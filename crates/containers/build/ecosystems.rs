pub mod dotnet;
pub mod evaluation;
pub(crate) mod node;
pub(crate) mod python;
pub(crate) mod rust;

use core::ops::Bound;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Component, NormalizeError, Path, PathBuf};

use nodejs_semver::{Range, Version};
use nonempty_collections::NEVec;
use serde::Deserialize;
use zirbana_registry::PinnedImage;

use self::dotnet::RollForward;
use self::evaluation::Evaluation;

static_toml::static_toml! {
    #[static_toml(auto_doc = false)]
    pub(crate) const IMAGES = include_toml!("images.toml");
}

// --- [VALUES] --------------------------------------------------------------------------

const REPOSITORY: &str = "repo";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ecosystem {
    Node { folder: PathBuf },
    Python { folder: PathBuf },
    Rust { folder: PathBuf, binary: Option<String> },
    Dotnet { project: PathBuf },
}

impl Ecosystem {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Node { folder } | Self::Python { folder } | Self::Rust { folder, .. } => folder,
            Self::Dotnet { project } => project,
        }
    }

    pub(crate) fn compiler_input(&self, path: &Path) -> bool {
        let extension = path.extension().and_then(OsStr::to_str);
        match self {
            Self::Node { .. } => matches!(extension, Some("json" | "jsonc" | "ts" | "mts" | "cts" | "tsx" | "js" | "mjs" | "cjs" | "jsx")),
            Self::Rust { .. } => extension == Some("rs") || rust::is_manifest(path),
            Self::Dotnet { project } => path.parent().is_some_and(|parent| project.starts_with(parent)) || path.to_str().is_some_and(dotnet::is_msbuild),
            Self::Python { .. } => false,
        }
    }

    pub(crate) fn folder(&self) -> &Path {
        match self {
            Self::Dotnet { project } => project.parent().unwrap_or_else(|| Path::new("")),
            other => other.path(),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseImages {
    pub builder: PinnedImage,
    pub runtime: PinnedImage,
}

impl Application {
    pub async fn inputs<E>(&self, manifests: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildInputs, E>
    where E: From<EcosystemError> {
        let images = self.images.as_ref();
        match &self.ecosystem {
            Ecosystem::Node { folder } => Ok(node::pnpm::build_inputs(folder, manifests, images)?),
            Ecosystem::Rust { folder, .. } => Ok(rust::build_inputs(folder, manifests, images)?),
            Ecosystem::Python { folder } => python::uv::build_inputs(folder, manifests, images, run).await,
            Ecosystem::Dotnet { project } => dotnet::build_inputs(project, manifests, images, run).await,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct BuildInputs {
    pub root: String,
    pub files: BTreeSet<String>,
    pub manifests: BTreeSet<String>,
    pub sources: BTreeSet<String>,
    pub placeholders: BTreeSet<String>,
    pub installed: bool,
    pub images: Images,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Images {
    pub builder: Cow<'static, str>,
    pub runtime: Cow<'static, str>,
    pub package_manager: Option<Version>,
}

impl Images {
    fn new<E>(stated: Option<&BaseImages>, pinned: impl FnOnce() -> Result<(&'static str, &'static str), E>) -> Result<Self, E> {
        let (builder, runtime) = match stated {
            Some(BaseImages { builder, runtime }) => (builder.reference.clone().into(), runtime.reference.clone().into()),
            None => pinned().map(|(builder, runtime)| (builder.into(), runtime.into()))?,
        };
        Ok(Self { builder, runtime, package_manager: None })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum PackageManagerField {
    #[display("devEngines.packageManager")]
    DevEngines,
    #[display("packageManager")]
    PackageManager,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Tool {
    #[display("Node")]
    Node,
    #[display("pnpm")]
    Pnpm,
}

#[derive(Debug, derive_more::Display)]
pub enum Input {
    #[display("`{}`", _0.display())]
    File(PathBuf),
    #[display("`uv workspace list` of the workspace at `{}`", _0.display())]
    Members(PathBuf),
    #[display("`uv export --package {package}` of the workspace at `{}`", root.display())]
    Export { package: String, root: PathBuf },
    #[display("the restore graph of `{}`", _0.display())]
    Graph(PathBuf),
    #[display("MSBuild imports of `{}`", _0.display())]
    Imports(PathBuf),
}

#[derive(Debug, thiserror::Error)]
pub enum EcosystemError {
    #[error("cannot quote a build argument for the shell")]
    Argument(#[from] shlex::QuoteError),
    #[error("no {lockfile} is at or above `{}`", folder.display())]
    Unlocked { folder: PathBuf, lockfile: &'static str },
    #[error("`{}` is no member of the workspace at `{}`", folder.display(), root.display())]
    Unlisted { folder: PathBuf, root: PathBuf },
    #[error("invalid Cargo workspace pattern `{pattern}`")]
    WorkspacePattern { pattern: String, source: glob::PatternError },
    #[error("`{}` is outside the repository", path.display())]
    Outside { path: PathBuf },
    #[error("`{}` is no UTF-8 path", path.display())]
    NonUtf8 { path: PathBuf },
    #[error("`{}` is absent from the captured source", path.display())]
    Missing { path: PathBuf },
    #[error("{input} is not of the form its tool writes")]
    Malformed { input: Input, source: Box<dyn core::error::Error + Send + Sync> },
    #[error("`{}` states `rollForward` {roll} with no SDK version", path.display())]
    Unversioned { path: PathBuf, roll: RollForward },
    #[error("`{}` states {tool} {range}, which {}", path.display(), match tool { Tool::Node => "no pinned Node image satisfies. State `images` to choose one", Tool::Pnpm => "no version its lockfile records satisfies" })]
    Unsatisfied { path: PathBuf, tool: Tool, range: Box<Range> },
    #[error("`{}` pins no pnpm release at `{field}`", path.display())]
    Unmanaged { path: PathBuf, field: PackageManagerField },
    #[error("`{}` states SDK {version} under `rollForward` {roll}, which no pinned SDK satisfies. State `images` to choose one", path.display())]
    Unrolled { path: PathBuf, version: semver::Version, roll: RollForward },
}

impl EcosystemError {
    fn malformed(input: Input, source: impl Into<Box<dyn core::error::Error + Send + Sync>>) -> Self { Self::Malformed { input, source: source.into() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PATHS]

pub(crate) fn is_manifest(path: &Path, folder: bool) -> bool {
    path.file_name().and_then(OsStr::to_str).is_some_and(|name| {
        name == node::pnpm::PATCHES || !folder && (node::pnpm::FILES.contains(&name) || python::uv::FILES.contains(&name) || rust::is_manifest(path) || path.to_str().is_some_and(dotnet::is_msbuild))
    })
}

pub(crate) fn normalize(path: &Path) -> String { path.components().filter(|&part| part != Component::CurDir).collect::<PathBuf>().display().to_string() }

pub(crate) fn join(folder: &str, name: &str) -> String { Path::new(folder).join(name).display().to_string() }

pub(crate) fn join_within(from: &str, relative: &str) -> Result<String, EcosystemError> {
    let path = Path::new(from).join(relative).components().filter(|&part| part != Component::CurDir).collect::<PathBuf>();
    match path.normalize_lexically() {
        Ok(normal) if normal.is_relative() => Ok(normal.display().to_string()),
        Ok(_) | Err(NormalizeError { .. }) => Err(EcosystemError::Outside { path }),
    }
}

pub(crate) fn in_repository(path: &str) -> String { if path.is_empty() { format!("/{REPOSITORY}") } else { format!("/{REPOSITORY}/{path}") } }

// --- [MANIFESTS]

fn decode<'de, T: Deserialize<'de>>(bytes: &'de [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)) }

fn find_root<'held>(folder: &Path, lockfile: &'static str, manifests: &'held BTreeMap<String, Vec<u8>>) -> Result<(String, String, &'held [u8]), EcosystemError> {
    let folder = normalize(folder);
    let (root, lock) = Path::new(&folder)
        .ancestors()
        .find_map(|root| manifests.get(root.join(lockfile).to_str()?).map(|lock| (root.display().to_string(), lock.as_slice())))
        .ok_or_else(|| EcosystemError::Unlocked { folder: PathBuf::from(&folder), lockfile })?;
    Ok((root, folder, lock))
}

fn find_present(root: &str, names: &[&str], manifests: &BTreeMap<String, Vec<u8>>) -> BTreeSet<String> {
    let held = |path: &String| {
        let below = format!("{path}/");
        let first = manifests.range::<str, _>((Bound::Included(below.as_str()), Bound::Unbounded)).next();
        manifests.contains_key(path) || first.is_some_and(|(key, _)| key.starts_with(&below))
    };
    names.iter().map(|name| join(root, name)).filter(held).collect()
}

fn reachable_from<N, I, E>(start: N, mut edges: impl FnMut(&N) -> Result<I, E>) -> Result<BTreeSet<N>, E>
where
    N: Ord + Clone,
    I: IntoIterator<Item = N>,
{
    let mut seen = BTreeSet::from([start.clone()]);
    let mut pending = vec![start];
    while let Some(node) = pending.pop() {
        pending.extend(edges(&node)?.into_iter().filter(|target| seen.insert(target.clone())));
    }
    Ok(seen)
}
