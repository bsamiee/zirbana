#![feature(adt_const_params, default_field_values, macro_attr, macro_metavar_expr, nonpoison_mutex, sync_nonpoison, type_changing_struct_update)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod app;
pub mod container;
pub mod daemon;
pub mod decoding;
pub mod diagnostics;
pub mod environment;
pub mod errors;
pub mod file;
pub mod grant;
pub mod hosting;
pub mod local;
pub mod machine;
pub mod monitoring;
pub mod names;
pub mod network;
pub mod overrides;
pub mod program;
pub mod project;
pub mod provider;
pub mod quantities;
pub mod reference;
mod renames;
pub mod resource;
pub mod route;
pub mod schedule;
pub mod schema;
pub mod secrets;
pub mod telemetry;
pub mod values;
pub mod volume;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use app::App;
pub use environment::Environment;
pub use project::{Document, Project};
