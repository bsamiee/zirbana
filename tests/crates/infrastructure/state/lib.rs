#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod environment;
mod memory;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use environment::{Parted, Step, follows, holder, keeps, over};
pub use memory::Memory;
