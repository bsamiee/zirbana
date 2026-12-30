#![feature(default_field_values, error_reporter, impl_trait_in_assoc_type, nonpoison_mutex, normalize_lexically, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod buildkit;
mod capture;
mod definition;
mod development;
mod discovery;
mod dockerfile;
pub mod ecosystems;
mod errors;
mod evaluation;
mod image;
mod secrets;
mod source;
mod stages;
mod variables;
mod watcher;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use buildkit::{Build, Builder, Cache, Identity, Offer, Pin, Sources, Tls};
pub use capture::{Artifact, Capture, Destination};
pub use development::{Archives, Development, LockedRevision};
pub use discovery::Candidate;
pub use dockerfile::Files;
pub use ecosystems::recipe::{Inputs, Purpose, Reaction, Recipe, Step, Toolchain};
pub use ecosystems::{Application, BaseImages, Ecosystem, EcosystemError, Evaluation, SystemPackages};
pub use errors::BuildError;
pub use evaluation::Evaluator;
pub use image::{BuildContext, Content, DevelopmentStage, Dockerfile, Image};
pub use source::{ArchivedTree, Edit, Refusal, Snapshot, SourceError, WorkingTree};
pub use variables::{VariableError, VariableName};
pub use watcher::Watcher;
