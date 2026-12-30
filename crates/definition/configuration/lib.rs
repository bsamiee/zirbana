#![feature(default_field_values, normalize_lexically)]

// --- [MODULES] -------------------------------------------------------------------------

mod access;
mod csharp;
mod descriptions;
mod discovery;
mod errors;
mod generated_files;
mod messages;
mod names;
pub mod openapi;
pub mod protobuf;
mod python;
pub mod queries;
mod reader;
mod rust;
mod typescript;
mod writer;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use access::Library;
pub use descriptions::{Calls, Interface, InterfaceError, Variables};
pub use discovery::{SourceTree, Toolchain};
pub use errors::{ProjectError, RenderError};
pub use generated_files::Written;
pub use reader::{Inputs, Language, Reader};
