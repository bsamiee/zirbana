#![feature(deref_patterns, error_reporter, impl_trait_in_assoc_type, nonpoison_mutex, sync_nonpoison)]

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod docker;
mod error;
mod fetch;
pub mod git;
pub mod machine;
pub mod registry;
pub mod secrets;
pub mod share;
pub mod ssh;
pub mod supervisor;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use error::{Call, DriverError, Unbuilt, Unended, Unforwarded, Unready};
