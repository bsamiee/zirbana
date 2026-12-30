// --- [MODULES] -------------------------------------------------------------------------

pub mod dotnet;
mod node;
mod python;
pub(crate) mod recipe;
mod rust;

use core::error::Error;
use core::fmt;
use core::str::FromStr;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, btree_map};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use itertools::Itertools;
use nodejs_semver::{Range, Version};
use nonempty_collections::NEVec;
use oci_spec::image::{Digest, Platform};
use serde::Deserialize;
use serde_with::{As, DisplayFromStr};
use zirbana_registry::{PinnedImage, sha256};

use self::dotnet::RollForward;
use self::recipe::{Purpose, Reaction, Recipe, Step};
use crate::dockerfile::{Command, FileCopy, Instruction, Selection, identity};
use crate::variables::{VariableError, VariableName};

// --- [VALUES] --------------------------------------------------------------------------

const REPOSITORY: &str = "/app";

#[expect(clippy::expect_used, reason = "The bundled TOML names each image by digest")]
static IMAGES: LazyLock<Images> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("pinned base images"));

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
            Self::Node { .. } => node::role(path).is_some(),
            Self::Rust { .. } => rust::role(path).is_some(),
            Self::Dotnet { project } => path.parent().is_some_and(|parent| project.strip_prefix(".").unwrap_or(project).starts_with(parent)) || dotnet::role(path).is_some(),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Dependency,
    Configuration,
    Source,
}

impl Role {
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> { [node::role, python::role, rust::role, dotnet::role].into_iter().filter_map(|role| role(path)).min() }

    #[must_use]
    pub const fn is_manifest(self) -> bool {
        match self {
            Self::Dependency | Self::Configuration => true,
            Self::Source => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub project: String,
    pub ecosystem: Ecosystem,
    pub command: Option<NEVec<String>> = None,
    pub inputs: Option<BTreeSet<PathBuf>> = None,
    pub cache: Vec<PathBuf> = Vec::new(),
    pub arguments: BTreeMap<VariableName, String> = BTreeMap::new(),
    pub secrets: BTreeSet<VariableName> = BTreeSet::new(),
    pub images: Option<BaseImages> = None,
    pub packages: SystemPackages = SystemPackages { .. },
}

impl Application {
    pub async fn recipe<E: From<EcosystemError>>(&self, purpose: Purpose, files: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Recipe, E> {
        let recipe = match self.read(purpose, files)? {
            Reading::Recipe(recipe) => *recipe,
            Reading::Evaluation(evaluation, read) => read(&run(evaluation).await?)?,
        };
        let whole = || self.command.as_ref().map(|_| BTreeSet::from([PathBuf::new()]));
        let read = self.inputs.clone().or_else(whole).unwrap_or_default().iter().map(|path| join_within("", path)).collect::<Result<BTreeSet<_>, _>>()?;
        Ok(Recipe { build: Step { inputs: recipe.build.inputs.with(&read), ..recipe.build }, ..recipe })
    }

    pub(crate) fn evaluation<'files>(&'files self, purpose: Purpose, files: &'files BTreeMap<String, Vec<u8>>) -> Option<Evaluation<'files>> {
        match self.read(purpose, files) {
            Ok(Reading::Evaluation(evaluation, _)) => Some(evaluation),
            Ok(Reading::Recipe(_)) | Err(_) => None,
        }
    }

    fn read<'files>(&'files self, purpose: Purpose, files: &'files BTreeMap<String, Vec<u8>>) -> Result<Reading<'files>, EcosystemError> {
        match &self.ecosystem {
            Ecosystem::Node { folder, include_workspace_root } => node::read(self, purpose, folder, *include_workspace_root, files).map(Reading::from),
            Ecosystem::Python { folder } => python::read(self, purpose, folder, files).map(Reading::from),
            Ecosystem::Rust { folder, binary } => rust::read(self, purpose, folder, binary.as_deref(), files),
            Ecosystem::Dotnet { project } => dotnet::read(self, purpose, project, files),
        }
    }

    fn images(&self, select: impl FnOnce() -> Result<[&'static PinnedImage; 2], EcosystemError>) -> Result<[&PinnedImage; 2], EcosystemError> {
        match &self.images {
            Some(BaseImages { builder, runtime }) => Ok([builder, runtime]),
            None => select(),
        }
    }

    fn authorities(&self, bundle: &str) -> Option<Instruction> {
        let certificates = || FileCopy { from: IMAGES.certificates.reference.whole(), files: Selection::Whole("/etc/ssl/certs/ca-certificates.crt".to_owned()), to: bundle.to_owned() };
        self.images.is_none().then(certificates).map(Instruction::Copy)
    }

    fn custom(&self, purpose: Purpose) -> Option<Command> {
        match purpose {
            Purpose::Release | Purpose::Development(Reaction::Restart) => self.command.as_ref().map(|words| Command::Words(words.iter().cloned().collect())),
            Purpose::Development(Reaction::Reload) => None,
        }
    }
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

#[serde_with::apply(PinnedImage => #[serde(with = "As::<DisplayFromStr>")], Vec<PinnedImage> => #[serde(with = "As::<Vec<DisplayFromStr>>")])]
#[derive(Deserialize)]
struct Images {
    certificates: PinnedImage,
    debian: PinnedImage,
    dotnet_runtime: Vec<PinnedImage>,
    dotnet_sdk: Vec<PinnedImage>,
    dotnet_sdk_aot: Vec<PinnedImage>,
    node: Vec<PinnedImage>,
    rust: PinnedImage,
    static_web_server: PinnedImage,
    uv: PinnedImage,
}

// --- [READINGS]

#[derive(Debug)]
pub struct Evaluation<'files> {
    pub image: &'files PinnedImage,
    pub files: BTreeMap<&'files str, &'files [u8]>,
    pub folder: String,
    pub command: Vec<String>,
    pub network: bool = false,
    pub secrets: &'files BTreeSet<VariableName> = &BTreeSet::new(),
    pub packages: &'files BTreeSet<String> = &BTreeSet::new(),
}

impl Evaluation<'_> {
    #[must_use]
    pub fn key(&self, platform: &Platform) -> Digest {
        let Self { image, files, folder, command, network, secrets, packages } = self;
        identity(&(image.reference.whole(), files.iter().map(|(path, bytes)| (path, sha256(bytes))).collect::<BTreeMap<_, _>>(), folder, command, network, platform, secrets, packages))
    }

    pub(crate) fn scope(&self, platform: &Platform) -> Digest { identity(&(&self.folder, &self.command, platform)) }
}

enum Reading<'files> {
    Recipe(Box<Recipe>),
    Evaluation(Evaluation<'files>, Box<dyn FnOnce(&[u8]) -> Result<Recipe, EcosystemError> + Send + 'files>),
}

impl From<Recipe> for Reading<'_> {
    fn from(recipe: Recipe) -> Self { Self::Recipe(Box::new(recipe)) }
}

pub(crate) struct Runnable {
    pub(crate) application: Application,
    pub(crate) entry: Option<NEVec<String>>,
}

// --- [FAILURES]

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EcosystemError {
    #[error(transparent)]
    Variable(#[from] VariableError),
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
    Malformed { input: String, source: Box<dyn Error + Send + Sync> },
    #[error("`{}` states Node {range}, which none of {} satisfies", path.display(), offered.iter().format(", "))]
    Unsatisfied { path: PathBuf, range: Box<Range>, offered: Vec<Version> },
    #[error("`{}` pins no exact release of {manager} at `{field}`", path.display())]
    Unmanaged { path: PathBuf, manager: PackageManager, field: &'static str },
    #[error("uv installs the packages and does not read `{setting}`, which is for pip. State an index in `uv.toml`, and its login as `UV_INDEX_<NAME>_USERNAME` and `UV_INDEX_<NAME>_PASSWORD`")]
    PipSetting { setting: String },
    #[error("`{}` states SDK {version} under `rollForward` {roll}, which none of {} satisfies", path.display(), offered.iter().format(", "))]
    Unrolled { path: PathBuf, version: semver::Version, roll: RollForward, offered: Vec<semver::Version> },
}

impl EcosystemError {
    pub(crate) fn malformed<S: Into<Box<dyn Error + Send + Sync>>>(input: impl Into<String>) -> impl FnOnce(S) -> Self {
        let input = input.into();
        move |source| Self::Malformed { input, source: source.into() }
    }
}

// --- [PROJECTS]

struct Marker<'files, T> {
    tool: T,
    path: &'files str,
    text: &'files str,
}

impl<'files, T> Marker<'files, T> {
    fn read<V, F: Into<Box<dyn Error + Send + Sync>>>(&self, parse: impl FnOnce(&'files str) -> Result<V, F>) -> Result<V, EcosystemError> {
        parse(self.text).map_err(EcosystemError::malformed(self.path))
    }
}

struct Project<'files> {
    root: String,
    path: String,
    files: &'files BTreeMap<String, Vec<u8>>,
}

impl<'files> Project<'files> {
    fn locate<T: Copy>(path: &Path, ranks: &[&[(&'static str, T)]], files: &'files BTreeMap<String, Vec<u8>>) -> Result<(Self, Option<Marker<'files, T>>), EcosystemError> {
        let path = join_within("", path)?;
        let marked = |at: &Path| {
            let folder = at.to_str()?;
            let present = |&(name, tool): &(&'static str, T)| Some((name, (tool, files.get_key_value(&join(folder, name))?)));
            ranks.iter().find_map(|rank| uncontested(at, rank.iter().filter_map(present)).transpose())
        };
        let nearest = Path::new(&path).ancestors().find_map(marked).transpose()?;
        let root = nearest.and_then(|(_, (file, _))| Path::new(file).parent()?.to_str()).unwrap_or_default().to_owned();
        let marker = nearest.map(|(tool, (file, bytes))| str::from_utf8(text(bytes)).map(|text| Marker { tool, path: file, text }).map_err(EcosystemError::malformed(file)));
        Ok((Self { root, path, files }, marker.transpose()?))
    }

    fn locked<T: Copy>(path: &Path, ranks: &[&[(&'static str, T)]], files: &'files BTreeMap<String, Vec<u8>>) -> Result<(Self, Marker<'files, T>), EcosystemError> {
        match Self::locate(path, ranks, files)? {
            (project, Some(marker)) => Ok((project, marker)),
            (Self { path, .. }, None) => Err(EcosystemError::Unlocked { folder: PathBuf::from(path), lockfiles: ranks.iter().flat_map(|rank| rank.iter().map(|&(lockfile, _)| lockfile)).collect() }),
        }
    }

    fn unlisted(&self) -> EcosystemError { EcosystemError::Unlisted { folder: PathBuf::from(&self.path), root: PathBuf::from(&self.root) } }

    fn above(&self, from: &str, names: &[&str]) -> impl Iterator<Item = &'files str> {
        let files = self.files;
        let folders = Path::new(from).ancestors().filter_map(Path::to_str);
        folders.flat_map(move |folder| names.iter().filter_map(move |name| Some(files.get_key_value(&join(folder, name))?.0.as_str())))
    }

    fn member(&self) -> Option<&str> { Path::new(&self.path).strip_prefix(&self.root).ok()?.to_str().filter(|member| !member.is_empty()) }

    fn quoted(&self) -> Result<Cow<'_, str>, shlex::QuoteError> { shlex::try_quote(self.member().unwrap_or(".")) }

    fn evaluation(&self, image: &'files PinnedImage, is_read: impl Fn(&str) -> bool, script: &str, arguments: impl IntoIterator<Item = String>) -> Evaluation<'files> {
        let files = self.files.iter().filter(|(path, _)| is_read(path)).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect();
        let command = ["sh", "-ec", script, "sh"].map(str::to_owned).into_iter().chain(arguments).collect();
        Evaluation { image, files, folder: in_repository(&self.root), command, .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISCOVERY]

pub(crate) fn reader(path: &Path) -> Option<fn(&str, &BTreeMap<String, Vec<u8>>) -> Result<Option<Runnable>, EcosystemError>> {
    match path.file_name()?.to_str()? {
        node::MANIFEST => Some(node::runnable),
        rust::MANIFEST => Some(rust::runnable),
        name if name == python::MANIFEST || python::is_pip_lock(name) => Some(python::runnable),
        _ if dotnet::is_project(path) => Some(dotnet::runnable),
        _ => None,
    }
}

pub(crate) fn owning_manifest(lockfile: &str) -> Option<&'static str> { python::is_pip_lock(lockfile).then_some(python::MANIFEST) }

fn uncontested<T>(folder: &Path, found: impl IntoIterator<Item = (&'static str, T)>) -> Result<Option<T>, EcosystemError> {
    let only = found.into_iter().at_most_one();
    let only = only.map_err(|several| EcosystemError::Contested { folder: folder.to_owned(), lockfiles: several.map(|(lockfile, _)| lockfile).collect() })?;
    Ok(only.map(|(_, marker)| marker))
}

// --- [PATHS]

fn named(path: &Path) -> impl fmt::Display { if path.as_os_str().is_empty() { Path::new(".") } else { path }.display() }

pub(crate) fn within(path: &Path) -> Option<PathBuf> { path.strip_prefix(".").unwrap_or(path).normalize_lexically().ok().filter(|path| path.is_relative()) }

pub(crate) fn join(folder: &str, name: &str) -> String { Path::new(folder).join(name).display().to_string() }

pub(crate) fn join_within(from: &str, relative: impl AsRef<Path>) -> Result<String, EcosystemError> {
    let path = Path::new(from).join(relative);
    within(&path).map(|path| path.display().to_string()).ok_or(EcosystemError::Outside { path })
}

fn folder(path: &str) -> &str { Path::new(path).parent().and_then(Path::to_str).unwrap_or_default() }

pub(crate) fn in_repository(path: &str) -> String { if path.is_empty() { REPOSITORY.to_owned() } else { format!("{REPOSITORY}/{path}") } }

fn from_repository(path: &Path) -> Result<String, EcosystemError> { join_within("", path.strip_prefix(REPOSITORY).map_err(|_| EcosystemError::Outside { path: path.to_owned() })?) }

// --- [IMAGES]

fn releases<V: FromStr + Ord>(pinned: &'static [PinnedImage]) -> impl DoubleEndedIterator<Item = (V, &'static PinnedImage)> {
    let version = |image: &PinnedImage| image.reference.tag()?.trim_end_matches("-trixie-slim").trim_end_matches("-aot").parse::<V>().ok();
    pinned.iter().filter_map(|image| Some((version(image)?, image))).sorted_by(|(one, _), (other, _)| one.cmp(other))
}

// --- [MANIFESTS]

fn text(bytes: &[u8]) -> &[u8] { bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes) }

fn decode<'de, T: Deserialize<'de>>(input: &str, bytes: &'de [u8]) -> Result<T, EcosystemError> {
    let mut json = serde_json::Deserializer::from_slice(text(bytes));
    let value = serde_path_to_error::deserialize(&mut json).map_err(EcosystemError::malformed(input))?;
    json.end().map(|()| value).map_err(EcosystemError::malformed(input))
}

pub(crate) fn reachable_from<N: Ord + Clone, E>(start: impl IntoIterator<Item = N>, mut edges: impl FnMut(&N) -> Result<Vec<N>, E>) -> Result<BTreeMap<N, Vec<N>>, E> {
    let mut pending = start.into_iter().collect::<Vec<_>>();
    let mut reached = BTreeMap::new();
    while let Some(node) = pending.pop() {
        if let btree_map::Entry::Vacant(place) = reached.entry(node) {
            let next = edges(place.key())?;
            pending.extend(next.iter().cloned());
            place.insert(next);
        }
    }
    Ok(reached)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::node::package_manager::PackageManager;
