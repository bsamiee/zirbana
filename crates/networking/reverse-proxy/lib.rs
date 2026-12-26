#![feature(default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod traefik;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use traefik::{Route, RouteError};
