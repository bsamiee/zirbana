#![feature(default_field_values, deref_patterns, error_reporter, impl_trait_in_assoc_type, normalize_lexically, try_blocks)]

use core::fmt;
use core::num::ParseIntError;
use core::str::Utf8Error;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::ExitStatus;

use bollard::errors::Error;
use gix::ObjectId;
use gix::bstr::BString;
use http::StatusCode;
use itertools::Itertools;
use nodejs_semver::Range;
use nonempty_collections::NEVec;
use oci_client::errors::OciDistributionError;
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use sysexits::ExitCode;
use url::ParseError;
use zirbana_docker::{At, DockerError, classified};
use zirbana_document::{Refusal, Registry};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Call {
    #[display("the tunnelled registry's `GET {path}`")]
    Registry { path: String },
    #[display("the registry's read of `{reference}`")]
    Manifest { reference: String },
    #[display("the image configuration {digest} of `{reference}`")]
    Configuration { reference: String, digest: String },
    #[display("BuildKit's build of `{name}`")]
    Solve { name: String },
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SnapshotRefusal {
    #[error("is under large-file storage, which a builder checks out as its pointer file")]
    Stored,
    #[error("is a submodule holding uncommitted work, which its commit leaves out")]
    Unclean,
    #[error("is a submodule of a remote no builder reaches, which fetches over `http`, `https`, or `git` with no credential")]
    Unreached,
    #[error("is a submodule whose relative URL resolves to no URL against its superproject's remote: {0}")]
    Unresolved(ParseError),
    #[error("is a submodule whose URL holds a NUL character, which no command line carries")]
    Nul,
    #[error("is unmerged outside the paths, and Git writes no tree of an index holding it")]
    Unmerged,
    #[error("is conflicted in Jujutsu's working-copy commit, which holds each side under a `.jjconflict-*` folder a builder checks out as files")]
    Conflicted,
}

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("Docker could not read `{image}` from its registry")]
    Registry { image: String, source: Error },
    #[error("`{image}` is no longer at {digest}, the digest `plan` read for it")]
    Moved { image: String, digest: Digest },
    #[error("{call} answered the digest `{found}`, which this engine cannot read")]
    Misdigested { call: Call, found: String, source: oci_spec::OciSpecError },
    #[error("BuildKit failed to build `{name}`{}", fmt::from_fn(|formatter| match output.as_ref() { "" => Ok(()), text => write!(formatter, "\n{text}") }))]
    Unsolved { name: String, output: Box<str>, source: Box<tonic::Status> },
    #[error("{}", refused.iter().format_with("; ", |(path, reason), line| line(&format_args!("`{path}` {reason}"))))]
    Unsnapped { refused: NEVec<(BString, SnapshotRefusal)> },
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error("commit {commit} holds a time no timestamp holds")]
    Dated { commit: ObjectId, source: jiff::Error },
    #[error("`{}` holds a modification time no timestamp holds", file.display())]
    Modified { file: PathBuf, source: jiff::Error },
    #[error("{call} broke off before its answer ended")]
    Exchange { call: Call, source: hyper::Error },
    #[error("{call} answered JSON this engine cannot read")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("Docker names image `{image}` by `{found}`, which reads as no digest")]
    Undigested { image: String, found: String, source: Undigest },
    #[error("image `{reference}` is signed by registry `{host}`, where the held credential does not decode")]
    Unsigned { reference: String, host: Registry, source: Box<AuthConfigError> },
    #[error("Docker lists `insecure-registries` without `127.0.0.0/8`, so it pulls no image from the tunnelled registry on its loopback: add `127.0.0.0/8` to that list and reload Docker")]
    Untunnelled,
    #[error("{call} answered {status}{}", fmt::from_fn(|line| if body.is_empty() { Ok(()) } else { write!(line, ": {body}") }))]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} failed: {source}")]
    Manifest { call: Call, source: Box<OciDistributionError> },
    #[error("{call} got no whole answer")]
    Sent { call: Call, source: reqwest::Error },
    #[error("`{command}` {at} exited {status}{}", fmt::from_fn(|line| if said.is_empty() { Ok(()) } else { write!(line, ": {said}") }))]
    Exited { at: At, command: String, status: i64, said: String },
    #[error("`{command}` {at} ended by the signal {signal}")]
    Signalled { at: At, command: String, signal: String },
    #[error("`{command}` could not run")]
    Unrun { command: String, source: io::Error },
    #[error("Docker answered of `{subject}` with no value its API requires")]
    Unanswered { subject: String },
    #[error("Docker published a port of `{container}` that is no number")]
    Ported { container: String, source: ParseIntError },
    #[error("the system's `{key}` could not be read")]
    Sysctl { key: &'static str, source: sysctl::SysctlError },
    #[error("the system states the ephemeral port range `{stated}`, which names no first and last port")]
    Unranged { stated: String },
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("no {lockfile} sits at or above `{}`", folder.display())]
    Unlocked { folder: PathBuf, lockfile: &'static str },
    #[error("`{}` is no member of the workspace at `{}`", folder.display(), root.display())]
    Unlisted { folder: PathBuf, root: PathBuf },
    #[error("`{}` names a path outside the repository", path.display())]
    Escapes { path: PathBuf },
    #[error("`{}` is no lockfile pnpm writes", path.display())]
    Yaml { path: PathBuf, source: Box<serde_saphyr::Error> },
    #[error("{input} is no TOML its tool reads")]
    Toml { input: Input, source: Box<toml::de::Error> },
    #[error("{input} is no JSON its tool reads")]
    Json { input: Input, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{input} is no UTF-8 text")]
    Text { input: Input, source: Utf8Error },
    #[error("`{}` holds a target name the engine refuses", path.display())]
    Named { path: PathBuf, source: Box<Refusal> },
    #[error("`{}` is no `global.json` .NET reads", path.display())]
    Global { path: PathBuf, source: jsonc_parser::errors::ParseError },
    #[error("`{}` states `rollForward` {roll} with no SDK version", path.display())]
    Unversioned { path: PathBuf, roll: RollForward },
    #[error("`{}` states {tool} {range}, which {}", path.display(), match tool { Tool::Node => "no image the catalog pins holds", Tool::Pnpm => "no version its lockfile records satisfies" })]
    Unsatisfied { path: PathBuf, tool: Tool, range: Box<Range> },
    #[error("`{}` pins no pnpm release at `{field}`", path.display())]
    Unmanaged { path: PathBuf, field: PackageManagerField },
    #[error("`{}` states SDK {version} under `rollForward` {roll}, which no SDK the catalog pins satisfies", path.display())]
    Unrolled { path: PathBuf, version: semver::Version, roll: RollForward },
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl ImageError {
    pub(crate) fn manifest(reference: &Reference, source: OciDistributionError) -> Self {
        let call = Call::Manifest { reference: reference.whole() };
        match source {
            OciDistributionError::RequestError(source) => Self::Sent { call, source },
            source => Self::Manifest { call, source: Box::new(source) },
        }
    }

    pub(crate) fn from_registry(image: String, source: Error) -> Self {
        match classified(source, DockerError::Docker) {
            DockerError::Docker(unread) => Self::Registry { image, source: unread },
            other => Self::Docker(other),
        }
    }

    pub(crate) fn from_status(command: String, status: ExitStatus, said: &[u8]) -> Self {
        match (status.code(), status.signal()) {
            (Some(code), _) => Self::Exited { at: At::Here, command, status: i64::from(code), said: String::from_utf8_lossy(said).into_owned() },
            (None, signal) => Self::Signalled { at: At::Here, command, signal: signal.map_or_else(|| status.to_string(), |number| number.to_string()) },
        }
    }
}

impl From<Error> for ImageError {
    fn from(value: Error) -> Self { Self::Docker(DockerError::from(value)) }
}

impl From<ImageError> for NEVec<ImageError> {
    fn from(value: ImageError) -> Self { Self::new(value) }
}

impl From<&ImageError> for ExitCode {
    fn from(value: &ImageError) -> Self {
        match value {
            ImageError::Sent { call: _, source } if source.is_builder() => Self::Software,
            ImageError::Manifest { call: _, source } if registry::manifest::refused(source) => Self::NoPerm,
            ImageError::Manifest { call: _, source } if matches!(source.as_ref(), OciDistributionError::RegistryError { code: 404, .. } | OciDistributionError::ServerError { code: 404, .. }) =>
                Self::DataErr,
            ImageError::Manifest { call: _, source }
                if matches!(
                    source.as_ref(),
                    OciDistributionError::DigestError(_) | OciDistributionError::JsonError(_) | OciDistributionError::ManifestParsingError(_) | OciDistributionError::ManifestEncodingError(_)
                ) =>
                Self::Protocol,
            ImageError::Exited { at: At::Container(_), command: _, status: _, said: _ }
            | ImageError::Unsolved { .. }
            | ImageError::Unsnapped { refused: _ }
            | ImageError::Git(_)
            | ImageError::Dated { commit: _, source: _ }
            | ImageError::Modified { file: _, source: _ }
            | ImageError::Unsigned { reference: _, host: _, source: _ }
            | ImageError::Refused(_)
            | ImageError::Unlocked { folder: _, lockfile: _ }
            | ImageError::Unlisted { folder: _, root: _ }
            | ImageError::Escapes { path: _ }
            | ImageError::Yaml { path: _, source: _ }
            | ImageError::Toml { input: _, source: _ }
            | ImageError::Json { input: _, source: _ }
            | ImageError::Text { input: _, source: _ }
            | ImageError::Named { path: _, source: _ }
            | ImageError::Global { path: _, source: _ }
            | ImageError::Unversioned { path: _, roll: _ }
            | ImageError::Unsatisfied { path: _, tool: _, range: _ }
            | ImageError::Unmanaged { path: _, field: _ }
            | ImageError::Unrolled { path: _, version: _, roll: _ } => Self::DataErr,
            ImageError::Registry { image: _, source: _ }
            | ImageError::Manifest { call: _, source: _ }
            | ImageError::Exited { at: At::Here, command: _, status: _, said: _ }
            | ImageError::Signalled { at: _, command: _, signal: _ }
            | ImageError::Sent { call: _, source: _ }
            | ImageError::Exchange { call: _, source: _ }
            | ImageError::Answered { .. } => Self::Unavailable,
            ImageError::Moved { image: _, digest: _ } => Self::TempFail,
            ImageError::Misdigested { call: _, found: _, source: _ }
            | ImageError::Undecoded { call: _, source: _ }
            | ImageError::Unanswered { subject: _ }
            | ImageError::Ported { container: _, source: _ }
            | ImageError::Undigested { image: _, found: _, source: _ } => Self::Protocol,
            ImageError::Untunnelled => Self::Config,
            ImageError::Sysctl { key: _, source: _ } | ImageError::Unranged { stated: _ } => Self::OsErr,
            ImageError::Unrun { command: _, source } | ImageError::Io(source) => source.kind().into(),
            ImageError::Docker(source) => source.into(),
            ImageError::Ssh(source) => source.into(),
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod acquisition;
mod closure;
mod recipe;
mod registry;
mod repository;
mod snapshot;
mod solve;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use acquisition::{Image, ImageSource, RegistryAuth, Undigest, acquire, select_acquisitions};
pub use closure::dotnet::RollForward;
pub use closure::{Closure, Evaluation, Images, Input, PackageManagerField, Tool, evaluate, read_closure};
pub use recipe::{Build, Dockerfile, hash_build};
pub use registry::manifest::{InspectedImage, inspect_images};
pub use registry::{AuthConfig, AuthConfigError, Credential, Unpaired, push, serve_registry, want_registry};
pub use repository::{RepositoryServer, serve_repository};
pub use snapshot::{ChangedPath, Entry, SNAPSHOTS, Snapshot, WorkingTree, read_entries, read_snapshots, remove_snapshots, snapshot};
pub use solve::{App, build, solve};
