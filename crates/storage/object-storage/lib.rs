#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod buckets;
mod client;
mod objects;
#[cfg(feature = "seaweedfs")]
pub mod seaweedfs;
#[cfg(feature = "transfers")]
pub mod transfers;

pub use client::{AccessKey, AddressingStyle, ObjectStorage};
