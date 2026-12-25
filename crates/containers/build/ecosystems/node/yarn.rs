use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use gix::bstr::ByteSlice;
use itertools::Itertools;
use serde::Deserialize;
use url::form_urlencoded;

use crate::definition::Steps;
use crate::ecosystems::node::{Graph, Node, Project};
use crate::ecosystems::{BuildInputs, EcosystemError, Workspace, in_repository, join, join_within};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LOCK: &str = "yarn.lock";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default)]
struct Entry {
    resolution: String,
    dependencies: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Settings {
    yarn_path: Option<String>,
    plugins: Vec<Plugin>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Plugin {
    Path(String),
    Detailed { path: String },
}

struct Locator<'text> {
    name: &'text str,
    protocol: &'text str,
    source: &'text str,
    selector: &'text str,
    parent: String,
}

impl<'text> Locator<'text> {
    fn parse(text: &'text str) -> Option<Self> {
        let (reference, binding) = text.split_once("::").unwrap_or((text, ""));
        let (name, range) = reference.split_at_checked(reference.get(1..)?.find('@')? + 1)?;
        let (protocol, rest) = range.strip_prefix('@')?.split_once(':')?;
        let (source, selector) = rest.split_once('#').unwrap_or((rest, ""));
        let bound = form_urlencoded::parse(binding.as_bytes()).find(|(key, _)| key == "locator");
        let parent = bound.and_then(|(_, parent)| Some(parent.split_once("@workspace:")?.1.to_owned())).unwrap_or_default();
        Some(Self { name, protocol, source, selector, parent })
    }

    fn at(&self, root: &str, path: &str) -> Result<String, EcosystemError> { join_within(&join(root, &self.parent), path) }

    fn folder(&self, root: &str) -> Option<Result<String, EcosystemError>> { matches!(self.protocol, "workspace" | "portal" | "link").then(|| self.at(root, self.source)) }

    fn patches(&self) -> impl Iterator<Item = &'text str> {
        let paths = self.selector.split('&').filter(move |_| self.protocol == "patch").map(|path| path.trim_start_matches("optional!"));
        paths.filter(|path| !path.is_empty() && !path.starts_with("builtin<"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(project: Project<'_>) -> Result<BuildInputs, EcosystemError> {
    let Workspace { root, folder, held, .. } = project.workspace;
    let refused = || EcosystemError::malformed(&*project.lockfile)("Yarn 1 wrote it, which is out of support. Run `yarn set version stable` and `yarn install`");
    (!project.locked.contains_str("# yarn lockfile v1")).ok_or_else(refused)?;
    let lock = serde_saphyr::from_slice_with_options::<BTreeMap<String, Entry>>(project.locked, serde_saphyr::options! { budget: None }).map_err(EcosystemError::malformed(&*project.lockfile))?;
    let descriptors =
        lock.iter().flat_map(|(keys, entry)| keys.split(", ").map(move |key| (key.split_once("::").map_or(key, |(descriptor, _)| descriptor), entry.resolution.as_str()))).collect::<BTreeMap<_, _>>();
    let locators = lock.values().filter_map(|entry| Locator::parse(&entry.resolution)).collect::<Vec<_>>();
    let members =
        locators.iter().filter(|locator| locator.protocol == "workspace").map(|locator| Ok((locator.at(root, locator.source)?, locator.name))).collect::<Result<BTreeMap<_, _>, EcosystemError>>()?;
    let named = members.iter().map(|(at, name)| (*name, at)).collect::<BTreeMap<_, _>>();
    let node = |resolution: &str| Locator::parse(resolution).and_then(|locator| locator.folder(root)).map_or_else(|| Ok(Node::Package(resolution.to_owned())), |at| at.map(Node::Folder));
    let linked = |from: &Node, name: &str, range: &str| match (range.split_once(':'), from) {
        (Some(("portal" | "link", path)), Node::Folder(at)) => Some(join_within(at, path).map(Node::Folder)),
        _ => {
            let locked = [format!("{name}@{range}"), format!("{name}@npm:{range}")].iter().find_map(|descriptor| descriptors.get(descriptor.as_str()).copied());
            locked.map_or_else(|| named.get(name).map(|&at| Ok(Node::Folder(at.clone()))), |resolution| Some(node(resolution)))
        }
    };
    let links = lock.values().map(|entry| {
        let from = node(&entry.resolution)?;
        let to = entry.dependencies.iter().filter_map(|(name, range)| linked(&from, name, range)).collect::<Result<_, _>>()?;
        Ok((from, to))
    });
    let links = links.collect::<Result<_, EcosystemError>>()?;
    let local = locators.iter().filter(|locator| matches!(locator.protocol, "file" | "exec")).map(|locator| locator.at(root, locator.source)).collect::<Result<_, _>>()?;
    let configuration = join(root, ".yarnrc.yml");
    let settings = held.get(&configuration).map(|bytes| serde_saphyr::from_slice::<Option<Settings>>(bytes).map_err(EcosystemError::malformed(configuration))).transpose()?.flatten();
    let Settings { yarn_path, plugins } = settings.unwrap_or_default();
    let program = yarn_path.map(|path| join_within(root, path)).transpose()?;
    let plugins = plugins.into_iter().map(|(Plugin::Path(path) | Plugin::Detailed { path })| join_within(root, path));
    let patches = locators.iter().flat_map(|locator| locator.patches().map(move |path| path.strip_prefix("~/").map_or_else(|| locator.at(root, path), |path| join_within(root, path))));
    let files = plugins.chain(patches).chain(program.clone().map(Ok)).collect::<Result<_, _>>()?;
    let graph = Graph { links, local, files };
    let sources = graph.sources(project.workspace)?;
    let name = |at: &String| members.get(at).map(|name| shlex::try_quote(name)).transpose();
    let application = name(folder)?.ok_or_else(|| project.workspace.unlisted())?;
    let focused = iter::once(root).chain(&sources).filter_map(|at| name(at).transpose()).collect::<Result<BTreeSet<_>, _>>()?.into_iter().join(" ");
    let release = project.release("yarn", None);
    let (installed, manager) = match program {
        Some(path) => (format!("RUN ln -sf {} /usr/local/bin/yarn", shlex::try_quote(&in_repository(&path))?), release.ok()),
        None => release.map(|release| (project.installed("@yarnpkg/cli-dist", &release), Some(release)))?,
    };
    let steps = Steps {
        prelude: Some(format!("{installed}\nENV YARN_ENABLE_GLOBAL_CACHE=1 YARN_ENABLE_TELEMETRY=0 YARN_NODE_LINKER=node-modules")),
        install: Some("yarn install --immutable --mode=skip-build".to_owned()),
        prepare: Some(format!("yarn workspaces focus {focused}")),
        stores: &["/root/.yarn/berry"],
        build: project.application.custom().unwrap_or_else(|| format!("yarn workspaces foreach --recursive --topological-dev --from {application} run build")),
        package: Some(format!("yarn workspaces focus --production {application}")),
        output: in_repository(folder),
        runtime: project.in_place(),
        ..
    };
    Ok(project.inputs(graph, sources, manager, steps))
}
