#![feature(error_reporter)]

mod errors;
mod launchd;
mod logs;
mod manager;
pub mod plan;
pub mod readiness;
mod schedule;
mod service;
mod status;
mod systemd;
mod transaction;

pub use errors::{Field, ServiceError};
pub use manager::{Control, Folders, Installed, Manager, ServiceManager};
pub use schedule::{Schedule, ScheduleStatus, ScheduledService};
pub use service::{Attempts, File, FileKind, Limits, Restart, Scope, Service, ServiceId, Signal, Start, Stop};
pub use status::{ActiveState, Observation, ProcessState, ServiceStatus};
