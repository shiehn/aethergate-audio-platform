//! Plays a quiet 440 Hz tone for two seconds on the default output.

#[cfg(target_os = "macos")]
fn main() -> Result<(), aethergate::OpenError> {
    use aethergate::{Direction, Granted, Host, Io, OpenRequest, Process};

    struct Sine {
        phase: f32,
        step: f32,
    }
    impl Process for Sine {
        fn prepare(&mut self, granted: &Granted) {
            self.step = 440.0 / granted.rate as f32;
        }
        fn process(&mut self, io: &mut Io<'_>) {
            for frame in io.output.chunks_mut(io.channels) {
                frame.fill(0.1 * (self.phase * std::f32::consts::TAU).sin());
                self.phase = (self.phase + self.step).fract();
            }
        }
    }

    let host = aethergate_coreaudio::CoreAudioHost::new();
    let sine = Sine {
        phase: 0.0,
        step: 0.0,
    };
    let stream = host.open(&OpenRequest::new(Direction::Output), Box::new(sine))?;
    std::thread::sleep(std::time::Duration::from_secs(2));
    stream.close();
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("This example needs macOS.");
}
