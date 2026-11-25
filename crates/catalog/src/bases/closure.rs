//! The closure of an app in its workspace and the images its build runs on (DESIGN 09.1, "An app's paths"): pnpm's and Cargo's read from the
//! snapshot's manifests and lockfile with no program run, uv's and .NET's by their tool's own command in a container of the base's build
//! image over the snapshot's manifests, and each toolchain by its ecosystem's own field, else the newest its base's pins hold.

use core::ops::ControlFlow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, NormalizeError, Path, PathBuf};

use nodejs_semver::{Range, Version};

use super::dotnet::Roll;
use super::{Base, Crate, Dotnet, Package, dotnet, node, python, rust};

/// What one app's build reads of its workspace, each path from the repository's root, which its generated Dockerfile copies and its rebuild
/// hash covers (DESIGN 09.1 and 09.2), and the images it runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closure {
    /// Folder of the workspace's lockfile, or of the `global.json` nearest a .NET project, empty at the repository's root.
    pub root: String,
    /// Each root file of the base's ecosystem the workspace holds: its lockfile, workspace file, toolchain files, and shared configuration.
    pub files: BTreeSet<String>,
    /// Each member's manifest, since a workspace is valid only with every one present.
    pub manifests: BTreeSet<String>,
    /// The app's folder and the folder of each workspace package it depends on.
    pub sources: BTreeSet<String>,
    /// Each empty file the build writes for a target of a member whose source it copies not, since Cargo refuses a workspace whose member
    /// lacks a target file its manifest infers.
    pub stubs: BTreeSet<String>,
    /// The images the build runs on, by the toolchain the workspace states.
    pub images: Images,
}

/// One pin of a base, a constant of the module that reads it (DESIGN:820, decision 524).
///
/// It names the images the base's stages run on, by digest, the version of the toolchain they hold, and the version of the package manager
/// its build stage installs where its image holds none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Images {
    /// Version of the toolchain both images hold, Node's, uv's, the .NET SDK's, or Rust's, as its major, minor, and patch.
    pub version: [u64; 3],
    /// Image of the build stage.
    pub build: &'static str,
    /// Image of the final stage.
    pub run: &'static str,
    /// Version of the package manager the build stage installs.
    pub manager: Option<&'static str>,
}

/// A command of a base's own tool, run in a container of its build image over the snapshot's manifests, whose standard output a closure
/// reads (DESIGN 09.1, `docs/ARCHITECTURE.md` section 02.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation<'snapshot> {
    /// Image the container runs, by digest.
    pub image: &'static str,
    /// Each file the container holds at `/repo/<path>`, by its path from the repository's root.
    pub files: BTreeMap<&'snapshot str, &'snapshot [u8]>,
    /// Folder the command runs in.
    pub workdir: String,
    /// Argument list the container runs.
    pub command: Vec<String>,
}

/// What reading a closure from a snapshot fails at.
#[derive(Debug, thiserror::Error)]
pub enum ClosureError {
    #[error("no {lockfile} sits at or above {folder}")]
    Unlocked { folder: String, lockfile: &'static str },
    #[error("{folder} is no member of the workspace at `{root}`")]
    Unlisted { folder: String, root: String },
    #[error("{path} names a path outside the repository")]
    Escapes { path: String, source: NormalizeError },
    #[error("{path} is no lockfile pnpm writes")]
    Yaml { path: String, source: Box<serde_saphyr::Error> },
    #[error("{path} is no TOML its tool reads")]
    Toml { path: String, source: toml::de::Error },
    #[error("{path} is no JSON its tool reads")]
    Json { path: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{path} is no `global.json` .NET reads")]
    Global { path: String, source: jsonc_parser::errors::ParseError },
    #[error("{pattern} of {path} is no member pattern Cargo reads")]
    Pattern { path: String, pattern: String, source: glob::PatternError },
    #[error("{path} states Node {range}, which no image the catalog pins holds")]
    Unpinned { path: String, range: Range },
    #[error("{path} states SDK {version} under `rollForward` {roll}, which no SDK the catalog pins satisfies")]
    Unrolled { path: String, version: Version, roll: Roll },
}

/// The closure of the app `base` names in `snapshot`, and the images its build runs on.
///
/// pnpm's is read from its workspace's lockfile, whose every importer is a member and each `link:` it resolves a dependency to, development
/// and optional ones among them, a workspace package it reads. Cargo's is read from its manifests: its members are the root's own package,
/// each crate a member glob names but those `exclude` names, and each path dependency inside the workspace's folder (Cargo's own rule), and it
/// holds the manifest of every crate a member's path dependency of any kind reaches, through `workspace = true` too. uv's is what `uv export
/// --only-emit-local` lists of the app and of the whole workspace, and .NET's the projects `GenerateRestoreGraphFile` walks through evaluated
/// `ProjectReference` items with each file of the repository `-preprocess` shows one imports, each command run by `run`.
///
/// # Errors
/// `run`'s, and a [`ClosureError`]: no lockfile at or above the app, a file its tool does not write or read, a path outside the repository,
/// an app that is no member, or a stated toolchain no pin holds.
pub async fn closure<E>(base: &Base, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ClosureError> {
    match base {
        Base::Node(Package { folder, build: _, cache: _, env: _ }) => Ok(node::read(folder, snapshot)?),
        Base::Rust(Crate { folder, bin: _, build: _, cache: _, env: _ }) => Ok(rust::read(folder, snapshot)?),
        Base::Python(Package { folder, build: _, cache: _, env: _ }) => python::read(folder, snapshot, run).await,
        Base::Dotnet(Dotnet { project, build: _, cache: _, env: _ }) => dotnet::read(project, snapshot, run).await,
    }
}

/// `relative` read from the folder `from`, each from the repository's root, with every `.` and `..` resolved by its text.
pub(super) fn joined(from: &str, relative: &str) -> Result<String, ClosureError> {
    let path = Path::new(from).join(relative).components().filter(|part| *part != Component::CurDir).collect::<PathBuf>();
    let normal = path.normalize_lexically().map_err(|source| ClosureError::Escapes { path: path.display().to_string(), source })?;
    Ok(normal.display().to_string())
}

/// `name` inside the folder `folder`, from the repository's root.
pub(super) fn inside(folder: &str, name: &str) -> String { Path::new(folder).join(name).display().to_string() }

/// The nearest folder at or above `folder` holding `file`, each from the repository's root, or the root itself, the last of its ancestors,
/// where none does.
pub(super) fn nearest(folder: &str, file: &str, snapshot: &BTreeMap<String, Vec<u8>>) -> String {
    let found = Path::new(folder)
        .ancestors()
        .try_fold(Path::new(""), |root, above| if snapshot.contains_key(&inside(&above.display().to_string(), file)) { ControlFlow::Break(above) } else { ControlFlow::Continue(root) });
    found.into_value().display().to_string()
}

/// The workspace root of `folder`, the folder of the nearest `lockfile` at or above it, with `folder` from the repository's root.
pub(super) fn rooted(folder: &str, lockfile: &'static str, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<(String, String), ClosureError> {
    let folder = joined("", folder)?;
    let root = nearest(&folder, lockfile, snapshot);
    snapshot.contains_key(&inside(&root, lockfile)).then_some(()).ok_or_else(|| ClosureError::Unlocked { folder: folder.clone(), lockfile })?;
    Ok((root, folder))
}

/// Each root file of `names` the snapshot holds inside `root`, a file or a folder of files.
pub(super) fn present(root: &str, names: &[&str], snapshot: &BTreeMap<String, Vec<u8>>) -> BTreeSet<String> {
    let held = |path: &String| snapshot.contains_key(path) || snapshot.keys().any(|key| Path::new(key).starts_with(path) && key != path);
    names.iter().map(|name| inside(root, name)).filter(held).collect()
}

/// Folders reached from `start` along `edges`, `start` among them.
pub(super) fn reached(start: String, edges: &BTreeMap<String, BTreeSet<String>>) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    let mut next = vec![start];
    while let Some(folder) = next.pop() {
        next.extend(edges.get(&folder).into_iter().flatten().filter(|target| !reached.contains(*target)).cloned());
        reached.insert(folder);
    }
    reached
}

/// `path` from the folder `root` it sits at or below.
pub(super) fn within(path: &str, root: &str) -> String { Path::new(path).components().skip(Path::new(root).components().count()).collect::<PathBuf>().display().to_string() }
