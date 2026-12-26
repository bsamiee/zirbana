#![cfg_attr(feature = "docker", feature(default_field_values))]

use core::num::NonZero;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "docker")]
pub mod container;
#[cfg(feature = "opentelemetry")]
mod metrics;
#[cfg(feature = "client")]
mod server;
#[cfg(feature = "client")]
mod statistics;

// --- [VALUES] --------------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(6379).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn key_prefix(user: &str) -> String {
    const RESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
    format!("{}:", utf8_percent_encode(user, RESERVED))
}

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "client")]
pub use server::{ADMINISTRATOR, Server, ValkeyError, copy_dataset, copy_dataset_as};
#[cfg(feature = "client")]
pub use statistics::ServerSample;
