#![feature(default_field_values, ip, map_try_insert, type_changing_struct_update)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod catalog;
pub mod connection;
pub mod dependencies;
pub mod errors;
pub mod network;
pub mod placement;
pub mod postgres;
pub mod reach;
pub mod resources;
pub mod scheduling;
pub mod selection;
pub mod services;
mod supervision;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use errors::PlanError;
