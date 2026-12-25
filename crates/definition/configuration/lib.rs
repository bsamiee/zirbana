#![feature(default_field_values, deref_patterns, normalize_lexically)]

pub mod csharp;
mod errors;
mod files;
mod location;
mod messages;
mod python;
#[cfg(feature = "postgres")]
pub mod queries;
pub mod rust;
mod typescript;
mod variables;

pub use errors::ProjectError;
pub use files::Written;
pub use location::{GeneratedFile, Library, SourceTree, Target, Toolchain};
