#![feature(default_field_values, error_reporter)]

// --- [MODULES] -------------------------------------------------------------------------

mod archives;
mod errors;
mod journal;
mod keys;
mod leases;
mod rehearsal;
mod repository;
mod retention;
mod stores;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use archives::{Archive, ArchiveId, Capture, Expiry, InvalidArchiveId, Listing, Selection, Subject, Unread};
pub use errors::{Need, Problem, RepositoryError};
#[cfg(feature = "google")]
pub use google_cloud_storage::client::{Storage, StorageControl};
pub use keys::Extent;
pub use leases::Terms;
pub use rehearsal::{Download, Proof, Rehearsal};
pub use repository::Repository;
pub use retention::{Policy, Pruned, RetainedArchive};
pub use stores::{Backend, Hold, Object, ObjectVersion, Store, Upload, Versions};
pub use zirbana_object_storage::transfers::Uploaded;
