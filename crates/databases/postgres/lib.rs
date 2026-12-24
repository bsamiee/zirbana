#![feature(default_field_values, error_reporter)]

pub mod backup;
pub mod configuration;
pub mod connection;
mod database_settings;
pub mod databases;
#[cfg(feature = "docker")]
pub mod docker;
pub mod errors;
pub mod extensions;
pub mod installation;
pub mod maintenance;
#[cfg(feature = "opentelemetry")]
mod metrics;
mod ownership;
#[cfg(feature = "docker")]
mod replica;
pub mod pgbouncer;
pub mod roles;
pub mod schema;
pub mod server;
pub mod statements;
pub mod statistics;

pub use connection::Endpoints;
pub use databases::{DatabaseChange, DatabaseSpec, ServerSpec};
pub use errors::PostgresError;
pub use server::Server;
