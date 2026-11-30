#![feature(deref_patterns)]

// --- [COMPOSITION] ---------------------------------------------------------------------

mod error;
pub mod machine;
pub mod plan;
pub mod session;
pub mod supervisor;
pub mod tend;
pub mod variables;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use error::PlannerError;
