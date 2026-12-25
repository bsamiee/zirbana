mod bun;
mod npm;
mod pnpm;
mod yarn;

use core::convert::Infallible;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use nodejs_semver::{Range, Version};
use serde::Deserialize;
use serde_with::{OneOrMany, serde_as};

use crate::definition::{Steps, cache_mount, copy, quoted};
use crate::ecosystems::{Application, BaseImages, BuildInputs, EcosystemError, IMAGES, Workspace, decode, in_repository, join, reachable_from, releases};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "package.json";
pub(super) const LOCKS: [&str; 5] = [pnpm::LOCK, bun::LOCK, yarn::LOCK, npm::SHRINKWRAP, npm::LOCK];
const FILES: [&str; 8] = [MANIFEST, ".npmrc", ".npm-extension.cjs", ".npm-extension.mjs", ".pnpmfile.cjs", ".pnpmfile.mjs", ".yarnrc.yml", "bunfig.toml"];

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

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Node {
    Folder(String),
    Package(String),
}

impl Node {
    fn folder(self) -> Option<String> {
        match self {
            Self::Folder(at) => Some(at),
            Self::Package(_) => None,
        }
    }
}

struct Graph {
    links: BTreeMap<Node, Vec<Node>>,
    local: BTreeSet<String>,
    files: BTreeSet<String>,
}

impl Graph {
    fn reached(&self, start: impl IntoIterator<Item = Node>) -> BTreeSet<String> {
        let Ok(reached) = reachable_from(start, |node| Ok::<_, Infallible>(self.links.get(node).cloned().unwrap_or_default()));
        reached.into_iter().filter_map(Node::folder).collect()
    }

    fn sources(&self, workspace: &Workspace<'_>) -> Result<BTreeSet<String>, EcosystemError> {
        let [folder, root] = [&workspace.folder, &workspace.root].map(|at| Node::Folder(at.clone()));
        let shared = self.links.get(&root).cloned().unwrap_or_default();
        self.links.contains_key(&folder).ok_or_else(|| workspace.unlisted())?;
        Ok(self.reached(iter::chain([folder], shared)))
    }
}

struct Project<'read> {
    application: &'read Application,
    workspace: &'read Workspace<'read>,
    lockfile: String,
    locked: &'read [u8],
    images: BaseImages,
    manifest: Manifest,
}

impl<'read> Project<'read> {
    fn new(application: &'read Application, workspace: &'read Workspace<'read>, (lockfile, locked): (&str, &'read [u8])) -> Result<Self, EcosystemError> {
        let stated = |folder: &str| {
            let path = join(folder, MANIFEST);
            let manifest = workspace.held.get(&path).map(|bytes| decode::<Manifest>(&path, bytes)).transpose()?.unwrap_or_default();
            Ok::<_, EcosystemError>((manifest.node().map(|range| (PathBuf::from(path), range)), manifest))
        };
        let ((above, manifest), (own, _)) = (stated(&workspace.root)?, stated(&workspace.folder)?);
        let engine = own.or(above);
        let images = application.images(|| {
            let image = releases::<Version>(&IMAGES.node).rev().find(|(held, _)| engine.as_ref().is_none_or(|(_, range)| range.satisfies(held)));
            image.map(|(_, image)| [image, image]).ok_or_else(|| {
                let (path, range) = engine.unwrap_or_else(|| (PathBuf::from(MANIFEST), Range::any()));
                EcosystemError::Unsatisfied { path, tool: "Node", range: Box::new(range) }
            })
        })?;
        Ok(Self { application, workspace, lockfile: join(&workspace.root, lockfile), locked, images, manifest })
    }

    fn release(&self, manager: &'static str, recorded: Option<&str>) -> Result<Version, EcosystemError> {
        let path = || PathBuf::from(join(&self.workspace.root, MANIFEST));
        let exact = |version: &str| version.split('+').next()?.parse::<Version>().ok();
        let unmanaged = |field| EcosystemError::Unmanaged { path: path(), field };
        match self.manifest.dev_engines.package_manager.as_slice() {
            [] => {
                let stated = self.manifest.package_manager.as_deref().and_then(|stated| stated.split_once('@'));
                stated.filter(|(name, _)| *name == manager).and_then(|(_, version)| exact(version)).ok_or_else(|| unmanaged("packageManager"))
            }
            engines => {
                let version = engines.iter().find(|engine| engine.name == manager).and_then(|engine| engine.version.as_deref());
                let (version, range) = version.and_then(|version| Some((version, Range::parse(version).ok()?))).ok_or_else(|| unmanaged("devEngines.packageManager"))?;
                let held = recorded.and_then(exact).filter(|locked| range.satisfies(locked)).or_else(|| exact(version));
                held.ok_or_else(|| EcosystemError::Unsatisfied { path: path(), tool: manager, range: Box::new(range) })
            }
        }
    }

    fn installed(&self, package: &str, release: &Version) -> String {
        format!("RUN {} npm install --global --force {package}@{release}", cache_mount("/root/.npm", &self.images.builder.digest, false))
    }

    fn within<'at>(&self, at: &'at str) -> Option<&'at str> { Path::new(at).strip_prefix(&self.workspace.root).ok()?.to_str() }

    fn in_place(&self) -> String { format!("WORKDIR {}\n{}", quoted(&join("/app", &self.workspace.folder)), copy("build", &in_repository(""), "/app")) }

    fn inputs(self, Graph { links, local, files }: Graph, sources: BTreeSet<String>, package_manager: Option<Version>, steps: Steps) -> BuildInputs {
        let Workspace { root, held, .. } = self.workspace;
        let (copied, archives): (BTreeSet<_>, BTreeSet<_>) = local.into_iter().partition(|path| held.contains_key(&join(path, MANIFEST)));
        let members = links.into_keys().filter_map(Node::folder).filter(|at| at != root && !copied.contains(at)).map(|at| join(&at, MANIFEST)).filter(|path| held.contains_key(path));
        let configuration = held.keys().filter(|path| is_configuration(Path::new(path)) && Path::new(path).parent() == Some(Path::new(root))).cloned();
        let manifests = members.chain(configuration).chain(copied.iter().cloned()).collect();
        let files = self.workspace.present(&FILES).into_iter().chain([self.lockfile]).chain(copied.iter().map(|at| join(at, MANIFEST))).chain(archives).chain(files).collect();
        BuildInputs { root: root.clone(), files, manifests, sources, images: self.images, package_manager, steps, .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_source(path: &Path) -> bool { matches!(path.extension().and_then(OsStr::to_str), Some("json" | "jsonc" | "ts" | "mts" | "cts" | "tsx" | "js" | "mjs" | "cjs" | "jsx")) }

fn is_yaml(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "yaml" || extension == "yml") }

fn is_configuration(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "json") && path.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with("tsconfig")) }

pub(super) fn is_input(path: &Path) -> bool {
    is_yaml(path) || is_configuration(path) || path.file_name().and_then(OsStr::to_str).is_some_and(|name| iter::chain(&FILES, &LOCKS).any(|input| *input == name))
}

pub(super) fn read(application: &Application, workspace: &Workspace<'_>) -> Result<BuildInputs, EcosystemError> {
    let (lockfile, locked) = workspace.lock(&LOCKS)?;
    let project = Project::new(application, workspace, (lockfile, locked))?;
    match lockfile {
        pnpm::LOCK => pnpm::read(project),
        bun::LOCK => bun::read(project),
        yarn::LOCK => yarn::read(project),
        _ => npm::read(project),
    }
}
