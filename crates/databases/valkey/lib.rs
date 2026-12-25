#![cfg_attr(feature = "docker", feature(default_field_values))]

use core::num::NonZero;

cfg_select! {
    feature = "client" => {
        #[cfg(feature = "docker")]
        pub mod container;
        #[cfg(feature = "opentelemetry")]
        mod metrics;
        mod server;
        mod snapshot;
        mod statistics;

        pub use server::{Server, ValkeyError};
        pub use snapshot::copy_dataset;
        pub use statistics::ServerSample;
    }
    _ => {}
}

// --- [VALUES] --------------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(6379).unwrap();
