//! `aethergate-web`: browser `AudioWorklet` adapter for [`aethergate::Process`].
//!
//! In a browser, the page (`AudioContext` + `AudioWorkletProcessor`) owns the audio device and calls us with
//! fixed-size blocks (128 frames per render quantum). There are no OS threads, no `Instant`, and (under
//! `panic = "abort"`) no unwind catching. `WebRunner` adapts any `aethergate::Process` into a pre-allocated
//! planar/interleaved WASM buffer bridge that `worklet.js` can call with zero allocations per block.
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

use aethergate::runner::{Runner, RunnerControl};
use aethergate::{DeviceId, Direction, Granted, IoTime, Process, SampleFormat};

/// Transport mode used between the main/worker thread and the `AudioWorklet`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebTransportMode {
    /// Zero-copy `SharedArrayBuffer` rings (requires `COOP`/`COEP` headers).
    SharedArrayBuffer,
    /// Transferable `ArrayBuffer` slabs over `MessagePort` (works on any site, including iframes).
    MessagePortTransfer,
}

/// Pre-allocated `AudioWorklet` runner wrapping [`aethergate::runner::Runner`].
pub struct WebRunner {
    runner: Runner,
    control: RunnerControl,
    channels: usize,
    max_frames: usize,
    sample_rate: u32,
    rendered_frames: u64,
    interleaved_in: Vec<f32>,
    interleaved_out: Vec<f32>,
    planar_out: Vec<f32>,
}

impl WebRunner {
    /// Creates a new `WebRunner` for `process` at the browser's `sample_rate`, `channels`, and `max_frames`
    /// (typically 128 frames per AudioWorklet quantum).
    pub fn new(
        process: Box<dyn Process>,
        sample_rate: u32,
        channels: u16,
        max_frames: u32,
    ) -> Self {
        let ch = channels.max(1);
        let mf = max_frames.max(1);
        let granted = Granted::new(
            DeviceId("webaudio".into()),
            Direction::Output,
            sample_rate.max(1),
            mf,
            ch,
            SampleFormat::F32,
        );
        let runner = Runner::new(process, &granted, None);
        let control = runner.control();
        let buf_len = usize::from(ch) * (mf as usize);
        Self {
            runner,
            control,
            channels: usize::from(ch),
            max_frames: mf as usize,
            sample_rate: sample_rate.max(1),
            rendered_frames: 0,
            interleaved_in: vec![0.0; buf_len],
            interleaved_out: vec![0.0; buf_len],
            planar_out: vec![0.0; buf_len],
        }
    }

    /// Control handle for pausing, resuming, or reading counters from outside the callback.
    pub fn control(&self) -> &RunnerControl {
        &self.control
    }

    /// Returns a mutable slice for planar channel `ch` of the output buffer (`len == max_frames`).
    pub fn planar_out_channel_mut(&mut self, ch: usize) -> Option<&mut [f32]> {
        if ch >= self.channels {
            return None;
        }
        let start = ch * self.max_frames;
        Some(&mut self.planar_out[start..start + self.max_frames])
    }

    /// Returns a slice for planar channel `ch` of the last rendered block (`len == frames`).
    pub fn planar_out_channel(&self, ch: usize, frames: usize) -> Option<&[f32]> {
        if ch >= self.channels || frames > self.max_frames {
            return None;
        }
        let start = ch * self.max_frames;
        Some(&self.planar_out[start..start + frames])
    }

    /// Runs one `AudioWorklet` render quantum of `frames` (`<= max_frames`), de-interleaving into `planar_out`.
    ///
    /// Allocates nothing and takes no lock.
    pub fn render_quantum(&mut self, frames: usize) -> usize {
        let n = frames.min(self.max_frames);
        if n == 0 {
            return 0;
        }
        let samples = n * self.channels;
        let now_ns = (self.rendered_frames as u128 * 1_000_000_000 / u128::from(self.sample_rate)) as u64;
        let time = IoTime::new(self.rendered_frames, now_ns, 0);
        self.runner.run(
            n,
            &mut self.interleaved_out[..samples],
            &self.interleaved_in[..samples],
            time,
        );
        for f in 0..n {
            for c in 0..self.channels {
                self.planar_out[c * self.max_frames + f] =
                    self.interleaved_out[f * self.channels + c];
            }
        }
        self.rendered_frames += n as u64;
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aethergate::Io;

    struct Tone(f32);
    impl Process for Tone {
        fn prepare(&mut self, _granted: &Granted) {}
        fn process(&mut self, io: &mut Io<'_>) {
            for frame in io.output.chunks_mut(io.channels) {
                frame[0] = self.0;
                if io.channels > 1 {
                    frame[1] = -self.0;
                }
            }
        }
    }

    #[test]
    fn renders_128_frame_worklet_quantum_and_deinterleaves() {
        let mut runner = WebRunner::new(Box::new(Tone(0.25)), 48_000, 2, 128);
        let rendered = runner.render_quantum(128);
        assert_eq!(rendered, 128);
        let left = runner.planar_out_channel(0, 128).unwrap();
        let right = runner.planar_out_channel(1, 128).unwrap();
        assert!(left.iter().all(|&s| (s - 0.25).abs() < 1e-6));
        assert!(right.iter().all(|&s| (s + 0.25).abs() < 1e-6));
    }
}
