#![cfg_attr(target_os = "linux", feature(default_field_values))]
#![cfg(target_os = "linux")]

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
mod azure;
mod fencing;
mod google;
mod health;
mod host;
mod hostinger;
mod incus;
mod logins;
mod machines;
mod offers;
mod suppliers;
mod survey;
