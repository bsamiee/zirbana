#![feature(default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

mod backends;
mod solutions;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use backends::{Backend, backends, partly_read};
pub use solutions::{changed, deployed, observed, solved};
