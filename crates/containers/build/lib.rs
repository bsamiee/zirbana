#![feature(default_field_values, error_reporter, impl_trait_in_assoc_type, normalize_lexically)]

// --- [MODULES] -------------------------------------------------------------------------

mod buildkit;
mod capture;
pub mod ecosystems;
mod errors;
mod image;
mod source;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use bollard_buildkit_proto::moby::buildkit::v1::{CacheOptions, CacheOptionsEntry, Exporter, SolveRequest, SolveResponse, StatusResponse};
pub use bollard_buildkit_proto::pb::Definition;
pub use buildkit::{Builder, Observer};
pub use capture::{Artifact, Build, Capture, Destination};
pub use ecosystems::{Application, BaseImages, BuildInputs, Ecosystem, EcosystemError, SystemPackages, VariableName};
pub use errors::BuildError;
pub use image::{Content, Dockerfile, DockerfileFrontend, Image, ImageDefinition};
pub use source::{ArchivedTree, Refusal, Snapshot, SourceError, WorkingTree};
