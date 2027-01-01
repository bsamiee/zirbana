#![feature(array_try_map, default_field_values, float_gamma)]
#![cfg_attr(feature = "probes", feature(error_reporter, nonpoison_mutex, sync_nonpoison))]
#![cfg_attr(feature = "storage", feature(cmp_minmax))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod alerts;
pub mod comparison;
pub mod contact;
pub mod schedules;
pub mod thresholds;

cfg_select! {
    feature = "probes" => {
        pub mod objectives;
        pub mod probes;
    }
    _ => {}
}

cfg_select! {
    feature = "storage" => {
        pub mod storage;
    }
    _ => {}
}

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

cfg_select! {
    feature = "probes" => {
        pub use objectives::ServiceLevelObjective;
        pub use probes::Probe;
    }
    _ => {}
}

cfg_select! {
    feature = "storage" => {
        pub use storage::MonitoringStore;
    }
    _ => {}
}
