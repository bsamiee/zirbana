#![feature(default_field_values, error_reporter)]
#![cfg_attr(any(feature = "aws", feature = "incus"), feature(ip))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod addresses;
pub mod attachments;
pub mod disks;
pub mod fencing;
pub mod hardware;
pub mod health;
pub mod inventory;
pub mod logins;
pub mod machines;
pub mod offers;
pub mod orders;
pub mod quotas;
