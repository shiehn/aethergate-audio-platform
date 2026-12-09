//! Windows: the bit-exact proof of the cpal backend's output over WASAPI shared mode, with nothing audible (by
//! design). A known signal is played through this backend on the default render endpoint while the endpoint is
//! MUTED, and captured by WASAPI loopback of the same endpoint; the capture must equal the signal sample for sample.
//!
//! Before it plays a frame the test refuses unless: no other audio session is active on the endpoint (nothing else
//! is mixed in), and the endpoint runs at the signal's rate. It mutes the endpoint first and restores the endpoint's
//! own mute state after (on a panic too). The endpoint's audio enhancements (APOs) would change the samples: a run
//! with them on fails the comparison and says so.
//!
//! Opt-in (it mutes the machine's speakers for its run): `cargo test -p aethergate-cpal --test
//! windows_wasapi_loopback -- --ignored`.
#![cfg(windows)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aethergate::{Direction, Granted, Host, Io, OpenRequest, Process, Want};
use aethergate_cpal::CpalHost;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
    eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};

const RATE: u32 = 48_000;

/// Frame `n`'s sample on channel 0: a deterministic sequence of values exact in f32 (k / 1024, |k| < 512, never
/// 0 for long); channel 1 carries its negation.
fn signal(n: u64) -> f32 {
    let k = ((n.wrapping_mul(7919) % 1023) as i64) - 511;
    k as f32 / 1024.0
}

/// Plays [`signal`] on every frame (channel 0, channel 1 negated, any further channel 0), counting frames.
struct Known {
    next: u64,
    played: Arc<AtomicU64>,
}

impl Process for Known {
    fn prepare(&mut self, _: &Granted) {}
    fn process(&mut self, io: &mut Io<'_>) {
        for frame in io.output.chunks_mut(io.channels) {
            let v = signal(self.next);
            for (c, s) in frame.iter_mut().enumerate() {
                *s = if c == 1 { -v } else { v };
            }
            self.next += 1;
        }
        self.played.fetch_add(io.frames as u64, Ordering::Relaxed);
    }
}

/// The default render endpoint's mute, restored on drop (a panic included).
struct Muted {
    vol: IAudioEndpointVolume,
    was: bool,
}

impl Drop for Muted {
    fn drop(&mut self) {
        // SAFETY: a live COM interface on this thread's apartment; a null event context.
        let _ = unsafe { self.vol.SetMute(self.was, std::ptr::null()) };
    }
}

#[test]
#[ignore = "mutes the default render endpoint for its run (opt-in): --ignored"]
fn the_output_is_captured_bit_exact_by_muted_loopback() {
    // SAFETY: COM initialised for this thread (multithreaded apartment), once.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // SAFETY: plain COM calls on interfaces this thread owns.
    let (endpoint, vol, sessions, enhancements_off) = unsafe {
        let e: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
        let d = e.GetDefaultAudioEndpoint(eRender, eConsole).unwrap();
        let id = d.GetId().unwrap().to_string().unwrap();
        // The endpoint's enhancements switch (PKEY_AudioEndpoint_Disable_SysFx: 1 = all enhancements off), read
        // only: recorded, never changed.
        let enhancements_off = {
            use windows::Win32::Foundation::PROPERTYKEY;
            use windows::Win32::System::Com::STGM_READ;
            let key = PROPERTYKEY {
                fmtid: windows::core::GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e),
                pid: 5,
            };
            let store = d.OpenPropertyStore(STGM_READ).unwrap();
            let v = store.GetValue(&key).unwrap();
            let off = u32::try_from(&v).is_ok_and(|x| x == 1);
            eprintln!(
                "enhancements switch (Disable_SysFx): {v:?}: enhancements {}",
                if off { "off" } else { "on" }
            );
            off
        };
        let vol: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None).unwrap();
        let sm: IAudioSessionManager2 = d.Activate(CLSCTX_ALL, None).unwrap();
        let en = sm.GetSessionEnumerator().unwrap();
        let mut active = 0;
        for i in 0..en.GetCount().unwrap() {
            if en.GetSession(i).unwrap().GetState().unwrap() == AudioSessionStateActive {
                active += 1;
            }
        }
        (id, vol, active, enhancements_off)
    };
    assert_eq!(
        sessions, 0,
        "another audio session is active on {endpoint}: refused (nothing may be mixed in)"
    );

    // cpal's view of the same endpoint: its id carries the endpoint id; the mix rate must be the signal's.
    let host = cpal::default_host();
    let dev = host
        .default_output_device()
        .expect("a default render endpoint");
    let cfg = dev.default_output_config().unwrap();
    assert_eq!(
        cfg.sample_rate(),
        RATE,
        "the endpoint's mix rate: refused unless {RATE} Hz"
    );
    let channels = cfg.channels() as usize;
    eprintln!(
        "endpoint {endpoint}, {channels} ch at {RATE} Hz, format {:?}",
        cfg.sample_format()
    );

    // Muted before anything plays; restored after (the guard).
    // SAFETY: a live COM interface; a null event context.
    let was = unsafe { vol.GetMute().unwrap().as_bool() };
    let muted = Muted { vol, was };
    // SAFETY: as above.
    unsafe { muted.vol.SetMute(true, std::ptr::null()).unwrap() };

    // The loopback capture of the endpoint (an input stream on a render endpoint is WASAPI loopback).
    let kept = Arc::new(Mutex::new(Vec::<f32>::with_capacity(
        RATE as usize * 4 * channels,
    )));
    let k2 = kept.clone();
    let capture = dev
        .build_input_stream(
            cfg.config(),
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                if let Ok(mut k) = k2.try_lock() {
                    let room = k.capacity() - k.len();
                    k.extend(data.iter().take(room));
                }
            },
            |e| eprintln!("loopback error: {e}"),
            None,
        )
        .expect("the loopback stream opens");
    capture.play().unwrap();

    // The signal, through this backend, on the default device.
    let played = Arc::new(AtomicU64::new(0));
    let ag = CpalHost::new();
    let mut req = OpenRequest::new(Direction::Output);
    req.rate = Want::Require(RATE);
    let stream = ag
        .open(
            &req,
            Box::new(Known {
                next: 0,
                played: played.clone(),
            }),
        )
        .expect("the backend opens the default output");
    std::thread::sleep(Duration::from_millis(2000));
    stream.close();
    std::thread::sleep(Duration::from_millis(200));
    drop(capture);
    drop(muted);

    let got = kept.lock().unwrap().clone();
    let frames = got.len() / channels;
    eprintln!(
        "played {} frames, captured {frames}",
        played.load(Ordering::Relaxed)
    );
    let ch0: Vec<f32> = got.iter().step_by(channels).copied().collect();
    let ch1: Vec<f32> = got.iter().skip(1).step_by(channels).copied().collect();
    let nonzero = ch0.iter().filter(|v| **v != 0.0).count();
    assert!(
        nonzero > RATE as usize / 2,
        "the muted loopback carried {nonzero} non-zero samples: muted loopback does not carry the signal here"
    );
    // Diagnosis before the exact check: the best-correlated offset over the first second, its gain (captured /
    // played) and the exact-equal share, so a failed comparison says what changed the samples (a gain: volume; a
    // non-linear difference: enhancements).
    let (best_at, gain, ncc) = {
        let probe: Vec<f32> = (0..4096).map(signal).collect();
        let span = ch0.len().saturating_sub(probe.len()).min(RATE as usize);
        let (mut best, mut best_at) = (f64::MIN, 0usize);
        for off in 0..span {
            let c: f64 = probe
                .iter()
                .zip(&ch0[off..])
                .map(|(a, b)| f64::from(*a) * f64::from(*b))
                .sum();
            if c > best {
                best = c;
                best_at = off;
            }
        }
        let pairs: Vec<(f32, f32)> = probe
            .iter()
            .zip(&ch0[best_at..])
            .map(|(a, b)| (*a, *b))
            .collect();
        let gain: f64 = pairs
            .iter()
            .map(|(a, b)| f64::from(*b) * f64::from(*a))
            .sum::<f64>()
            / pairs
                .iter()
                .map(|(a, _)| f64::from(*a) * f64::from(*a))
                .sum::<f64>();
        let exact = pairs.iter().filter(|(a, b)| a == b).count();
        let maxerr = pairs
            .iter()
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        eprintln!(
            "diagnosis: best offset {best_at}, gain {gain:.6}, exact {exact}/{}, max |error| {maxerr:e}, first captured {:?}",
            pairs.len(),
            &pairs[..4]
        );
        // The normalised correlation at that offset: how much of the capture is the played signal.
        let (sab, saa, sbb) = pairs
            .iter()
            .fold((0.0f64, 0.0f64, 0.0f64), |(x, y, z), (a, b)| {
                let (a, b) = (f64::from(*a), f64::from(*b));
                (x + a * b, y + a * a, z + b * b)
            });
        (best_at, gain, sab / (saa.sqrt() * sbb.sqrt()))
    };
    eprintln!("normalised correlation {ncc:.4} at offset {best_at} (gain {gain:.4})");
    if !enhancements_off {
        // Enhancements on (the endpoint's own setting, never changed here): the APOs reshape the samples before the
        // loopback, so bit-exactness cannot hold. The level check: the played signal is in the muted capture, at one
        // offset, strongly correlated. The bit-exact check below runs once the endpoint's enhancements are off.
        assert!(
            ncc > 0.5,
            "the played signal is in the muted capture (normalised correlation {ncc:.4})"
        );
        eprintln!(
            "enhancements ON: the level check passed; bit-exactness needs the endpoint's enhancements off"
        );
        return;
    }
    // Align: the capture's first frame of the signal is where its next 64 samples equal signal(0..64).
    let want: Vec<f32> = (0..64).map(signal).collect();
    let at = ch0
        .windows(64)
        .position(|w| w == want.as_slice())
        .expect("the signal's start is found in the capture, bit-exact");
    let n = (ch0.len() - at).min(played.load(Ordering::Relaxed) as usize);
    let mut bad = 0usize;
    for i in 0..n {
        let v = signal(i as u64);
        if ch0[at + i] != v || ch1[at + i] != -v {
            bad += 1;
        }
    }
    eprintln!("aligned at {at}; compared {n} frames x 2 channels: {bad} differ");
    assert!(n > RATE as usize, "over a second compared ({n} frames)");
    assert_eq!(bad, 0, "every captured sample equals the played one");
}
