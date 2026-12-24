#![feature(default_field_values, deref_patterns, normalize_lexically)]

mod csharp;
mod errors;
mod files;
mod location;
mod python;
#[cfg(feature = "postgres")]
pub mod queries;
mod rust;
mod typescript;
mod variables;

pub use errors::ProjectError;
pub use location::{GeneratedFile, Library, SourceTree, Target, Toolchain};
