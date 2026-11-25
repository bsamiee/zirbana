//! The closure of a `rust` app, read from its Cargo workspace's manifests with no program run (DESIGN 09.1, "An app's paths").

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use glob::{MatchOptions, Pattern};
use serde::{Deserialize, de};

use super::closure::{Closure, ClosureError, Images, inside, joined, present, reached, rooted};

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
    lib: Option<Target>,
    #[serde(default)]
    bin: Vec<Target>,
    #[serde(default)]
    example: Vec<Target>,
    #[serde(default)]
    test: Vec<Target>,
    #[serde(default)]
    bench: Vec<Target>,
}

/// A target table of a manifest: its name, and its root file where the manifest names one.
#[derive(Deserialize)]
struct Target {
    name: Option<String>,
    path: Option<String>,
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

/// The closure of the crate at `folder`, read from its workspace's manifests, with a stub for each target file Cargo infers of a package whose
/// source the build copies not: each target a manifest declares with no `path`, at the file Cargo looks for first, and `src/lib.rs` where it
/// declares no library and no binary (a trial of `cargo build -p` over such a workspace).
pub(super) fn read(folder: &str, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ClosureError> {
    // The images of Rust 1.100.0, the official image's on ECR Public at Docker Hub's digest, and Debian's (decision 524).
    const PIN: Images = Images {
        version: [1, 100, 0],
        build: "public.ecr.aws/docker/library/rust:1.100.0-slim-trixie@sha256:3b199fd6db7d709274df56565b8f4003f9e30d7bfcff9d53148c86053b7855e2",
        run: "public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0",
        manager: None,
    };
    // Each root file of Cargo's ecosystem, from its workspace's root.
    const CARGO: [&str; 6] = ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "rust-toolchain", ".cargo/config.toml", ".cargo/config"];
    let manifest = |crate_: &str| {
        let path = inside(crate_, "Cargo.toml");
        snapshot.get(&path).map(|bytes| toml::from_slice::<Manifest>(bytes).map_err(|source| ClosureError::Toml { path, source }))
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
    let mut inferred = BTreeMap::<String, Vec<String>>::new();
    let mut next = kept.chain(packaged.then(|| root.clone())).collect::<Vec<_>>();
    while let Some(crate_) = next.pop() {
        let Some(read) = manifest(&crate_).transpose()? else { continue };
        let library = match (&read.lib, read.bin.is_empty()) {
            (Some(Target { name: _, path: None }), _) | (None, true) => Some("src/lib.rs".to_owned()),
            (Some(Target { name: _, path: Some(_) }), _) | (None, false) => None,
        };
        let declared = [("src/bin", &read.bin), ("examples", &read.example), ("tests", &read.test), ("benches", &read.bench)];
        let declared =
            declared.into_iter().flat_map(|(kind, targets)| targets.iter().filter(|target| target.path.is_none()).filter_map(move |target| Some(format!("{kind}/{}.rs", target.name.as_ref()?))));
        let targets = iter::chain(library, declared).map(|file| inside(&crate_, &file));
        inferred.insert(crate_.clone(), read.package.as_ref().map_or_default(|_| targets.collect()));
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
    let stubs = inferred.into_iter().filter(|(crate_, _)| !sources.contains(crate_)).flat_map(|(_, targets)| targets).collect();
    Ok(Closure { root, files, manifests, sources, stubs, images: PIN })
}
