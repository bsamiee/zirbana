#![feature(array_try_map, default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

mod checkout;
pub mod github;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use checkout::{CheckoutError, Commit, Remote};
