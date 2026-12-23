#![feature(default_field_values, impl_trait_in_assoc_type, normalize_lexically)]

mod buildkit;
mod definition;
pub mod ecosystems;
mod errors;
mod source;

pub use buildkit::{ImageBuild, build};
pub use definition::{ImageContent, ImageDefinition};
pub use ecosystems::{Application, BuildInputs, Ecosystem, EcosystemError};
pub use errors::BuildError;
pub use source::{Refusal, Snapshot, SourceError, WorkingTree};
