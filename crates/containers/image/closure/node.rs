use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nodejs_semver::{Range, SemverError, Version, VersionParts};
use oci_spec::distribution::Reference;
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::ImageError;
use crate::closure::{Closure, Images, Input, PackageManagerField, Tool, find_present, find_root, join, join_within, reach};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum OnFail {
    Ignore,
    Warn,
    Error,
    Download,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default)]
struct Lock {
    importers: BTreeMap<String, Importer>,
    packages: BTreeMap<String, Locked>,
    snapshots: BTreeMap<String, Snapshot>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Importer {
    dependencies: BTreeMap<String, Resolved>,
    dev_dependencies: BTreeMap<String, Resolved>,
    optional_dependencies: BTreeMap<String, Resolved>,
    package_manager_dependencies: BTreeMap<String, Resolved>,
}

#[derive(Deserialize)]
struct Resolved {
    version: String,
}

#[derive(Deserialize)]
struct Locked {
    resolution: Resolution,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Resolution {
    Directory { directory: String },
    Tarball { tarball: String },
    Registry(IgnoredAny),
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Snapshot {
    dependencies: BTreeMap<String, String>,
    optional_dependencies: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    #[serde(default)]
    engines: Engines,
    #[serde(default)]
    dev_engines: DevEngines,
    package_manager: Option<String>,
}

#[derive(Default, Deserialize)]
struct Engines {
    node: Option<Range>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DevEngines {
    package_manager: Option<Declared>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Declared {
    One(Engine),
    Many(Vec<Engine>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Engine {
    name: String,
    version: Option<String>,
    on_fail: Option<OnFail>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Node {
    Folder(String),
    Key(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn read(folder: &Path, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ImageError> {
    const NODE: [&str; 3] = [
        "public.ecr.aws/docker/library/node:26.13.1-slim@sha256:abe7e5a82b61a8ef67b315b85497c9e65173387ccf2f4a029248184b8e020be5",
        "public.ecr.aws/docker/library/node:24.22.3-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530",
        "public.ecr.aws/docker/library/node:22.23.5-slim@sha256:be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb",
    ];
    const FILES: [&str; 9] = ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", ".npmrc", ".pnpmfile.cjs", ".pnpmfile.mjs", "patches", "tsconfig.json", "tsconfig.base.json"];
    fn manifest(path: String, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Option<(String, Manifest)>, ImageError> {
        match snapshot.get(&path).map(|bytes| serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes))) {
            Some(Ok(manifest)) => Ok(Some((path, manifest))),
            Some(Err(source)) => Err(ImageError::Json { input: Input::File(PathBuf::from(path)), source }),
            None => Ok(None),
        }
    }
    fn exact(text: &str) -> Option<Version> {
        match Version::parse(text) {
            Ok(version) => {
                let VersionParts { major, minor, patch, pre_release, build: _ } = version.into_parts();
                Some(Version::new(major, minor, patch, pre_release, Vec::new()))
            }
            Err(SemverError) => None,
        }
    }
    fn keyed(name: &str, version: &str, base: &str) -> Result<Node, ImageError> {
        let at = version.find('@');
        let before = |stop: char| at.is_some_and(|at| version.find(stop).is_none_or(|stop| at < stop));
        match version.strip_prefix("link:") {
            Some(link) => Ok(Node::Folder(join_within(base, link)?)),
            None if version.starts_with('@') || (before('(') && before(':')) => Ok(Node::Key(version.to_owned())),
            None => Ok(Node::Key(format!("{name}@{version}"))),
        }
    }
    let (root, folder) = find_root(folder, "pnpm-lock.yaml", snapshot)?;
    let lockfile = join(&root, "pnpm-lock.yaml");
    let documents = serde_saphyr::from_slice_multiple::<Lock>(&snapshot[&lockfile]).map_err(|source| ImageError::Yaml { path: PathBuf::from(&lockfile), source: Box::new(source) })?;
    let top = documents.first().and_then(|first| first.importers.get("."));
    let recorded = top.and_then(|held| held.package_manager_dependencies.get("pnpm")).and_then(|pnpm| exact(&pnpm.version));
    let lock = documents.into_iter().fold(Lock::default(), |mut merged, Lock { importers, packages, snapshots }| {
        merged.importers.extend(importers);
        merged.packages.extend(packages);
        merged.snapshots.extend(snapshots);
        merged
    });
    let resolution = |key: &str| lock.packages.get(key.split('(').next().unwrap_or(key)).map(|locked| &locked.resolution);
    let importers = lock.importers.iter().map(|(importer, held)| {
        let Importer { dependencies, dev_dependencies, optional_dependencies, package_manager_dependencies: _ } = held;
        let at = join_within(&root, importer)?;
        let listed = [dependencies, dev_dependencies, optional_dependencies].into_iter().flatten();
        let targets = listed.map(|(name, Resolved { version })| keyed(name, version, &at));
        Ok((Node::Folder(at.clone()), targets.collect::<Result<BTreeSet<_>, ImageError>>()?))
    });
    let injected = lock.snapshots.iter().filter(|(key, _)| matches!(resolution(key), Some(Resolution::Directory { directory: _ })));
    let injected = injected.map(|(key, Snapshot { dependencies, optional_dependencies })| {
        let targets = iter::chain(dependencies, optional_dependencies).map(|(name, version)| keyed(name, version, &root));
        Ok((Node::Key(key.clone()), targets.collect::<Result<BTreeSet<_>, ImageError>>()?))
    });
    let edges = importers.chain(injected).collect::<Result<BTreeMap<_, _>, ImageError>>()?;
    let app = Node::Folder(folder.clone());
    edges.contains_key(&app).ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(&folder), root: PathBuf::from(&root) })?;
    let reached = reach(app, &edges);
    let sources = reached.iter().filter_map(|node| match node {
        Node::Folder(at) => Some(at.clone()),
        Node::Key(_) => None,
    });
    let locals = reached.iter().filter_map(|node| match node {
        Node::Key(key) => resolution(key),
        Node::Folder(_) => None,
    });
    let folders = locals.clone().filter_map(|local| match local {
        Resolution::Directory { directory } => Some(join_within(&root, directory)),
        Resolution::Tarball { tarball: _ } | Resolution::Registry(IgnoredAny) => None,
    });
    let folders = folders.collect::<Result<BTreeSet<_>, _>>()?;
    let tarballs = locals.filter_map(|local| match local {
        Resolution::Tarball { tarball } => tarball.strip_prefix("file:").map(|file| join_within(&root, file)),
        Resolution::Directory { directory: _ } | Resolution::Registry(IgnoredAny) => None,
    });
    let tarballs = tarballs.collect::<Result<BTreeSet<_>, _>>()?;
    let own = manifest(join(&folder, "package.json"), snapshot)?;
    let (stated, pin) = match manifest(join(&root, "package.json"), snapshot)? {
        Some((path, Manifest { engines: Engines { node }, dev_engines: DevEngines { package_manager: declared }, package_manager })) =>
            (node.map(|range| (path.clone(), range)), Some((path, declared, package_manager))),
        None => (None, None),
    };
    let stated = own.and_then(|(path, Manifest { engines: Engines { node }, dev_engines: _, package_manager: _ })| node.map(|range| (path, range))).or(stated);
    let [newest, ..] = NODE;
    #[expect(clippy::expect_used, reason = "Each pinned Node image is a reference whose tag opens with its release's `major.minor.patch`")]
    let released = |image: &str| {
        let reference = image.parse::<Reference>().expect("a pinned image's reference");
        let release = reference.tag().map(Version::parse).expect("a pinned image's tag").expect("a pinned image's release");
        Version::new(release.major(), release.minor(), release.patch(), Vec::new(), Vec::new())
    };
    let image = match stated {
        Some((stating, range)) => NODE.into_iter().filter(|image| range.satisfies(&released(image))).max_by_key(|image| released(image)).ok_or(ImageError::Unsatisfied {
            path: PathBuf::from(stating),
            tool: Tool::Node,
            range: Box::new(range),
        })?,
        None => newest,
    };
    let (path, declared, written) = pin.unwrap_or_else(|| (join(&root, "package.json"), None, None));
    let unmanaged = |field: PackageManagerField| ImageError::Unmanaged { path: PathBuf::from(&path), field };
    let engine = match declared {
        Some(Declared::One(Engine { name, version, on_fail })) => Some((name, version, on_fail.unwrap_or(OnFail::Download))),
        Some(Declared::Many(entries)) => {
            let last = entries.len().saturating_sub(1);
            let index = entries.iter().position(|entry| entry.name == "pnpm").unwrap_or(0);
            let defaulted = if index == last { OnFail::Error } else { OnFail::Ignore };
            entries.into_iter().nth(index).map(|Engine { name, version, on_fail }| (name, version, on_fail.unwrap_or(defaulted)))
        }
        None => None,
    };
    let manager = match (engine, written) {
        (Some((name, Some(version), OnFail::Warn | OnFail::Error | OnFail::Download)), _) if name == "pnpm" => {
            let range = Range::parse(&version).map_err(|SemverError| unmanaged(PackageManagerField::DevEngines))?;
            let held = recorded.filter(|locked| range.satisfies(locked)).or_else(|| exact(&version));
            held.ok_or_else(|| ImageError::Unsatisfied { path: PathBuf::from(&path), tool: Tool::Pnpm, range: Box::new(range) })?
        }
        (Some((_, _, OnFail::Ignore | OnFail::Warn | OnFail::Error | OnFail::Download)), _) => return Err(unmanaged(PackageManagerField::DevEngines)),
        (None, Some(written)) => written.strip_prefix("pnpm@").and_then(exact).ok_or_else(|| unmanaged(PackageManagerField::PackageManager))?,
        (None, None) => return Err(unmanaged(PackageManagerField::PackageManager)),
    };
    let images = Images { build: image, run: image, manager: Some(manager) };
    let members = edges.keys().filter_map(|member| match member {
        Node::Folder(at) if *at != root && !folders.contains(at) => Some(join(at, "package.json")),
        Node::Folder(_) | Node::Key(_) => None,
    });
    let manifests = members.chain(folders.iter().cloned()).collect();
    let files = iter::chain(find_present(&root, &FILES, snapshot), tarballs).chain(folders.iter().map(|at| join(at, "package.json"))).collect();
    Ok(Closure { root, files, manifests, sources: sources.collect(), stubs: BTreeSet::new(), installed: true, images })
}
