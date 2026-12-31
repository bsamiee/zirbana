#![feature(array_try_map, default_field_values, nonpoison_mutex, once_cell_try, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod engine;
mod images;
mod machines;
mod preparation;
mod proxy;
mod reaper;
mod services;
mod systems;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use engine::{Engine, events_during, serve};
pub use images::{BUSYBOX, Catalog, build_image, image, pull};
pub use machines::{Volume, machine_image};
pub use preparation::{prepare, run_id};
pub use proxy::{Call, Interception, Proxy, beside, intercepted};
pub use reaper::{Object, docker, engine_socket, own, unique_name};
pub use services::{AZURITE_ACCOUNT, AZURITE_KEY, Service, azurite, buildkit};
pub use systems::{Endpoint, Interruption, Launch, Network, Outage, SystemContainer, mount_disk};
