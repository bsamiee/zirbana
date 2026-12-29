#![feature(default_field_values, error_reporter)]

// --- [MODULES] -------------------------------------------------------------------------

mod archives;
mod journal;
mod repository;
mod retention;
mod stores;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use archives::{Archive, Capture, Defect, Expiry, Listing, Subject, Unread};
pub use journal::Extent;
pub use repository::{Repository, RepositoryError, Versions};
pub use retention::Pruned;
pub use stores::{Hold, Store, objects::Objects};
