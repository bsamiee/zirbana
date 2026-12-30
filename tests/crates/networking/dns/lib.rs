#![feature(array_try_map, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod container;
mod hierarchy;
mod name_server;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use hierarchy::Hierarchy;
pub use name_server::{Impairment, NameServer, Symptom};
