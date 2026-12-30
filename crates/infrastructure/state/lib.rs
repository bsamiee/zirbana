#![feature(associated_type_defaults, default_field_values, mut_restriction)]

// --- [MODULES] -------------------------------------------------------------------------

mod attachments;
mod changes;
mod claim;
mod document;
mod encryption;
mod errors;
pub mod exchange;
mod head;
mod journal;
mod lease;
mod object;
mod partition;
pub mod records;
mod scope;
pub mod store;
mod tree;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use attachments::{Attachments, Blob};
pub use claim::Claim;
pub use document::Document;
pub use encryption::{Readers, Sealed, StateKey};
pub use errors::{KeyFault, StateFailure};
pub use partition::{Inspection, Partition};
pub use records::{Address, Snapshot, Value};
pub use scope::{Holder, Scope};
#[cfg(feature = "postgres")]
pub use store::Postgres;
pub use store::{Files, Store};
