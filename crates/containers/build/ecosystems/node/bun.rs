use std::borrow::Cow;
use std::collections::BTreeMap;

use itertools::Itertools;
use jsonc_parser::ParseOptions;
use nodejs_semver::Version;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_with::{Map, serde_as};

use crate::definition::{Steps, copy};
use crate::ecosystems::node::{Graph, Node, Project};
use crate::ecosystems::{BuildInputs, EcosystemError, in_repository, join_within};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LOCK: &str = "bun.lock";
const PROGRAM: &str = "/usr/local/lib/node_modules/bun";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Lock {
    workspaces: BTreeMap<String, Member>,
    #[serde(default)]
    packages: BTreeMap<String, Vec<Field>>,
    #[serde(default)]
    patched_dependencies: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Member {
    name: Option<String>,
    dependencies: BTreeMap<String, String>,
    dev_dependencies: BTreeMap<String, String>,
    optional_dependencies: BTreeMap<String, String>,
    peer_dependencies: BTreeMap<String, String>,
}

impl Member {
    fn stated(&self) -> impl Iterator<Item = (&String, &String)> { [&self.dependencies, &self.dev_dependencies, &self.optional_dependencies, &self.peer_dependencies].into_iter().flatten() }
}

#[serde_as]
#[derive(Deserialize)]
#[serde(untagged)]
enum Field {
    Text(String),
    Package {
        #[serde(default)]
        #[serde_as(as = "Map<_, _>")]
        dependencies: Vec<(String, IgnoredAny)>,
    },
    Other(IgnoredAny),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(project: Project<'_>) -> Result<BuildInputs, EcosystemError> {
    let root = &project.workspace.root;
    let text = str::from_utf8(project.locked).map_err(EcosystemError::malformed(&*project.lockfile))?;
    let Lock { workspaces, packages, patched_dependencies } = jsonc_parser::parse_to_serde_value(text, &ParseOptions::default()).map_err(EcosystemError::malformed(&*project.lockfile))?;
    let member = |fields: &Vec<Field>| match fields.first()? {
        Field::Text(resolution) => Some(join_within(root, resolution.split_once("@workspace:")?.1).map(Node::Folder)),
        Field::Package { .. } | Field::Other(_) => None,
    };
    let links = workspaces.iter().map(|(at, stated)| {
        let at = join_within(root, at)?;
        let own = |name: &str| packages.get(&format!("{}/{name}", stated.name.as_deref()?));
        let linked = stated.stated().filter_map(|(name, range)| match range.strip_prefix("link:") {
            Some(path) => Some(join_within(&at, path).map(Node::Folder)),
            None => member(own(name).or_else(|| packages.get(name))?),
        });
        Ok((Node::Folder(at.clone()), linked.collect::<Result<Vec<_>, _>>()?))
    });
    let links = links.collect::<Result<BTreeMap<_, _>, EcosystemError>>()?;
    let named = packages.values().flatten().flat_map(|field| match field {
        Field::Package { dependencies } => dependencies.as_slice(),
        Field::Text(_) | Field::Other(_) => &[],
    });
    let shared = named.filter_map(|(name, _)| member(packages.get(name)?)).collect::<Result<Vec<_>, _>>()?;
    let above = Node::Folder(root.clone());
    let shared = [links.get(&above).cloned().unwrap_or_default(), shared].concat();
    let local = workspaces
        .iter()
        .flat_map(|(at, stated)| stated.stated().map(move |(_, range)| (at, range)))
        .filter_map(|(at, range)| Some((at, range.strip_prefix("file:").or_else(|| range.starts_with('.').then_some(range.as_str()))?)));
    let local = local.map(|(at, path)| join_within(&join_within(root, at)?, path)).collect::<Result<_, EcosystemError>>()?;
    let files = patched_dependencies.into_values().map(|path| join_within(root, path)).collect::<Result<_, _>>()?;
    let graph = Graph { links: links.into_iter().chain([(above, shared)]).collect(), local, files };
    let sources = graph.sources(project.workspace)?;
    let release = project.release("bun", None)?;
    let folders = sources.iter().filter_map(|at| project.within(at)).map(|at| shlex::try_quote(&format!("./{at}")).map(Cow::into_owned)).collect::<Result<Vec<_>, _>>()?;
    let selected = folders.iter().format_with("", |folder, out| out(&format_args!(" --filter {folder}"))).to_string();
    let package = if release < Version::from((1, 4, 0)) {
        format!("find . -name node_modules -prune -exec rm -rf {{}} + && bun install --production --frozen-lockfile{selected}")
    } else {
        "bun prune --production".to_owned()
    };
    let steps = Steps {
        prelude: Some(format!("{} && node {PROGRAM}/install.js", project.installed("bun", &release))),
        prepare: Some(format!("bun install --frozen-lockfile --filter ./{selected}")),
        stores: &["/root/.bun/install/cache"],
        build: project.application.custom().unwrap_or_else(|| format!("bun run --if-present{selected} build")),
        package: Some(package),
        output: in_repository(&project.workspace.folder),
        runtime: format!("{}\n{}", copy("build", &format!("{PROGRAM}/bin/bun.exe"), "/usr/local/bin/bun"), project.in_place()),
        ..
    };
    Ok(project.inputs(graph, sources, Some(release), steps))
}
