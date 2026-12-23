#![feature(closure_lifetime_binder, default_field_values, deref_patterns, nonpoison_mutex, sync_nonpoison, type_changing_struct_update)]

// --- [COMPOSITION] ---------------------------------------------------------------------

mod commands;
mod containers;
#[path = "crates/definition/project/fixtures.rs"]
mod fixtures;
mod instances;
mod metrics;
mod plan;
mod resources;
#[path = "crates/infrastructure/placement/solutions.rs"]
mod solutions;
mod supervisor;
mod tend;
