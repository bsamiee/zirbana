#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod memory;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use memory::{Access, Memory, holder, over};
