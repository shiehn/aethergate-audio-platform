//! The backend on a simulated device. No CoreAudio function is called.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use aethergate::contract::{self, Expect};
use aethergate::runner::install_realtime_panic_hook;
use aethergate::*;

use crate::hal::{
    self, Cycle, Hal, HalError, Handler, Input, IoProcId, Latency, ListenerId, MicrophoneAccess,
    Output, RawBuffer, Stamp, fourcc,
};
use crate::host::CoreAudioHost;

#[global_allocator]
static GUARD: runecraft_rt::alloc_guard::GuardedAlloc = runecraft_rt::alloc_guard::GuardedAlloc;

const SPEAKERS: u32 = 41;
const MICROPHONE: u32 = 7;

/// The running device thread and its stop flag.
type Running = Option<(Arc<AtomicBool>, JoinHandle<()>)>;
/// A change made to the device, and the event it should post.
type Case = (fn(&mut Sim), Event);

struct Sim {
    alive: bool,
    rate: f64,
    block: u32,
    /// Frames in each call, when the device gives more than its block.
    oversized: Option<usize>,
    layout: Vec<u32>,
    input_layout: Vec<u32>,
    /// What the speakers have as inputs, and the microphone as outputs: none, unless it is a combined device.
    other_layout: Vec<u32>,
    /// How many of those streams the callback has switched off.
    switched_off: usize,
    switch_offs: usize,
    fail_switch_off: bool,
    /// The speakers' first stream's terminal type, their data source, and another process's IO on them.
    terminal: u32,
    source: Option<u32>,
    elsewhere: bool,
    /// An input ran without the user's permission.
    prompted: bool,
    running: bool,
    access: MicrophoneAccess,
    /// The input gives exact zeros.
    quiet: bool,
    /// The device stops calling, and says nothing.
    stall: bool,
    /// Which HAL calls touched the microphone's settings or callbacks.
    microphone_used: bool,
    hog: i32,
    is_f32: bool,
    stuck_rate: bool,
    extra_device: bool,
    fail_create: bool,
    fail_start: bool,
    fail_stop: bool,
    handler: Option<Arc<dyn Handler>>,
    overloads: Option<Arc<AtomicU64>>,
    /// The order of registrations and removals.
    log: Vec<&'static str>,
    writes: Vec<f64>,
}

#[derive(Clone)]
struct Fake {
    sim: Arc<Mutex<Sim>>,
    /// The last cycle's samples, one buffer after another.
    heard: Arc<Mutex<Vec<f32>>>,
    /// Frames the device's clock skips before its next cycle.
    skip: Arc<AtomicU64>,
    run: Arc<Mutex<Running>>,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            sim: Arc::new(Mutex::new(Sim {
                alive: true,
                rate: 48_000.0,
                block: 128,
                oversized: None,
                layout: vec![2],
                input_layout: vec![1],
                other_layout: vec![],
                switched_off: 0,
                switch_offs: 0,
                fail_switch_off: false,
                terminal: 0,
                source: None,
                elsewhere: false,
                prompted: false,
                running: false,
                access: MicrophoneAccess::Allowed,
                quiet: false,
                stall: false,
                microphone_used: false,
                hog: -1,
                is_f32: true,
                stuck_rate: false,
                extra_device: false,
                fail_create: false,
                fail_start: false,
                fail_stop: false,
                handler: None,
                overloads: None,
                log: Vec::new(),
                writes: Vec::new(),
            })),
            heard: Arc::default(),
            skip: Arc::default(),
            run: Arc::default(),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Sim) -> T) -> T {
        f(&mut self.sim.lock().unwrap())
    }

    fn host(&self) -> CoreAudioHost {
        CoreAudioHost::over(Box::new(self.clone()))
    }

    fn halt(&self) {
        if let Some((stop, thread)) = self.run.lock().unwrap().take() {
            stop.store(true, Ordering::Release);
            thread.join().unwrap();
        }
    }
}

const FAILED: HalError = HalError::Status {
    call: "a simulated call",
    status: -50,
};

impl Hal for Fake {
    fn devices(&mut self) -> Result<Vec<hal::DeviceId>, HalError> {
        Ok(if self.with(|s| s.extra_device) {
            vec![SPEAKERS, 7, 50]
        } else {
            vec![SPEAKERS, 7]
        })
    }
    fn default_device(&mut self, dir: Direction) -> Result<hal::DeviceId, HalError> {
        Ok(if dir == Direction::Input {
            MICROPHONE
        } else {
            SPEAKERS
        })
    }
    fn uid(&mut self, dev: hal::DeviceId) -> Result<String, HalError> {
        Ok(format!("sim-{dev}"))
    }
    fn name(&mut self, _: hal::DeviceId) -> Result<String, HalError> {
        Ok("Simulated speakers".into())
    }
    fn transport_type(&mut self, _: hal::DeviceId) -> Result<u32, HalError> {
        Ok(fourcc(b"bltn"))
    }
    fn terminal_type(&mut self, dev: hal::DeviceId, _: Direction) -> Result<u32, HalError> {
        Ok(if dev == MICROPHONE {
            fourcc(b"micr")
        } else {
            self.with(|s| s.terminal)
        })
    }
    fn data_source(&mut self, dev: hal::DeviceId, _: Direction) -> Result<Option<u32>, HalError> {
        Ok(if dev == MICROPHONE {
            None
        } else {
            self.with(|s| s.source)
        })
    }
    fn running_somewhere(&mut self, dev: hal::DeviceId) -> Result<bool, HalError> {
        Ok(self.with(|s| (s.running && dev == SPEAKERS) || s.elsewhere))
    }
    fn layout(&mut self, dev: hal::DeviceId, dir: Direction) -> Result<Vec<u32>, HalError> {
        Ok(match (dev, dir) {
            (MICROPHONE, Direction::Input) => self.with(|s| s.input_layout.clone()),
            (MICROPHONE, _) | (_, Direction::Input) => self.with(|s| s.other_layout.clone()),
            _ => self.with(|s| s.layout.clone()),
        })
    }
    fn is_f32(&mut self, _: hal::DeviceId, _: Direction) -> Result<bool, HalError> {
        Ok(self.with(|s| s.is_f32))
    }
    fn output_channel_name(&mut self, _: hal::DeviceId, channel: u32) -> Result<String, HalError> {
        Ok(if channel == 1 {
            "Main L".into()
        } else {
            String::new()
        })
    }
    fn nominal_sample_rate(&mut self, _: hal::DeviceId) -> Result<f64, HalError> {
        Ok(self.with(|s| s.rate))
    }
    fn available_nominal_sample_rates(
        &mut self,
        _: hal::DeviceId,
    ) -> Result<Vec<(f64, f64)>, HalError> {
        Ok(vec![(44_100.0, 44_100.0), (48_000.0, 48_000.0)])
    }
    fn set_nominal_sample_rate(&mut self, _: hal::DeviceId, hz: f64) -> Result<(), HalError> {
        self.with(|s| {
            s.writes.push(hz);
            if !s.stuck_rate {
                s.rate = hz;
            }
        });
        Ok(())
    }
    fn buffer_frame_size(&mut self, _: hal::DeviceId) -> Result<u32, HalError> {
        Ok(self.with(|s| s.block))
    }
    fn latency(&mut self, _: hal::DeviceId, _: Direction) -> Result<Latency, HalError> {
        Ok(Latency {
            device: 31,
            safety_offset: 17,
            stream: 9,
        })
    }
    fn clock_domain(&mut self, dev: hal::DeviceId) -> Result<u32, HalError> {
        Ok(if dev == MICROPHONE { 0 } else { 5 })
    }
    fn microphone_access(&mut self) -> Result<MicrophoneAccess, HalError> {
        Ok(self.with(|s| s.access))
    }
    fn hog_mode_owner(&mut self, _: hal::DeviceId) -> Result<i32, HalError> {
        Ok(self.with(|s| s.hog))
    }
    fn is_alive(&mut self, _: hal::DeviceId) -> Result<bool, HalError> {
        Ok(self.with(|s| s.alive))
    }
    fn create_io_proc(
        &mut self,
        dev: hal::DeviceId,
        handler: Arc<dyn Handler>,
    ) -> Result<IoProcId, HalError> {
        self.with(|s| {
            if s.fail_create {
                return Err(FAILED);
            }
            s.log.push("create");
            s.microphone_used |= dev == MICROPHONE;
            s.switched_off = 0;
            s.handler = Some(handler);
            Ok(IoProcId(1))
        })
    }
    fn streams(&mut self, dev: hal::DeviceId, dir: Direction) -> Result<Vec<u32>, HalError> {
        let streams = self.layout(dev, dir)?.len() as u32;
        Ok((100..100 + streams).collect())
    }
    fn switch_off(
        &mut self,
        dev: hal::DeviceId,
        _: IoProcId,
        dir: Direction,
        count: usize,
    ) -> Result<(), HalError> {
        assert_eq!(dir == Direction::Output, dev == MICROPHONE);
        self.with(|s| {
            s.log.push("switch off");
            if s.fail_switch_off || count != s.other_layout.len() {
                return Err(FAILED);
            }
            s.switched_off = count;
            s.switch_offs += 1;
            Ok(())
        })
    }
    fn start(&mut self, dev: hal::DeviceId, _: IoProcId) -> Result<(), HalError> {
        let (handler, block) = self.with(|s| {
            if s.fail_start {
                return Err(FAILED);
            }
            s.log.push("start");
            s.running = true;
            let inputs_on = dev == MICROPHONE || s.switched_off < s.other_layout.len();
            s.prompted |= inputs_on && s.access != MicrophoneAccess::Allowed;
            let frames = s.oversized.unwrap_or(s.block as usize);
            Ok((s.handler.clone().unwrap(), frames))
        })?;
        let (inputs, outputs) = (
            self.layout(dev, Direction::Input)?,
            self.layout(dev, Direction::Output)?,
        );
        let stop = Arc::new(AtomicBool::new(false));
        let (stopping, fake) = (stop.clone(), self.clone());
        let thread = thread::spawn(move || {
            let mut at = 0u64;
            while !stopping.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
                let (quiet, stall) = fake.with(|s| (s.quiet, s.stall));
                if stall {
                    continue;
                }
                // Input channel c, counted from 1 over all buffers, holds c plus a small step for each frame.
                let mut first = 0;
                let mut recorded: Vec<Vec<f32>> = Vec::new();
                for width in inputs.iter().map(|w| *w as usize) {
                    let sample =
                        |i: usize| (first + i % width + 1) as f32 + (i / width) as f32 / 1024.0;
                    recorded.push(
                        (0..width * block)
                            .map(|i| if quiet { 0.0 } else { sample(i) })
                            .collect(),
                    );
                    first += width;
                }
                let mut played: Vec<Vec<f32>> = outputs
                    .iter()
                    .map(|w| vec![9.0; *w as usize * block])
                    .collect();
                let (mut given, mut wanted) =
                    (raw(&mut recorded, &inputs), raw(&mut played, &outputs));
                let unused = if dev == MICROPHONE {
                    &mut wanted
                } else {
                    &mut given
                };
                let off = fake.with(|s| s.switched_off);
                for b in unused.iter_mut().take(off) {
                    b.data = std::ptr::null_mut();
                }
                at += fake.skip.swap(0, Ordering::Relaxed);
                let time = Stamp {
                    sample_time: Some(at as f64),
                    host_ticks: Some(1_000 + at),
                };
                // SAFETY: the buffers point into `recorded` and `played`, which nothing else uses during the call.
                let mut cycle = unsafe {
                    Cycle {
                        input: Input::new(&given),
                        input_time: time,
                        output: Output::new(&wanted),
                        output_time: time,
                    }
                };
                handler.io(&mut cycle);
                at += block as u64;
                *fake.heard.lock().unwrap() = played.concat();
            }
        });
        *self.run.lock().unwrap() = Some((stop, thread));
        Ok(())
    }
    fn stop(&mut self, _: hal::DeviceId, _: IoProcId) -> Result<(), HalError> {
        if self.with(|s| s.fail_stop) {
            return Err(FAILED);
        }
        self.with(|s| {
            s.log.push("stop");
            s.running = false;
        });
        self.halt();
        Ok(())
    }
    fn destroy_io_proc(&mut self, _: hal::DeviceId, _: IoProcId) -> Result<(), HalError> {
        self.halt();
        let handler = self.with(|s| {
            s.log.push("destroy");
            s.handler.take()
        });
        drop(handler);
        Ok(())
    }
    fn add_overload_listener(
        &mut self,
        _: hal::DeviceId,
        count: Arc<AtomicU64>,
    ) -> Result<ListenerId, HalError> {
        self.with(|s| {
            s.log.push("listen");
            s.overloads = Some(count);
        });
        Ok(ListenerId(2))
    }
    fn remove_overload_listener(
        &mut self,
        _: hal::DeviceId,
        _: ListenerId,
    ) -> Result<(), HalError> {
        self.with(|s| {
            s.log.push("unlisten");
            s.overloads = None;
        });
        Ok(())
    }
}

fn raw(data: &mut [Vec<f32>], layout: &[u32]) -> Vec<RawBuffer> {
    data.iter_mut()
        .zip(layout)
        .map(|(d, c)| RawBuffer {
            channels: *c,
            bytes: d.len() as u32 * 4,
            data: d.as_mut_ptr().cast::<c_void>(),
        })
        .collect()
}

/// Writes 1, 2, 3... on the channels, and keeps the flags it was given.
struct Numbered(Arc<AtomicU64>);

impl Process for Numbered {
    fn prepare(&mut self, _: &Granted) {}
    fn process(&mut self, io: &mut Io<'_>) {
        self.0.fetch_or(u64::from(io.time.flags), Ordering::Relaxed);
        for (i, s) in io.output.iter_mut().enumerate() {
            *s = (i % io.channels + 1) as f32;
        }
    }
}

fn numbered() -> Box<dyn Process> {
    Box::new(Numbered(Arc::default()))
}

fn wait(what: &str, done: impl Fn() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "never reached: {what}"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

fn output() -> OpenRequest {
    OpenRequest::new(Direction::Output)
}

#[test]
fn the_backend_keeps_the_hosts_contract() {
    install_realtime_panic_hook();
    let expect = Expect::new(DeviceChoice::Default, Direction::Output, 12_345, 3, 128);
    contract::all(&Fake::new().host(), &expect);
}

#[test]
fn devices_and_channel_names() {
    let fake = Fake::new();
    fake.with(|s| s.layout = vec![2, 1]);
    let host = fake.host();
    let devices = host.devices().unwrap();
    assert_eq!(devices.len(), 2);
    let mic = &devices[1];
    assert_eq!(mic.directions, [Direction::Input]);
    assert_eq!(
        (mic.output_channels, mic.input_channels, mic.is_default),
        (None, Some(1), true)
    );
    let d = &devices[0];
    assert_eq!(
        (d.output_channels, d.is_default, d.transport),
        (Some(3), true, Transport::BuiltIn)
    );
    assert_eq!(d.rates, [44_100, 48_000]);
    assert_eq!(
        host.output_channel_names(&d.id).unwrap(),
        ["Main L", "Output 2", "Output 3"]
    );
    assert_eq!(
        host.output_channel_names(&DeviceId("none".into())),
        Err(HostError::NoSuchDevice)
    );
}

#[test]
fn a_stream_reports_its_latency_and_closes_in_order() {
    let fake = Fake::new();
    let stream = fake.host().open(&output(), numbered()).unwrap();
    let g = stream.granted();
    assert_eq!((g.rate, g.period_frames, g.channels), (48_000, 128, 2));
    let l = g.latency;
    assert_eq!(
        (
            l.output_device_frames,
            l.output_safety_frames,
            l.buffer_frames
        ),
        (Some(31 + 9), Some(17), Some(128))
    );
    stream.close();
    assert_eq!(
        fake.with(|s| s.log.clone()),
        ["listen", "create", "start", "stop", "destroy", "unlisten"]
    );
    assert!(
        fake.with(|s| s.writes.is_empty()),
        "a plain open writes nothing to the device"
    );
}

#[test]
fn channels_map_across_the_devices_buffers() {
    for (layout, channels, frame) in [
        (vec![2], 2, vec![1.0, 2.0]),
        (vec![1, 1], 2, vec![1.0, 2.0]),
        (vec![1, 3], 2, vec![1.0, 2.0, 0.0, 0.0]),
        (vec![4], 1, vec![1.0, 0.0, 0.0, 0.0]),
        (vec![2, 2], 3, vec![1.0, 2.0, 3.0, 0.0]),
    ] {
        let fake = Fake::new();
        fake.with(|s| s.layout = layout.clone());
        let mut req = output();
        req.channels = Want::Require(channels);
        let stream = fake.host().open(&req, numbered()).unwrap();
        let want: Vec<f32> = layout
            .iter()
            .scan(0, |first, &width| {
                let part = &frame[*first..*first + width as usize];
                *first += width as usize;
                Some(part.repeat(128))
            })
            .flatten()
            .collect();
        wait("the numbered channels", || {
            *fake.heard.lock().unwrap() == want
        });
        stream.close();
    }
}

#[test]
fn the_rate_changes_only_when_allowed() {
    let fake = Fake::new();
    let mut req = output();
    req.rate = Want::Require(44_100);
    assert!(matches!(
        fake.host().open(&req, numbered()),
        Err(OpenError::Unsupported { .. })
    ));
    assert!(fake.with(|s| s.writes.is_empty()));

    req.configure = Configure::MayConfigure;
    let stream = fake.host().open(&req, numbered()).unwrap();
    assert_eq!(stream.granted().rate, 44_100);
    stream.close();
    assert_eq!(fake.with(|s| s.writes.clone()), [44_100.0]);
}

#[test]
fn a_failed_open_puts_the_rate_back_and_leaves_nothing() {
    for broken in ["rate", "create", "start"] {
        let fake = Fake::new();
        fake.with(|s| match broken {
            "rate" => s.stuck_rate = true,
            "create" => s.fail_create = true,
            _ => s.fail_start = true,
        });
        let mut req = output();
        req.rate = Want::Require(44_100);
        req.configure = Configure::MayConfigure;
        assert!(fake.host().open(&req, numbered()).is_err(), "{broken}");
        fake.with(|s| {
            assert_eq!(s.writes, [44_100.0, 48_000.0], "{broken}");
            assert!(
                s.handler.is_none() && s.overloads.is_none(),
                "{broken}: {:?}",
                s.log
            );
        });
    }
}

#[test]
fn refusals() {
    let refused = |set: fn(&mut Sim), req: &OpenRequest| {
        let fake = Fake::new();
        fake.with(set);
        fake.host().open(req, numbered()).unwrap_err()
    };
    assert_eq!(
        refused(|s| s.hog = 1, &output()),
        OpenError::Busy { pid: Some(1) }
    );
    assert!(matches!(
        refused(|s| s.is_f32 = false, &output()),
        OpenError::Unsupported { .. }
    ));
    assert!(matches!(
        refused(|s| s.block = 16, &output()),
        OpenError::BelowFloor { .. }
    ));
    assert_eq!(
        refused(|s| s.layout = vec![], &output()),
        OpenError::NoDevice
    );
    let mut req = output();
    req.device = DeviceChoice::Id(DeviceId("none".into()));
    assert_eq!(refused(|_| (), &req), OpenError::NoSuchDevice);
    let mut req = output();
    req.period_frames = Want::Require(256);
    assert!(matches!(
        refused(|_| (), &req),
        OpenError::Unsupported { .. }
    ));
}

#[test]
fn a_lost_or_changed_device_stops_the_stream_and_posts_once() {
    let id = || DeviceId("sim-41".into());
    let cases: [Case; 3] = [
        (|s| s.alive = false, Event::Lost(id())),
        (
            |s| s.rate = 44_100.0,
            Event::Changed {
                id: id(),
                what: Change::Rate(44_100),
            },
        ),
        (
            |s| s.block = 256,
            Event::Changed {
                id: id(),
                what: Change::Period(256),
            },
        ),
    ];
    for (change, event) in cases {
        let fake = Fake::new();
        let host = fake.host();
        let (sink, events) = EventSink::channel(8);
        let watch = host.watch(sink).unwrap();
        let stream = host.open(&output(), numbered()).unwrap();
        fake.with(change);
        assert_eq!(events.recv_timeout(Duration::from_secs(10)).unwrap(), event);
        assert!(stream.is_stopped());
        assert!(
            events.recv_timeout(Duration::from_millis(250)).is_err(),
            "posted once"
        );
        stream.close();
        drop(watch);
    }
}

#[test]
fn a_new_device_is_posted() {
    let fake = Fake::new();
    let (sink, events) = EventSink::channel(8);
    let _watch = fake.host().watch(sink).unwrap();
    fake.with(|s| s.extra_device = true);
    assert_eq!(
        events.recv_timeout(Duration::from_secs(10)).unwrap(),
        Event::Added(DeviceId("sim-50".into()))
    );
}

#[test]
fn overloads_are_counted() {
    let fake = Fake::new();
    let stream = fake.host().open(&output(), numbered()).unwrap();
    let overload = |n| {
        fake.with(|s| {
            s.overloads
                .as_ref()
                .unwrap()
                .fetch_add(n, Ordering::Relaxed)
        })
    };
    overload(3);
    wait("three overloads", || stream.counters().read().starved == 3);
    overload(2);
    wait("five overloads", || stream.counters().read().starved == 5);
    stream.close();
}

#[test]
fn a_skip_in_the_devices_clock_is_flagged() {
    let (fake, flags) = (Fake::new(), Arc::new(AtomicU64::new(0)));
    let stream = fake
        .host()
        .open(&output(), Box::new(Numbered(flags.clone())))
        .unwrap();
    wait("ten calls", || stream.counters().read().callbacks >= 10);
    assert_eq!(
        flags.load(Ordering::Relaxed),
        0,
        "a steady clock has no flag"
    );
    fake.skip.store(64, Ordering::Relaxed);
    wait("the flag", || {
        flags.load(Ordering::Relaxed) == u64::from(DISCONTINUITY)
    });
    stream.close();
}

#[test]
fn a_pause_rests_the_device_and_is_no_skip() {
    let (fake, flags) = (Fake::new(), Arc::new(AtomicU64::new(0)));
    // A long period (4096 frames, 85 ms): a call is late only after 170 ms, which a busy machine's scheduler does not
    // reach, while the pause below lasts longer than that, so a pause counted as late still shows.
    fake.with(|s| s.block = 4096);
    let stream = fake
        .host()
        .open(&output(), Box::new(Numbered(flags.clone())))
        .unwrap();
    let frames = || stream.counters().read().frames;
    wait("the first frames", || frames() > 0);
    stream.pause().unwrap();
    assert!(
        fake.run.lock().unwrap().is_none(),
        "the device's thread has ended"
    );
    let at = frames();
    // The device's clock moves on while nothing plays.
    fake.skip.store(48_000, Ordering::Relaxed);
    thread::sleep(Duration::from_millis(400));
    stream.resume().unwrap();
    wait("frames after the pause", || frames() > at);
    assert_eq!(
        flags.load(Ordering::Relaxed),
        0,
        "no skip and no reset is reported"
    );
    assert_eq!(
        stream.counters().read().late,
        0,
        "the pause is not a late call"
    );
    fake.with(|s| s.fail_start = true);
    stream.pause().unwrap();
    assert!(stream.resume().is_err());
    stream.close();
    assert!(fake.with(|s| s.handler.is_none() && s.overloads.is_none()));
}

#[test]
fn pausing_and_resuming_twice_touch_the_device_once() {
    let fake = Fake::new();
    let stream = fake.host().open(&output(), numbered()).unwrap();
    let count = |what| fake.with(|s| s.log.iter().filter(|l| **l == what).count());
    stream.resume().unwrap();
    assert_eq!(
        (count("start"), count("stop")),
        (1, 0),
        "a running stream is not started again"
    );
    stream.pause().unwrap();
    stream.pause().unwrap();
    assert_eq!(
        (count("start"), count("stop")),
        (1, 1),
        "a paused stream is not stopped again"
    );
    stream.resume().unwrap();
    stream.resume().unwrap();
    assert_eq!((count("start"), count("stop")), (2, 1));
    // A device that will not stop plays on, and the next pause tries again.
    fake.with(|s| s.fail_stop = true);
    assert!(stream.pause().is_err());
    let at = stream.counters().read().frames;
    wait("frames after a failed pause", || {
        stream.counters().read().frames > at
    });
    fake.with(|s| s.fail_stop = false);
    stream.pause().unwrap();
    assert_eq!((count("start"), count("stop")), (2, 2));
    stream.close();
}

/// One call's time and samples.
type Block = (IoTime, Vec<f32>);

/// Keeps what an input stream was given.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<Block>>>);

impl Process for Recorder {
    fn prepare(&mut self, _: &Granted) {
        self.0.lock().unwrap().reserve(100_000);
    }
    fn process(&mut self, io: &mut Io<'_>) {
        assert!(io.output.is_empty());
        // Test only: the copy allocates, so it is made outside the realtime scope's rule.
        runecraft_rt::alloc_guard::leave_realtime_for_unwind();
        self.0.lock().unwrap().push((io.time, io.input.to_vec()));
    }
}

fn input() -> OpenRequest {
    OpenRequest::new(Direction::Input)
}

#[test]
fn an_input_keeps_the_hosts_contract() {
    install_realtime_panic_hook();
    let expect = Expect::new(DeviceChoice::Default, Direction::Input, 12_345, 2, 128);
    contract::all(&Fake::new().host(), &expect);
}

#[test]
fn an_input_opens_only_when_the_microphone_is_allowed() {
    for (access, error) in [
        (MicrophoneAccess::NotAsked, OpenError::PermissionNeeded),
        (MicrophoneAccess::Denied, OpenError::Denied),
        (MicrophoneAccess::Restricted, OpenError::Denied),
    ] {
        let fake = Fake::new();
        fake.with(|s| s.access = access);
        assert_eq!(fake.host().microphone_access(), Ok(access));
        assert_eq!(fake.host().open(&input(), numbered()).unwrap_err(), error);
        fake.with(|s| {
            assert!(
                !s.microphone_used && s.log.is_empty(),
                "nothing is opened: {:?}",
                s.log
            )
        });
        // Playing needs no microphone.
        fake.host().open(&output(), numbered()).unwrap().close();
    }
}

#[test]
fn an_input_gives_its_channels_times_and_latency() {
    for (layout, channels, first) in [
        (vec![1], 1, vec![1.0]),
        (vec![2], 2, vec![1.0, 2.0]),
        (vec![1, 1], 2, vec![1.0, 2.0]),
        (vec![2, 2], 3, vec![1.0, 2.0, 3.0]),
        (vec![4], 2, vec![1.0, 2.0]),
    ] {
        let (fake, kept) = (Fake::new(), Recorder::default());
        fake.with(|s| s.input_layout = layout);
        let mut req = input();
        req.channels = Want::Require(channels);
        let stream = fake.host().open(&req, Box::new(kept.clone())).unwrap();
        let l = stream.granted().latency;
        assert_eq!(
            (l.input_device_frames, l.output_device_frames),
            (Some(31 + 17 + 9), None)
        );
        assert_eq!(stream.granted().clock_domain, None, "0 means unknown");
        wait("three blocks", || kept.0.lock().unwrap().len() >= 3);
        stream.close();
        let blocks = kept.0.lock().unwrap();
        for pair in blocks.windows(2) {
            assert_eq!(pair[1].0.device_frame - pair[0].0.device_frame, 128);
            assert_eq!((pair[1].0.lost_frames, pair[1].0.flags), (0, 0));
        }
        let (time, block) = &blocks[0];
        assert_eq!(
            time.host_ns,
            runecraft_rt::clock::ticks_to_ns(1_000 + time.device_frame),
            "when it was captured"
        );
        for (k, frame) in block.chunks(channels.into()).enumerate() {
            let want: Vec<f32> = first.iter().map(|c| c + k as f32 / 1024.0).collect();
            assert_eq!(frame, want);
        }
    }
    let fake = Fake::new();
    let stream = fake.host().open(&output(), numbered()).unwrap();
    assert_eq!(stream.granted().clock_domain, Some(5));
    stream.close();
}

fn lose_input(oversized: Option<usize>) {
    let (fake, kept) = (Fake::new(), Recorder::default());
    fake.with(|s| s.oversized = oversized);
    let stream = fake.host().open(&input(), Box::new(kept.clone())).unwrap();
    wait("a block", || !kept.0.lock().unwrap().is_empty());
    fake.skip.store(777, Ordering::Relaxed);
    let lost = || {
        kept.0
            .lock()
            .unwrap()
            .iter()
            .map(|b| b.0.lost_frames)
            .collect::<Vec<_>>()
    };
    wait("the loss", || lost().iter().any(|n| *n > 0));
    thread::sleep(Duration::from_millis(20));
    assert_eq!(stream.counters().read().input_discontinuities, 1);
    stream.close();
    assert_eq!(lost().iter().sum::<u64>(), 777);
    assert_eq!(lost().iter().filter(|n| **n > 0).count(), 1);
    for pair in kept.0.lock().unwrap().windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let expected = a.0.device_frame + a.1.len() as u64 + b.0.lost_frames;
        assert_eq!(
            b.0.device_frame, expected,
            "no frame is missing or repeated"
        );
    }
}

#[test]
fn lost_input_is_counted_exactly_and_told_once() {
    lose_input(None);
}

#[test]
fn a_loss_before_an_oversized_call_is_told_once() {
    lose_input(Some(20_000));
}

#[test]
fn nothing_is_written_to_an_input_device() {
    let fake = Fake::new();
    let mut req = input();
    req.configure = Configure::MayConfigure;
    req.rate = Want::Prefer(44_100);
    let stream = fake.host().open(&req, numbered()).unwrap();
    assert_eq!(stream.granted().rate, 48_000);
    stream.close();
    req.rate = Want::Require(44_100);
    assert!(matches!(
        fake.host().open(&req, numbered()),
        Err(OpenError::Unsupported { .. })
    ));
    assert!(fake.with(|s| s.writes.is_empty()));
}

#[test]
fn silence_is_counted_from_the_start_and_after_sound_stops() {
    let fake = Fake::new();
    fake.with(|s| s.quiet = true);
    let stream = fake.host().open(&input(), numbered()).unwrap();
    let silent = || stream.counters().read().input_silent_frames;
    wait("silence from the start", || silent() > 1_000);
    fake.with(|s| s.quiet = false);
    wait("sound", || silent() == 0);
    fake.with(|s| s.quiet = true);
    wait("silence after sound", || silent() > 1_000);
    stream.close();
}

#[test]
fn an_input_that_stops_being_called_is_lost_but_a_paused_one_is_not() {
    let fake = Fake::new();
    let host = fake.host();
    let (sink, events) = EventSink::channel(8);
    let _watch = host.watch(sink).unwrap();
    let stream = host.open(&input(), numbered()).unwrap();
    wait("a call", || stream.counters().read().callbacks > 2);
    stream.pause().unwrap();
    assert!(
        events.recv_timeout(Duration::from_millis(1_500)).is_err(),
        "a pause is not a loss"
    );
    stream.resume().unwrap();
    wait("a call after the pause", || {
        !stream.is_stopped() && stream.counters().read().late == 0
    });
    fake.with(|s| s.stall = true);
    assert_eq!(
        events.recv_timeout(Duration::from_secs(10)).unwrap(),
        Event::Lost(DeviceId("sim-7".into()))
    );
    assert!(stream.is_stopped());
    stream.close();
}

const REFUSES: [MicrophoneAccess; 3] = [
    MicrophoneAccess::NotAsked,
    MicrophoneAccess::Denied,
    MicrophoneAccess::Restricted,
];

#[test]
fn playing_switches_the_devices_inputs_off() {
    for access in REFUSES {
        let fake = Fake::new();
        fake.with(|s| (s.access, s.other_layout) = (access, vec![2, 1]));
        let stream = fake.host().open(&output(), numbered()).unwrap();
        wait("sound", || fake.heard.lock().unwrap().contains(&1.0));
        stream.pause().unwrap();
        // The device changed during the pause.
        fake.with(|s| (s.other_layout, s.switched_off) = (vec![2, 2, 2], 0));
        stream.resume().unwrap();
        assert!(fake.with(|s| s.running && s.switched_off == 3 && !s.prompted));
        stream.close();
    }
}

#[test]
fn an_input_leaves_the_devices_outputs_off() {
    let (fake, kept) = (Fake::new(), Recorder::default());
    fake.with(|s| s.other_layout = vec![2]);
    let stream = fake.host().open(&input(), Box::new(kept.clone())).unwrap();
    wait("a block", || !kept.0.lock().unwrap().is_empty());
    assert_eq!(fake.with(|s| s.switched_off), 1);
    stream.close();
    // Outputs that stay on ask nobody for anything, so they do not stop a recording.
    fake.with(|s| s.fail_switch_off = true);
    fake.host().open(&input(), numbered()).unwrap().close();
}

#[test]
fn a_device_without_the_other_direction_is_told_nothing() {
    let fake = Fake::new();
    fake.host().open(&output(), numbered()).unwrap().close();
    fake.host().open(&input(), numbered()).unwrap().close();
    assert!(!fake.with(|s| s.log.contains(&"switch off")));
}

#[test]
fn an_output_plays_even_if_its_inputs_stay_on() {
    for access in REFUSES {
        let fake = Fake::new();
        fake.with(|s| (s.access, s.other_layout, s.fail_switch_off) = (access, vec![2], true));
        let host = fake.host();
        let (sink, events) = EventSink::channel(8);
        let _watch = host.watch(sink).unwrap();
        let stream = host.open(&output(), numbered()).unwrap();
        let told = stream.granted().fallback.clone().unwrap();
        assert!(told.contains("inputs could not be switched off"), "{told}");
        wait("sound", || fake.heard.lock().unwrap().contains(&1.0));
        stream.pause().unwrap();
        stream.resume().unwrap();
        fake.with(|s| s.other_layout = vec![2, 2]);
        assert!(
            events.recv_timeout(Duration::from_millis(300)).is_err(),
            "told once"
        );
        assert!(!stream.is_stopped());
        stream.close();
    }
}

#[test]
fn inputs_that_appear_while_playing_are_switched_off_or_told_once() {
    let fake = Fake::new();
    fake.with(|s| s.access = MicrophoneAccess::NotAsked);
    let host = fake.host();
    let (sink, events) = EventSink::channel(8);
    let _watch = host.watch(sink).unwrap();
    let stream = host.open(&output(), numbered()).unwrap();
    assert_eq!(stream.granted().fallback, None);
    fake.with(|s| s.other_layout = vec![2]);
    wait("the new input to be off", || {
        fake.with(|s| s.switched_off == 1)
    });
    thread::sleep(Duration::from_millis(300));
    assert_eq!(fake.with(|s| s.switch_offs), 1, "once for each change");
    fake.with(|s| (s.other_layout, s.fail_switch_off) = (vec![2, 2], true));
    let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        matches!(&event, Event::Changed { what: Change::Other(w), .. } if w.contains("microphone")),
        "{event:?}"
    );
    fake.with(|s| s.other_layout = vec![2, 2, 2]);
    assert!(
        events.recv_timeout(Duration::from_millis(300)).is_err(),
        "told once"
    );
    assert!(
        !stream.is_stopped() && fake.with(|s| s.running),
        "it plays on"
    );
    stream.close();
}

fn speakers(host: &CoreAudioHost) -> aethergate::DeviceInfo {
    let devices = host.devices().unwrap();
    devices
        .into_iter()
        .find(|d| d.id.0 == format!("sim-{SPEAKERS}"))
        .unwrap()
}

#[test]
fn a_device_says_what_its_sound_comes_out_of() {
    for (terminal, source, want) in [
        (fourcc(b"spkr"), None, Terminal::Speaker),
        (fourcc(b"hdph"), Some(fourcc(b"ispk")), Terminal::Headphones),
        (0, Some(fourcc(b"ispk")), Terminal::Speaker),
        (0, Some(fourcc(b"hdpn")), Terminal::Headphones),
        (fourcc(b"hdmi"), None, Terminal::Digital),
        (0, None, Terminal::Unknown),
        (fourcc(b"what"), Some(fourcc(b"what")), Terminal::Unknown),
    ] {
        let fake = Fake::new();
        fake.with(|s| (s.terminal, s.source) = (terminal, source));
        assert_eq!(speakers(&fake.host()).terminal, want);
    }
    let fake = Fake::new();
    let mic = fake
        .host()
        .devices()
        .unwrap()
        .into_iter()
        .find(|d| d.id.0 == format!("sim-{MICROPHONE}"));
    assert_eq!(mic.unwrap().terminal, Terminal::Microphone);
}

#[test]
fn another_process_on_a_device_is_seen_but_never_named_and_ours_is_not_counted() {
    let fake = Fake::new();
    let host = fake.host();
    assert_eq!(speakers(&host).in_use_elsewhere, Some(false));
    fake.with(|s| s.elsewhere = true);
    assert_eq!(speakers(&host).in_use_elsewhere, Some(true));
    fake.with(|s| s.elsewhere = false);
    // With a stream of ours open, the device's flag cannot tell ours from another's.
    let stream = host.open(&output(), numbered()).unwrap();
    assert_eq!(speakers(&host).in_use_elsewhere, None);
    stream.close();
    assert_eq!(speakers(&host).in_use_elsewhere, Some(false));
}

#[test]
fn channels_are_named_by_the_device_or_numbered() {
    let fake = Fake::new();
    fake.with(|s| s.layout = vec![4]);
    let host = fake.host();
    let id = DeviceId(format!("sim-{SPEAKERS}"));
    let names = host.channel_names(&id, Direction::Output).unwrap();
    assert_eq!(names, ["Main L", "Output 2", "Output 3", "Output 4"]);
    let mic = DeviceId(format!("sim-{MICROPHONE}"));
    assert_eq!(
        host.channel_names(&mic, Direction::Input).unwrap(),
        ["Input 1"]
    );
    let none = DeviceId("sim-none".into());
    assert!(matches!(
        host.channel_names(&none, Direction::Output),
        Err(HostError::NoSuchDevice)
    ));
}

#[test]
fn at_most_takes_the_devices_own_value_or_refuses_above_it() {
    let fake = Fake::new();
    let mut req = output();
    req.period_frames = Want::AtMost(512);
    let stream = fake.host().open(&req, numbered()).unwrap();
    assert_eq!(
        stream.granted().period_frames,
        128,
        "the device's own block"
    );
    stream.close();
    req.period_frames = Want::AtMost(64);
    assert!(matches!(
        fake.host().open(&req, numbered()),
        Err(OpenError::Unsupported { .. })
    ));
    req.period_frames = Want::AtMost(16);
    assert!(matches!(
        fake.host().open(&req, numbered()),
        Err(OpenError::BelowFloor { .. })
    ));
    req.period_frames = Want::Any;
    req.rate = Want::AtMost(96_000);
    let stream = fake.host().open(&req, numbered()).unwrap();
    assert_eq!(stream.granted().rate, 48_000);
    stream.close();
    req.rate = Want::AtMost(44_100);
    assert!(matches!(
        fake.host().open(&req, numbered()),
        Err(OpenError::Unsupported { .. })
    ));
    req.rate = Want::Any;
    req.channels = Want::AtMost(1);
    let stream = fake.host().open(&req, numbered()).unwrap();
    assert_eq!(stream.granted().channels, 1);
    stream.close();
    req.channels = Want::AtMost(0);
    assert!(matches!(
        fake.host().open(&req, numbered()),
        Err(OpenError::Unsupported { .. })
    ));
    assert!(
        fake.with(|s| s.writes.is_empty()),
        "nothing is written to the device"
    );
}

/// A host alone, and every other test here, loads nothing.
#[cfg(target_os = "macos")]
#[test]
fn coreaudio_is_loaded_only_when_a_device_is_asked_for() {
    let _host = CoreAudioHost::new();
    assert!(!crate::sys::coreaudio_is_loaded());
}
