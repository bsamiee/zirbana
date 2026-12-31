#![feature(default_field_values, error_reporter)]

// --- [MODULES] -------------------------------------------------------------------------

mod archives;
mod errors;
mod journal;
mod leases;
mod rehearsal;
mod repository;
mod retention;
mod stores;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use archives::{Archive, ArchiveId, Capture, Defect, Expiry, InvalidArchiveId, Listing, Selection, Subject, Unread};
pub use errors::{Need, Problem, RepositoryError};
#[cfg(feature = "google")]
pub use google_cloud_storage::client::{Storage, StorageControl};
pub use journal::Extent;
pub use leases::Terms;
pub use rehearsal::{Fetched, Proof, Rehearsal};
pub use repository::Repository;
pub use retention::{Policy, Pruned, RetainedArchive};
pub use stores::{Hold, Store, Versions, objects::Objects};
