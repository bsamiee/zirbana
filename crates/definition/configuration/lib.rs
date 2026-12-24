#![feature(deref_patterns, normalize_lexically)]

mod csharp;
mod errors;
mod files;
mod location;
mod python;
mod rust;
mod typescript;
mod variables;

pub use errors::ProjectError;
pub use location::{GeneratedFile, Library, SourceTree, Target, Toolchain};
