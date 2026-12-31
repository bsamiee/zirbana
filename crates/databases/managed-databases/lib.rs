#![feature(default_field_values, error_reporter)]

// --- [MODULES] -------------------------------------------------------------------------

mod client;
pub mod copies;
pub mod endpoints;
pub mod offers;
pub mod pools;
pub mod servers;
mod service;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::{ServerClient, public_address};
pub use service::{Administrator, DatabaseService, Trust};
