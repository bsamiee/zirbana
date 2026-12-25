#![feature(default_field_values, error_reporter)]

pub mod alerts;
pub mod objectives;
pub mod probes;
#[cfg(feature = "storage")]
pub mod storage;

pub use objectives::ServiceLevelObjective;
pub use probes::{InvalidSetting, Probe};
#[cfg(feature = "storage")]
pub use storage::MonitoringStore;
