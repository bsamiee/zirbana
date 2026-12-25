use std::collections::BTreeMap;
use std::path::Path;

use nodejs_semver::{Range, Version};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_with::{Map, OneOrMany, serde_as};

use crate::definition::{Steps, packaged};
use crate::ecosystems::node::{Graph, Node, Project, is_yaml};
use crate::ecosystems::{BuildInputs, EcosystemError, Workspace, in_repository, join, join_within, reachable_from};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LOCK: &str = "pnpm-lock.yaml";
const SETTINGS: &str = "pnpm-workspace.yaml";

// --- [TYPES] ---------------------------------------------------------------------------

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
#[serde(default, rename_all = "camelCase")]
struct Resolution {
    inject_workspace_packages: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Lock {
    settings: Resolution,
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

pub(super) fn read(project: Project<'_>) -> Result<BuildInputs, EcosystemError> {
    let Workspace { root, held, .. } = project.workspace;
    let documents = serde_saphyr::from_slice_multiple_with_options::<Lock>(project.locked, serde_saphyr::options! { budget: None }).map_err(EcosystemError::malformed(&*project.lockfile))?;
    let recorded = documents.first().and_then(|first| first.projects.get(".")?.package_manager_dependencies.get("pnpm")?.target());
    let Lock { settings: Resolution { inject_workspace_packages }, projects, packages, snapshots } = documents.last().ok_or_else(|| project.workspace.unlisted())?;
    let named = projects.iter().filter_map(|(path, stated)| Some((stated.name.as_deref()?, path.as_str()))).collect::<BTreeMap<_, _>>();
    let projects = projects.iter().map(|(path, stated)| Ok((join_within(root, path)?, stated))).collect::<Result<BTreeMap<_, _>, EcosystemError>>()?;
    let owner = |path: String| Path::new(&path).ancestors().filter_map(Path::to_str).find(|at| at != root && projects.contains_key(*at)).map(str::to_owned).unwrap_or(path);
    let links = |entry: &Entry, base: &str| {
        let resolve = |(name, target): (&str, &str)| match target.split_once(':')? {
            ("link", path) => Some(join_within(base, path)),
            ("workspace", path) if path.starts_with('.') => Some(join_within(base, path)),
            ("workspace", range) => named.get(range.rsplit_once('@').map_or(name, |(alias, _)| alias)).map(|path| join_within(root, path)),
            _ => None,
        };
        entry.linked().filter_map(resolve).map(|path| path.map(owner).map(Node::Folder)).collect::<Result<Vec<_>, _>>()
    };
    let shared = packages.values().chain(snapshots.values()).chain(projects.get(root).copied()).map(|entry| links(entry, root)).collect::<Result<Vec<_>, _>>()?.concat();
    let linked = projects.iter().map(|(at, stated)| Ok((Node::Folder(at.clone()), links(stated, at)?))).chain([Ok((Node::Folder(root.clone()), shared))]);
    let local = packages.keys().filter_map(|key| key.split_once("@file:")?.1.split('(').next()).map(|path| join_within(root, path));
    let files = reachable_from(project.workspace.present(&[SETTINGS]), |path| {
        let at = Path::new(path);
        let stated = held.get(path).filter(|_| is_yaml(at)).map(|bytes| serde_saphyr::from_slice::<Option<Settings>>(bytes).map_err(EcosystemError::malformed(path))).transpose()?.flatten();
        let files = stated.unwrap_or_default().files().filter(|file| !Path::new(file).iter().any(|part| part == "node_modules"));
        files.map(|file| join_within(at.parent().and_then(Path::to_str).unwrap_or_default(), file)).collect::<Result<Vec<_>, EcosystemError>>()
    })?;
    let graph = Graph { links: linked.collect::<Result<_, EcosystemError>>()?, local: local.collect::<Result<_, _>>()?, files };
    let sources = graph.sources(project.workspace)?;
    let release = project.release("pnpm", recorded)?;
    let steps = steps(&project, &release, *inject_workspace_packages)?;
    Ok(project.inputs(graph, sources, Some(release), steps))
}

fn steps(project: &Project<'_>, release: &Version, injected: bool) -> Result<Steps, shlex::QuoteError> {
    const OUT: &str = "/out";
    const STORE: &str = "/store";
    let Workspace { root, folder, member, held } = project.workspace;
    let since = |range: &str| Range::parse(range).is_ok_and(|range| range.satisfies(release));
    let closure = shlex::try_quote(&format!("{{./{member}}}..."))?.into_owned();
    let workspace = !member.is_empty() || held.contains_key(&join(root, SETTINGS));
    let selected = if workspace { format!(" --filter '{{.}}' --filter {closure}") } else { String::new() };
    let fetched = if since(">=12.31.0") { selected.as_str() } else { "" };
    let (package, runtime) = if workspace {
        let legacy = if !injected && since("^10 || >=11.0.0 <11.26.0 || >=12.0.0 <12.2.0") { " --legacy" } else { "" };
        (format!("pnpm --filter {} --prod --config.deploy-all-files=true deploy{legacy} {OUT}", shlex::try_quote(&format!("./{member}"))?), packaged(OUT))
    } else {
        ("pnpm prune --prod".to_owned(), packaged(&in_repository(root)))
    };
    Ok(Steps {
        lockfile_only: true,
        prelude: Some(format!("{}\nENV PNPM_CONFIG_VIRTUAL_STORE_TYPE=project", project.installed("pnpm", release))),
        install: Some(format!("pnpm fetch{fetched} --prefer-offline --store-dir {STORE}")),
        prepare: Some(format!("pnpm install{selected} --prefer-offline --frozen-lockfile --store-dir {STORE}")),
        stores: &[STORE],
        build: project.application.custom().unwrap_or_else(|| format!("pnpm --filter {closure} run --if-present build")),
        package: Some(format!("{package} --prefer-offline --store-dir {STORE}")),
        output: in_repository(folder),
        runtime,
        ..
    })
}
