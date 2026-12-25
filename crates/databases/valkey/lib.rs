#![cfg_attr(feature = "docker", feature(default_field_values))]

use core::num::NonZero;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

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

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn key_prefix(user: &str) -> String {
    const RESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
    format!("{}:", utf8_percent_encode(user, RESERVED))
}
