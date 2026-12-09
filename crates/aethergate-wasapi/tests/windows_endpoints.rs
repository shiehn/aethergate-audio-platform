//! This machine's capture endpoints, listed through the real host. Nothing is opened: no capture client is initialized
//! or started, so no microphone is used and Windows shows no indicator.
#![cfg(windows)]

use aethergate::{DeviceChoice, Direction, Host, HostError};
use aethergate_wasapi::{MicrophoneAccess, WasapiHost};

#[test]
fn the_endpoints_are_listed_without_opening_any() {
    let host = WasapiHost::new();
    let access = host.microphone_access();
    assert!(matches!(
        access,
        MicrophoneAccess::Allowed | MicrophoneAccess::Denied
    ));
    // A hosted CI runner may have no audio service or no capture endpoint: there (and only under CI) the check is
    // skipped. On a developer's machine either is a failure.
    let ci = std::env::var_os("CI").is_some();
    let devices = match host.devices() {
        Ok(d) if d.is_empty() && ci => {
            eprintln!("skipped: this CI runner has no capture endpoint");
            return;
        }
        Ok(d) => d,
        Err(e) if ci => {
            eprintln!("skipped: this CI runner cannot list endpoints ({e})");
            return;
        }
        Err(e) => panic!("the endpoint list: {e}"),
    };
    for d in &devices {
        assert_eq!(d.directions, vec![Direction::Input], "{d:?}");
        assert!(d.input_channels.is_some_and(|c| c > 0), "{d:?}");
        assert!(d.rates.len() == 1 && d.rates[0] > 0, "{d:?}");
        assert!(!d.id.0.is_empty() && !d.name.is_empty(), "{d:?}");
    }
    assert!(devices.iter().filter(|d| d.is_default).count() <= 1);
    match host.current(&DeviceChoice::Default, Direction::Input) {
        Ok(s) => {
            assert!(devices.iter().any(|d| d.is_default));
            assert!(s.rate > 0 && s.channels > 0 && s.period_frames > 0);
        }
        Err(HostError::NoSuchDevice) => assert!(devices.iter().all(|d| !d.is_default)),
        Err(e) => panic!("the default endpoint's settings: {e}"),
    }
    // A summary for the report (test output only).
    let summary: Vec<String> = devices
        .iter()
        .map(|d| {
            format!(
                "{} ch @ {} Hz{}",
                d.input_channels.unwrap_or(0),
                d.rates[0],
                if d.is_default { " (default)" } else { "" }
            )
        })
        .collect();
    eprintln!(
        "microphone access: {access:?}; {} capture endpoints: {summary:?}",
        devices.len()
    );
}
