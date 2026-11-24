//! Per language: builders of a declaring package, accessor.

mod csharp;
mod description;
mod python;
mod rust;
pub mod typescript;

pub use description::{CodegenError, Fault};
