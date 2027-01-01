#![feature(default_field_values)]
#![cfg_attr(feature = "client", feature(error_reporter, type_changing_struct_update))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod connection;
pub mod hazards;
pub mod installation;
pub mod partitions;

cfg_select! {
    feature = "client" => {
        pub mod backup;
        #[cfg(feature = "docker")]
        pub mod configuration;
        pub mod databases;
        #[cfg(feature = "docker")]
        pub mod docker;
        pub mod errors;
        pub mod extensions;
        pub mod maintenance;
        #[cfg(feature = "opentelemetry")]
        mod metrics;
        mod ownership;
        pub mod pgbackrest;
        pub mod pgbouncer;
        pub mod replication;
        pub mod roles;
        pub mod schema;
        pub mod server;
        pub mod statements;
        pub mod statistics;
    }
    _ => {}
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use connection::Connection;

cfg_select! {
    feature = "client" => {
        pub use databases::{DatabaseSpec, ServerPlan, ServerSpec};
        pub use errors::PostgresError;
        pub use roles::connection_limits::Demand;
        pub use server::{Hosting, Server};
    }
    _ => {}
}
