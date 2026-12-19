use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use itertools::Itertools;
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
    #[serde(alias = "importers")]
    projects: BTreeMap<String, Project>,
    packages: BTreeMap<String, Locked>,
    snapshots: BTreeMap<String, Snapshot>,
    settings: Settings,
}

#[derive(Default, Deserialize)]
struct Settings {
    #[serde(default)]
    catalogs: BTreeMap<String, BTreeMap<String, Dependency>>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Project {
    name: Option<String>,
    dependencies: BTreeMap<String, Dependency>,
    dev_dependencies: BTreeMap<String, Dependency>,
    optional_dependencies: BTreeMap<String, Dependency>,
    package_manager_dependencies: BTreeMap<String, Dependency>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Dependency {
    Text(String),
    Fields { version: Option<String>, specifier: Option<String> },
}

impl Dependency {
    fn version(&self) -> Option<&str> {
        match self {
            Self::Text(version) => Some(version),
            Self::Fields { version, specifier: _ } => version.as_deref(),
        }
    }

    fn specifier(&self) -> Option<&str> {
        match self {
            Self::Text(specifier) => Some(specifier),
            Self::Fields { version: _, specifier } => specifier.as_deref(),
        }
    }
}

#[derive(Deserialize)]
struct Locked {
    resolution: Option<Resolution<String>>,
    integrity: Option<IgnoredAny>,
    #[serde(flatten)]
    shared: Snapshot,
    #[serde(default)]
    snapshots: Vec<Snapshot>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Resolution<P> {
    Directory { directory: P },
    Tarball { tarball: P },
    Registry(IgnoredAny),
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Snapshot {
    dependencies: BTreeMap<String, Dependency>,
    optional_dependencies: BTreeMap<String, Dependency>,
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

pub(super) const PATCHES: &str = "patches";
pub(super) const FILES: [&str; 9] = ["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", ".npmrc", ".pnpmfile.cjs", ".pnpmfile.mjs", PATCHES, "tsconfig.json", "tsconfig.base.json"];

pub(crate) fn read(folder: &Path, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ImageError> {
    const NODE: [&str; 4] = [
        "public.ecr.aws/docker/library/node:27.0.0-alpha.0.4.0-trixie-slim@sha256:be9f3ede0863c9984ebb6cd059913b5309e7fd2a8d5f72888ce5537d3ca3b45f",
        "public.ecr.aws/docker/library/node:26.15.1-trixie-slim@sha256:a74d637856659a6f5bb7e8e815a0c9c0be1901711ae0d0279c1e8a53e8d0c27e",
        "public.ecr.aws/docker/library/node:24.24.0-trixie-slim@sha256:fc3d17e5f2086c620cceb5410af6a7b1e44e6e3079865fbd991101784c896fe6",
        "public.ecr.aws/docker/library/node:22.24.0-trixie-slim@sha256:45721e27b64d8e502e2f73c1662ecc4ec1e21da6c750402cbff7b508b4e42298",
    ];
    static RELEASES: LazyLock<[(Option<Version>, &str); NODE.len()]> = LazyLock::new(|| {
        NODE.map(|image| {
            let reference = image.parse::<Reference>().ok();
            let release = reference.as_ref().and_then(Reference::tag).and_then(|tag| tag.strip_suffix("-trixie-slim")).and_then(exact);
            (release, image)
        })
    });
    fn manifest(path: String, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Option<(String, Manifest)>, ImageError> {
        match snapshot.get(&path).map(|bytes| zirbana_document::read(bytes)) {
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
    fn package_name(stated: &str) -> Option<&str> { stated.rsplit_once('@').and_then(|(name, _)| (!name.is_empty()).then_some(name)) }
    let (root, folder) = find_root(folder, "pnpm-lock.yaml", snapshot)?;
    let lockfile = join(&root, "pnpm-lock.yaml");
    let invalid = |source| ImageError::Yaml { path: PathBuf::from(&lockfile), source: Box::new(source) };
    let documents = serde_saphyr::from_slice_multiple::<Lock>(&snapshot[&lockfile]).map_err(invalid)?;
    let recorded = documents.first().and_then(|first| first.projects.get(".")).and_then(|held| held.package_manager_dependencies.get("pnpm")).and_then(Dependency::version).and_then(exact);
    let empty = Lock::default();
    let lock = documents.last().unwrap_or(&empty);
    let resolution = |key: &str| {
        let (key, held) = lock.packages.get_key_value(key).or_else(|| lock.packages.get_key_value(key.split_once('(')?.0))?;
        match &held.resolution {
            Some(Resolution::Directory { directory }) => Some(Resolution::Directory { directory: directory.as_str() }),
            Some(Resolution::Tarball { tarball }) => Some(Resolution::Tarball { tarball: tarball.as_str() }),
            None if held.integrity.is_none() => Some(Resolution::Directory { directory: key.split_once("@file:")?.1 }),
            Some(Resolution::Registry(IgnoredAny)) | None => None,
        }
    };
    let named = lock.projects.iter().filter_map(|(path, project)| Some((project.name.as_deref()?, path.as_str()))).into_group_map();
    let file_packages = lock.packages.keys().filter_map(|key| Some((key.split_once("@file:")?.0, key.as_str()))).into_group_map();
    let project_target = |name: &str, value: &str, base: &str| {
        let catalog = value.strip_prefix("catalog:").and_then(|catalog| lock.settings.catalogs.get(if catalog.is_empty() { "default" } else { catalog })?.get(name));
        let alias = catalog.and_then(Dependency::specifier).and_then(|specifier| specifier.strip_prefix("npm:")).and_then(package_name);
        let name = alias.unwrap_or(name);
        let value = catalog.and_then(Dependency::version).unwrap_or(value);
        match value.strip_prefix("workspace:") {
            Some(target) => {
                let package = package_name(target).unwrap_or(name);
                match (named.get(package).map(Vec::as_slice), file_packages.get(package).map(Vec::as_slice)) {
                    (Some([path]), None | Some([_, _, ..])) => Ok(Node::Folder(join_within(&root, path)?)),
                    (None | Some([_, _, ..]), Some([key])) => Ok(Node::Key((*key).to_owned())),
                    _ => Err(invalid(serde::de::Error::custom(format_args!("cannot derive the workspace dependency {name} from {value}")))),
                }
            }
            None => keyed(name, value.strip_prefix("npm:").unwrap_or(value), base),
        }
    };
    let projects = lock.projects.iter().map(|(project, held)| {
        let Project { name: _, dependencies, dev_dependencies, optional_dependencies, package_manager_dependencies: _ } = held;
        let at = join_within(&root, project)?;
        let listed = [dependencies, dev_dependencies, optional_dependencies].into_iter().flatten();
        let targets = listed
            .filter_map(|(name, dep)| Some((name, dep.version().or_else(|| dep.specifier())?)))
            .map(|(name, value)| project_target(name, value, &at))
            .collect::<Result<BTreeSet<_>, ImageError>>()?;
        Ok((Node::Folder(at), targets))
    });
    let packages = lock.packages.iter().filter(|(key, _)| !lock.snapshots.contains_key(*key)).map(|(key, held)| (key, &held.shared, held.snapshots.as_slice()));
    let legacy = lock.snapshots.iter().map(|(key, held)| (key, held, [].as_slice()));
    let directories = packages.chain(legacy).filter(|(key, _, _)| matches!(resolution(key), Some(Resolution::Directory { directory: _ }))).map(|(key, shared, variants)| {
        let listed = iter::chain([shared], variants).flat_map(|Snapshot { dependencies, optional_dependencies }| iter::chain(dependencies, optional_dependencies));
        let targets = listed.filter_map(|(name, reference)| Some(keyed(name, reference.version()?, &root)));
        Ok((Node::Key(key.clone()), targets.collect::<Result<BTreeSet<_>, ImageError>>()?))
    });
    let edges = projects.chain(directories).collect::<Result<BTreeMap<_, _>, ImageError>>()?;
    let app = Node::Folder(folder.clone());
    edges.contains_key(&app).ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(&folder), root: PathBuf::from(&root) })?;
    let reached = reach(&app, &edges);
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
    let entry = (root != folder).then(|| manifest(join(&folder, "package.json"), snapshot)).transpose()?.flatten();
    let entry = entry.and_then(|(path, member)| member.engines.node.map(|range| (path, range)));
    let path = join(&root, "package.json");
    let (path, declared, written, stated) = match manifest(path.clone(), snapshot)? {
        Some((path, Manifest { engines: Engines { node }, dev_engines, package_manager })) => {
            let range = entry.or_else(|| node.map(|range| (path.clone(), range)));
            (path, dev_engines.package_manager, package_manager, range)
        }
        None => (path, None, None, entry),
    };
    let [newest, ..] = NODE;
    let image = match stated {
        Some((stating, range)) => RELEASES.iter().find_map(|(release, image)| range.satisfies(release.as_ref()?).then_some(*image)).ok_or(ImageError::Unsatisfied {
            path: PathBuf::from(stating),
            tool: Tool::Node,
            range: Box::new(range),
        })?,
        None => newest,
    };
    let unmanaged = |field: PackageManagerField| ImageError::Unmanaged { path: PathBuf::from(&path), field };
    let engine = match declared {
        Some(Declared::One(Engine { name, version, on_fail })) => Some((name, version, on_fail.unwrap_or(OnFail::Download))),
        Some(Declared::Many(entries)) => {
            let last = entries.len().saturating_sub(1);
            let index = entries.iter().position(|engine| engine.name == "pnpm").unwrap_or(0);
            let defaulted = if index == last { OnFail::Error } else { OnFail::Ignore };
            entries.into_iter().nth(index).map(|Engine { name, version, on_fail }| (name, version, on_fail.unwrap_or(defaulted)))
        }
        None => None,
    };
    let manager = match (engine, written) {
        (Some((name, Some(version), OnFail::Warn | OnFail::Error | OnFail::Download)), _) if name == "pnpm" => {
            let range = Range::parse(&version).map_err(|SemverError| unmanaged(PackageManagerField::DevEngines))?;
            let held = recorded.filter(|locked| range.satisfies(locked)).or_else(|| exact(&version));
            held.ok_or_else(|| ImageError::Unsatisfied { path: PathBuf::from(&path), tool: Tool::Pnpm, range: Box::new(range) })
        }
        (Some((_, _, OnFail::Ignore | OnFail::Warn | OnFail::Error | OnFail::Download)), _) => Err(unmanaged(PackageManagerField::DevEngines)),
        (None, Some(written)) => written.strip_prefix("pnpm@").and_then(exact).ok_or_else(|| unmanaged(PackageManagerField::PackageManager)),
        (None, None) => Err(unmanaged(PackageManagerField::PackageManager)),
    }?;
    let images = Images { build: image, run: image, manager: Some(manager) };
    let members = edges.keys().filter_map(|member| match member {
        Node::Folder(at) if *at != root && !folders.contains(at) => Some(join(at, "package.json")),
        Node::Folder(_) | Node::Key(_) => None,
    });
    let manifests = members.chain(folders.iter().cloned()).collect();
    let files = iter::chain(find_present(&root, &FILES, snapshot), tarballs).chain(folders.iter().map(|at| join(at, "package.json"))).collect();
    Ok(Closure { root, files, manifests, sources: sources.collect(), stubs: BTreeSet::new(), installed: true, images })
}
