#![cfg(test)]
#![feature(closure_lifetime_binder, default_field_values, deref_patterns, nonpoison_mutex, sync_nonpoison, type_changing_struct_update)]

mod commands;
mod containers;
mod document;
mod instances;
mod plan;
mod resources;
mod shares;
mod store;
mod supervisor;
mod tend;
