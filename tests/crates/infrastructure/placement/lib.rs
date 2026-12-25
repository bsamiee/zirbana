#![feature(default_field_values)]

mod backends;
mod solutions;

pub use backends::{Backend, backends, partly_read};
pub use solutions::{changed, deployed, observed, solved};
