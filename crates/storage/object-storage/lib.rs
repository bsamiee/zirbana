#![feature(default_field_values, error_reporter)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod buckets;
mod objects;
mod s3;
#[cfg(feature = "tenants")]
pub mod tenants;
#[cfg(feature = "transfers")]
pub mod transfers;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use s3::{AddressingStyle, ObjectStorage};
