#![feature(default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

mod blobs;
pub mod claim;
pub mod encryption;
pub mod environment;
pub mod errors;
mod journal;
mod log;
pub mod records;
pub mod store;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use blobs::Blob;
pub use claim::{Claim, Holder, Scope};
pub use encryption::{Readers, Sealed, StateKey};
pub use environment::{Environment, Inspection};
pub use errors::{KeyFault, StateFailure};
pub use log::{Appender, Log};
pub use records::{Address, Snapshot, Value};
#[cfg(feature = "postgres")]
pub use store::Postgres;
pub use store::{Files, Store};
