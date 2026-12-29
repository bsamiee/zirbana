#![feature(default_field_values, error_reporter)]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "transfers")]
mod archives;
pub mod buckets;
#[cfg(feature = "transfers")]
mod conditions;
mod objects;
mod s3;
#[cfg(feature = "tenants")]
pub mod tenants;
#[cfg(feature = "transfers")]
pub mod transfers;

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "transfers")]
pub use archives::{BucketArchive, BucketChanges, BucketError, BucketRestore};
#[cfg(feature = "transfers")]
pub use conditions::{BucketStore, Enforcement, ObjectProperty, RestoreCondition, RestoreConditions, UploadConditions};
pub use objects::Capability;
pub use s3::{AddressingStyle, ObjectStorage};
