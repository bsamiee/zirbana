#![feature(default_field_values, deref_patterns, normalize_lexically)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod csharp;
mod discovery;
mod errors;
mod generated_files;
mod messages;
mod python;
#[cfg(feature = "postgres")]
pub mod queries;
pub mod rust;
mod typescript;
mod variables;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use discovery::{GeneratedFile, Library, SourceTree, Target, Toolchain};
pub use errors::ProjectError;
pub use generated_files::Written;
