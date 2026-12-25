#![feature(default_field_values, error_reporter, map_try_insert, nonpoison_mutex, sync_nonpoison, type_changing_struct_update)]
#![cfg_attr(feature = "suppliers", feature(trait_alias))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod execution;
pub mod graph;
pub mod record;
#[cfg(feature = "suppliers")]
pub mod supplier;
