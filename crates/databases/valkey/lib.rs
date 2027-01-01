#![cfg_attr(feature = "client", feature(default_field_values, error_reporter))]

// --- [MODULES] -------------------------------------------------------------------------

mod connection;

cfg_select! {
    feature = "client" => {
        mod acl;
        #[cfg(feature = "docker")]
        pub mod container;
        mod errors;
        #[cfg(feature = "opentelemetry")]
        mod metrics;
        mod server;
        mod snapshot;
        mod statistics;
    }
    _ => {}
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use connection::{ADMINISTRATOR, Endpoint, Engine, PORT, TLS_PORT, key_prefix};
pub use zirbana_reachability::paths::{Login, Transport, Trust};

cfg_select! {
    feature = "client" => {
        pub use acl::{Access, Changes, Grant, LoginState, Scope};
        pub use errors::{Subject, ValkeyError};
        pub use server::Server;
        pub use snapshot::Snapshot;
        pub use statistics::{Reading, ServerSample};
    }
    _ => {}
}
