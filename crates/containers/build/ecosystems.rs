// --- [MODULES] -------------------------------------------------------------------------

pub mod discovery;
pub mod dotnet;
pub mod evaluation;
mod node;
mod python;
mod rust;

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
use crate::image::dockerfile::{Steps, exec_form};

// --- [VALUES] --------------------------------------------------------------------------

const AUTOMATIC: [&str; 4] = ["BUILDPLATFORM", "SOURCE_DATE_EPOCH", "TARGETARCH", "TARGETPLATFORM"];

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
    pub(crate) fn is_compiler_input(&self, path: &Path) -> bool {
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
    pub packages: SystemPackages = SystemPackages { .. },
}

impl Application {
    pub async fn inputs<E>(&self, manifests: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildInputs, E>
    where E: From<EcosystemError> {
        match &self.ecosystem {
            Ecosystem::Node { folder, .. } => Ok(node::read(self, folder, manifests)?),
            Ecosystem::Python { folder } => Ok(python::read(self, folder, manifests)?),
            Ecosystem::Rust { folder, binary } => rust::read(self, folder, binary.as_deref(), manifests, run).await,
            Ecosystem::Dotnet { project } => dotnet::read(self, project, manifests, run).await,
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemPackages {
    pub builder: BTreeSet<String> = BTreeSet::new(),
    pub runtime: BTreeSet<String> = BTreeSet::new(),
}

pub(crate) fn install_packages(packages: &BTreeSet<String>) -> Result<Option<String>, EcosystemError> {
    Ok((!packages.is_empty())
        .then(|| {
            shlex::try_join(packages.iter().map(String::as_str)).map(|packages| format!("apt-get update && apt-get install -y --no-install-recommends -- {packages} && rm -rf /var/lib/apt/lists/*"))
        })
        .transpose()?)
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
    omitted: BTreeSet<PathBuf> = BTreeSet::new(),
    pub placeholders: BTreeSet<String> = BTreeSet::new(),
    pub images: BaseImages,
    pub package_manager: Option<Version> = None,
    pub(crate) steps: Steps,
}

impl BuildInputs {
    fn omitted<'member>(members: impl IntoIterator<Item = &'member str>, sources: &BTreeSet<String>) -> BTreeSet<PathBuf> {
        let nested = |at: &&Path| at.ancestors().skip(1).filter_map(Path::to_str).any(|parent| sources.contains(parent));
        members.into_iter().filter(|at| !sources.contains(*at)).map(Path::new).filter(nested).map(Path::to_owned).collect()
    }

    #[must_use]
    pub fn source_paths<'path>(&self, paths: impl IntoIterator<Item = &'path Path>) -> BTreeSet<PathBuf> {
        let shared = self.omitted.iter().flat_map(|at| at.ancestors().skip(1)).collect::<BTreeSet<_>>();
        let whole = self.sources.iter().map(Path::new).filter(|at| !shared.contains(at)).map(Path::to_owned);
        let owned = |path: &'path Path| {
            let owner = path.ancestors().find(|at| self.omitted.contains(*at) || at.to_str().is_some_and(|at| self.sources.contains(at)))?;
            (shared.contains(owner) && !self.omitted.contains(owner)).then_some(())?;
            Some(path.ancestors().take_while(|at| !shared.contains(at)).last().unwrap_or(path).to_owned())
        };
        let partial = (!shared.is_empty()).then(|| paths.into_iter().filter_map(owned));
        whole.chain(partial.into_iter().flatten()).collect()
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EcosystemError {
    #[error("`{name}` cannot name a variable of a build. Use ASCII letters, digits and `_` with no digit first, and none of {}, which BuildKit sets", AUTOMATIC.iter().format(", "))]
    Variable { name: String },
    #[error("the build secret `{name}` is also a public build argument")]
    PublicSecret { name: VariableName },
    #[error(transparent)]
    Argument(#[from] shlex::QuoteError),
    #[error("the source holds no {} at or above `{}`. Write one with the package manager, and do not ignore it in version control", lockfiles.iter().format(" or "), named(folder))]
    Unlocked { folder: PathBuf, lockfiles: Vec<&'static str> },
    #[error("`{}` holds {}, each written by another package manager. Keep the one you install with", named(folder), lockfiles.iter().format(" and "))]
    Contested { folder: PathBuf, lockfiles: Vec<&'static str> },
    #[error("the workspace at `{}` has no `{}`. Correct the path, or add it to the members of the workspace", named(root), named(folder))]
    Unlisted { folder: PathBuf, root: PathBuf },
    #[error("`{}` is outside the repository", path.display())]
    Outside { path: PathBuf },
    #[error("`{}` is outside the Dockerfile context `{}`", path.display(), named(context))]
    OutsideContext { path: PathBuf, context: PathBuf },
    #[error("runtime system packages need a Debian-based static file server image. Set `images.runtime` or remove `packages.runtime`")]
    StaticPackages,
    #[error("could not read {input}")]
    Malformed { input: String, source: Box<dyn core::error::Error + Send + Sync> },
    #[error("`{}` states Node {range}, which none of {} satisfies", path.display(), offered.iter().format(", "))]
    Unsatisfied { path: PathBuf, range: Box<Range>, offered: Vec<Version> },
    #[error("`{}` pins no exact release of {manager} at `{field}`", path.display())]
    Unmanaged { path: PathBuf, manager: PackageManager, field: &'static str },
    #[error("`{}` states SDK {version} under `rollForward` {roll}, which none of {} satisfies", path.display(), offered.iter().format(", "))]
    Unrolled { path: PathBuf, version: semver::Version, roll: RollForward, offered: Vec<semver::Version> },
}

impl EcosystemError {
    fn malformed<S: Into<Box<dyn core::error::Error + Send + Sync>>>(input: impl Into<String>) -> impl FnOnce(S) -> Self {
        let input = input.into();
        move |source| Self::Malformed { input, source: source.into() }
    }
}

struct Marker<'held, T> {
    tool: T,
    path: &'held str,
    text: &'held str,
}

impl<'held, T> Marker<'held, T> {
    fn read<V, F: Into<Box<dyn core::error::Error + Send + Sync>>>(&self, parse: impl FnOnce(&'held str) -> Result<V, F>) -> Result<V, EcosystemError> {
        parse(self.text).map_err(EcosystemError::malformed(self.path))
    }
}

struct Workspace<'held> {
    root: String,
    folder: String,
    held: &'held BTreeMap<String, Vec<u8>>,
}

impl<'held> Workspace<'held> {
    fn new<T: Copy>(project: &Path, markers: &[(&'static str, T)], held: &'held BTreeMap<String, Vec<u8>>) -> Result<(Self, Option<Marker<'held, T>>), EcosystemError> {
        Self::with_fallback(project, markers, None, held)
    }

    fn with_fallback<T: Copy>(
        project: &Path,
        markers: &[(&'static str, T)],
        fallback: Option<(&'static str, T)>,
        held: &'held BTreeMap<String, Vec<u8>>,
    ) -> Result<(Self, Option<Marker<'held, T>>), EcosystemError> {
        let folder = join_within("", project)?;
        let marking = |at: &Path| {
            let ancestor = at.to_str()?;
            let found = |(name, tool)| Some((name, (tool, held.get_key_value(&join(ancestor, name))?)));
            uncontested(at, markers.iter().copied().filter_map(found)).map(|marker| marker.or_else(|| fallback.and_then(found).map(|(_, entry)| entry))).transpose()
        };
        let nearest = Path::new(&folder).ancestors().find_map(marking).transpose()?;
        let root = nearest.and_then(|(_, (path, _))| Path::new(path).parent()?.to_str()).unwrap_or_default();
        let marker = nearest.map(|(tool, (path, bytes))| {
            let stated = str::from_utf8(text(bytes)).map_err(EcosystemError::malformed(path));
            stated.map(|text| Marker { tool, path, text })
        });
        Ok((Self { root: root.to_owned(), folder, held }, marker.transpose()?))
    }

    fn locked<T: Copy>(project: &Path, lockfiles: &[(&'static str, T)], held: &'held BTreeMap<String, Vec<u8>>) -> Result<(Self, Marker<'held, T>), EcosystemError> {
        let (workspace, lock) = Self::new(project, lockfiles, held)?;
        let lock = lock.ok_or_else(|| EcosystemError::Unlocked { folder: PathBuf::from(&workspace.folder), lockfiles: lockfiles.iter().map(|&(lockfile, _)| lockfile).collect() })?;
        Ok((workspace, lock))
    }

    fn unlisted(&self) -> EcosystemError { EcosystemError::Unlisted { folder: PathBuf::from(&self.folder), root: PathBuf::from(&self.root) } }

    fn above(&self, from: &str, names: &[&str]) -> impl Iterator<Item = &'held str> {
        let held = self.held;
        let folders = Path::new(from).ancestors().filter_map(Path::to_str);
        folders.flat_map(move |folder| names.iter().filter_map(move |name| Some(held.get_key_value(&join(folder, name))?.0.as_str())))
    }

    fn member(&self) -> Option<&str> { Path::new(&self.folder).strip_prefix(&self.root).ok()?.to_str().filter(|member| !member.is_empty()) }

    fn quoted(&self) -> Result<Cow<'_, str>, shlex::QuoteError> { shlex::try_quote(self.member().unwrap_or(".")) }

    fn evaluation<'asked>(&'asked self, image: &'asked PinnedImage, reads: impl Fn(&str) -> bool, script: &str, arguments: impl IntoIterator<Item = String>) -> Evaluation<'asked> {
        let files = self.held.iter().filter(|(path, _)| reads(path)).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect();
        let command = ["sh", "-ec", script, "sh"].map(str::to_owned).into_iter().chain(arguments).collect();
        Evaluation { image, files, folder: in_repository(&self.root), command, .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PATHS]

pub(crate) fn is_manifest(path: &Path) -> bool { !rust::is_source(path) && (node::is_input(path) || python::is_input(path) || rust::is_input(path) || dotnet::is_input(path)) }

fn uncontested<T>(folder: &Path, found: impl IntoIterator<Item = (&'static str, T)>) -> Result<Option<T>, EcosystemError> {
    let only = found.into_iter().at_most_one();
    let only = only.map_err(|several| EcosystemError::Contested { folder: folder.to_owned(), lockfiles: several.map(|(lockfile, _)| lockfile).collect() })?;
    Ok(only.map(|(_, held)| held))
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

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::node::lockfile::PackageManager;
