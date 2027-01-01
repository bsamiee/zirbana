#![feature(adt_const_params, const_default, const_trait_impl, default_field_values, integer_casts, macro_attr, macro_derive, macro_metavar_expr, map_try_insert, type_changing_struct_update)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod app;
pub mod backups;
pub mod builds;
pub mod cluster;
pub mod container;
pub mod daemon;
pub mod declaration;
pub mod decoding;
pub mod delivery;
pub mod diagnostics;
pub mod environment;
pub mod errors;
pub mod file;
pub mod filesystem;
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
pub mod registry;
pub mod resource;
pub mod route;
mod rules;
pub mod schedule;
pub mod schema;
pub mod secrets;
pub mod telemetry;
pub mod values;
mod view;
pub mod volume;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use app::App;
pub use environment::Environment;
pub use project::Document;
pub use rules::DocumentError;
pub use view::View;
