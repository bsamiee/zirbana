#![feature(default_field_values, error_reporter, impl_trait_in_assoc_type, normalize_lexically, try_blocks)]

pub mod acquisition;
pub mod closure;
mod error;
mod file;
pub mod recipe;
pub mod registry;
pub mod repository;
pub mod snapshot;
pub mod solve;
pub mod transfer;

pub use error::{Call, ImageError, SnapshotRefusal};
