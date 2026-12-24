#![feature(default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod buckets;
pub mod client;
pub mod objects;
mod presigned_urls;
#[cfg(feature = "seaweedfs")]
pub mod seaweedfs;
#[cfg(feature = "transfers")]
pub mod transfers;

pub use client::{AccessKey, AddressingStyle, ObjectStorage};
