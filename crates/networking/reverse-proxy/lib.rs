#![feature(default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

mod routes;
pub mod traefik;

pub use routes::{Listener, Route, RouteError};
