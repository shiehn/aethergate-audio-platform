//! Lists the output devices of this Mac. It opens nothing.

#[cfg(target_os = "macos")]
fn main() -> Result<(), aethergate::HostError> {
    use aethergate::Host;
    let host = aethergate_coreaudio::CoreAudioHost::new();
    for d in host.devices()? {
        println!("{}{}", d.name, if d.is_default { " (default)" } else { "" });
        println!(
            "  channels: {}",
            host.output_channel_names(&d.id)?.join(", ")
        );
        println!("  rates: {:?}", d.rates);
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("This example needs macOS.");
}
