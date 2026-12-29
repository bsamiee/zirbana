#![feature(default_field_values)]
#![cfg_attr(any(feature = "aws", feature = "google"), feature(error_reporter))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod admission;
pub mod copies;
pub mod endpoints;
pub mod offers;
#[cfg(feature = "digitalocean")]
pub mod pools;
pub mod servers;
