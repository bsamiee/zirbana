#![feature(array_try_map, default_field_values, deref_patterns, error_reporter, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod archiving;
mod backup;
mod connection_limits;
mod connections;
mod fixtures;
mod host;
mod members;
mod pgbouncer;
mod planning;
mod replication;
mod schema;
