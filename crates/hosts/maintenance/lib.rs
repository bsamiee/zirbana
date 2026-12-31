#![feature(array_try_map, default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

mod maintenance;
mod system;
mod updates;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use maintenance::{Answer, Failure, Maintenance, Next, Stop, Work};
pub use system::{Boot, System};
pub use updates::{Updates, supports};
pub use zirbana_service_manager::ServiceError;
