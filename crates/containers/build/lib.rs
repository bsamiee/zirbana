#![feature(default_field_values, error_reporter, impl_trait_in_assoc_type, normalize_lexically)]

// --- [MODULES] -------------------------------------------------------------------------

mod buildkit;
mod capture;
mod development;
pub mod ecosystems;
mod errors;
mod image;
mod secrets;
mod source;
mod watcher;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use bollard_buildkit_proto::moby::buildkit::v1::{CacheOptions, CacheOptionsEntry, Exporter, SolveRequest, SolveResponse};
pub use bollard_buildkit_proto::pb::Definition;
pub use buildkit::{Builder, Files};
pub use capture::{Artifact, Build, Capture, Destination};
pub use development::{Development, Reaction};
pub use ecosystems::{Application, BaseImages, BuildInputs, Ecosystem, EcosystemError, Inputs, SystemPackages, VariableName};
pub use errors::BuildError;
pub use image::recipe::{Purpose, Toolchain};
pub use image::{Content, DevelopmentStage, Dockerfile, DockerfileFrontend, Image, ImageDefinition};
pub use source::{ArchivedTree, Edit, Refusal, Snapshot, SourceError, WorkingTree};
pub use watcher::Watcher;
