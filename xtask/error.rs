use core::error::Error;
use core::fmt;
use std::error::Report;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

use nonempty_collections::NEVec;
use zirbana_codegen::error::CodegenError;

#[derive(Debug, thiserror::Error)]
pub(crate) enum XtaskError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Walk(#[from] ignore::Error),
    #[error(transparent)]
    Description(#[from] serde_json::Error),
    #[error(transparent)]
    Version(#[from] VersionError),
    #[error(fmt = listed)]
    Unwritten(NEVec<CodegenError>),
    #[error(fmt = listed)]
    Unbumped(NEVec<Unbumped>),
    #[error(transparent)]
    Decode(#[from] toml::de::Error),
    #[error(transparent)]
    Encode(#[from] toml::ser::Error),
    #[error("a tagged digest is required in {path} for {image}")]
    Unpinned { path: PathBuf, image: String },
    #[error("invalid image {image} in {path}")]
    Pin { path: PathBuf, image: String, source: oci_spec::distribution::ParseError },
}

fn listed<E: Error>(errors: &NEVec<E>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    let (first, rest) = errors.split_first();
    write!(out, "{}", Report::new(first))?;
    rest.iter().try_for_each(|error| write!(out, "\n{}", Report::new(error)))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum VersionError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Manifest(#[from] toml_edit::TomlError),
    #[error(transparent)]
    Metadata(#[from] cargo_metadata::Error),
    #[error("Cargo.toml has no workspace package version")]
    Missing,
    #[error("cargo update --workspace failed with {0}")]
    Lock(ExitStatus),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Unbumped {
    #[error(transparent)]
    Registry(#[from] zirbana_image::error::ImageError),
    #[error("{reference} has {count} runnable manifests for {platform}, expected one")]
    Platform { reference: String, platform: String, count: usize },
}
