//! The cpal backend on real Linux devices, with no speaker involved:
//! - **the ALSA loopback card** (`snd-aloop`: what is played on `hw:Loopback,0` is captured on `hw:Loopback,1`): the
//!   generic contract (`aethergate::contract::all`) on its playback side, then a 440 Hz sine played through one stream
//!   and captured through another, both through this backend;
//! - **an ALSA file sink** (a `type file` PCM over `null`, defined in `~/.asoundrc`), where a machine cannot load the
//!   loopback module: the sine played into it, on a normal thread (the sink keeps no clock), and read back from its
//!   file.
//!
//! Without the device each test says so and passes, unless `AETHERGATE_REQUIRE_LOOPBACK=1` (or, for the file sink,
//! `AETHERGATE_FILE_PCM=<its raw file>`) asks for it, as CI does.
//!
//! The guarded allocator is this binary's: an allocation inside a stream's callback (its realtime scope) ends it.
#![cfg(target_os = "linux")]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aethergate::contract::{self, Expect};
use aethergate::{
    Change, DeviceChoice, DeviceId, Direction, Event, EventSink, Granted, Host, Io, OpenRequest,
    Process, RoleReport, ThreadClass, Want,
};
use aethergate_cpal::{CLOCKLESS_NOTICE, CpalHost};

const PLAY: &str = "alsa:hw:CARD=Loopback,DEV=0";
const CAPTURE: &str = "alsa:hw:CARD=Loopback,DEV=1";
const FILE_PCM: &str = "alsa:aethergate_file";
const HZ: f32 = 440.0;
/// The file sink keeps no clock: it has played at least this many frames by the time it is found clockless.
const FILE_FRAMES: u64 = 48_000;

#[global_allocator]
static ALLOC: runecraft_rt::alloc_guard::GuardedAlloc = runecraft_rt::alloc_guard::GuardedAlloc;

/// The tests share one card: each holds this while it has a stream open, so they never contend for a device.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Takes the card, after installing the realtime panic hook this guarded binary needs (the contract's injected panic
/// unwinds out of a realtime scope; without the hook, the unwind's allocation ends the binary).
fn serial() -> std::sync::MutexGuard<'static, ()> {
    aethergate::runner::install_realtime_panic_hook();
    ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner())
}

fn has(host: &CpalHost, id: &str) -> bool {
    host.devices()
        .map(|d| d.iter().any(|i| i.id.0 == id))
        .unwrap_or(false)
}

fn loopback(host: &CpalHost) -> bool {
    if has(host, PLAY) && has(host, CAPTURE) {
        return true;
    }
    assert!(
        std::env::var_os("AETHERGATE_REQUIRE_LOOPBACK").is_none(),
        "AETHERGATE_REQUIRE_LOOPBACK is set but the loopback card is missing (modprobe snd-aloop)"
    );
    eprintln!("skipped: no ALSA loopback card (modprobe snd-aloop)");
    false
}

/// A 440 Hz sine at half scale on every channel, its phase carried across calls; counts the frames it has written.
struct Sine {
    rate: f32,
    phase: f32,
    played: Arc<AtomicU64>,
}

impl Sine {
    fn new() -> (Sine, Arc<AtomicU64>) {
        let played = Arc::new(AtomicU64::new(0));
        let s = Sine {
            rate: 48_000.0,
            phase: 0.0,
            played: played.clone(),
        };
        (s, played)
    }
}
impl Process for Sine {
    fn prepare(&mut self, g: &Granted) {
        self.rate = g.rate as f32;
    }
    fn process(&mut self, io: &mut Io<'_>) {
        for frame in io.output.chunks_mut(io.channels) {
            let v = 0.5 * (self.phase * std::f32::consts::TAU).sin();
            self.phase = (self.phase + HZ / self.rate) % 1.0;
            frame.fill(v);
        }
        self.played.fetch_add(io.frames as u64, Ordering::Relaxed);
    }
}

/// Keeps channel 0 of what it is given, into a buffer reserved up front (a test's capture: `try_lock`, never a wait).
struct Capture {
    kept: Arc<Mutex<Vec<f32>>>,
    calls: Arc<AtomicU64>,
}
impl Process for Capture {
    fn prepare(&mut self, _: &Granted) {}
    fn process(&mut self, io: &mut Io<'_>) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut k) = self.kept.try_lock() {
            let room = k.capacity() - k.len();
            k.extend(io.input.iter().step_by(io.channels).take(room));
        }
    }
}

/// The peak and the zero-crossing frequency of the second half of `s` at `rate`.
fn measure(s: &[f32], rate: u32) -> (f32, f32) {
    let tail = &s[s.len() / 2..];
    let peak = tail.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let ups = tail
        .windows(2)
        .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
        .count() as f32;
    (peak, ups / (tail.len() as f32 / rate as f32))
}

fn request(id: &str, direction: Direction) -> OpenRequest {
    let mut r = OpenRequest::new(direction);
    r.device = DeviceChoice::Id(DeviceId(id.into()));
    r.period_frames = Want::Require(1024);
    r.rate = Want::Require(48_000);
    r.configure = aethergate::Configure::MayConfigure;
    r
}

#[test]
fn the_loopback_keeps_the_generic_contract() {
    let _one = serial();
    let host = CpalHost::new();
    if !loopback(&host) {
        return;
    }
    let e = Expect::new(
        DeviceChoice::Id(DeviceId(PLAY.into())),
        Direction::Output,
        7,
        64,
        1024,
    );
    contract::all(&host, &e);
}

#[test]
fn a_sine_played_on_the_loopback_is_captured_on_its_other_side() {
    let _one = serial();
    let host = CpalHost::new();
    if !loopback(&host) {
        return;
    }
    let kept = Arc::new(Mutex::new(Vec::with_capacity(48_000 * 2)));
    let calls = Arc::new(AtomicU64::new(0));
    let capture = host
        .open(
            &request(CAPTURE, Direction::Input),
            Box::new(Capture {
                kept: kept.clone(),
                calls: calls.clone(),
            }),
        )
        .expect("the capture side opens");
    let play = host
        .open(&request(PLAY, Direction::Output), Box::new(Sine::new().0))
        .expect("the playback side opens");
    std::thread::sleep(Duration::from_millis(1500));
    let (pc, cc) = (play.counters().read(), capture.counters().read());
    let (role, rate) = (play.granted().role.clone(), play.granted().rate);
    play.close();
    capture.close();
    let s = kept.lock().unwrap().clone();
    eprintln!(
        "played {pc:?}\ncaptured {cc:?} ({} frames), role {role:?}",
        s.len()
    );
    assert!(
        s.len() > 24_000,
        "at least half a second captured ({} frames)",
        s.len()
    );
    let (peak, hz) = measure(&s, rate);
    assert!(
        (peak - 0.5).abs() < 0.01,
        "the captured peak is the played one: {peak}"
    );
    assert!(
        (hz - HZ).abs() < 2.0,
        "the captured frequency is the played one: {hz} Hz"
    );
    assert_eq!(pc.panics + cc.panics, 0);
}

#[test]
fn a_sine_played_into_an_alsa_file_sink_reaches_its_file() {
    let _one = serial();
    let Some(file) = std::env::var_os("AETHERGATE_FILE_PCM") else {
        eprintln!(
            "skipped: set AETHERGATE_FILE_PCM to the raw file of a `{FILE_PCM}` PCM (see the module docs)"
        );
        return;
    };
    let host = CpalHost::new();
    assert!(
        has(&host, FILE_PCM),
        "AETHERGATE_FILE_PCM is set but `{FILE_PCM}` is not listed"
    );
    let _ = std::fs::remove_file(&file);
    let mut r = request(FILE_PCM, Direction::Output);
    r.channels = Want::Require(2);
    // A file over `null` keeps no clock: it takes every period at once. Asked for realtime (the default), the stream's
    // thread would never block and the process's realtime CPU limit (`RLIMIT_RTTIME`) would end it with `SIGXCPU`;
    // the wall-clock check demotes it first and paces it from then on.
    assert_eq!(r.role, ThreadClass::Realtime);
    let (sink, events) = EventSink::channel(16);
    let _watch = host.watch(sink).expect("watch");
    let (sine, played) = Sine::new();
    let play = host.open(&r, Box::new(sine)).expect("the file sink opens");
    let promoted = matches!(play.granted().role, RoleReport::Realtime { .. });
    // Found clockless within a few seconds' worth of frames (3 s of lead growth), the notice posted.
    let t = Instant::now();
    let mut notice = false;
    while !notice && t.elapsed() < Duration::from_secs(10) {
        notice = matches!(
            events.recv_timeout(Duration::from_millis(100)),
            Ok(Event::Changed { ref id, what: Change::Other(ref w) }) if id.0 == FILE_PCM && w == CLOCKLESS_NOTICE
        );
    }
    assert!(notice, "the clockless notice was posted");
    assert!(played.load(Ordering::Relaxed) >= FILE_FRAMES);
    // Paced from then on: half a second of wall time plays about half a second of frames.
    let (f0, t0) = (played.load(Ordering::Relaxed), Instant::now());
    std::thread::sleep(Duration::from_millis(500));
    let (f1, dt) = (played.load(Ordering::Relaxed), t0.elapsed());
    let rate = play.granted().rate;
    let counters = play.counters().read();
    play.close();
    let per_second = (f1 - f0) as f64 / dt.as_secs_f64();
    assert!(
        (per_second / f64::from(rate) - 1.0).abs() < 0.15,
        "paced by the wall clock: {per_second:.0} frames/s at {rate} Hz"
    );
    assert_eq!(
        counters.role_lost,
        u64::from(promoted),
        "a promoted thread is demoted exactly once ({:?})",
        counters
    );
    eprintln!("file sink: promoted {promoted}, {counters:?}");
    // The sink writes what it is played (`format "raw"`): this backend's first choice, 32-bit float, interleaved stereo.
    let bytes = std::fs::read(&file).expect("the file sink wrote its file");
    let left: Vec<f32> = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|f| f32::from_le_bytes([f[0], f[1], f[2], f[3]]))
        .collect();
    assert!(
        left.len() as u64 >= FILE_FRAMES,
        "a second written ({} frames)",
        left.len()
    );
    // Bounded: about 3.5 s of audio (the burst until it is found, then paced), under the 10 s cap (4 MiB).
    assert!(bytes.len() < 10 * 48_000 * 8, "{} bytes", bytes.len());
    eprintln!("the file sink wrote {} bytes", bytes.len());
    let (peak, hz) = measure(&left, rate);
    assert!(
        (peak - 0.5).abs() < 0.01,
        "the written peak is the played one: {peak}"
    );
    assert!(
        (hz - HZ).abs() < 2.0,
        "the written frequency is the played one: {hz} Hz"
    );
}

/// A real, clocked device is never taken for a clockless one: ten seconds on the loopback card, asked for realtime,
/// keep the thread's role (no `role_lost`, no clockless notice) and play in real time.
#[test]
fn a_clocked_device_is_never_demoted() {
    let _one = serial();
    let host = CpalHost::new();
    if !loopback(&host) {
        return;
    }
    let (sink, events) = EventSink::channel(16);
    let _watch = host.watch(sink).expect("watch");
    let (sine, played) = Sine::new();
    let play = host
        .open(&request(PLAY, Direction::Output), Box::new(sine))
        .expect("the playback side opens");
    let t = Instant::now();
    std::thread::sleep(Duration::from_secs(10));
    let (frames, dt) = (played.load(Ordering::Relaxed), t.elapsed());
    let (role, rate, counters) = (
        play.granted().role.clone(),
        play.granted().rate,
        play.counters().read(),
    );
    play.close();
    eprintln!("ten seconds: {frames} frames, role {role:?}, {counters:?}");
    assert_eq!(counters.role_lost, 0, "never demoted");
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|e| matches!(e, Event::Changed { what: Change::Other(ref w), .. } if w == CLOCKLESS_NOTICE)),
        "no clockless notice"
    );
    let per_second = frames as f64 / dt.as_secs_f64();
    assert!(
        (per_second / f64::from(rate) - 1.0).abs() < 0.05,
        "real time: {per_second:.0} frames/s at {rate} Hz"
    );
}

/// Writes silence: a real speaker stays quiet while the stream runs.
struct Silence;
impl Process for Silence {
    fn prepare(&mut self, _: &Granted) {}
    fn process(&mut self, io: &mut Io<'_>) {
        io.output.fill(0.0);
    }
}

/// The machine's real default output (ALSA `default`: a sound server's ALSA plugin where one runs, PulseAudio or
/// pipewire-alsa, which negotiate their own large buffers), asked for realtime with a small period, for two minutes:
/// never taken for a clockless device. Only with `AETHERGATE_REAL_DEFAULT=1` (a real sound card; never CI). It plays
/// silence.
#[test]
fn the_real_default_output_is_never_demoted() {
    if std::env::var_os("AETHERGATE_REAL_DEFAULT").is_none() {
        eprintln!("skipped: set AETHERGATE_REAL_DEFAULT=1 on a machine with a real sound card");
        return;
    }
    let _one = serial();
    let host = CpalHost::new();
    let secs: u64 = std::env::var("AETHERGATE_REAL_DEFAULT_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(120);
    let (sink, events) = EventSink::channel(64);
    let _watch = host.watch(sink).expect("watch");
    let mut r = OpenRequest::new(Direction::Output);
    r.period_frames = Want::Prefer(64);
    let play = host
        .open(&r, Box::new(Silence))
        .expect("the default output opens");
    let g = play.granted().clone();
    let t = Instant::now();
    std::thread::sleep(Duration::from_secs(secs));
    let (counters, dt) = (play.counters().read(), t.elapsed());
    play.close();
    eprintln!(
        "{} for {:.0} s: {} Hz, period {}, role {:?}, {counters:?}",
        g.device.0,
        dt.as_secs_f64(),
        g.rate,
        g.period_frames,
        g.role
    );
    assert_eq!(counters.role_lost, 0, "never demoted");
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|e| matches!(e, Event::Changed { what: Change::Other(ref w), .. } if w == CLOCKLESS_NOTICE)),
        "no clockless notice"
    );
    let per_second = counters.frames as f64 / dt.as_secs_f64();
    assert!(
        (per_second / f64::from(g.rate) - 1.0).abs() < 0.02,
        "real time: {per_second:.0} frames/s at {} Hz",
        g.rate
    );
}
