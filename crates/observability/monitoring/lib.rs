#![feature(default_field_values, error_reporter)]

pub mod alerts;
mod errors;
pub mod objectives;
pub mod probes;
#[cfg(feature = "storage")]
pub mod storage;

#[cfg(feature = "opentelemetry")]
mod signals;

pub use errors::InvalidSetting;
pub use objectives::ServiceLevelObjective;
pub use probes::Probe;
#[cfg(feature = "storage")]
pub use storage::MonitoringStore;
