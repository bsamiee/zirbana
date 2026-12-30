#![cfg_attr(target_os = "linux", feature(default_field_values, nonpoison_mutex, sync_nonpoison))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod branches;
#[cfg(target_os = "linux")]
mod copies;
#[cfg(target_os = "linux")]
mod endpoints;
#[cfg(target_os = "linux")]
mod host;
#[cfg(target_os = "linux")]
mod offers;
#[cfg(target_os = "linux")]
mod pools;
#[cfg(target_os = "linux")]
mod scenarios;
#[cfg(target_os = "linux")]
mod servers;
