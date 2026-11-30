#![feature(deref_patterns)]

// --- [COMPOSITION] ---------------------------------------------------------------------

mod error;
pub mod session;
pub mod variables;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use error::PlannerError;
