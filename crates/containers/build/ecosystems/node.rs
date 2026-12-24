use core::iter;
use std::collections::BTreeMap;
use std::path::PathBuf;

use nodejs_semver::{Range, Version};
use serde::Deserialize;
use serde::de::Error;
use serde_with::{OneOrMany, serde_as};

use crate::definition::{Steps, cache_mount, hash, packaged};
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Images, Workspace, decode, in_repository, join, join_within, reachable_from, release, text};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LOCK: &str = "pnpm-lock.yaml";
const MANIFEST: &str = "package.json";
const WORKSPACE: &str = "pnpm-workspace.yaml";
pub(super) const FILES: [&str; 8] = [MANIFEST, LOCK, WORKSPACE, ".npmrc", ".pnpmfile.cjs", ".pnpmfile.mjs", "tsconfig.json", "tsconfig.base.json"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Manifest {
    engines: Engines,
    dev_engines: DevEngines,
    package_manager: Option<String>,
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
    package_manager: Vec<Engine>,
}

#[derive(Deserialize)]
struct Engine {
    name: String,
    version: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Settings {
    patched_dependencies: BTreeMap<String, String>,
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
    Fields {
        version: Option<String>,
        specifier: Option<String>,
        #[serde(default)]
        injected: bool,
    },
}

impl Dependency {
    fn target(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Fields { version, specifier, injected } => version.as_deref().or(specifier.as_deref().filter(|_| !injected)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(application: &Application, workspace: &Workspace<'_>) -> Result<BuildInputs, EcosystemError> {
    let Workspace { root, folder, held, .. } = workspace;
    let locked = join(root, LOCK);
    let documents = serde_saphyr::from_slice_multiple::<Lock>(text(workspace.lock)).map_err(EcosystemError::malformed(&*locked))?;
    let recorded = documents.first().and_then(|first| first.projects.get(".")?.package_manager_dependencies.get("pnpm")?.target());
    let Lock { projects, packages, snapshots } = documents.last().ok_or_else(|| workspace.unlisted())?;
    let named = projects.iter().filter_map(|(path, project)| Some((project.name.as_deref()?, path.as_str()))).collect::<BTreeMap<_, _>>();
    let projects = projects.iter().map(|(path, project)| Ok((join_within(root, path)?, project))).collect::<Result<BTreeMap<_, _>, EcosystemError>>()?;
    projects.contains_key(folder).ok_or_else(|| workspace.unlisted())?;
    let links = |entry: &Entry, base: &str| {
        let resolve = |(name, target): (&str, &str)| match target.split_once(':') {
            Some(("link", path)) => join_within(base, path).map(Some),
            Some(("workspace", path)) if path.starts_with('.') => join_within(base, path).map(Some),
            Some(("workspace", range)) => {
                let name = range.rsplit_once('@').map_or(name, |(alias, _)| alias);
                let path = named.get(name).ok_or_else(|| EcosystemError::malformed(&*locked)(serde_saphyr::Error::custom(format_args!("no project is named {name}"))))?;
                join_within(root, path).map(Some)
            }
            _ => Ok(None),
        };
        entry.linked().map(resolve).filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()
    };
    let shared = iter::chain(packages.values(), snapshots.values()).map(|entry| links(entry, root)).collect::<Result<Vec<_>, _>>()?.concat();
    let sources = reachable_from(iter::chain([folder.clone()], shared), |at| projects.get(at).map_or_else(|| Ok(Vec::new()), |project| links(project, at)))?;
    let local = packages.keys().filter_map(|key| key.split_once("@file:")?.1.split('(').next()).map(|path| join_within(root, path)).collect::<Result<Vec<_>, _>>()?;
    let (copied, archives): (Vec<_>, Vec<_>) = local.into_iter().partition(|path| held.contains_key(&join(path, MANIFEST)));
    let settings = held.get(&join(root, WORKSPACE)).map(|bytes| serde_saphyr::from_slice::<Option<Settings>>(bytes).map_err(EcosystemError::malformed(WORKSPACE))).transpose()?.flatten();
    let patches = settings.unwrap_or_default().patched_dependencies.into_values().map(|path| join_within(root, &path)).collect::<Result<Vec<_>, _>>()?;
    let members = projects.keys().filter(|at| *at != root && !copied.contains(at)).map(|at| join(at, MANIFEST)).collect::<Vec<_>>();
    let files = workspace.present(&FILES).into_iter().chain(copied.iter().map(|at| join(at, MANIFEST))).chain(archives).chain(patches).collect();
    let images = images(application, workspace, recorded)?;
    let steps = steps(application, workspace, &images)?;
    Ok(BuildInputs { root: root.clone(), files, manifests: iter::chain(members, copied).collect(), sources, images, steps, .. })
}

fn images(application: &Application, workspace: &Workspace<'_>, recorded: Option<&str>) -> Result<Images, EcosystemError> {
    const NODE: [&str; 4] = [IMAGES.node_27, IMAGES.node_26, IMAGES.node_24, IMAGES.node_22];
    let exact = |version: &str| version.split('+').next()?.parse::<Version>().ok();
    let manifest = |folder: &str| {
        let path = join(folder, MANIFEST);
        let stated = workspace.held.get(&path).map(|bytes| decode::<Manifest>(&path, bytes)).transpose()?.unwrap_or_default();
        Ok::<_, EcosystemError>((PathBuf::from(path), stated))
    };
    let ((root, stated), (member, own)) = (manifest(&workspace.root)?, manifest(&workspace.folder)?);
    let engine = own.engines.node.map(|range| (member, range)).or_else(|| Some((root.clone(), stated.engines.node?)));
    let images = application.images(|| {
        let [newest, ..] = NODE;
        let Some((path, range)) = engine else { return Ok([newest, newest]) };
        let satisfying = NODE.into_iter().find(|image| release::<Version>(image).is_some_and(|held| range.satisfies(&held)));
        satisfying.map(|image| [image, image]).ok_or_else(|| EcosystemError::Unsatisfied { path, tool: "Node", range: Box::new(range) })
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
    Ok(Images { package_manager: Some(manager), ..images })
}

fn steps(application: &Application, workspace: &Workspace<'_>, images: &Images) -> Result<Steps, shlex::QuoteError> {
    const OUT: &str = "/out";
    const STORE: &str = "/store";
    let Workspace { root, folder, member, held, .. } = workspace;
    let filter = shlex::try_quote(&format!("./{member}"))?.into_owned();
    let standalone = member.is_empty() && !held.contains_key(&join(root, WORKSPACE));
    let package = if standalone { "pnpm prune --prod".to_owned() } else { format!("pnpm --filter {filter} --prod deploy {OUT}") };
    let prelude = images.package_manager.as_ref().map(|manager| {
        let mount = cache_mount("/root/.npm", &hash(images.builder.as_bytes()), false);
        format!("ENV PNPM_CONFIG_VIRTUAL_STORE_TYPE=project\nRUN {mount} npm install --global pnpm@{manager}")
    });
    Ok(Steps {
        lockfile_only: true,
        prelude,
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
