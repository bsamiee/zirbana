//! Per language: builders of a declaring package.
#![feature(deref_patterns, iterator_try_collect)]

mod description;
pub mod python;
mod refusal;
mod schema;
pub mod typescript;

pub use refusal::{CodegenError, Fault, Named, Unbuilt, Unmade};
