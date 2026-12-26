#![feature(default_field_values, map_try_insert)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod traefik;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use traefik::{Route, RouteError};
