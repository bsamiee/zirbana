use core::{error, fmt};
use std::error::Report;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatusError;

use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use sysexits::ExitCode;
use zirbana_bindings::DeclarationError;
use zirbana_build::acquisition::spell_platform;
use zirbana_build::ImageError;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Failure {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("could not replace {path}")]
    Write { path: PathBuf, source: io::Error },
    #[error("could not read Cargo workspace")]
    Metadata(#[from] cargo_metadata::Error),
    #[error("could not parse {path}")]
    Toml { path: PathBuf, source: toml_edit::TomlError },
    #[error("could not parse {path}")]
    Json { path: PathBuf, source: jsonc_parser::errors::ParseError },
    #[error("could not encode the declaration schema")]
    Schema(#[from] serde_json::Error),
    #[error("{path} requires {field}")]
    Field { path: PathBuf, field: &'static str },
    #[error("invalid workspace version in {path}")]
    Version { path: PathBuf, source: semver::Error },
    #[error("could not read tracked files in {path}")]
    Git { path: PathBuf, source: gix::Error },
    #[error("{path} changed during the operation")]
    Changed { path: PathBuf },
    #[error("could not run {program} update --workspace")]
    Cargo { program: PathBuf, source: io::Error },
    #[error("{program} update --workspace failed\n{stderr}")]
    Lock { program: PathBuf, source: ExitStatusError, stderr: String },
    #[error("{}", reports(_0))]
    Codegen(NEVec<DeclarationError>),
    #[error("invalid OCI platform {spec} in {path}")]
    PlatformSpec { path: PathBuf, spec: String },
    #[error("{key} in {path} requires an explicit image tag")]
    Tag { path: PathBuf, key: String },
    #[error("invalid OCI reference for {key} in {path}")]
    Reference { path: PathBuf, key: String, source: oci_spec::distribution::ParseError },
    #[error("{key} in {path} requires a SHA-256 image digest, found {digest}")]
    Digest { path: PathBuf, key: String, digest: String },
    #[error("no catalog images match {0}")]
    Selection(String),
    #[error("duplicate catalog pin for {key} in {path}")]
    Duplicate { path: PathBuf, key: String },
    #[error("could not inspect {reference}")]
    Registry { reference: Box<Reference>, source: Box<ImageError> },
    #[error(transparent)]
    RegistryClient(Box<ImageError>),
    #[error("no inspection result for {0}")]
    MissingImage(Box<Reference>),
    #[error("{reference} has {count} runnable manifests for {}, expected one", spell_platform(platform))]
    Platform { reference: Box<Reference>, platform: Box<Platform>, count: usize },
    #[error("{}", reports(_0))]
    Diagnostics(NEVec<Self>),
    #[error("{}\nrollback failed:\n{}", Report::new(primary.as_ref()), reports(rollback))]
    Rollback { primary: Box<Self>, rollback: NEVec<Self> },
}

impl From<&Failure> for ExitCode {
    fn from(error: &Failure) -> Self {
        match error {
            Failure::Io(source) | Failure::Write { source, .. } | Failure::Cargo { source, .. } => source.kind().into(),
            Failure::Registry { source, .. } | Failure::RegistryClient(source) => source.as_ref().into(),
            Failure::Diagnostics(errors) => errors.first().into(),
            Failure::Rollback { primary, .. } => primary.as_ref().into(),
            Failure::Changed { .. } => Self::TempFail,
            Failure::Metadata(_) => Self::Config,
            Failure::Lock { .. } => Self::Unavailable,
            Failure::Selection(_) | Failure::Duplicate { .. } => Self::Usage,
            Failure::Codegen(errors) => errors.first().into(),
            Failure::Git { .. } | Failure::Schema(_) | Failure::MissingImage(_) => Self::Software,
            Failure::Toml { .. }
            | Failure::Json { .. }
            | Failure::Field { .. }
            | Failure::Version { .. }
            | Failure::PlatformSpec { .. }
            | Failure::Tag { .. }
            | Failure::Reference { .. }
            | Failure::Digest { .. }
            | Failure::Platform { .. } => Self::DataErr,
        }
    }
}

fn reports<E: error::Error>(errors: &NEVec<E>) -> impl fmt::Display { errors.iter().format_with("\n", |error, write| write(&Report::new(error))) }
