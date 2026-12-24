#![feature(default_field_values, error_reporter)]

pub mod backup;
pub mod configuration;
pub mod connection;
mod database_settings;
pub mod databases;
pub mod errors;
pub mod extensions;
#[cfg(feature = "opentelemetry")]
mod metrics;
mod ownership;
pub mod pgbouncer;
pub mod roles;
pub mod schema;
pub mod server;
pub mod statements;
pub mod statistics;
pub mod template_databases;
pub mod tools;

pub use connection::Endpoints;
pub use databases::{DatabaseChange, DatabaseSpec, ServerSpec};
pub use errors::PostgresError;
pub use server::Server;
