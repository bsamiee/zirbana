#![feature(default_field_values)]
#![cfg_attr(feature = "manager", feature(iter_next_chunk))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "grpc")]
mod health;
pub mod supervision;

#[cfg(feature = "grpc")]
pub use health::{HealthError, grpc_health};

cfg_select! {
    feature = "manager" => {
        mod bus;
        mod collections;
        mod control;
        mod errors;
        mod files;
        mod installation;
        mod journal;
        mod launchd;
        mod logs;
        mod manager;
        mod observation;
        pub mod plan;
        pub mod readiness;
        mod reconciliation;
        mod schedule;
        mod service;
        mod status;
        mod supervisor;
        mod systemd;
        pub mod units;

        pub use errors::{CheckError, ServiceError};
        pub use files::{FileAction, FileChange, FileState};
        pub use installation::InstalledService;
        pub use logs::{LogEntry, LogItem, LogQuery, LogSource, LogStart, Severity};
        pub use manager::{Folders, ServiceManager};
        pub use observation::Observation;
        pub use schedule::{Schedule, Timing};
        pub use service::{Activation, File, FileKind, Readiness, Service, ServiceId, Trigger};
        pub use status::{ActiveState, ExecutedCommand, Execution, LoadState, ProcessState, ServiceStatus, SystemState, UnitResult};
        pub use supervision::{Field, Manager};
        pub use supervisor::Control;
    }
    _ => {}
}
