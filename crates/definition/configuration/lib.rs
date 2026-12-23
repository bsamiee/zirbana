#![feature(deref_patterns, normalize_lexically)]

mod csharp;
pub mod errors;
mod files;
mod location;
mod python;
mod rust;
mod typescript;
mod variables;

pub use errors::ProjectError;
pub use files::WriteError;
pub use location::{CSharpNamespace, GeneratedFile, SourceTree, Target, Toolchain};
