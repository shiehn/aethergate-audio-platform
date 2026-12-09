//! Typed errors. A feature a backend lacks is [`HostError::Unsupported`] / [`OpenError::Unsupported`], never a
//! pretended success.

use std::fmt;

/// A host call that is not an open failed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostError {
    /// The backend, or this OS, does not have this feature.
    Unsupported {
        /// What.
        what: String,
    },
    /// No such device.
    NoSuchDevice,
    /// The backend's API failed.
    Backend {
        /// The API's code.
        code: i64,
        /// Its text.
        text: String,
    },
}

/// An open was refused; nothing stays open.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum OpenError {
    /// There is no device in that direction.
    NoDevice,
    /// No device has that id.
    NoSuchDevice,
    /// Another client holds the device exclusively (a hogged device, a session in use, a driver already open).
    Busy {
        /// The holder, when known.
        pid: Option<u32>,
    },
    /// A [`crate::Want::Require`], a mode or a feature the device or backend cannot give.
    Unsupported {
        /// What.
        what: String,
    },
    /// The period is under the floor ([`crate::FLOOR_PERIOD_NS`]).
    BelowFloor {
        /// The period that was refused, in nanoseconds.
        period_ns: u64,
    },
    /// The OS denied access (microphone privacy, a permission).
    Denied,
    /// The user has not been asked for access yet (the microphone). The app asks, then opens again.
    PermissionNeeded,
    /// The backend's API failed.
    Backend {
        /// The API's code.
        code: i64,
        /// Its text.
        text: String,
    },
    /// An open that may configure the device ([`crate::Configure::MayConfigure`]) could not set its sample rate:
    /// the write itself failed, and the device keeps its own rate.
    RateNotSet {
        /// The rate asked for.
        rate: u32,
        /// The backend's code.
        code: i64,
        /// Its text.
        text: String,
    },
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostError::Unsupported { what } => write!(f, "unsupported: {what}"),
            HostError::NoSuchDevice => write!(f, "no such device"),
            HostError::Backend { code, text } => write!(f, "backend error {code}: {text}"),
        }
    }
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenError::NoDevice => write!(f, "no device"),
            OpenError::NoSuchDevice => write!(f, "no such device"),
            OpenError::Busy { pid: Some(p) } => write!(f, "busy (held by pid {p})"),
            OpenError::Busy { pid: None } => write!(f, "busy"),
            OpenError::Unsupported { what } => write!(f, "unsupported: {what}"),
            OpenError::BelowFloor { period_ns } => {
                write!(
                    f,
                    "a period of {period_ns} ns is under the floor of {} ns",
                    crate::FLOOR_PERIOD_NS
                )
            }
            OpenError::Denied => write!(f, "access denied"),
            OpenError::PermissionNeeded => write!(f, "the user has not been asked for access yet"),
            OpenError::Backend { code, text } => write!(f, "backend error {code}: {text}"),
            OpenError::RateNotSet { rate, code, text } => {
                write!(
                    f,
                    "the device's rate could not be set to {rate} Hz ({code}: {text})"
                )
            }
        }
    }
}

impl std::error::Error for HostError {}
impl std::error::Error for OpenError {}
