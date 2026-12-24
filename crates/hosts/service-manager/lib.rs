#![cfg_attr(feature = "manager", feature(default_field_values, iter_next_chunk))]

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

        pub use errors::{Field, ServiceError};
        pub use logs::{LogEntry, Severity};
        pub use manager::{Control, Folders, InstalledService, Manager, ServiceManager};
        pub use schedule::Schedule;
        pub use service::{FileKind, Readiness, Service, ServiceId};
        pub use status::{ActiveState, Observation, ProcessState, ServiceStatus};
    }
    _ => {}
}
