//! Windows: the cpal backend over WASAPI shared mode. These tests open no stream and play nothing: the device list
//! and its ids. (A machine with no audio endpoint, as a CI runner may be, lists none, which is a valid answer.)
#![cfg(windows)]

use aethergate::Host;
use aethergate_cpal::CpalHost;

#[test]
fn the_wasapi_endpoints_are_listed_with_unique_ids() {
    let host = CpalHost::new();
    let devices = host.devices().expect("WASAPI enumerates");
    for d in &devices {
        println!(
            "{:?} {:?} out={:?} in={:?} rates={:?}",
            d.id.0, d.name, d.output_channels, d.input_channels, d.rates
        );
        assert!(!d.id.0.is_empty(), "an endpoint with no id: {d:?}");
        assert!(
            !d.directions.is_empty(),
            "an endpoint with no direction: {d:?}"
        );
    }
    let mut ids: Vec<&str> = devices.iter().map(|d| d.id.0.as_str()).collect();
    ids.sort_unstable();
    let n = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), n, "ids are unique");
}
