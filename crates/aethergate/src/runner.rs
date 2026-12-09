//! The callback contract, written once for every backend: a backend's thread calls [`Runner::run`] with the frames
//! the device wants, and the runner keeps the promises of the trait.
//! - Calls of at most `max_frames_per_call` frames (an oversized delivery is split).
//! - `process` and nothing else inside the realtime scopes (`RealtimeScope`, the allocation guard; `FzScope`).
//! - A panic in `process` is caught here: that call's output is zeroed, `panics` is counted, and the stream is
//!   poisoned: every later call writes silence and never re-enters `process`. Under runecraft-rt's allocation guard
//!   (`GuardedAlloc`) the panic machinery's own allocations (the payload box, the hook's formatting) happen inside the
//!   realtime scope and would abort the process before the catch: an application with the guard installed calls
//!   [`install_realtime_panic_hook`] once at start-up, or its own hook calls
//!   `runecraft_core::scope::leave_realtime_for_unwind` first. A panic whose message is formatted (`panic!("{x}")`,
//!   and std's own: an index out of bounds, `unwrap` on `None` or `Err`) builds that message before any hook runs; the
//!   guard lets a panicking thread allocate, so that passes too, and the hook covers the payload's free at the catch.
//!   The guard is a debug and test allocator: a release build without it is unaffected.
//! - A broken grant ([`RunnerControl::break_grant`]): the stream stopped, the event posted without blocking; every
//!   later call is silence.
//! - An interruption ([`RunnerControl::interrupt`] until [`RunnerControl::resume`]): silence and no `process` call,
//!   the grant kept.
//!
//! The runner is the callback thread's (`run` takes `&mut`); everything another thread does to the stream goes
//! through its [`RunnerControl`] (atomics plus a non-blocking post), so no lock is shared with the callback.
//! - `late`: a call starting more than 2 periods after the previous one (on the monotonic time).
//!
//! `run` allocates nothing and takes no lock; the only shared state is atomics.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use runecraft_core::fpu::FzScope;
use runecraft_core::scope::RealtimeScope;

use crate::{Counters, Event, EventSink, Granted, Io, IoTime, Process};

/// Installs, once per process, a panic hook that first ends the panicking thread's realtime scope for the unwind
/// (`runecraft_core::scope::leave_realtime_for_unwind`; nothing on a thread outside one) and then runs the hook
/// that was installed before. Under the allocation guard this is what lets a panic in `process` reach the runner's
/// catch, poisoning the stream, instead of aborting the process. Idempotent; call it before opening a stream.
///
/// A panic whose message is formatted (`panic!("{x}")`, and std's own: an index out of bounds, `unwrap` on `None` or
/// `Err`) builds that message before any hook runs; the guard lets a panicking thread allocate, so it reaches the catch
/// too (tests/panic_under_guard.rs). The guard is a debug and test allocator: a release build without it is unaffected.
pub fn install_realtime_panic_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // `--cfg mutant_hook_stays_realtime` (never in a normal build) skips it: tests/panic_under_guard.rs
            // then dies in the guard.
            if !cfg!(mutant_hook_stays_realtime) {
                runecraft_core::scope::leave_realtime_for_unwind();
            }
            previous(info);
        }));
    });
}

/// The shared callback machinery of one stream.
pub struct Runner {
    process: Box<dyn Process>,
    channels: usize,
    max_frames: usize,
    period_ns: u64,
    last_start_ns: Option<u64>,
    counters: Arc<Counters>,
    stopped: Arc<AtomicBool>,
    poisoned: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    /// Set by a pause: the gap before the next call is not a late call.
    rested: Arc<AtomicBool>,
    events: Option<EventSink>,
    /// Why the grant broke, recorded before the stream stops ([`crate::Stream::ended_by`]). Never touched by `run`.
    ended: Arc<Mutex<Option<Event>>>,
}

impl Runner {
    /// A runner over `process` for what was `granted`; `prepare` is called here, on the opening thread.
    pub fn new(
        mut process: Box<dyn Process>,
        granted: &Granted,
        events: Option<EventSink>,
    ) -> Runner {
        process.prepare(granted);
        let rate = u64::from(granted.rate.max(1));
        Runner {
            process,
            channels: usize::from(granted.channels),
            max_frames: granted.max_frames_per_call as usize,
            period_ns: u64::from(granted.period_frames) * 1_000_000_000 / rate,
            last_start_ns: None,
            counters: Arc::new(Counters::default()),
            stopped: Arc::new(AtomicBool::new(false)),
            ended: Arc::new(Mutex::new(None)),
            poisoned: Arc::new(AtomicBool::new(false)),
            interrupted: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
            rested: Arc::new(AtomicBool::new(false)),
            events,
        }
    }

    /// The counters, to hand to the [`crate::Stream`].
    pub fn counters(&self) -> Arc<Counters> {
        self.counters.clone()
    }

    /// The stopped flag, to hand to the [`crate::Stream`].
    pub fn stopped(&self) -> Arc<AtomicBool> {
        self.stopped.clone()
    }

    /// Why the grant broke, to hand to the [`crate::Stream`] ([`crate::Stream::reporting_end`]).
    pub fn ended(&self) -> Arc<Mutex<Option<Event>>> {
        self.ended.clone()
    }

    /// The poisoned flag, to hand to the [`crate::Stream`].
    pub fn poisoned(&self) -> Arc<AtomicBool> {
        self.poisoned.clone()
    }

    /// Prime the calling thread before its first real call: silence written, no `process`.
    pub fn prime(&mut self, output: &mut [f32]) {
        // The thread-locals the callback reads are touched here, outside the realtime scopes, so their first use
        // (a lazily registered destructor) never allocates inside one.
        runecraft_core::scope::prime_thread();
        output.fill(0.0);
        Counters::bump(&self.counters.primes);
    }

    /// One wake: `frames` frames into `output` (interleaved, `frames × channels`) from `input`, at `time`.
    pub fn run(&mut self, frames: usize, output: &mut [f32], input: &[f32], time: IoTime) {
        Counters::bump(&self.counters.callbacks);
        if self.rested.swap(false, Ordering::AcqRel) {
            self.last_start_ns = None;
        }
        if let Some(prev) = self.last_start_ns
            && time.host_ns > prev
            && time.host_ns - prev > 2 * self.period_ns
        {
            Counters::bump(&self.counters.late);
        }
        self.last_start_ns = Some(time.host_ns);
        debug_assert!(
            output.is_empty() || output.len() >= frames * self.channels,
            "an output of {} samples for {frames} frames of {} channels",
            output.len(),
            self.channels
        );
        let out_len = (frames * self.channels).min(output.len());
        let in_len = (frames * self.channels).min(input.len());
        if in_len > 0 {
            let silent = &self.counters.input_silent_frames;
            if input[..in_len].iter().all(|s| *s == 0.0) {
                Counters::bump_by(silent, frames as u64);
            } else {
                silent.store(0, Ordering::Relaxed);
            }
        }
        // `--cfg mutant_runner_interrupt_still_calls` ignores the interruption: the contract's interruption test fails.
        let interrupted =
            self.interrupted.load(Ordering::Acquire) && !cfg!(mutant_runner_interrupt_still_calls);
        if self.stopped.load(Ordering::Acquire)
            || self.poisoned.load(Ordering::Acquire)
            || self.paused.load(Ordering::Acquire)
            || interrupted
        {
            output[..out_len].fill(0.0);
            return;
        }
        let step = if cfg!(mutant_runner_no_split) {
            frames.max(1)
        } else {
            self.max_frames.max(1)
        };
        if frames > step {
            Counters::bump(&self.counters.splits);
        }
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(step);
            let (o0, o1) = (
                (done * self.channels).min(out_len),
                ((done + n) * self.channels).min(out_len),
            );
            let (i0, i1) = (
                (done * self.channels).min(in_len),
                ((done + n) * self.channels).min(in_len),
            );
            let mut io = Io {
                frames: n,
                channels: self.channels,
                output: &mut output[o0..o1],
                input: &input[i0..i1],
                time: IoTime {
                    device_frame: time.device_frame + done as u64,
                    host_ns: time.host_ns,
                    // Told once, with the first part of a split call.
                    lost_frames: if done == 0 { time.lost_frames } else { 0 },
                    flags: time.flags,
                },
            };
            let process = &mut self.process;
            let ok = {
                let _rt = RealtimeScope::enter();
                let _fz = FzScope::enter();
                // No crash log: the realtime boundary; a panic is counted and poisons the stream (both readable).
                catch_unwind(AssertUnwindSafe(|| process.process(&mut io))).is_ok()
            };
            if !ok {
                Counters::bump(&self.counters.panics);
                output[o0..out_len].fill(0.0);
                if !cfg!(mutant_runner_no_poison) {
                    self.poisoned.store(true, Ordering::Release);
                }
                return;
            }
            done += n;
        }
        Counters::bump_by(&self.counters.frames, frames as u64);
    }

    /// The thread-safe handle the backend's notifier and error threads use to stop, interrupt or resume this stream
    /// and post its events, while the callback thread alone holds the runner (`run`, `&mut`). No lock is shared with
    /// the callback: the handle's state is atomics, and `run` reads them.
    pub fn control(&self) -> RunnerControl {
        RunnerControl {
            stopped: self.stopped.clone(),
            interrupted: self.interrupted.clone(),
            paused: self.paused.clone(),
            rested: self.rested.clone(),
            events: self.events.clone(),
            ended: self.ended.clone(),
        }
    }

    /// Whether the stream is interrupted now (read by [`crate::Stream::is_interrupted`]).
    pub fn interrupted(&self) -> Arc<AtomicBool> {
        self.interrupted.clone()
    }
}

/// [`Runner::control`]: stop, interrupt and resume a stream and post its events from any thread but the callback's.
/// `Clone + Send + Sync`; every call is a store and a non-blocking post. Posting is not realtime-safe
/// ([`EventSink`]), so these are for a notifier, error or control thread, never the callback; the callback sees the
/// effect at its next `run` (silence, `process` not entered).
#[derive(Clone, Debug)]
pub struct RunnerControl {
    stopped: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    rested: Arc<AtomicBool>,
    events: Option<EventSink>,
    ended: Arc<Mutex<Option<Event>>>,
}

impl RunnerControl {
    /// Post `event` without blocking and without stopping the stream.
    pub fn notify(&self, event: Event) {
        if let Some(e) = &self.events {
            e.post(event);
        }
    }

    /// The grant broke (a new rate, fewer channels, a lost device): the stream stops, so every later call writes
    /// silence and `process` is not entered again, and `event` is posted without blocking (a full channel sets the
    /// sticky resync). The first cause is recorded before the stream stops, so a stream found stopped already says
    /// why ([`crate::Stream::ended_by`]), whether or not the event was delivered.
    pub fn break_grant(&self, event: Event) {
        if !cfg!(mutant_runner_end_unrecorded) {
            let mut ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
            if ended.is_none() {
                *ended = Some(event.clone());
            }
        }
        if !cfg!(mutant_runner_break_not_stopped) {
            self.stopped.store(true, Ordering::Release);
        }
        self.notify(event);
    }

    /// The app paused the stream, or resumed it ([`crate::Stream::pause`]). While paused, every call writes silence and
    /// `process` is not entered. The backend also stops and starts the device.
    pub fn set_paused(&self, paused: bool) {
        self.rested.store(true, Ordering::Release);
        self.paused.store(paused, Ordering::Release);
    }

    /// The OS paused the stream on `id`: until [`RunnerControl::resume`], every call writes silence and `process` is
    /// not entered; the grant holds (nothing is stopped). Posts [`Event::Interrupted`].
    pub fn interrupt(&self, id: crate::DeviceId, why: crate::Interruption) {
        self.interrupted.store(true, Ordering::Release);
        self.notify(Event::Interrupted { id, why });
    }

    /// The interrupted stream on `id` runs again on the same grant. Posts [`Event::Resumed`].
    pub fn resume(&self, id: crate::DeviceId) {
        self.interrupted.store(false, Ordering::Release);
        self.notify(Event::Resumed(id));
    }
}

impl Counters {
    /// Add `n` to a counter.
    pub fn bump_by(c: &std::sync::atomic::AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }
}

// The control handle crosses to a backend's notifier and error threads.
const _: fn() = || {
    fn send_sync<T: Send + Sync + Clone>() {}
    send_sync::<RunnerControl>();
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeviceId, Direction, LatencyReport, Mode, RoleReport, SampleFormat};
    use std::sync::Mutex;

    pub(crate) fn granted(max: u32) -> Granted {
        Granted {
            device: DeviceId("t".into()),
            direction: Direction::Output,
            rate: 48_000,
            period_frames: max,
            max_frames_per_call: max,
            channels: 2,
            format: SampleFormat::F32,
            mode: Mode::Shared,
            fallback: None,
            role: RoleReport::Degraded {
                reason: "test".into(),
            },
            rt_join: None,
            latency: LatencyReport::default(),
            server_mediated: None,
            clock_domain: None,
            capture_time: false,
            shared_cycle: None,
        }
    }

    /// A process that records each call's frame count and fills with 1.0; it panics on call `panic_at`.
    struct Rec {
        calls: Arc<Mutex<Vec<usize>>>,
        panic_at: Option<usize>,
        n: usize,
    }
    impl Process for Rec {
        fn prepare(&mut self, _g: &Granted) {}
        fn process(&mut self, io: &mut Io<'_>) {
            self.n += 1;
            if Some(self.n) == self.panic_at {
                panic!("injected");
            }
            // No allocation here: the Vec has room reserved by the test.
            if let Ok(mut c) = self.calls.try_lock() {
                c.push(io.frames);
            }
            io.output.fill(1.0);
        }
    }

    fn rec(panic_at: Option<usize>) -> (Box<dyn Process>, Arc<Mutex<Vec<usize>>>) {
        let calls = Arc::new(Mutex::new(Vec::with_capacity(64)));
        (
            Box::new(Rec {
                calls: calls.clone(),
                panic_at,
                n: 0,
            }),
            calls,
        )
    }

    fn t(ns: u64) -> IoTime {
        IoTime {
            device_frame: 0,
            host_ns: ns,
            lost_frames: 0,
            flags: 0,
        }
    }

    /// An oversized delivery is split into calls within the grant (`--cfg mutant_runner_no_split` fails this).
    #[test]
    fn an_oversized_delivery_is_split_within_the_grant() {
        let (p, calls) = rec(None);
        let mut r = Runner::new(p, &granted(64), None);
        let mut out = vec![0.0f32; 150 * 2];
        r.run(150, &mut out, &[], t(1));
        assert_eq!(*calls.lock().unwrap(), vec![64, 64, 22]);
        assert!(out.iter().all(|s| *s == 1.0));
        assert_eq!(r.counters().splits.load(Ordering::Relaxed), 1);
        assert_eq!(r.counters().frames.load(Ordering::Relaxed), 150);
    }

    /// A panic poisons the stream: that call's output is zeroed, and every later call is silence with `process`
    /// never entered (`--cfg mutant_runner_no_poison` fails this).
    #[test]
    fn a_panic_poisons_the_stream() {
        let (p, calls) = rec(Some(2));
        let mut r = Runner::new(p, &granted(64), None);
        let mut out = vec![0.5f32; 64 * 2];
        r.run(64, &mut out, &[], t(1));
        assert!(out.iter().all(|s| *s == 1.0));
        r.run(64, &mut out, &[], t(2));
        assert!(
            out.iter().all(|s| *s == 0.0),
            "the panicking call's output is zeroed"
        );
        assert_eq!(r.counters().panics.load(Ordering::Relaxed), 1);
        assert!(r.poisoned().load(Ordering::Relaxed));
        out.fill(0.5);
        r.run(64, &mut out, &[], t(3));
        assert!(out.iter().all(|s| *s == 0.0), "silence after poisoning");
        assert_eq!(
            calls.lock().unwrap().len(),
            1,
            "process is never entered again"
        );
    }

    /// A broken grant: silence, stopped, the event posted; a full channel sets the sticky resync
    /// (`--cfg mutant_runner_break_not_stopped` fails this).
    #[test]
    fn a_broken_grant_stops_the_stream_and_posts_without_blocking() {
        let (sink, rx) = EventSink::channel(1);
        let (p, calls) = rec(None);
        let mut r = Runner::new(p, &granted(64), Some(sink.clone()));
        let mut out = vec![0.5f32; 64 * 2];
        // From another thread, as a backend's error path does.
        let control = r.control();
        std::thread::spawn(move || control.break_grant(Event::Lost(DeviceId("t".into()))))
            .join()
            .unwrap();
        assert!(r.stopped().load(Ordering::Relaxed));
        assert_eq!(
            *r.ended().lock().unwrap(),
            Some(Event::Lost(DeviceId("t".into()))),
            "the cause is recorded with the stop (`--cfg mutant_runner_end_unrecorded` fails this)"
        );
        // A second break keeps the first cause.
        r.control()
            .break_grant(Event::Lost(DeviceId("again".into())));
        assert_eq!(
            *r.ended().lock().unwrap(),
            Some(Event::Lost(DeviceId("t".into())))
        );
        r.run(64, &mut out, &[], t(1));
        assert!(out.iter().all(|s| *s == 0.0));
        assert!(
            calls.lock().unwrap().is_empty(),
            "process is not entered after the break"
        );
        assert_eq!(rx.try_recv(), Ok(Event::Lost(DeviceId("t".into()))));
        assert!(sink.post(Event::Lost(DeviceId("u".into()))));
        assert!(
            !sink.post(Event::Lost(DeviceId("v".into()))),
            "the channel is full"
        );
        assert!(sink.take_resync(), "a dropped event sets the sticky flag");
        assert!(!sink.take_resync(), "and reading clears it");
    }

    /// `late` is defined in time: a call more than 2 periods after the previous one.
    #[test]
    fn late_is_two_periods_in_time() {
        let (p, _) = rec(None);
        let mut r = Runner::new(p, &granted(480), None); // 10 ms at 48 kHz
        let mut out = vec![0.0f32; 480 * 2];
        r.run(480, &mut out, &[], t(1_000_000_000));
        r.run(480, &mut out, &[], t(1_020_000_000)); // 20 ms: not late
        r.run(480, &mut out, &[], t(1_040_000_001)); // just over 20 ms: late
        assert_eq!(r.counters().late.load(Ordering::Relaxed), 1);
    }
}
