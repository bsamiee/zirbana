#![feature(default_field_values, error_reporter)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod alerts;
pub mod captures;
#[cfg(feature = "probes")]
pub mod objectives;
#[cfg(feature = "probes")]
pub mod probes;
#[cfg(feature = "storage")]
pub mod storage;
pub mod thresholds;
mod timing;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{setting} {reason}")]
pub struct InvalidSetting {
    pub setting: &'static str,
    pub reason: String,
}

impl InvalidSetting {
    pub(crate) fn new(setting: &'static str, reason: impl Into<String>) -> Self { Self { setting, reason: reason.into() } }
}

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "probes")]
pub use objectives::ServiceLevelObjective;
#[cfg(feature = "probes")]
pub use probes::Probe;
#[cfg(feature = "storage")]
pub use storage::MonitoringStore;
