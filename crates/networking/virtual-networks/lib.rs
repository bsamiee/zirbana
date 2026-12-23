#![cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod firewalls;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
pub mod internet_access;
#[cfg(feature = "digitalocean")]
pub mod nat_gateways;
pub mod networks;
mod operations;
pub mod peerings;
pub mod routes;

pub use operations::{Operation, Outcome};
