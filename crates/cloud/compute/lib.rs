#![feature(macro_metavar_expr)]
#![cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "hostinger", feature = "incus"))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
pub mod addresses;
#[cfg(any(feature = "aws", feature = "digitalocean", feature = "incus"))]
mod cloud_init;
#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "incus"))]
pub mod disks;
pub mod hardware;
#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "incus"))]
pub mod images;
pub mod machines;
pub mod offers;
pub mod quotas;
pub mod reservations;
mod resource;

pub use resource::{Found, Identity, Lookup, Operation, Submitted, is_same};
