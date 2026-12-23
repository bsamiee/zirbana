#![feature(default_field_values, error_reporter)]

mod activity;
pub mod client;
pub mod containers;
pub mod devices;
mod errors;
pub mod expiry;
pub mod images;
#[cfg(feature = "opentelemetry")]
mod metrics;
pub mod networks;
pub mod projects;
pub mod statistics;
mod volumes;

pub use client::{Daemon, Docker, Gateway, Host};
pub use containers::ContainerSpec;
pub use containers::health::NotReady;
pub use errors::{Conflict, ConflictOwner, DockerError};
pub use images::{ImageReference, ImageStore};
pub use projects::{Label, Namespace, Owner, Project};
