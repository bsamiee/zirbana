#![feature(default_field_values, type_changing_struct_update)]

// --- [MODULES] -------------------------------------------------------------------------

mod builders;
pub mod csharp;
mod errors;
pub mod messages;
mod names;
pub mod operations;
pub mod python;
pub mod rust;
mod source;
pub mod types;
pub mod typescript;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use builders::{Builders, Language};
pub use errors::DeclarationError;
pub use names::{pascal, unique_name, unique_names};
pub use source::format_source;
