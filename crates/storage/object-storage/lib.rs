#![feature(error_reporter)]

pub mod buckets;
pub mod capabilities;
pub mod client;
pub mod errors;
#[cfg(feature = "seaweedfs")]
pub mod identities;
pub mod objects;
mod presigned_urls;
#[cfg(feature = "seaweedfs")]
pub mod seaweedfs;
#[cfg(feature = "transfers")]
pub mod transfers;

pub use client::{AccessKey, AddressingStyle, ObjectStorage};
pub use errors::StorageError;
