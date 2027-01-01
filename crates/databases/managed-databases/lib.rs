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

pub use client::{Access, ServerClient, public_address};
pub use service::DatabaseService;
pub use zirbana_reachability::paths::{Transport, Trust};
