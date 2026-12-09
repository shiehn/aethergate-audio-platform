//! Plays a quiet 440 Hz tone for two seconds on the default output.

use aethergate::{Direction, Granted, Host, Io, OpenRequest, Process};
use aethergate_cpal::CpalHost;
use std::{error::Error, thread, time::Duration};

struct Sine {
    phase: f32,
    step: f32,
}

impl Process for Sine {
    // Before the first call: what the device granted.
    fn prepare(&mut self, granted: &Granted) {
        self.step = 440.0 / granted.rate as f32;
    }

    // On the audio thread: no allocation, lock or system call.
    fn process(&mut self, io: &mut Io<'_>) {
        for frame in io.output.chunks_mut(io.channels) {
            frame.fill(0.1 * (self.phase * std::f32::consts::TAU).sin());
            self.phase = (self.phase + self.step).fract();
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let sine = Sine {
        phase: 0.0,
        step: 0.0,
    };
    let request = OpenRequest::new(Direction::Output);
    let stream = CpalHost::new().open(&request, Box::new(sine))?;
    println!("playing at {} Hz", stream.granted().rate);
    thread::sleep(Duration::from_secs(2));
    stream.close();
    Ok(())
}
