#![feature(default_field_values)]
#![cfg_attr(feature = "manager", feature(iter_next_chunk))]

pub mod supervision;

cfg_select! {
    feature = "manager" => {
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

        pub use errors::ServiceError;
        pub use logs::{LogEntry, LogStart, Severity};
        pub use manager::{Control, Folders, InstalledService, ServiceManager};
        pub use schedule::{Schedule, Timing};
        pub use service::{FileKind, Readiness, Service, ServiceId};
        pub use status::{ActiveState, Observation, ProcessState, ServiceStatus};
        pub use supervision::{Field, Manager};
    }
    _ => {}
}
