#![doc = include_str!("misuse.md")]
#![feature(default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

mod delivery;
pub mod postgres;
pub mod schedules;
mod store;
pub mod versions;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use delivery::History;
pub use store::{RETENTION, Store, work};
