#![cfg_attr(feature = "client", feature(default_field_values))]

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
        mod replication;
        mod server;
        mod statistics;

        pub use acl::{ADMINISTRATOR, Access, Changes, Grant, Scope};
        pub use errors::ValkeyError;
        pub use replication::Snapshot;
        pub use server::Server;
        pub use statistics::{Keyspace, ServerSample};
    }
    _ => {}
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use connection::{Endpoint, PORT, Tls, key_prefix};
