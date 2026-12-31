#![feature(default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

mod backends;
mod solutions;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use backends::{Backend, backends};
pub use solutions::{changed, deployed, observed, scheduled, solved};
