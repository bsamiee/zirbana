#![feature(nonpoison_mutex, once_cell_try, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod reaper;
mod services;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use reaper::{Object, docker, engine_socket, own, unique_name};
pub use services::{Service, azurite, image};
