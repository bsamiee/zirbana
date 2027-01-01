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

pub use connection::{Endpoint, Engine, Login, PORT, TLS_PORT, Tls, key_prefix};

cfg_select! {
    feature = "client" => {
        pub use acl::{ADMINISTRATOR, Access, Changes, Grant, LoginState, Scope};
        pub use errors::{Subject, ValkeyError};
        pub use server::Server;
        pub use snapshot::Snapshot;
        pub use statistics::{Keyspace, Reading, ServerSample};
    }
    _ => {}
}
