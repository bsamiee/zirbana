use core::iter;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use nodejs_semver::{Range, Version};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_with::{Map, OneOrMany, serde_as};

use crate::definition::{Steps, cache_mount, packaged};
use crate::ecosystems::{Application, BaseImages, BuildInputs, EcosystemError, IMAGES, Workspace, decode, in_repository, join, join_within, reachable_from, releases};

// --- [VALUES] --------------------------------------------------------------------------

const LOCK: &str = "pnpm-lock.yaml";
pub(super) const LOCKS: [&str; 1] = [LOCK];
const MANIFEST: &str = "package.json";
const SETTINGS: &str = "pnpm-workspace.yaml";
const FILES: [&str; 5] = [MANIFEST, LOCK, ".npmrc", ".pnpmfile.cjs", ".pnpmfile.mjs"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Manifest {
    engines: Engines,
    dev_engines: Engines,
    package_manager: Option<String>,
}

impl Manifest {
    fn node(&self) -> Option<Range> {
        let mut runtimes = iter::chain(&self.engines.runtime, &self.dev_engines.runtime).filter(|runtime| runtime.name == "node");
        self.engines.node.clone().or_else(|| runtimes.find_map(|runtime| Range::parse(runtime.version.as_deref()?).ok()))
    }
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Engines {
    node: Option<Range>,
    #[serde_as(as = "OneOrMany<_>")]
    runtime: Vec<Engine>,
    #[serde_as(as = "OneOrMany<_>")]
    package_manager: Vec<Engine>,
}

#[derive(Deserialize)]
struct Engine {
    name: String,
    version: Option<String>,
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Settings {
    #[serde_as(as = "Map<_, _>")]
    include: Vec<(String, IgnoredAny)>,
    #[serde_as(as = "OneOrMany<_>")]
    pnpmfile: Vec<String>,
    patched_dependencies: Option<Patches>,
}

impl Settings {
    fn files(self) -> impl Iterator<Item = String> {
        let patches = self.patched_dependencies.map_or_default(|(Patches::Ruled { rules } | Patches::Flat(rules))| rules);
        let patches = patches.into_values().map(|(Patch::Path(path) | Patch::Detailed { path })| path);
        self.include.into_iter().map(|(source, _)| source).filter(|source| source.starts_with('.')).chain(self.pnpmfile).chain(patches)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Patches {
    Ruled { rules: BTreeMap<String, Patch> },
    Flat(BTreeMap<String, Patch>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Patch {
    Path(String),
    Detailed { path: String },
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Lock {
    #[serde(alias = "importers")]
    projects: BTreeMap<String, Entry>,
    packages: BTreeMap<String, Entry>,
    snapshots: BTreeMap<String, Entry>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Entry {
    name: Option<String>,
    dependencies: BTreeMap<String, Dependency>,
    dev_dependencies: BTreeMap<String, Dependency>,
    optional_dependencies: BTreeMap<String, Dependency>,
    package_manager_dependencies: BTreeMap<String, Dependency>,
}

impl Entry {
    fn linked(&self) -> impl Iterator<Item = (&str, &str)> {
        [&self.dependencies, &self.dev_dependencies, &self.optional_dependencies].into_iter().flatten().filter_map(|(name, stated)| Some((name.as_str(), stated.target()?)))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Dependency {
    Text(String),
    Fields { version: Option<String>, specifier: Option<String> },
}

impl Dependency {
    fn target(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Fields { version, specifier } => version.as_deref().or(specifier.as_deref()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_source(path: &Path) -> bool {
    matches!(path.extension().and_then(OsStr::to_str), Some("json" | "jsonc" | "ts" | "mts" | "cts" | "tsx" | "js" | "mjs" | "cjs" | "jsx"))
}

fn is_yaml(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "yaml" || extension == "yml") }

fn is_configuration(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "json") && path.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with("tsconfig")) }

pub(super) fn is_input(path: &Path) -> bool { is_yaml(path) || is_configuration(path) || path.file_name().and_then(OsStr::to_str).is_some_and(|name| FILES.contains(&name)) }

pub(super) fn read(application: &Application, workspace: &Workspace<'_>) -> Result<BuildInputs, EcosystemError> {
    let Workspace { root, folder, held, .. } = workspace;
    let (lockfile, locked) = workspace.lock(&LOCKS)?;
    let documents = serde_saphyr::from_slice_multiple::<Lock>(locked).map_err(EcosystemError::malformed(join(root, lockfile)))?;
    let recorded = documents.first().and_then(|first| first.projects.get(".")?.package_manager_dependencies.get("pnpm")?.target());
    let Lock { projects, packages, snapshots } = documents.last().ok_or_else(|| workspace.unlisted())?;
    let named = projects.iter().filter_map(|(path, project)| Some((project.name.as_deref()?, path.as_str()))).collect::<BTreeMap<_, _>>();
    let projects = projects.iter().map(|(path, project)| Ok((join_within(root, path)?, project))).collect::<Result<BTreeMap<_, _>, EcosystemError>>()?;
    projects.contains_key(folder).ok_or_else(|| workspace.unlisted())?;
    let owner = |path: String| Path::new(&path).ancestors().filter_map(Path::to_str).find(|at| at != root && projects.contains_key(*at)).map(str::to_owned).unwrap_or(path);
    let links = |entry: &Entry, base: &str| {
        let resolve = |(name, target): (&str, &str)| match target.split_once(':')? {
            ("link", path) => Some(join_within(base, path)),
            ("workspace", path) if path.starts_with('.') => Some(join_within(base, path)),
            ("workspace", range) => named.get(range.rsplit_once('@').map_or(name, |(alias, _)| alias)).map(|path| join_within(root, path)),
            _ => None,
        };
        entry.linked().filter_map(resolve).map(|path| path.map(owner)).collect::<Result<Vec<_>, _>>()
    };
    let shared = packages.values().chain(snapshots.values()).chain(projects.get(root).copied()).map(|entry| links(entry, root)).collect::<Result<Vec<_>, _>>()?.concat();
    let sources = reachable_from(iter::chain([folder.clone()], shared), |at| projects.get(at).map_or_else(|| Ok(Vec::new()), |project| links(project, at)))?;
    let local = packages.keys().filter_map(|key| key.split_once("@file:")?.1.split('(').next()).map(|path| join_within(root, path)).collect::<Result<Vec<_>, _>>()?;
    let (copied, archives): (Vec<_>, Vec<_>) = local.into_iter().partition(|path| held.contains_key(&join(path, MANIFEST)));
    let settings = reachable_from(workspace.present(&[SETTINGS]), |path| {
        let at = Path::new(path);
        let stated = held.get(path).filter(|_| is_yaml(at)).map(|bytes| serde_saphyr::from_slice::<Option<Settings>>(bytes).map_err(EcosystemError::malformed(path))).transpose()?.flatten();
        let files = stated.unwrap_or_default().files().filter(|file| !Path::new(file).iter().any(|part| part == "node_modules"));
        files.map(|file| join_within(at.parent().and_then(Path::to_str).unwrap_or_default(), file)).collect::<Result<Vec<_>, EcosystemError>>()
    })?;
    let members = projects.keys().filter(|at| *at != root && !copied.contains(at)).map(|at| join(at, MANIFEST));
    let configuration = held.keys().map(String::as_str).filter(|path| is_configuration(Path::new(path)) && Path::new(path).parent() == Some(Path::new(root))).map(str::to_owned);
    let manifests = members.chain(configuration).chain(copied.iter().cloned()).collect();
    let files = workspace.present(&FILES).into_iter().chain(copied.iter().map(|at| join(at, MANIFEST))).chain(archives).chain(settings).collect();
    let (images, manager) = toolchain(application, workspace, recorded)?;
    let steps = steps(application, workspace, (&images, &manager))?;
    Ok(BuildInputs { root: root.clone(), files, manifests, sources, images, package_manager: Some(manager), steps, .. })
}

fn toolchain(application: &Application, workspace: &Workspace<'_>, recorded: Option<&str>) -> Result<(BaseImages, Version), EcosystemError> {
    let exact = |version: &str| version.split('+').next()?.parse::<Version>().ok();
    let manifest = |folder: &str| {
        let path = join(folder, MANIFEST);
        let stated = workspace.held.get(&path).map(|bytes| decode::<Manifest>(&path, bytes)).transpose()?.unwrap_or_default();
        Ok::<_, EcosystemError>((PathBuf::from(path), stated))
    };
    let ((root, stated), (member, own)) = (manifest(&workspace.root)?, manifest(&workspace.folder)?);
    let engine = own.node().map(|range| (member, range)).or_else(|| Some((root.clone(), stated.node()?)));
    let images = application.images(|| {
        let satisfying = releases::<Version>(&IMAGES.node).rev().find(|(held, _)| engine.as_ref().is_none_or(|(_, range)| range.satisfies(held)));
        satisfying.map(|(_, image)| [image, image]).ok_or_else(|| {
            let (path, range) = engine.unwrap_or_else(|| (root.clone(), Range::any()));
            EcosystemError::Unsatisfied { path, tool: "Node", range: Box::new(range) }
        })
    })?;
    let unmanaged = |field| EcosystemError::Unmanaged { path: root.clone(), field };
    let manager = match stated.dev_engines.package_manager.as_slice() {
        [] => stated.package_manager.and_then(|named| exact(named.strip_prefix("pnpm@")?)).ok_or_else(|| unmanaged("packageManager"))?,
        engines => {
            let version = engines.iter().find(|named| named.name == "pnpm").and_then(|named| named.version.as_deref());
            let (version, range) = version.and_then(|version| Some((version, Range::parse(version).ok()?))).ok_or_else(|| unmanaged("devEngines.packageManager"))?;
            let held = recorded.and_then(exact).filter(|locked| range.satisfies(locked)).or_else(|| exact(version));
            held.ok_or_else(|| EcosystemError::Unsatisfied { path: root.clone(), tool: "pnpm", range: Box::new(range) })?
        }
    };
    Ok((images, manager))
}

fn steps(application: &Application, workspace: &Workspace<'_>, (images, manager): (&BaseImages, &Version)) -> Result<Steps, shlex::QuoteError> {
    const OUT: &str = "/out";
    const STORE: &str = "/store";
    let Workspace { root, folder, member, held } = workspace;
    let filter = shlex::try_quote(&format!("./{member}"))?.into_owned();
    let standalone = member.is_empty() && !held.contains_key(&join(root, SETTINGS));
    let package = if standalone { "pnpm prune --prod".to_owned() } else { format!("pnpm --filter {filter} --prod deploy {OUT}") };
    let mount = cache_mount("/root/.npm", &images.builder.digest, false);
    Ok(Steps {
        lockfile_only: true,
        prelude: Some(format!("ENV PNPM_CONFIG_VIRTUAL_STORE_TYPE=project\nRUN {mount} npm install --global pnpm@{manager}")),
        install: Some(format!("pnpm fetch --prefer-offline --store-dir {STORE}")),
        prepare: Some(format!("pnpm install --prefer-offline --frozen-lockfile --store-dir {STORE}")),
        stores: &[STORE],
        build: application.custom().or_else(|| Some(format!("pnpm --filter {filter} run --if-present build"))),
        package: Some(format!("{package} --prefer-offline --store-dir {STORE}")),
        output: in_repository(folder),
        runtime: packaged(if standalone { in_repository(root) } else { OUT.to_owned() }.as_str()),
        ..
    })
}
