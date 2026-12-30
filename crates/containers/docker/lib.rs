#![feature(default_field_values, error_reporter, nonpoison_mutex, normalize_lexically, sync_nonpoison)]
#![recursion_limit = "256"]

// --- [MODULES] -------------------------------------------------------------------------

pub mod client;
pub mod containers;
pub mod devices;
mod errors;
pub mod expiry;
pub mod images;
pub mod networks;
pub mod output;
mod ownership;
pub mod ports;
pub mod progress;
pub mod projects;
#[cfg(feature = "ssh")]
pub mod relay;
pub mod statistics;
pub mod volumes;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::{Daemon, Docker, Gateway, Host};
pub use containers::specification::ContainerSpec;
pub use errors::{ConnectionError, DockerError, NotReady};
pub use ownership::{Conflict, ConflictOwner, Label, Namespace, Owner, Project, Resource, SharedNetwork};
