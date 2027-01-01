#![feature(default_field_values, normalize_lexically)]

// --- [MODULES] -------------------------------------------------------------------------

mod access;
mod csharp;
mod descriptions;
mod discovery;
mod errors;
mod generated_files;
mod messages;
pub mod openapi;
mod protobuf;
mod python;
pub mod queries;
mod reachability;
mod reader;
mod rust;
mod typescript;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use access::Library;
pub use descriptions::{Interface, Variables};
pub use discovery::SourceTree;
pub use errors::{ProjectError, RenderError, RenderErrors, WriteError};
pub use generated_files::Written;
pub use reader::{Inputs, Language, Reader};
