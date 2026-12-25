pub mod dotnet;
pub mod evaluation;
mod node;
mod python;
pub(crate) mod rust;

use core::fmt;
use core::str::FromStr;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use itertools::Itertools;
use nodejs_semver::{Range, Version};
use nonempty_collections::NEVec;
use nutype::nutype;
use oci_spec::distribution::Reference;
use serde::Deserialize;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use zirbana_registry::PinnedImage;

use self::dotnet::RollForward;
use self::evaluation::Evaluation;
pub use self::node::PackageManager;
use crate::definition::{Steps, exec_form};

// --- [VALUES] --------------------------------------------------------------------------

const AUTOMATIC: [&str; 3] = ["BUILDPLATFORM", "TARGETARCH", "TARGETPLATFORM"];

const REPOSITORY: &str = "/repo";

#[expect(clippy::expect_used, reason = "The bundled TOML names each image by digest")]
pub(crate) static IMAGES: LazyLock<Images> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("pinned base images"));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ecosystem {
    Node { folder: PathBuf, include_workspace_root: bool = false },
    Python { folder: PathBuf },
    Rust { folder: PathBuf, binary: Option<String> },
    Dotnet { project: PathBuf },
}

impl Ecosystem {
    pub(crate) fn compiler_input(&self, path: &Path) -> bool {
        match self {
            Self::Node { .. } => node::is_source(path),
            Self::Rust { .. } => rust::is_input(path),
            Self::Dotnet { project } => path.parent().is_some_and(|parent| project.strip_prefix(".").unwrap_or(project).starts_with(parent)) || dotnet::is_input(path),
            Self::Python { .. } => false,
        }
    }

    pub(crate) fn folder(&self) -> &Path {
        match self {
            Self::Node { folder, .. } | Self::Python { folder } | Self::Rust { folder, .. } => folder,
            Self::Dotnet { project } => project.parent().unwrap_or_else(|| Path::new("")),
        }
    }
}

#[nutype(
    validate(with = VariableName::check, error = EcosystemError),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Borrow, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct VariableName(String);

impl VariableName {
    fn check(name: &str) -> Result<(), EcosystemError> {
        let is_name = !name.is_empty() && !name.starts_with(|first: char| first.is_ascii_digit()) && name.bytes().all(|byte| byte == b'_' || byte.is_ascii_alphanumeric());
        (is_name && !AUTOMATIC.contains(&name)).ok_or_else(|| EcosystemError::Variable { name: name.to_owned() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub project: String,
    pub ecosystem: Ecosystem,
    pub command: Option<NEVec<String>> = None,
    pub cache: Vec<PathBuf> = Vec::new(),
    pub arguments: BTreeMap<VariableName, String> = BTreeMap::new(),
    pub secrets: BTreeSet<VariableName> = BTreeSet::new(),
    pub images: Option<BaseImages> = None,
}

impl Application {
    pub async fn inputs<E>(&self, manifests: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildInputs, E>
    where E: From<EcosystemError> {
        match &self.ecosystem {
            Ecosystem::Node { folder, .. } => Ok(node::read(self, &Workspace::new(folder, &node::LOCKS, manifests)?)?),
            Ecosystem::Python { folder } => Ok(python::read(self, &Workspace::new(folder, &[python::LOCK], manifests)?)?),
            Ecosystem::Rust { folder, binary } => rust::read(self, binary.as_deref(), &Workspace::new(folder, &[rust::LOCK], manifests)?, run).await,
            Ecosystem::Dotnet { project } => dotnet::read(self, &Workspace::new(project, &[dotnet::GLOBAL], manifests)?, run).await,
        }
    }

    fn images(&self, select: impl FnOnce() -> Result<[&'static PinnedImage; 2], EcosystemError>) -> Result<BaseImages, EcosystemError> {
        self.images.clone().map_or_else(|| select().map(|[builder, runtime]| BaseImages { builder: builder.clone(), runtime: runtime.clone() }), Ok)
    }

    fn trusted(&self, bundle: &str) -> Option<String> { self.images.is_none().then(|| format!("COPY --from={} /etc/ssl/certs/ca-certificates.crt {bundle}", IMAGES.certificates.reference)) }

    fn custom(&self) -> Option<String> { self.command.as_ref().map(|words| exec_form(words.iter().map(String::as_str))) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseImages {
    pub builder: PinnedImage,
    pub runtime: PinnedImage,
}

#[derive(Deserialize)]
pub(crate) struct Images {
    pub(crate) certificates: PinnedImage,
    pub(crate) debian: PinnedImage,
    pub(crate) dotnet_runtime: Vec<PinnedImage>,
    pub(crate) dotnet_sdk: Vec<PinnedImage>,
    pub(crate) dotnet_sdk_aot: Vec<PinnedImage>,
    pub(crate) node: Vec<PinnedImage>,
    pub(crate) rust: PinnedImage,
    pub(crate) static_web_server: PinnedImage,
    pub(crate) uv: PinnedImage,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BuildInputs {
    pub root: String,
    pub files: BTreeSet<String>,
    pub manifests: BTreeSet<String>,
    pub sources: BTreeSet<String>,
    pub placeholders: BTreeSet<String> = BTreeSet::new(),
    pub images: BaseImages,
    pub package_manager: Option<Version> = None,
    pub(crate) steps: Steps,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EcosystemError {
    #[error("`{name}` cannot name a variable of a build. Use ASCII letters, digits and `_` with no digit first, and none of {}, which BuildKit sets", AUTOMATIC.iter().format(", "))]
    Variable { name: String },
    #[error(transparent)]
    Argument(#[from] shlex::QuoteError),
    #[error("the source holds no {} at or above `{}`. Write one with the package manager, and do not ignore it in version control", lockfiles.iter().format(" or "), named(folder))]
    Unlocked { folder: PathBuf, lockfiles: &'static [&'static str] },
    #[error("`{}` holds {}, each written by another package manager. Keep the one you install with", named(folder), lockfiles.iter().format(" and "))]
    Contested { folder: PathBuf, lockfiles: Vec<&'static str> },
    #[error("the workspace at `{}` has no `{}`. Correct the path, or add it to the members of the workspace", named(root), named(folder))]
    Unlisted { folder: PathBuf, root: PathBuf },
    #[error("`{}` is outside the repository", path.display())]
    Outside { path: PathBuf },
    #[error("could not read {input}")]
    Malformed { input: String, source: Box<dyn core::error::Error + Send + Sync> },
    #[error("`{}` states Node {range}, which none of {} satisfies", path.display(), offered.iter().format(", "))]
    Unsatisfied { path: PathBuf, range: Box<Range>, offered: Vec<Version> },
    #[error("`{}` pins no exact release of {manager} at `{field}`", path.display())]
    Unmanaged { path: PathBuf, manager: &'static str, field: &'static str },
    #[error("`{}` states SDK {version} under `rollForward` {roll}, which none of {} satisfies", path.display(), offered.iter().format(", "))]
    Unrolled { path: PathBuf, version: semver::Version, roll: RollForward, offered: Vec<semver::Version> },
}

impl EcosystemError {
    fn malformed<S: Into<Box<dyn core::error::Error + Send + Sync>>>(input: impl Into<String>) -> impl FnOnce(S) -> Self {
        let input = input.into();
        move |source| Self::Malformed { input, source: source.into() }
    }
}

struct Workspace<'held> {
    root: String,
    folder: String,
    member: String,
    held: &'held BTreeMap<String, Vec<u8>>,
}

impl<'held> Workspace<'held> {
    fn new(path: &Path, markers: &[&str], held: &'held BTreeMap<String, Vec<u8>>) -> Result<Self, EcosystemError> {
        let folder = join_within("", path)?;
        let marked = |at: &&str| markers.iter().any(|marker| held.contains_key(&join(at, marker)));
        let root = Path::new(&folder).ancestors().filter_map(Path::to_str).find(marked).unwrap_or_default().to_owned();
        let member = folder.strip_prefix(&root).unwrap_or_default().trim_start_matches('/').to_owned();
        Ok(Self { root, folder, member, held })
    }

    fn lock(&self, lockfiles: &'static [&'static str]) -> Result<(&'static str, &'held [u8]), EcosystemError> {
        let found = lockfiles.iter().filter_map(|&lockfile| Some((lockfile, text(self.held.get(&join(&self.root, lockfile))?))));
        uncontested(Path::new(&self.root), found)?.ok_or_else(|| EcosystemError::Unlocked { folder: PathBuf::from(&self.folder), lockfiles })
    }

    fn unlisted(&self) -> EcosystemError { EcosystemError::Unlisted { folder: PathBuf::from(&self.folder), root: PathBuf::from(&self.root) } }

    fn present(&self, names: &[&str]) -> BTreeSet<String> { names.iter().map(|name| join(&self.root, name)).filter(|path| self.held.contains_key(path)).collect() }

    fn above(&self, from: &str, names: &[&str]) -> Vec<String> {
        let folders = Path::new(from).ancestors().filter_map(Path::to_str);
        folders.flat_map(|folder| names.iter().map(move |name| join(folder, name))).filter(|path| self.held.contains_key(path)).collect()
    }

    fn quoted(&self) -> Result<Cow<'_, str>, shlex::QuoteError> { shlex::try_quote(if self.member.is_empty() { "." } else { &self.member }) }

    fn evaluation<'asked>(&'asked self, image: &'asked PinnedImage, reads: impl Fn(&Path) -> bool, script: &str, arguments: impl IntoIterator<Item = String>) -> Evaluation<'asked> {
        let files = self.held.iter().filter(|(path, _)| reads(Path::new(path))).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect();
        let command = ["sh", "-ec", script, "sh"].map(str::to_owned).into_iter().chain(arguments).collect();
        Evaluation { image, files, folder: in_repository(&self.root), command, .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PATHS]

pub(crate) fn is_manifest(path: &Path) -> bool { node::is_input(path) || python::is_input(path) || rust::is_input(path) || dotnet::is_input(path) }

fn uncontested<Held>(folder: &Path, found: impl Iterator<Item = (&'static str, Held)>) -> Result<Option<(&'static str, Held)>, EcosystemError> {
    found.at_most_one().map_err(|several| EcosystemError::Contested { folder: folder.to_owned(), lockfiles: several.map(|(lockfile, _)| lockfile).collect() })
}

fn named(path: &Path) -> impl fmt::Display { if path.as_os_str().is_empty() { Path::new(".") } else { path }.display() }

pub(crate) fn within(path: &Path) -> Option<PathBuf> { path.strip_prefix(".").unwrap_or(path).normalize_lexically().ok().filter(|path| path.is_relative()) }

pub(crate) fn join(folder: &str, name: &str) -> String { Path::new(folder).join(name).display().to_string() }

pub(crate) fn join_within(from: &str, relative: impl AsRef<Path>) -> Result<String, EcosystemError> {
    let path = Path::new(from).join(relative);
    within(&path).map(|held| held.display().to_string()).ok_or(EcosystemError::Outside { path })
}

pub(crate) fn in_repository(path: &str) -> String { if path.is_empty() { REPOSITORY.to_owned() } else { format!("{REPOSITORY}/{path}") } }

fn from_repository(path: &Path) -> Result<String, EcosystemError> { join_within("", path.strip_prefix(REPOSITORY).map_err(|_| EcosystemError::Outside { path: path.to_owned() })?) }

// --- [IMAGES]

fn releases<V: FromStr + Ord>(pinned: &'static [PinnedImage]) -> impl DoubleEndedIterator<Item = (V, &'static PinnedImage)> {
    let version = |image: &PinnedImage| image.reference.parse::<Reference>().ok()?.tag()?.trim_end_matches("-trixie-slim").trim_end_matches("-aot").parse::<V>().ok();
    pinned.iter().filter_map(|image| Some((version(image)?, image))).sorted_by(|(one, _), (other, _)| one.cmp(other))
}

// --- [MANIFESTS]

fn text(bytes: &[u8]) -> &[u8] { bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes) }

fn decode<'de, T: Deserialize<'de>>(input: &str, bytes: &'de [u8]) -> Result<T, EcosystemError> { zirbana_registry::decode(text(bytes)).map_err(EcosystemError::malformed(input)) }

fn reachable_from<N: Ord + Clone, E>(start: impl IntoIterator<Item = N>, mut edges: impl FnMut(&N) -> Result<Vec<N>, E>) -> Result<BTreeSet<N>, E> {
    let mut pending = start.into_iter().collect::<Vec<_>>();
    let mut seen = BTreeSet::new();
    while let Some(node) = pending.pop() {
        if seen.insert(node.clone()) {
            pending.extend(edges(&node)?);
        }
    }
    Ok(seen)
}
