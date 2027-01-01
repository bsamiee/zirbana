#![feature(default_field_values)]
#![cfg_attr(feature = "checks", feature(error_reporter))]
#![cfg_attr(feature = "manager", feature(iter_next_chunk))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod runs;
pub mod supervision;

cfg_select! {
    feature = "checks" => {
        mod checks;
        pub mod liveness;
    }
    _ => {}
}

cfg_select! {
    feature = "manager" => {
        mod collections;
        mod errors;
        mod files;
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
    }
    _ => {}
}

// --- [EXPORTS] -------------------------------------------------------------------------

cfg_select! {
    feature = "checks" => {
        pub use checks::{CheckError, HealthError, grpc_health};
    }
    _ => {}
}

cfg_select! {
    feature = "manager" => {
        pub use errors::ServiceError;
        pub use files::FileChange;
        pub use logs::{LogEntry, LogItem, LogQuery, LogSource, LogStart, Severity};
        pub use manager::{Folders, ServiceGroup, ServiceManager};
        pub use observation::{InstalledService, Observation};
        pub use schedule::{Schedule, Timing};
        pub use service::{Activation, File, FileKind, Readiness, Service, ServiceId, Trigger};
        pub use status::{ActiveState, ExecutedCommand, Execution, LoadState, ProcessState, ServiceStatus, SystemState, UnitResult};
        pub use supervision::{Field, Manager};
        pub use supervisor::{Control, Ending};
    }
    _ => {}
}
