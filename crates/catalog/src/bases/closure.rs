//! The closure of an app in its workspace where its manifests and lockfile state it literally, pnpm's and Cargo's, read from the snapshot with
//! no program run (DESIGN 09.1, "An app's paths").

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, NormalizeError, Path, PathBuf};

use glob::{MatchOptions, Pattern};
use serde::{Deserialize, de};

/// What one app's build reads of its workspace, each path from the repository's root, which its generated Dockerfile copies and its rebuild
/// hash covers (DESIGN 09.1 and 09.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closure {
    /// Folder of the workspace's lockfile, empty at the repository's root.
    pub root: String,
    /// Each root file of the base's ecosystem the workspace holds: its lockfile, workspace file, toolchain files, and shared configuration.
    pub files: BTreeSet<String>,
    /// Each member's manifest, since a workspace is valid only with every one present.
    pub manifests: BTreeSet<String>,
    /// The app's folder and the folder of each workspace package it depends on.
    pub sources: BTreeSet<String>,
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
    Lockfile { path: String, source: Box<serde_saphyr::Error> },
    #[error("{path} is no manifest Cargo reads")]
    Manifest { path: String, source: toml::de::Error },
    #[error("{pattern} of {path} is no member pattern Cargo reads")]
    Pattern { path: String, pattern: String, source: glob::PatternError },
}

/// `relative` read from the folder `from`, each from the repository's root, with every `.` and `..` resolved by its text.
fn joined(from: &str, relative: &str) -> Result<String, ClosureError> {
    let path = Path::new(from).join(relative).components().filter(|part| *part != Component::CurDir).collect::<PathBuf>();
    let normal = path.normalize_lexically().map_err(|source| ClosureError::Escapes { path: path.display().to_string(), source })?;
    Ok(normal.display().to_string())
}

/// `name` inside the folder `folder`, from the repository's root.
fn inside(folder: &str, name: &str) -> String { Path::new(folder).join(name).display().to_string() }

/// The workspace root of `folder`: the nearest folder at or above it holding `lockfile`, with `folder` from the repository's root.
fn rooted(folder: &str, lockfile: &'static str, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<(String, String), ClosureError> {
    let folder = joined("", folder)?;
    let root = Path::new(&folder).ancestors().map(|above| above.display().to_string()).find(|above| snapshot.contains_key(&inside(above, lockfile)));
    root.map(|root| (root, folder.clone())).ok_or(ClosureError::Unlocked { folder, lockfile })
}

/// Each root file of `names` the snapshot holds inside `root`, a file or a folder of files.
fn present(root: &str, names: &[&str], snapshot: &BTreeMap<String, Vec<u8>>) -> BTreeSet<String> {
    let held = |path: &String| snapshot.contains_key(path) || snapshot.keys().any(|key| Path::new(key).starts_with(path) && key != path);
    names.iter().map(|name| inside(root, name)).filter(held).collect()
}

/// Folders reached from `start` along `edges`, `start` among them.
fn reached(start: String, edges: &BTreeMap<String, BTreeSet<String>>) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    let mut next = vec![start];
    while let Some(folder) = next.pop() {
        next.extend(edges.get(&folder).into_iter().flatten().filter(|target| !reached.contains(*target)).cloned());
        reached.insert(folder);
    }
    reached
}

/// One document of `pnpm-lock.yaml`: pnpm 12 writes its own version's document before the workspace's, each with `importers`.
#[derive(Deserialize)]
struct Lock {
    #[serde(default)]
    importers: BTreeMap<String, Importer>,
}

/// A workspace project of the lockfile, by its folder from the lockfile's, with each dependency it resolves.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Importer {
    #[serde(default)]
    dependencies: BTreeMap<String, Resolved>,
    #[serde(default)]
    dev_dependencies: BTreeMap<String, Resolved>,
    #[serde(default)]
    optional_dependencies: BTreeMap<String, Resolved>,
}

/// A dependency as the lockfile resolves it: `link:<folder>` from its importer's for a `workspace:` one.
#[derive(Deserialize)]
struct Resolved {
    version: String,
}

/// The closure of the pnpm package at `folder`, read from its workspace's lockfile.
///
/// Every importer of the lockfile is a member, and each `link:` it resolves a dependency to, development and optional ones among them, is a
/// workspace package it reads.
///
/// # Errors
/// No lockfile at or above `folder`, a lockfile pnpm does not write, a link outside the repository, or a folder no importer names.
pub fn pnpm(folder: &str, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ClosureError> {
    // Each root file of pnpm's ecosystem, from its workspace's root: `pnpm fetch` reads the first six, and a TypeScript build the last two.
    const PNPM: [&str; 9] = ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", ".npmrc", ".pnpmfile.cjs", ".pnpmfile.mjs", "patches", "tsconfig.json", "tsconfig.base.json"];
    let (root, folder) = rooted(folder, "pnpm-lock.yaml", snapshot)?;
    let path = inside(&root, "pnpm-lock.yaml");
    let documents = serde_saphyr::from_slice_multiple::<Lock>(&snapshot[&path]).map_err(|source| ClosureError::Lockfile { path, source: Box::new(source) })?;
    let mut edges = BTreeMap::<String, BTreeSet<String>>::new();
    for (importer, Importer { dependencies, dev_dependencies, optional_dependencies }) in documents.into_iter().flat_map(|lock| lock.importers) {
        let at = joined(&root, &importer)?;
        let links = [dependencies, dev_dependencies, optional_dependencies].into_iter().flatten().filter_map(|(_, Resolved { version })| version.strip_prefix("link:").map(|link| joined(&at, link)));
        let links = links.collect::<Result<Vec<_>, _>>()?;
        edges.entry(at).or_default().extend(links);
    }
    let unlisted = || ClosureError::Unlisted { folder: folder.clone(), root: root.clone() };
    (folder != root && edges.contains_key(&folder)).then_some(()).ok_or_else(unlisted)?;
    let manifests = edges.keys().filter(|member| **member != root).map(|member| inside(member, "package.json")).collect();
    let (files, sources) = (present(&root, &PNPM, snapshot), reached(folder, &edges));
    Ok(Closure { root, files, manifests, sources })
}

/// A Cargo manifest's tables the closure reads.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Manifest {
    package: Option<de::IgnoredAny>,
    workspace: Option<Workspace>,
    #[serde(flatten)]
    depends: Depends,
    #[serde(default)]
    target: BTreeMap<String, Depends>,
}

/// A manifest's `[workspace]`.
#[derive(Deserialize)]
struct Workspace {
    #[serde(default)]
    members: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    dependencies: BTreeMap<String, Dependency>,
}

/// The dependency tables of a manifest or of one of its targets.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Depends {
    #[serde(default)]
    dependencies: BTreeMap<String, Dependency>,
    #[serde(default)]
    dev_dependencies: BTreeMap<String, Dependency>,
    #[serde(default)]
    build_dependencies: BTreeMap<String, Dependency>,
}

/// A dependency: a version alone, or a table naming its `path` or taking the workspace's own.
#[derive(Deserialize)]
#[serde(untagged)]
enum Dependency {
    Version(#[expect(dead_code, reason = "A version names no folder, and the variant decodes the form alone")] String),
    Table {
        path: Option<String>,
        #[serde(default)]
        workspace: bool,
    },
}

/// The closure of the crate at `folder`, read from its workspace's manifests.
///
/// Its members are the root's own package, each crate a member glob names but those `exclude` names, and each path dependency inside the
/// workspace's folder (Cargo's own rule), and it holds the manifest of every crate a member's path dependency of any kind reaches, through
/// `workspace = true` too, since Cargo loads each one.
///
/// # Errors
/// No `Cargo.lock` at or above `folder`, a manifest Cargo does not read, a member pattern Cargo does not read, a path outside the repository,
/// or a folder that is no member.
pub fn cargo(folder: &str, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ClosureError> {
    // Each root file of Cargo's ecosystem, from its workspace's root.
    const CARGO: [&str; 6] = ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "rust-toolchain", ".cargo/config.toml", ".cargo/config"];
    let manifest = |crate_: &str| {
        let path = inside(crate_, "Cargo.toml");
        snapshot.get(&path).map(|bytes| toml::from_slice::<Manifest>(bytes).map_err(|source| ClosureError::Manifest { path, source }))
    };
    let (root, folder) = rooted(folder, "Cargo.lock", snapshot)?;
    let listed = inside(&root, "Cargo.toml");
    let top = manifest(&root).transpose()?;
    let packaged = top.as_ref().is_some_and(|top| top.package.is_some());
    let (members, exclude, shared) = top.and_then(|top| top.workspace).map_or_else(Default::default, |Workspace { members, exclude, dependencies }| (members, exclude, dependencies));
    let patterns = members.iter().map(|member| Pattern::new(&joined(&root, member)?).map_err(|source| ClosureError::Pattern { path: listed.clone(), pattern: member.clone(), source }));
    let patterns = patterns.collect::<Result<Vec<_>, _>>()?;
    let excluded = exclude.iter().map(|excluded| joined(&root, excluded)).collect::<Result<Vec<_>, _>>()?;
    let options = MatchOptions { require_literal_separator: true, ..MatchOptions::new() };
    let globbed = snapshot.keys().filter_map(|key| key.strip_suffix("/Cargo.toml")).filter(|crate_| patterns.iter().any(|pattern| pattern.matches_with(crate_, options)));
    let kept = globbed.filter(|crate_| !excluded.iter().any(|excluded| Path::new(crate_).starts_with(excluded))).map(str::to_owned);
    let shared = |name: &str| {
        shared.get(name).and_then(|dependency| match dependency {
            Dependency::Table { path: Some(path), workspace: _ } => Some(joined(&root, path)),
            Dependency::Table { path: None, workspace: _ } | Dependency::Version(_) => None,
        })
    };
    let mut edges = BTreeMap::<String, BTreeSet<String>>::new();
    let mut next = kept.chain(packaged.then(|| root.clone())).collect::<Vec<_>>();
    while let Some(crate_) = next.pop() {
        let Some(read) = manifest(&crate_).transpose()? else { continue };
        let tables =
            iter::once(read.depends).chain(read.target.into_values()).flat_map(|Depends { dependencies, dev_dependencies, build_dependencies }| [dependencies, dev_dependencies, build_dependencies]);
        let paths = tables.flatten().filter_map(|(name, dependency)| match dependency {
            Dependency::Table { path: Some(path), workspace: _ } => Some(joined(&crate_, &path)),
            Dependency::Table { path: None, workspace: true } => shared(&name),
            Dependency::Table { path: None, workspace: false } | Dependency::Version(_) => None,
        });
        let paths = paths.collect::<Result<BTreeSet<_>, _>>()?;
        next.extend(paths.iter().filter(|path| !edges.contains_key(*path) && **path != crate_).cloned());
        edges.insert(crate_, paths);
    }
    let member = edges.contains_key(&folder) && Path::new(&folder).starts_with(&root);
    member.then_some(()).ok_or_else(|| ClosureError::Unlisted { folder: folder.clone(), root: root.clone() })?;
    let manifests = edges.keys().filter(|crate_| **crate_ != root).map(|crate_| inside(crate_, "Cargo.toml")).collect();
    let (files, sources) = (present(&root, &CARGO, snapshot), reached(folder, &edges));
    Ok(Closure { root, files, manifests, sources })
}
