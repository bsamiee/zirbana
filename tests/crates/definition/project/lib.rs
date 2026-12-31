// --- [MODULES] -------------------------------------------------------------------------

mod decoding;
pub mod packages;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use decoding::{assert_refused, checked, decode, document};
