#![feature(adt_const_params, default_field_values, macro_attr, macro_metavar_expr, type_changing_struct_update)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod app;
pub mod container;
pub mod daemon;
pub mod decoding;
pub mod diagnostics;
pub mod environment;
pub mod errors;
pub mod hosting;
pub mod local;
pub mod machine;
pub mod names;
pub mod network;
pub mod project;
pub mod provider;
pub mod quantities;
pub mod reference;
pub mod resource;
pub mod route;
pub mod schema;
pub mod telemetry;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use app::App;
pub use environment::Environment;
pub use project::{Document, Project};
