#![feature(default_field_values, error_reporter)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod buckets;
mod client;
mod objects;
#[cfg(feature = "seaweedfs")]
pub mod seaweedfs;
#[cfg(feature = "transfers")]
pub mod transfers;

pub use client::{AccessKey, AddressingStyle, ObjectStorage};
