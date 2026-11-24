//! Per language: builders of a declaring package, accessor.
#![feature(deref_patterns)]

mod csharp;
mod description;
pub mod python;
mod rust;
pub mod typescript;

pub use description::{CodegenError, Fault, Unbuilt};
