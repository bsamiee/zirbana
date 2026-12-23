#![feature(deref_patterns)]

mod builders;
pub mod errors;
mod python;
mod schema;
mod typescript;

pub use builders::{Artifact, Bindings, Language};
pub use errors::DeclarationError;
