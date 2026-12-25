use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::Itertools;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_with::{Map, serde_as};

use crate::definition::Steps;
use crate::ecosystems::node::{Graph, Node, Project};
use crate::ecosystems::{BuildInputs, EcosystemError, decode, in_repository, join, join_within};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LOCK: &str = "package-lock.json";
pub(super) const SHRINKWRAP: &str = "npm-shrinkwrap.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Lock {
    packages: BTreeMap<String, Entry>,
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Entry {
    resolved: Option<String>,
    link: bool,
    patched: Option<Patch>,
    #[serde_as(as = "Map<_, _>")]
    dependencies: Vec<(String, IgnoredAny)>,
    #[serde_as(as = "Map<_, _>")]
    dev_dependencies: Vec<(String, IgnoredAny)>,
    #[serde_as(as = "Map<_, _>")]
    optional_dependencies: Vec<(String, IgnoredAny)>,
    #[serde_as(as = "Map<_, _>")]
    peer_dependencies: Vec<(String, IgnoredAny)>,
}

#[derive(Deserialize)]
struct Patch {
    path: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(project: Project<'_>) -> Result<BuildInputs, EcosystemError> {
    let root = &project.workspace.root;
    let Lock { packages } = decode(&project.lockfile, project.locked)?;
    let node = |key: &str| if Path::new(key).iter().any(|part| part == "node_modules") { Ok(Node::Package(key.to_owned())) } else { join_within(root, key).map(Node::Folder) };
    let installed = |from: &str, name: &str| {
        let above = Path::new(from).ancestors().filter_map(Path::to_str);
        let (key, entry) = above.map(|at| join(&join(at, "node_modules"), name)).find_map(|key| packages.get_key_value(&key))?;
        Some(node(entry.resolved.as_deref().filter(|_| entry.link).unwrap_or(key)))
    };
    let links = packages.iter().filter(|(_, entry)| !entry.link).map(|(key, entry)| {
        let stated = [&entry.dependencies, &entry.dev_dependencies, &entry.optional_dependencies, &entry.peer_dependencies].into_iter().flatten();
        Ok((node(key)?, stated.filter_map(|(name, _)| installed(key, name)).collect::<Result<_, _>>()?))
    });
    let links = links.collect::<Result<_, EcosystemError>>()?;
    let local = packages.values().filter_map(|entry| entry.resolved.as_deref()?.strip_prefix("file:")).map(|path| join_within(root, path)).collect::<Result<_, _>>()?;
    let files = packages.values().filter_map(|entry| entry.patched.as_ref()).map(|patch| join_within(root, &patch.path)).collect::<Result<_, _>>()?;
    let graph = Graph { links, local, files };
    let sources = graph.sources(project.workspace)?;
    let manager = project.release("npm", None).ok();
    let steps = steps(&project, &graph, &sources)?;
    let prelude = manager.as_ref().map(|release| project.installed("npm", release));
    Ok(project.inputs(graph, sources, manager, Steps { prelude, ..steps }))
}

fn steps(project: &Project<'_>, graph: &Graph, sources: &BTreeSet<String>) -> Result<Steps, EcosystemError> {
    let member = &project.workspace.member;
    let ordered = sources.iter().map(|at| Ok((graph.reached([Node::Folder(at.clone())])?.len(), at))).collect::<Result<BTreeSet<_>, EcosystemError>>()?;
    let folders = ordered.into_iter().filter_map(|(_, at)| project.within(at)).map(|at| shlex::try_quote(if at.is_empty() { "." } else { at })).collect::<Result<Vec<_>, _>>()?;
    let selected = if member.is_empty() { String::new() } else { folders.iter().format_with("", |folder, out| out(&format_args!(" --workspace {folder}"))).to_string() };
    let build = folders.iter().map(|folder| format!("npm --prefix {folder} run --if-present build")).join(" && ");
    Ok(Steps {
        install: Some(format!("npm ci --prefer-offline --no-audit --no-fund --ignore-scripts --include-workspace-root{selected}")),
        prepare: Some(r#"npm rebuild && for script in preinstall install postinstall prepublish prepare; do npm run --if-present "$script" || exit; done"#.to_owned()),
        stores: &["/root/.npm"],
        build: project.application.custom().or(Some(build)),
        package: Some(format!("npm prune --omit=dev --ignore-scripts --no-audit --no-fund --include-workspace-root{selected}")),
        output: in_repository(&project.workspace.folder),
        runtime: project.in_place(),
        ..
    })
}
