#![cfg_attr(feature = "docker", feature(default_field_values))]

#[cfg(feature = "docker")]
pub mod container;
#[cfg(feature = "opentelemetry")]
mod metrics;
mod server;
mod snapshot;
mod statistics;

pub use server::{Server, ValkeyError, key_prefix};
pub use snapshot::copy_dataset;
pub use statistics::ServerSample;
