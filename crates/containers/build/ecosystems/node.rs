mod bun;
mod npm;
mod pnpm;
mod yarn;

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use nodejs_semver::{Range, Version};
use serde::Deserialize;
use serde_with::{MapSkipError, OneOrMany, serde_as};

use crate::definition::{Steps, cache_mount, copy, escaped, gather};
use crate::ecosystems::{Application, BaseImages, BuildInputs, EcosystemError, IMAGES, Workspace, decode, in_repository, join, join_within, reachable_from, releases, uncontested};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "package.json";
pub(super) const LOCKS: [&str; 4] = [pnpm::LOCK, bun::LOCK, yarn::LOCK, npm::LOCK];
const CONFIGURATION: [&str; 8] = [MANIFEST, "pnpm-workspace.yaml", ".pnpmfile.", ".npm-extension.", ".npmrc", ".yarnrc.yml", "bunfig.toml", "tsconfig"];
const WITHOUT_SCRIPTS: &str = "{ npm pkg delete scripts --include-workspace-root --workspaces 2>/dev/null || npm pkg delete scripts; }";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum PackageManager {
    Pnpm,
    Bun,
    Yarn,
    Npm,
}

impl PackageManager {
    pub fn of(folder: &Path) -> Result<Option<Self>, EcosystemError> {
        let present = LOCKS.into_iter().map(|lockfile| Ok(fs_err::exists(folder.join(lockfile))?.then_some((lockfile, Self::writing(lockfile)))));
        let present = present.filter_map(Result::transpose).collect::<io::Result<Vec<_>>>().map_err(EcosystemError::malformed(folder.display().to_string()))?;
        Ok(uncontested(folder, present.into_iter())?.map(|(_, manager)| manager))
    }

    fn writing(lockfile: &str) -> Self {
        match lockfile {
            pnpm::LOCK => Self::Pnpm,
            bun::LOCK => Self::Bun,
            yarn::LOCK => Self::Yarn,
            _ => Self::Npm,
        }
    }
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Manifest {
    name: String,
    engines: Engines,
    dev_engines: DevEngines,
    package_manager: Option<String>,
    dependencies: BTreeMap<String, String>,
    dev_dependencies: BTreeMap<String, String>,
    optional_dependencies: BTreeMap<String, String>,
    peer_dependencies: BTreeMap<String, String>,
    #[serde_as(as = "MapSkipError<_, _>")]
    overrides: BTreeMap<String, String>,
    #[serde_as(as = "MapSkipError<_, _>")]
    resolutions: BTreeMap<String, String>,
}

impl Manifest {
    fn node(&self) -> Option<Range> {
        let runtime = || self.dev_engines.runtime.iter().find(|runtime| runtime.name == "node");
        self.engines.node.clone().or_else(|| Range::parse(runtime()?.version.as_deref()?).ok())
    }

    fn stated(&self, released: bool) -> impl Iterator<Item = (&String, &String)> {
        let kept = [&self.dependencies, &self.optional_dependencies, &self.peer_dependencies, &self.overrides, &self.resolutions];
        kept.into_iter().chain((!released).then_some(&self.dev_dependencies)).flatten()
    }
}

#[derive(Default, Deserialize)]
struct Engines {
    node: Option<Range>,
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct DevEngines {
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

struct Project<'read> {
    workspace: &'read Workspace<'read>,
    images: BaseImages,
    members: BTreeMap<String, Manifest>,
    named: BTreeMap<String, String>,
}

impl<'read> Project<'read> {
    fn new(application: &Application, workspace: &'read Workspace<'read>, locked: impl IntoIterator<Item: AsRef<Path>>) -> Result<Self, EcosystemError> {
        let member = |at: &Path| {
            let at = join_within(&workspace.root, at)?;
            let path = join(&at, MANIFEST);
            let manifest = workspace.held.get(&path).map(|bytes| decode::<Manifest>(&path, bytes)).transpose()?;
            Ok::<_, EcosystemError>((at, manifest.unwrap_or_default()))
        };
        let members = locked.into_iter().map(|at| member(at.as_ref())).collect::<Result<BTreeMap<_, _>, _>>()?;
        let named = members.iter().map(|(at, manifest)| (manifest.name.clone(), at.clone())).collect();
        let stated = |at: &String| Some((PathBuf::from(join(at, MANIFEST)), members.get(at)?.node()?));
        members.contains_key(&workspace.folder).ok_or_else(|| workspace.unlisted())?;
        let engine = stated(&workspace.folder).or_else(|| stated(&workspace.root));
        let images = application.images(|| {
            let image = releases::<Version>(&IMAGES.node).rev().find(|(held, _)| engine.as_ref().is_none_or(|(_, range)| range.satisfies(held)));
            image.map(|(_, image)| [image, image]).ok_or_else(|| {
                let (path, range) = engine.unwrap_or_else(|| (PathBuf::from(MANIFEST), Range::any()));
                EcosystemError::Unsatisfied { path, tool: "Node", range: Box::new(range) }
            })
        })?;
        Ok(Self { workspace, images, members, named })
    }

    fn release(&self, manager: &'static str, recorded: Option<&str>) -> Result<Version, EcosystemError> {
        let path = || PathBuf::from(join(&self.workspace.root, MANIFEST));
        let exact = |version: &str| version.split('+').next()?.parse::<Version>().ok();
        let unmanaged = |field| EcosystemError::Unmanaged { path: path(), field };
        let root = self.members.get(&self.workspace.root);
        match root.map_or(&[][..], |root| root.dev_engines.package_manager.as_slice()) {
            [] => {
                let stated = root.and_then(|root| root.package_manager.as_deref()?.split_once('@'));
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

    fn linked(&self, at: &str, released: bool) -> Result<Vec<String>, EcosystemError> {
        let folder = |(name, stated): (&String, &String)| match stated.split_once(':') {
            Some(("link" | "portal", path)) => Some(join_within(at, path)),
            Some(("file" | "workspace", path)) if let Some(folder) = join_within(at, path).ok().filter(|folder| self.members.contains_key(folder)) => Some(Ok(folder)),
            Some(("workspace", alias)) => self.named.get(alias.rsplit_once('@').map_or(name.as_str(), |(name, _)| name)).cloned().map(Ok),
            _ => self.named.get(name).cloned().map(Ok),
        };
        self.members.get(at).into_iter().flat_map(|manifest| manifest.stated(released)).filter_map(folder).collect()
    }

    fn reached(&self, released: bool) -> Result<BTreeSet<String>, EcosystemError> {
        let start = iter::chain([self.workspace.folder.clone()], self.linked(&self.workspace.root, released)?);
        reachable_from(start, |at| self.linked(at, released))
    }

    fn dependencies_first(&self) -> Result<Vec<String>, EcosystemError> {
        let below = |at: String| Ok::<_, EcosystemError>((reachable_from([at.clone()], |at| self.linked(at, false))?.len(), at));
        let ordered = self.reached(false)?.into_iter().filter(|at| self.members.contains_key(at)).map(below).collect::<Result<BTreeSet<_>, _>>()?;
        let within = ordered.iter().filter_map(|(_, at)| Path::new(at).strip_prefix(&self.workspace.root).ok());
        within.map(|at| Ok(shlex::try_quote(&format!("./{}", at.display()))?.into_owned())).collect()
    }

    fn installed(&self, package: &str, release: &Version) -> String {
        format!("RUN {} npm install --global --force --allow-scripts={package} {package}@{release}", cache_mount("/root/.npm", &self.images.builder.digest, false))
    }

    fn placed(&self, copying: &str) -> String { format!("WORKDIR {}\n{copying}", escaped(&join("/app", &self.workspace.folder))) }

    fn in_place(&self) -> Result<String, EcosystemError> {
        let (root, released) = (&self.workspace.root, self.reached(true)?);
        let whole = released.contains(root).then(|| copy("build", &in_repository(root), &join("/app", root)));
        let copied = released.into_iter().chain([MANIFEST, "node_modules"].map(|name| join(root, name))).collect::<Vec<_>>();
        Ok(self.placed(&whole.unwrap_or_else(|| gather("build", &in_repository(""), &copied, "/app"))))
    }

    fn inputs(self, package_manager: Option<Version>, steps: Steps) -> Result<BuildInputs, EcosystemError> {
        let Workspace { root, held, .. } = self.workspace;
        let is_early = |path: &Path| is_vendored(path) || is_input(path) && path.parent() == Some(Path::new(""));
        let early = held.keys().filter(|path| Path::new(path).strip_prefix(root).is_ok_and(is_early)).cloned();
        let stated = self.members.iter().flat_map(|(at, manifest)| manifest.stated(false).map(move |(_, stated)| (at, stated)));
        let local =
            stated.filter_map(|(at, stated)| Some(join_within(at, stated.strip_prefix("file:").or_else(|| stated.strip_prefix("portal:")).or_else(|| stated.starts_with('.').then_some(stated))?)));
        let local = local.collect::<Result<Vec<_>, _>>()?.into_iter().filter(|path| !self.members.contains_key(path));
        let (files, sources) = (iter::chain(early, local).collect(), self.reached(false)?);
        let manifests = self.members.into_keys().filter(|at| at != root).map(|at| join(&at, MANIFEST)).collect();
        Ok(BuildInputs { root: root.clone(), files, manifests, sources, images: self.images, package_manager, steps, .. })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_source(path: &Path) -> bool { matches!(path.extension().and_then(OsStr::to_str), Some("json" | "jsonc" | "ts" | "mts" | "cts" | "tsx" | "js" | "mjs" | "cjs" | "jsx")) }

fn is_vendored(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "patch" || extension == "cjs" && path.iter().any(|folder| folder == ".yarn")) }

pub(super) fn is_input(path: &Path) -> bool {
    is_vendored(path) || path.file_name().and_then(OsStr::to_str).is_some_and(|name| LOCKS.contains(&name) || CONFIGURATION.iter().any(|stated| name.starts_with(stated)))
}

pub(super) fn read(application: &Application, workspace: &Workspace<'_>) -> Result<BuildInputs, EcosystemError> {
    let (lockfile, locked) = workspace.lock(&LOCKS)?;
    let read = match PackageManager::writing(lockfile) {
        PackageManager::Pnpm => pnpm::read,
        PackageManager::Bun => bun::read,
        PackageManager::Yarn => yarn::read,
        PackageManager::Npm => npm::read,
    };
    read(application, workspace, &join(&workspace.root, lockfile), locked)
}
