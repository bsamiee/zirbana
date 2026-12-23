#![cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "hostinger", feature = "incus"))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod addresses;
#[cfg(any(feature = "aws", feature = "digitalocean", feature = "incus"))]
mod cloud_init;
pub mod disks;
pub mod hardware;
pub mod images;
pub mod machines;
pub mod offers;
pub mod quotas;
pub mod reservations;
mod resource;

pub use machines::Machines;
pub use resource::{Identity, Lookup, Observation, Scope, Submission, is_same};
