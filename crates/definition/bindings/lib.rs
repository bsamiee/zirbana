#![feature(deref_patterns)]

mod builders;
mod python;
mod schema;
mod typescript;

pub use builders::{Artifact, Bindings, DeclarationError, Language};
