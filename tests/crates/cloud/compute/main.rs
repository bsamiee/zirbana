#![feature(default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod azure;
#[cfg(target_os = "linux")]
mod fencing;
#[cfg(target_os = "linux")]
mod google;
#[cfg(target_os = "linux")]
mod health;
mod host;
#[cfg(target_os = "linux")]
mod inventory;
#[cfg(target_os = "linux")]
mod logins;
mod machines;
#[cfg(target_os = "linux")]
mod offers;
#[cfg(target_os = "linux")]
mod quotas;
#[cfg(target_os = "linux")]
mod suppliers;
