#![feature(default_field_values, error_reporter, mut_restriction)]
#![cfg_attr(any(feature = "aws", feature = "incus"), feature(ip))]

// --- [MODULES] -------------------------------------------------------------------------

mod accounts;
pub mod addresses;
pub mod attachments;
pub mod disks;
pub mod fencing;
pub mod hardware;
pub mod health;
pub mod inventory;
pub mod machines;
pub mod offers;
pub mod quotas;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use accounts::{Compute, KeyAuthority, KeyChange, LoginKey, Orphan, Suppliers};
