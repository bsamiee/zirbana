#![feature(default_field_values, error_reporter)]

// --- [MODULES] -------------------------------------------------------------------------

mod archives;
mod journal;
mod leases;
mod rehearsal;
mod repository;
mod retention;
mod stores;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use archives::{Archive, ArchiveId, Capture, Defect, Expiry, InvalidArchiveId, Listing, Selection, Subject, Unread};
#[cfg(feature = "google")]
pub use google_cloud_storage::client::{Storage, StorageControl};
pub use journal::Extent;
pub use leases::Terms;
pub use rehearsal::{Fetched, Proof, Rehearsal};
pub use repository::{Problem, Repository, RepositoryError};
pub use retention::{Need, Policy, Pruned, RemainingPoint, RestorePoint};
pub use stores::{Hold, Store, Versions, objects::Objects};
