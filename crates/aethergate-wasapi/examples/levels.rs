//! Show the default input's level for three seconds (Windows). It opens the microphone, so Windows shows its
//! indicator while it runs; it opens nothing when the privacy settings deny this app the microphone.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::{thread, time::Duration};

    use aethergate::{Direction, Granted, Host, Io, OpenRequest, Process};
    use aethergate_wasapi::{MicrophoneAccess, WasapiHost};

    struct Peak(Arc<AtomicU32>);

    impl Process for Peak {
        fn prepare(&mut self, _granted: &Granted) {}

        // On the audio thread: no allocation, lock or system call.
        fn process(&mut self, io: &mut Io<'_>) {
            let peak = io.input.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            self.0.fetch_max(peak.to_bits(), Ordering::Relaxed);
        }
    }

    let host = WasapiHost::new();
    if host.microphone_access() == MicrophoneAccess::Denied {
        println!("the microphone is off for this app: Settings > Privacy & security > Microphone");
        return Ok(());
    }
    let peak = Arc::new(AtomicU32::new(0));
    let stream = host.open(
        &OpenRequest::new(Direction::Input),
        Box::new(Peak(peak.clone())),
    )?;
    let g = stream.granted();
    println!("recording at {} Hz, {} channels", g.rate, g.channels);
    for _ in 0..15 {
        thread::sleep(Duration::from_millis(200));
        let level = f32::from_bits(peak.swap(0, Ordering::Relaxed));
        println!("peak {:5.1} dBFS", 20.0 * level.max(1e-6).log10());
    }
    let lost = stream.counters().read().input_discontinuities;
    stream.close();
    println!("{lost} discontinuities");
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    println!("this example records on Windows only");
}
