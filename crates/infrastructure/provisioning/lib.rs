#![feature(associated_type_defaults, default_field_values, error_reporter, map_try_insert, mut_restriction, type_changing_struct_update)]
#![cfg_attr(feature = "suppliers", feature(trait_alias))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod errors;
pub mod execution;
pub mod graph;
pub mod history;
pub mod outputs;
pub mod procedure;
pub mod record;
pub mod resources;
#[cfg(feature = "suppliers")]
pub mod supplier;
