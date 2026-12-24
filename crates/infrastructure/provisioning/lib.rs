#![feature(default_field_values, map_try_insert, type_changing_struct_update)]
#![cfg_attr(any(feature = "state", feature = "suppliers"), feature(error_reporter))]
#![cfg_attr(feature = "suppliers", feature(trait_alias))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod execution;
pub mod graph;
pub mod record;
#[cfg(feature = "suppliers")]
pub mod supplier;
