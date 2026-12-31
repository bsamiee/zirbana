#![feature(array_try_map, default_field_values, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod host;
mod moves;
#[cfg(target_os = "linux")]
mod providers;
mod publications;
mod records;
mod route53;
