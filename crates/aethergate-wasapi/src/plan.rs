//! An open request against an endpoint: what is granted, or why not. Pure; no device is opened here.

use aethergate::{
    DeviceChoice, Direction, Mode, OpenError, OpenRequest, Want, below_floor, floor_period_frames,
};

use crate::MicrophoneAccess;
use crate::api::{Api, ApiError, Shape};

/// What an open will ask the engine for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The endpoint.
    pub id: String,
    /// What the shared engine runs it at.
    pub shape: Shape,
    /// The channels granted: the endpoint's first `channels` (all of them unless an `AtMost` asked for fewer).
    pub channels: u16,
    /// The granted period, in frames.
    pub period_frames: u32,
    /// The engine buffer to ask for, in frames.
    pub buffer_frames: u32,
    /// What was granted differently from a `Prefer`, if anything.
    pub fallback: Option<String>,
}

/// An API failure as an open's refusal.
pub(crate) fn open_error(e: ApiError) -> OpenError {
    match e {
        ApiError::Invalidated | ApiError::NotFound => OpenError::NoSuchDevice,
        ApiError::Denied => OpenError::Denied,
        ApiError::Busy => OpenError::Busy { pid: None },
        ApiError::UnknownFormat => OpenError::Unsupported {
            what: "the endpoint's mix format".into(),
        },
        e @ ApiError::Failed { .. } => OpenError::Backend {
            code: e.code(),
            text: e.to_string(),
        },
    }
}

/// The endpoint `choice` names, among the active capture endpoints.
pub(crate) fn resolve<A: Api>(api: &A, choice: &DeviceChoice) -> Result<String, OpenError> {
    match choice {
        DeviceChoice::Default => api
            .default_endpoint()
            .map_err(open_error)?
            .ok_or(OpenError::NoDevice),
        DeviceChoice::Id(id) => {
            let all = api.endpoints().map_err(open_error)?;
            all.into_iter()
                .find(|e| e.id == id.0)
                .map(|e| e.id)
                .ok_or(OpenError::NoSuchDevice)
        }
        _ => Err(OpenError::Unsupported {
            what: "that device choice".into(),
        }),
    }
}

/// The engine's period at `shape`, never under the floor.
pub(crate) fn period_of(shape: &Shape) -> u32 {
    shape.period_frames.max(floor_period_frames(shape.rate))
}

/// The engine buffer an open asks for: four periods, and at least a fifth of a second, so that a late wake loses
/// nothing (input latency is set by the period, not by this).
pub(crate) fn buffer_of(shape: &Shape, period: u32) -> u32 {
    period.saturating_mul(4).max(shape.rate / 5)
}

/// Plan an open. Refusals come before any device is opened, in the order the request's fields are checked.
pub(crate) fn plan<A: Api>(api: &A, req: &OpenRequest) -> Result<Plan, OpenError> {
    if req.direction == Direction::Output {
        return Err(OpenError::Unsupported {
            what: "output: this backend captures only (aethergate-cpal plays)".into(),
        });
    }
    if req.mode == Mode::Exclusive {
        return Err(OpenError::Unsupported {
            what: "exclusive mode".into(),
        });
    }
    let id = resolve(api, &req.device)?;
    // The privacy setting first: a denied microphone starts no capture at all.
    // `--cfg mutant_wasapi_privacy_ignored` opens anyway: the deny test must fail.
    if api.microphone_access() == MicrophoneAccess::Denied && !cfg!(mutant_wasapi_privacy_ignored) {
        return Err(OpenError::Denied);
    }
    let shape = api.shape(&id).map_err(open_error)?;
    let mut fallback = Vec::new();
    match req.rate {
        // `--cfg mutant_wasapi_require_rate_ignored` grants the device's rate: the negotiation test must fail.
        Want::Require(r) if r != shape.rate && !cfg!(mutant_wasapi_require_rate_ignored) => {
            return Err(OpenError::Unsupported {
                what: format!("{r} Hz (the endpoint runs at {} Hz)", shape.rate),
            });
        }
        Want::AtMost(r) if shape.rate > r => {
            return Err(OpenError::Unsupported {
                what: format!("at most {r} Hz (the endpoint runs at {} Hz)", shape.rate),
            });
        }
        Want::Prefer(r) if r != shape.rate => {
            fallback.push(format!(
                "{r} Hz asked, the endpoint runs at {} Hz",
                shape.rate
            ));
        }
        _ => {}
    }
    let mut channels = shape.channels;
    match req.channels {
        Want::AtMost(0) => {
            return Err(OpenError::Unsupported {
                what: "at most 0 channels".into(),
            });
        }
        Want::AtMost(c) => channels = c.min(shape.channels),
        Want::Require(c) if c != shape.channels => {
            return Err(OpenError::Unsupported {
                what: format!("{c} channels (the endpoint has {})", shape.channels),
            });
        }
        Want::Prefer(c) if c != shape.channels => {
            fallback.push(format!(
                "{c} channels asked, the endpoint has {}",
                shape.channels
            ));
        }
        _ => {}
    }
    let period = period_of(&shape);
    match req.period_frames {
        Want::Require(p) | Want::AtMost(p) if below_floor(p, shape.rate) => {
            return Err(OpenError::BelowFloor {
                period_ns: u64::from(p) * 1_000_000_000 / u64::from(shape.rate.max(1)),
            });
        }
        Want::Require(p) if p != period => {
            return Err(OpenError::Unsupported {
                what: format!("a period of {p} frames (the shared engine wakes every {period})"),
            });
        }
        Want::AtMost(p) if period > p => {
            return Err(OpenError::Unsupported {
                what: format!(
                    "a period of at most {p} frames (the shared engine wakes every {period})"
                ),
            });
        }
        Want::Prefer(p) if p != period => {
            fallback.push(format!(
                "a period of {p} frames asked, the shared engine wakes every {period}"
            ));
        }
        _ => {}
    }
    Ok(Plan {
        id,
        shape,
        channels,
        period_frames: period,
        buffer_frames: buffer_of(&shape, period),
        fallback: (!fallback.is_empty()).then(|| fallback.join("; ")),
    })
}
