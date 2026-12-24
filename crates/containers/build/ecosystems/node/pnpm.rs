use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use itertools::Itertools;
use nodejs_semver::{Range, SemverError};
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::ecosystems::node::{Declared, Engines, Manifest, OnFail, exact, image};
use crate::ecosystems::{BaseImages, BuildInputs, EcosystemError, Images, Input, PackageManagerField, Tool, find_present, find_root, join, join_within, reachable_from};

// --- [VALUES] --------------------------------------------------------------------------

pub(in crate::ecosystems) const PATCHES: &str = "patches";
const LOCK: &str = "pnpm-lock.yaml";
pub(in crate::ecosystems) const FILES: [&str; 9] = ["package.json", LOCK, "pnpm-workspace.yaml", ".npmrc", ".pnpmfile.cjs", ".pnpmfile.mjs", PATCHES, "tsconfig.json", "tsconfig.base.json"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Lock {
    #[serde(alias = "importers")]
    projects: BTreeMap<String, Project>,
    packages: BTreeMap<String, Locked>,
    snapshots: BTreeMap<String, Snapshot>,
    settings: Settings,
    patched_dependencies: BTreeMap<String, Patch>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Patch {
    Located { path: String },
    Hash(IgnoredAny),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Workspace {
    #[serde(default)]
    patched_dependencies: BTreeMap<String, String>,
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
#[serde(from = "Stated")]
struct Dependency {
    version: Option<String>,
    specifier: Option<String>,
    injected: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Stated {
    Text(String),
    Fields {
        version: Option<String>,
        specifier: Option<String>,
        #[serde(default)]
        injected: bool,
    },
}

impl From<Stated> for Dependency {
    fn from(stated: Stated) -> Self {
        match stated {
            Stated::Text(text) => Self { version: Some(text.clone()), specifier: Some(text), injected: false },
            Stated::Fields { version, specifier, injected } => Self { version, specifier, injected },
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

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Node<'lock> {
    Folder(String),
    Key(&'lock str),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(in crate::ecosystems) fn build_inputs(folder: &Path, package_files: &BTreeMap<String, Vec<u8>>, images: Option<&BaseImages>) -> Result<BuildInputs, EcosystemError> {
    fn parts(key: &str) -> Option<(&str, &str)> {
        let (head, tail) = key.strip_prefix('@').unwrap_or(key).split_once('@')?;
        (!head.is_empty() && !head.contains(['(', ':'])).then_some(())?;
        Some((key.strip_suffix(tail)?.strip_suffix('@')?, tail))
    }
    let (root, folder, encoded) = find_root(folder, LOCK, package_files)?;
    let invalid = |source: serde_saphyr::Error| EcosystemError::malformed(Input::File(Path::new(&root).join(LOCK)), source);
    let documents = serde_saphyr::from_slice_multiple::<Lock>(encoded.strip_prefix(b"\xef\xbb\xbf").unwrap_or(encoded)).map_err(invalid)?;
    let recorded = documents.first().and_then(|first| first.projects.get(".")).and_then(|held| held.package_manager_dependencies.get("pnpm")).and_then(|held| held.version.as_deref()).and_then(exact);
    let empty = Lock::default();
    let lock = documents.last().unwrap_or(&empty);
    let locked_package = |key: &str| lock.packages.get_key_value(key).or_else(|| lock.packages.get_key_value(key.split_once('(')?.0));
    let resolution = |key: &str| {
        let (key, held) = locked_package(key)?;
        match &held.resolution {
            Some(Resolution::Directory { directory }) => Some(Resolution::Directory { directory: directory.as_str() }),
            Some(Resolution::Tarball { tarball }) => Some(Resolution::Tarball { tarball: tarball.as_str() }),
            None if held.integrity.is_none() => Some(Resolution::Directory { directory: key.split_once("@file:")?.1 }),
            Some(Resolution::Registry(IgnoredAny)) | None => None,
        }
    };
    let indexed = lock.packages.keys().chain(lock.snapshots.keys()).filter_map(|key| Some((parts(key)?, key.as_str()))).collect::<BTreeMap<_, _>>();
    let keyed = |name: &str, version: &str, base: &str| {
        if let Some(link) = version.strip_prefix("link:") {
            return join_within(base, link).map(Node::Folder).map(Some);
        }
        let (name, version) = parts(version).unwrap_or((name, version));
        let key = indexed.get(&(name, version)).or_else(|| indexed.get(&(name, version.split_once('(')?.0)));
        Ok(key.copied().map(Node::Key))
    };
    let named = lock.projects.iter().filter_map(|(path, project)| Some((project.name.as_deref()?, path.as_str()))).into_group_map();
    let file_packages = lock.packages.keys().filter_map(|key| Some((key.split_once("@file:")?.0, key.as_str()))).into_group_map();
    let project_target = |name: &str, value: &str, injected: bool, base: &str| {
        let catalog = value.strip_prefix("catalog:").and_then(|catalog| lock.settings.catalogs.get(if catalog.is_empty() { "default" } else { catalog })?.get(name));
        let alias = catalog.and_then(|held| held.specifier.as_deref()).and_then(|specifier| specifier.strip_prefix("npm:")).and_then(parts).map(|(package, _)| package);
        let name = alias.unwrap_or(name);
        let value = catalog.and_then(|held| held.version.as_deref()).unwrap_or(value);
        let origin = if catalog.is_some() { root.as_str() } else { base };
        match value.strip_prefix("workspace:") {
            Some(target) if matches!(Path::new(target).components().next(), Some(Component::CurDir | Component::ParentDir)) => Ok(Some(Node::Folder(join_within(origin, target)?))),
            Some(target) => {
                let package = parts(target).map_or(name, |(package, _)| package);
                match (injected, named.get(package).map(Vec::as_slice), file_packages.get(package).map(Vec::as_slice)) {
                    (false, Some([path]), _) | (_, Some([path]), None | Some([_, _, ..])) => Ok(Some(Node::Folder(join_within(&root, path)?))),
                    (true, _, Some([key])) | (_, None | Some([_, _, ..]), Some([key])) => Ok(Some(Node::Key(key))),
                    _ => Err(invalid(serde::de::Error::custom(format_args!("cannot derive the workspace dependency {name} from {value}")))),
                }
            }
            None => keyed(name, value.strip_prefix("npm:").unwrap_or(value), origin),
        }
    };
    let projects = lock.projects.iter().map(|(path, project)| Ok((join_within(&root, path)?, project))).collect::<Result<BTreeMap<_, _>, EcosystemError>>()?;
    projects.contains_key(&folder).ok_or_else(|| EcosystemError::Unlisted { folder: PathBuf::from(&folder), root: PathBuf::from(&root) })?;
    let reached = reachable_from(Node::Folder(folder.clone()), |node| match node {
        Node::Folder(at) => projects
            .get(at)
            .into_iter()
            .flat_map(|project| [&project.dependencies, &project.dev_dependencies, &project.optional_dependencies])
            .flatten()
            .filter_map(|(name, dep)| project_target(name, dep.version.as_deref().or(dep.specifier.as_deref())?, dep.injected, at).transpose())
            .collect::<Result<Vec<_>, _>>(),
        Node::Key(key) => {
            let entry = lock.snapshots.get(*key).map(|held| (held, [].as_slice())).or_else(|| locked_package(key).map(|(_, held)| (&held.shared, held.snapshots.as_slice())));
            entry
                .into_iter()
                .flat_map(|(shared, variants)| iter::chain([shared], variants))
                .flat_map(|entry| iter::chain(&entry.dependencies, &entry.optional_dependencies))
                .filter_map(|(name, reference)| keyed(name, reference.version.as_deref()?, &root).transpose())
                .collect::<Result<Vec<_>, _>>()
        }
    })?;
    let sources = reached.iter().filter_map(|node| match node {
        Node::Folder(at) => Some(at.clone()),
        Node::Key(_) => None,
    });
    let mut folders = BTreeSet::new();
    let mut tarballs = BTreeSet::new();
    for local in reached.iter().filter_map(|node| match node {
        Node::Key(key) => resolution(key),
        Node::Folder(_) => None,
    }) {
        match local {
            Resolution::Directory { directory } => folders.extend([join_within(&root, directory)?]),
            Resolution::Tarball { tarball } => tarballs.extend(tarball.strip_prefix("file:").map(|file| join_within(&root, file)).transpose()?),
            Resolution::Registry(IgnoredAny) => {}
        }
    }
    let entry = (root != folder).then(|| Manifest::read(join(&folder, "package.json"), package_files)).transpose()?.flatten();
    let entry = entry.and_then(|(path, member)| member.engines.node.map(|range| (path, range)));
    let path = join(&root, "package.json");
    let (path, declared, written, stated, configured) = match Manifest::read(path.clone(), package_files)? {
        Some((path, Manifest { engines: Engines { node }, dev_engines, package_manager, pnpm })) => {
            let range = entry.or_else(|| node.map(|range| (path.clone(), range)));
            (path, dev_engines.package_manager, package_manager, range, pnpm)
        }
        None => (path, None, None, entry, None),
    };
    let images = Images::new(images, || image(stated).map(|image| (image, image)))?;
    let unmanaged = |field: PackageManagerField| EcosystemError::Unmanaged { path: PathBuf::from(&path), field };
    let engine = declared.and_then(|declared| Declared::select(declared, "pnpm"));
    let manager = match (engine, written) {
        (Some((name, Some(version), OnFail::Warn | OnFail::Error | OnFail::Download)), _) if name == "pnpm" => {
            let range = Range::parse(&version).map_err(|SemverError| unmanaged(PackageManagerField::DevEngines))?;
            let held = recorded.filter(|locked| range.satisfies(locked)).or_else(|| exact(&version));
            held.ok_or_else(|| EcosystemError::Unsatisfied { path: PathBuf::from(&path), tool: Tool::Pnpm, range: Box::new(range) })
        }
        (Some((_, _, OnFail::Ignore | OnFail::Warn | OnFail::Error | OnFail::Download)), _) => Err(unmanaged(PackageManagerField::DevEngines)),
        (None, Some(written)) => written.strip_prefix("pnpm@").and_then(exact).ok_or_else(|| unmanaged(PackageManagerField::PackageManager)),
        (None, None) => Err(unmanaged(PackageManagerField::PackageManager)),
    }?;
    let images = Images { package_manager: Some(manager), ..images };
    let members = projects.keys().filter(|at| *at != &root && !folders.contains(*at)).map(|at| join(at, "package.json"));
    let manifests = members.chain(folders.iter().cloned()).collect();
    let workspace_file = join(&root, "pnpm-workspace.yaml");
    let workspace = package_files
        .get(&workspace_file)
        .map(|bytes| serde_saphyr::from_slice::<Option<Workspace>>(bytes).map_err(|source| EcosystemError::malformed(Input::File(PathBuf::from(&workspace_file)), source)))
        .transpose()?
        .flatten();
    let patch_paths = documents.iter().flat_map(|document| document.patched_dependencies.values()).filter_map(|patch| match patch {
        Patch::Located { path: file } => Some(file.as_str()),
        Patch::Hash(IgnoredAny) => None,
    });
    let configured = iter::chain(&workspace, &configured).flat_map(|config| config.patched_dependencies.values().map(String::as_str));
    let patches = iter::chain(patch_paths, configured).map(|relative| join_within(&root, relative)).collect::<Result<Vec<_>, _>>()?;
    let files = iter::chain(find_present(&root, &FILES, package_files), tarballs).chain(folders.iter().map(|at| join(at, "package.json"))).chain(patches).collect();
    Ok(BuildInputs { root, files, manifests, sources: sources.collect(), placeholders: BTreeSet::new(), installed: true, images })
}
