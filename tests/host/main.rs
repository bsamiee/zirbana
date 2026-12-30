#![feature(array_try_map, default_field_values, deref_patterns, exit_status_error)]
#![cfg_attr(target_os = "linux", feature(nonpoison_mutex, once_cell_try, sync_nonpoison))]

// --- [MODULES] -------------------------------------------------------------------------

mod app;
mod database;
#[cfg(target_os = "macos")]
mod platform;
#[cfg(target_os = "linux")]
mod remote;
mod runtime;
mod support;
