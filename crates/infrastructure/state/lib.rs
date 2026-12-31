#![feature(array_try_map, associated_type_defaults, default_field_values, error_reporter, impl_trait_in_assoc_type, mut_restriction, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod attachments;
mod changes;
mod checkpoint;
mod claim;
mod document;
mod encryption;
mod errors;
pub mod exchange;
mod head;
mod lease;
mod object;
mod partition;
pub mod records;
mod revision;
mod scope;
pub mod store;
mod tree;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use attachments::Blob;
pub use claim::{Claim, ClaimRequest};
pub use document::Document;
pub use encryption::{Readers, Sealed, StateKey};
pub use errors::{KeyFault, StateFailure, Unreleased};
pub use partition::{Inspection, Partition};
pub use records::{Address, Snapshot, Value};
pub use scope::{Holder, Scope};
#[cfg(feature = "postgres")]
pub use store::Postgres;
pub use store::{Files, Replaceable, Store};
