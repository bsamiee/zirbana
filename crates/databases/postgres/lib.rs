#![cfg_attr(feature = "client", feature(default_field_values, error_reporter, nonpoison_mutex, sync_nonpoison))]

pub mod hazards;
pub mod installation;
pub mod pgbouncer;

cfg_select! {
    feature = "client" => {
        pub mod backup;
        pub mod configuration;
        pub mod connection;
        mod database_settings;
        pub mod databases;
        #[cfg(feature = "docker")]
        pub mod docker;
        pub mod errors;
        pub mod extensions;
        pub mod maintenance;
        #[cfg(feature = "opentelemetry")]
        mod metrics;
        mod ownership;
        #[cfg(feature = "docker")]
        mod replica;
        pub mod roles;
        pub mod schema;
        pub mod server;
        pub mod statements;
        pub mod statistics;

        pub use connection::Endpoints;
        pub use databases::{DatabaseChange, DatabaseSpec, ServerSpec};
        pub use errors::PostgresError;
        pub use server::Server;
    }
    _ => {}
}
