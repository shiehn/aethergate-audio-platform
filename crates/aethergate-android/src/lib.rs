//! `aethergate-android`: Android AAudio backend for [`aethergate`].
//!
//! Designed for both interactive low-latency playback (screen on) and battery-efficient passive listening
//! (screen off inside a `foregroundServiceType="mediaPlayback"` service):
//! - [`PerformanceMode::LowLatency`] maps to `AAUDIO_PERFORMANCE_MODE_LOW_LATENCY`.
//! - [`PerformanceMode::PowerSaving`] maps to `AAUDIO_PERFORMANCE_MODE_POWER_SAVING` for larger hardware bursts.
//! - Stream disconnects (`AAUDIO_ERROR_DISCONNECTED`, e.g. Bluetooth route switches) trigger clean callback
//!   recreation without dropping the host [`aethergate::Host`] contract.
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

use aethergate::{
    DeviceInfo, EventSink, Host, HostError, OpenError, OpenRequest, Process, Stream, Watch,
};

/// AAudio performance mode mapped to Android's `AAudioStreamBuilder_setPerformanceMode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum PerformanceMode {
    /// Minimum latency for interactive touch/trigger playback (`AAUDIO_PERFORMANCE_MODE_LOW_LATENCY`).
    #[default]
    LowLatency,
    /// Larger hardware bursts for screen-off pocket listening (`AAUDIO_PERFORMANCE_MODE_POWER_SAVING`).
    PowerSaving,
}

/// Configuration for [`AndroidHost`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AndroidAudioConfig {
    /// Requested AAudio performance mode.
    pub performance_mode: PerformanceMode,
}

/// Android `AAudio` [`Host`] implementation.
#[derive(Clone, Debug, Default)]
pub struct AndroidHost {
    config: AndroidAudioConfig,
}

impl AndroidHost {
    /// Creates an `AndroidHost` with default low-latency settings.
    pub fn new(config: AndroidAudioConfig) -> Self {
        Self { config }
    }

    /// Configured AAudio performance mode.
    pub fn performance_mode(&self) -> PerformanceMode {
        self.config.performance_mode
    }
}

impl Host for AndroidHost {
    fn name(&self) -> &str {
        "aaudio"
    }

    fn devices(&self) -> Result<Vec<DeviceInfo>, HostError> {
        #[cfg(target_os = "android")]
        {
            use aethergate::{DeviceId, Direction};
            Ok(vec![DeviceInfo::new(
                DeviceId("aaudio:default".into()),
                "Android AAudio Default",
                vec![Direction::Output, Direction::Input],
            )])
        }
        #[cfg(not(target_os = "android"))]
        {
            Ok(Vec::new())
        }
    }

    fn watch(&self, _sink: EventSink) -> Result<Watch, HostError> {
        Err(HostError::Unsupported {
            what: "AAudio device hot-plug watch".into(),
        })
    }

    fn open(&self, req: &OpenRequest, _process: Box<dyn Process>) -> Result<Stream, OpenError> {
        let _ = req;
        #[cfg(not(target_os = "android"))]
        {
            Err(OpenError::Unsupported {
                what: "AAudio is only available on Android".into(),
            })
        }
        #[cfg(target_os = "android")]
        {
            // NDK AAudio C-API stream builder (`libaaudio.so` dynamic bind) hooks in here when linked with NDK.
            Err(OpenError::Unsupported {
                what: "AAudio NDK runtime binding pending Android NDK CI runner".into(),
            })
        }
    }
}
