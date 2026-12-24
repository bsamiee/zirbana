pub mod dotnet;
pub mod evaluation;
mod node;
mod python;
pub(crate) mod rust;

use core::str::FromStr;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Component, NormalizeError, Path, PathBuf};
use std::sync::LazyLock;

use itertools::Itertools;
use nodejs_semver::{Range, Version};
use nonempty_collections::NEVec;
use serde::Deserialize;
use zirbana_registry::PinnedImage;

use self::dotnet::RollForward;
use self::evaluation::Evaluation;
use crate::definition::{Steps, exec_form};

// --- [VALUES] --------------------------------------------------------------------------

const REPOSITORY: &str = "/repo";

#[expect(clippy::expect_used, reason = "The bundled TOML names each image by digest")]
static IMAGES: LazyLock<BTreeMap<String, PinnedImage>> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("pinned base images"));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ecosystem {
    Node { folder: PathBuf },
    Python { folder: PathBuf },
    Rust { folder: PathBuf, binary: Option<String> },
    Dotnet { project: PathBuf },
}

impl Ecosystem {
    pub(crate) fn compiler_input(&self, path: &Path) -> bool {
        let extension = path.extension().and_then(OsStr::to_str);
        match self {
            Self::Node { .. } => matches!(extension, Some("json" | "jsonc" | "ts" | "mts" | "cts" | "tsx" | "js" | "mjs" | "cjs" | "jsx")),
            Self::Rust { .. } => rust::is_input(path),
            Self::Dotnet { project } => path.parent().is_some_and(|parent| project.starts_with(parent)) || dotnet::is_input(path),
            Self::Python { .. } => false,
        }
    }

    pub(crate) fn folder(&self) -> &Path {
        match self {
            Self::Node { folder } | Self::Python { folder } | Self::Rust { folder, .. } => folder,
            Self::Dotnet { project } => project.parent().unwrap_or_else(|| Path::new("")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub project: String,
    pub ecosystem: Ecosystem,
    pub command: Option<NEVec<String>> = None,
    pub cache: Vec<PathBuf> = Vec::new(),
    pub arguments: BTreeMap<String, String> = BTreeMap::new(),
    pub secrets: BTreeSet<String> = BTreeSet::new(),
    pub images: Option<BaseImages> = None,
}

impl Application {
    pub async fn inputs<E>(&self, manifests: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildInputs, E>
    where E: From<EcosystemError> {
        match &self.ecosystem {
            Ecosystem::Node { folder } => Ok(node::read(self, &Workspace::new(folder, node::LOCK, manifests))?),
            Ecosystem::Python { folder } => python::read(self, &Workspace::new(folder, python::LOCK, manifests), run).await,
            Ecosystem::Rust { folder, binary } => rust::read(self, binary.as_deref(), &Workspace::new(folder, rust::LOCK, manifests), run).await,
            Ecosystem::Dotnet { project } => dotnet::read(self, &Workspace::new(project, dotnet::GLOBAL, manifests), run).await,
        }
    }

    fn images(&self, select: impl FnOnce() -> Result<[&'static PinnedImage; 2], EcosystemError>) -> Result<BaseImages, EcosystemError> {
        self.images.clone().map_or_else(|| select().map(|images| images.map(PinnedImage::clone)).map(|[builder, runtime]| BaseImages { builder, runtime }), Ok)
    }

    fn custom(&self) -> Option<String> { self.command.as_ref().map(|words| exec_form(words.iter().map(String::as_str))) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseImages {
    pub builder: PinnedImage,
    pub runtime: PinnedImage,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BuildInputs {
    pub root: String,
    pub files: BTreeSet<String>,
    pub manifests: BTreeSet<String>,
    pub sources: BTreeSet<String>,
    pub placeholders: BTreeSet<String> = BTreeSet::new(),
    pub installed: bool = true,
    pub images: BaseImages,
    pub package_manager: Option<Version> = None,
    pub(crate) steps: Steps,
}

#[derive(Debug, thiserror::Error)]
pub enum EcosystemError {
    #[error("cannot quote a build argument for the shell")]
    Argument(#[from] shlex::QuoteError),
    #[error("no {lockfile} is at or above `{}`", folder.display())]
    Unlocked { folder: PathBuf, lockfile: &'static str },
    #[error("`{}` is no member of the workspace at `{}`", folder.display(), root.display())]
    Unlisted { folder: PathBuf, root: PathBuf },
    #[error("`{}` is outside the repository", path.display())]
    Outside { path: PathBuf },
    #[error("{input} is not of the form its tool writes")]
    Malformed { input: String, source: Box<dyn core::error::Error + Send + Sync> },
    #[error("`{}` states {tool} {range}, which no {tool} on offer satisfies. State `images` or lock another version", path.display())]
    Unsatisfied { path: PathBuf, tool: &'static str, range: Box<Range> },
    #[error("`{}` pins no pnpm release at `{field}`", path.display())]
    Unmanaged { path: PathBuf, field: &'static str },
    #[error("`{}` states SDK {version} under `rollForward` {roll}, which no pinned SDK satisfies. State `images` to choose one", path.display())]
    Unrolled { path: PathBuf, version: semver::Version, roll: RollForward },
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
    fn new(path: &Path, marker: &str, held: &'held BTreeMap<String, Vec<u8>>) -> Self {
        let folder = normalize(path);
        let root = Path::new(&folder).ancestors().filter_map(Path::to_str).find(|root| held.contains_key(&join(root, marker))).unwrap_or_default().to_owned();
        let member = folder.strip_prefix(&root).unwrap_or_default().trim_start_matches('/').to_owned();
        Self { root, folder, member, held }
    }

    fn lock(&self, lockfile: &'static str) -> Result<&'held [u8], EcosystemError> {
        self.held.get(&join(&self.root, lockfile)).map(|bytes| text(bytes)).ok_or_else(|| EcosystemError::Unlocked { folder: PathBuf::from(&self.folder), lockfile })
    }

    fn unlisted(&self) -> EcosystemError { EcosystemError::Unlisted { folder: PathBuf::from(&self.folder), root: PathBuf::from(&self.root) } }

    fn present(&self, names: &[&str]) -> BTreeSet<String> { names.iter().map(|name| join(&self.root, name)).filter(|path| self.held.contains_key(path)).collect() }

    fn above(&self, from: &str, names: &[&str]) -> Vec<String> {
        let folders = Path::new(from).ancestors().filter_map(Path::to_str);
        folders.flat_map(|folder| names.iter().map(move |name| join(folder, name))).filter(|path| self.held.contains_key(path)).collect()
    }

    fn quoted(&self) -> Result<Cow<'_, str>, shlex::QuoteError> { shlex::try_quote(if self.member.is_empty() { "." } else { &self.member }) }

    async fn ask<E>(
        &self,
        run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
        image: &str,
        reads: impl Fn(&Path) -> bool,
        script: &str,
        arguments: impl IntoIterator<Item = String>,
    ) -> Result<Vec<u8>, E> {
        let files = self.held.iter().filter(|(path, _)| reads(Path::new(path))).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect();
        let command = ["sh", "-ec", script, "sh"].map(str::to_owned).into_iter().chain(arguments).collect();
        run(Evaluation { image, files, folder: in_repository(&self.root), command }).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PATHS]

pub(crate) fn is_manifest(path: &Path) -> bool {
    path.file_name().and_then(OsStr::to_str).is_some_and(|name| node::FILES.contains(&name) || python::FILES.contains(&name)) || rust::is_input(path) || dotnet::is_input(path)
}

pub(crate) fn normalize(path: &Path) -> String { path.components().filter(|&part| part != Component::CurDir).collect::<PathBuf>().display().to_string() }

pub(crate) fn join(folder: &str, name: &str) -> String { Path::new(folder).join(name).display().to_string() }

pub(crate) fn join_within(from: &str, relative: &str) -> Result<String, EcosystemError> {
    let path = PathBuf::from(normalize(&Path::new(from).join(relative)));
    match path.normalize_lexically() {
        Ok(normal) if normal.is_relative() => Ok(normal.display().to_string()),
        Ok(_) | Err(NormalizeError { .. }) => Err(EcosystemError::Outside { path }),
    }
}

pub(crate) fn in_repository(path: &str) -> String { if path.is_empty() { REPOSITORY.to_owned() } else { format!("{REPOSITORY}/{path}") } }

fn listed(tool: &str, printed: &[u8]) -> Result<Vec<String>, EcosystemError> {
    str::from_utf8(printed).map_err(EcosystemError::malformed(tool))?.lines().map(|line| from_repository(Path::new(line))).collect()
}

fn from_repository(path: &Path) -> Result<String, EcosystemError> {
    let outside = || EcosystemError::Outside { path: path.to_owned() };
    join_within("", path.strip_prefix(REPOSITORY).ok().and_then(Path::to_str).ok_or_else(outside)?)
}

// --- [IMAGES]

#[expect(clippy::expect_used, reason = "Callers name rows of the bundled TOML")]
pub(crate) fn pinned(name: &str) -> &'static PinnedImage { IMAGES.get(name).expect("a pinned base image") }

fn releases<V: FromStr + Ord>(prefix: &str) -> impl DoubleEndedIterator<Item = (V, &'static PinnedImage)> {
    let version = |image: &PinnedImage| image.reference.split('@').next()?.rsplit(':').next()?.trim_end_matches("-trixie-slim").parse::<V>().ok();
    IMAGES.iter().filter(|(name, _)| name.starts_with(prefix)).filter_map(|(_, image)| Some((version(image)?, image))).sorted_by(|(one, _), (other, _)| one.cmp(other))
}

// --- [MANIFESTS]

fn text(bytes: &[u8]) -> &[u8] { bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes) }

fn decode<'de, T: Deserialize<'de>>(input: &str, bytes: &'de [u8]) -> Result<T, EcosystemError> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(text(bytes))).map_err(EcosystemError::malformed(input))
}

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
