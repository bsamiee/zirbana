#![cfg_attr(feature = "client", feature(default_field_values, error_reporter, nonpoison_mutex, sync_nonpoison))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod hazards;
pub mod installation;

cfg_select! {
    feature = "client" => {
        pub mod backup;
        pub mod configuration;
        pub mod connection;
        pub mod databases;
        #[cfg(feature = "docker")]
        pub mod docker;
        pub mod errors;
        pub mod extensions;
        pub mod maintenance;
        #[cfg(feature = "opentelemetry")]
        mod metrics;
        mod ownership;
        pub mod pgbouncer;
        pub mod roles;
        pub mod schema;
        pub mod statements;
        pub mod statistics;

        pub use connection::{Endpoints, Server};
        pub use databases::{DatabaseChange, DatabaseSpec, ServerSpec};
        pub use errors::PostgresError;
    }
    _ => {}
}
