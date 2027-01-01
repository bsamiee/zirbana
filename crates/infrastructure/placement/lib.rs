#![feature(default_field_values, macro_derive, macro_metavar_expr, type_changing_struct_update)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod candidates;
pub mod catalog;
pub mod connection;
pub mod dependencies;
mod errors;
pub mod inventory;
pub mod placement;
pub mod postgres;
pub mod resources;
pub mod scheduling;
pub mod selection;
pub mod services;
mod supervision;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use errors::{Interruption, IssuedValue, Location, MachineConflict, PlacementConflict, PlanError, UnconnectedReason, UnsuitableReason};
