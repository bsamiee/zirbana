#![feature(default_field_values, ip, type_changing_struct_update)]

pub mod address;
pub mod catalog;
pub mod connection;
pub mod dependencies;
pub mod errors;
pub mod network;
pub mod placement;
pub mod postgres;
pub mod resources;
pub mod scheduling;
pub mod selection;
pub mod services;
mod supervision;

pub use errors::PlanError;
