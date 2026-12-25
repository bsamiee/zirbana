#![feature(default_field_values, error_reporter)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod buckets;
mod client;
mod objects;
#[cfg(feature = "tenants")]
pub mod tenants;
#[cfg(feature = "transfers")]
pub mod transfers;

pub use client::{AddressingStyle, ObjectStorage};
