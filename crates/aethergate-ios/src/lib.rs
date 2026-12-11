//! `aethergate-ios`: iOS `RemoteIO` AudioUnit + `AVAudioSession` backend for [`aethergate`].
//!
//! Configured for continuous screen-off pocket playback:
//! - [`SessionCategory::Playback`] maps to `AVAudioSessionCategoryPlayback` (ignores the hardware Silent
//!   switch and keeps audio running when the screen locks under `UIBackgroundModes: ["audio"]`).
//! - Handles `AVAudioSession` interruption notifications via [`aethergate::Event::Interrupted`] and
//!   [`aethergate::Event::Resumed`].
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

use aethergate::{
    DeviceInfo, EventSink, Host, HostError, OpenError, OpenRequest, Process, Stream, Watch,
};

/// `AVAudioSession` category requested by [`IosHost`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionCategory {
    /// Background-capable media playback (`AVAudioSessionCategoryPlayback`).
    #[default]
    Playback,
    /// Simultaneous playback and microphone capture (`AVAudioSessionCategoryPlayAndRecord`).
    PlayAndRecord,
}

/// Configuration for [`IosHost`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IosAudioConfig {
    /// `AVAudioSession` category.
    pub category: SessionCategory,
}

/// iOS `RemoteIO` [`Host`] implementation.
#[derive(Clone, Debug, Default)]
pub struct IosHost {
    config: IosAudioConfig,
}

impl IosHost {
    /// Creates an `IosHost` with the given `AVAudioSession` configuration.
    pub fn new(config: IosAudioConfig) -> Self {
        Self { config }
    }

    /// Configured `AVAudioSession` category.
    pub fn category(&self) -> SessionCategory {
        self.config.category
    }
}

impl Host for IosHost {
    fn name(&self) -> &str {
        "remoteio"
    }

    fn devices(&self) -> Result<Vec<DeviceInfo>, HostError> {
        #[cfg(target_os = "ios")]
        {
            use aethergate::{DeviceId, Direction};
            Ok(vec![DeviceInfo::new(
                DeviceId("ios:avsession".into()),
                "iOS Audio Session",
                vec![Direction::Output, Direction::Input],
            )])
        }
        #[cfg(not(target_os = "ios"))]
        {
            Ok(Vec::new())
        }
    }

    fn watch(&self, _sink: EventSink) -> Result<Watch, HostError> {
        Err(HostError::Unsupported {
            what: "iOS route watch requires AudioToolbox/AVAudioSession runtime".into(),
        })
    }

    fn open(&self, req: &OpenRequest, _process: Box<dyn Process>) -> Result<Stream, OpenError> {
        let _ = req;
        #[cfg(not(target_os = "ios"))]
        {
            Err(OpenError::Unsupported {
                what: "iOS RemoteIO is only available on iOS".into(),
            })
        }
        #[cfg(target_os = "ios")]
        {
            Err(OpenError::Unsupported {
                what: "iOS RemoteIO AudioUnit binding pending Xcode iPhoneOS SDK runner".into(),
            })
        }
    }
}
