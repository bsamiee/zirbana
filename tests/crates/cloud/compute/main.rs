#![feature(default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod google;
mod host;
#[cfg(target_os = "linux")]
mod inventory;
mod machines;
#[cfg(target_os = "linux")]
mod offers;
#[cfg(target_os = "linux")]
mod quotas;
#[cfg(target_os = "linux")]
mod suppliers;
