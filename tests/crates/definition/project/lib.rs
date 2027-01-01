#![doc = include_str!("misuse.md")]

// --- [MODULES] -------------------------------------------------------------------------

mod decoding;
pub mod packages;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use decoding::{assert_refused, decode, document};
