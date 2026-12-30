#![feature(array_try_map, default_field_values, nonpoison_mutex, once_cell_try, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod reaper;
mod services;
mod systems;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use reaper::{Object, docker, engine_socket, own, unique_name};
pub use services::{AZURITE_ACCOUNT, AZURITE_KEY, Service, azurite, build_image, buildkit, image};
pub use systems::{Endpoint, Interruption, Launch, Network, Outage, SystemContainer, mount_disk};
