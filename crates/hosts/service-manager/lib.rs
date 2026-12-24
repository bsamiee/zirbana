#![cfg_attr(feature = "manager", feature(iter_next_chunk))]

#[cfg(feature = "manager")]
mod errors;
#[cfg(feature = "manager")]
mod launchd;
#[cfg(feature = "manager")]
mod logs;
#[cfg(feature = "manager")]
mod manager;
#[cfg(feature = "manager")]
pub mod plan;
#[cfg(feature = "manager")]
pub mod readiness;
#[cfg(feature = "manager")]
mod schedule;
#[cfg(feature = "manager")]
mod service;
#[cfg(feature = "manager")]
mod status;
pub mod supervision;
#[cfg(feature = "manager")]
mod systemd;
#[cfg(feature = "manager")]
mod transaction;

#[cfg(feature = "manager")]
pub use errors::{Field, ServiceError};
#[cfg(feature = "manager")]
pub use manager::{Control, Folders, InstalledService, Manager, ServiceManager};
#[cfg(feature = "manager")]
pub use schedule::{Schedule, ScheduleStatus, ScheduledService};
#[cfg(feature = "manager")]
pub use service::{FileKind, Readiness, Service, ServiceId};
#[cfg(feature = "manager")]
pub use status::{ActiveState, Observation, ProcessState, ServiceStatus};
