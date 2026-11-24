//! Per language: builders of a declaring package.
#![feature(deref_patterns, iterator_try_collect)]

mod description;
pub mod python;
pub mod typescript;

pub use description::{CodegenError, Fault, Unbuilt};
