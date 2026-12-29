#![feature(default_field_values, error_reporter, nonpoison_mutex, normalize_lexically, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod client;
pub mod containers;
pub mod devices;
mod errors;
pub mod expiry;
pub mod images;
pub mod networks;
pub mod progress;
pub mod projects;
pub mod statistics;
mod volumes;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::{Daemon, Docker, Gateway, Host};
pub use containers::ContainerSpec;
pub use containers::health::NotReady;
pub use errors::{Conflict, ConflictOwner, ConnectionError, DockerError, StartFailure};
pub use projects::{Label, Namespace, Owner, Project};
pub use volumes::volume_identity;
