// --- [MODULES] -------------------------------------------------------------------------

mod bun;
mod npm;
mod pnpm;
mod yarn;

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;

use petgraph::data::{Element, FromElements};
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::{Dfs, EdgeFiltered, EdgeRef, Visitable, Walker};
use serde::Deserialize;
use serde_with::{As, MapSkipError, Same};

use super::package_manager::PackageManager;
use crate::ecosystems::{EcosystemError, Marker, Project, join, join_within};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DEPENDENCIES]

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Group {
    Production,
    Development,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Reference {
    Text(String),
    Resolved {
        specifier: Option<String>,
        version: Option<String>,
        #[serde(default, with = "As::<MapSkipError<Same, Same>>")]
        with: BTreeMap<String, String>,
    },
}

impl Reference {
    fn specifier(&self) -> Option<&str> {
        match self {
            Self::Text(specifier) => Some(specifier),
            Self::Resolved { specifier, .. } => specifier.as_deref(),
        }
    }

    fn version(&self) -> Option<&str> { if let Self::Resolved { version, .. } = self { version.as_deref() } else { None } }

    fn resolved(&self) -> Option<&str> { self.version().or(self.specifier()) }

    fn bindings(&self) -> impl Iterator<Item = (&String, &String)> { if let Self::Resolved { with, .. } = self { Some(with) } else { None }.into_iter().flatten() }
}

#[serde_with::apply(BTreeMap<String, Reference> => #[serde(with = "As::<MapSkipError<Same, Same>>")])]
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Groups {
    dependencies: BTreeMap<String, Reference>,
    dev_dependencies: BTreeMap<String, Reference>,
    optional_dependencies: BTreeMap<String, Reference>,
    peer_dependencies: BTreeMap<String, Reference>,
}

impl Groups {
    fn installed(&self) -> impl Iterator<Item = (Group, &str, &Reference)> {
        let groups = [(Group::Production, &self.dependencies), (Group::Production, &self.optional_dependencies), (Group::Development, &self.dev_dependencies)];
        groups.into_iter().flat_map(|(group, references)| references.iter().map(move |(name, reference)| (group, name.as_str(), reference)))
    }

    fn peers(&self) -> impl Iterator<Item = (Group, &str, &Reference)> { self.peer_dependencies.iter().map(|(name, reference)| (Group::Production, name.as_str(), reference)) }
}

// --- [PACKAGES]

pub(super) enum Package {
    Member { folder: String, name: Option<String> },
    Linked(String),
    Copied(String),
    Packed(String),
    Remote,
}

impl Package {
    pub(super) fn member(&self) -> Option<&str> { if let Self::Member { folder, .. } = self { Some(folder) } else { None } }

    pub(super) fn name(&self) -> Option<&str> { if let Self::Member { name, .. } = self { name.as_deref() } else { None } }

    pub(super) fn folder(&self) -> Option<&str> {
        match self {
            Self::Member { folder, .. } | Self::Linked(folder) | Self::Copied(folder) => Some(folder),
            Self::Packed(_) | Self::Remote => None,
        }
    }

    pub(super) fn path(&self) -> Option<&str> { if let Self::Packed(path) = self { Some(path) } else { self.folder() } }
}

struct Entry {
    key: String,
    package: Package,
    dependencies: Vec<(Group, String)>,
}

// --- [LOCKFILES]

pub(super) struct Lockfile {
    pub(super) manager: PackageManager,
    pub(super) release: Option<String>,
    packages: DiGraph<Package, Group>,
    application: NodeIndex,
    root: Option<NodeIndex>,
}

impl Lockfile {
    pub(super) fn read(project: &Project<'_>, include_root: bool, lock: &Marker<'_, PackageManager>) -> Result<Self, EcosystemError> {
        let (release, entries) = match lock.tool {
            PackageManager::Pnpm => pnpm::read(&project.root, lock)?,
            PackageManager::Bun => (None, bun::read(&project.root, lock)?),
            PackageManager::Yarn => (None, yarn::read(project, lock)?),
            PackageManager::Npm => (None, npm::read(&project.root, lock)?),
        };
        let keys = entries.iter().enumerate().map(|(index, entry)| (entry.key.as_str(), index)).collect::<BTreeMap<_, _>>();
        let members = entries.iter().enumerate().filter_map(|(index, entry)| Some((entry.package.member()?, index))).collect::<BTreeMap<_, _>>();
        let member = |folder: &str| members.get(folder).copied().map(NodeIndex::new);
        let application = member(&project.path).ok_or_else(|| project.unlisted())?;
        let root = member(&project.root).filter(|root| *root != application && (include_root || lock.tool.installs_root()));

        let edges = entries.iter().enumerate().flat_map(|(source, entry)| {
            let original = if let Package::Copied(folder) = &entry.package { members.get(folder.as_str()) } else { None };
            let dependencies = entry.dependencies.iter().filter_map(|(group, key)| Some((*group, keys.get(key.as_str())?)));
            dependencies.chain(original.map(|target| (Group::Production, target))).map(move |(weight, &target)| Element::Edge { source, target, weight })
        });
        let edges = edges.collect::<Vec<_>>();
        let packages = DiGraph::from_elements(entries.into_iter().map(|entry| Element::Node { weight: entry.package }).chain(edges));
        Ok(Self { manager: lock.tool, release, packages, application, root })
    }

    // --- [MEMBERS]

    pub(super) fn members(&self) -> impl Iterator<Item = &str> { self.packages.node_weights().filter_map(Package::member) }

    pub(super) fn name(&self, folder: &str) -> Option<&str> { self.packages.node_weights().find(|package| package.member() == Some(folder))?.name() }

    pub(super) fn root(&self) -> Option<&str> { self.packages.node_weight(self.root?)?.member() }

    // --- [CLOSURES]

    pub(super) fn reached(&self, groups: &[Group]) -> Vec<&Package> {
        let tools = self.root.into_iter().flat_map(|root| self.packages.edges(root)).filter(|edge| groups.contains(edge.weight())).map(|edge| edge.target());
        self.closure(iter::once(self.application).chain(tools).collect(), groups)
    }

    pub(super) fn levels<'member>(&self, members: BTreeSet<&'member str>) -> Vec<BTreeSet<&'member str>> {
        let indices = self.packages.node_indices().filter_map(|index| Some((*members.get(self.packages[index].member()?)?, index)));
        let closure = |index| self.closure(vec![index], &[Group::Production, Group::Development]).into_iter().filter_map(Package::member).collect::<BTreeSet<_>>();
        let closures = indices.map(|(member, index)| (member, closure(index))).collect::<BTreeMap<_, _>>();
        let needs = |member: &str, other: &str| closures.get(member).is_some_and(|closure| closure.contains(other));
        let waiting = |pending: &BTreeSet<&'member str>| {
            let waits = |member: &&str| pending.iter().any(|other| needs(member, other) && !needs(other, member));
            pending.iter().copied().filter(waits).collect::<BTreeSet<_>>()
        };
        iter::successors(Some(members), |pending| Some(waiting(pending))).take_while(|pending| !pending.is_empty()).map(|pending| &pending - &waiting(&pending)).collect()
    }

    fn closure(&self, start: Vec<NodeIndex>, groups: &[Group]) -> Vec<&Package> {
        let installed = EdgeFiltered::from_fn(&self.packages, |edge| groups.contains(edge.weight()));
        Dfs::from_parts(start, installed.visit_map()).iter(&installed).map(|index| &self.packages[index]).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn located(from: &str, path: &str) -> String { join_within(from, path).unwrap_or_else(|_| join(from, path)) }

fn split_name(locator: &str) -> Option<(&str, &str)> {
    let (at, separator) = locator.match_indices('@').find(|&(at, _)| at > 0)?;
    let (name, rest) = locator.split_at_checked(at)?;
    Some((name, rest.strip_prefix(separator)?))
}

fn nearest(keys: &BTreeMap<String, String>, from: &str, modules: &str, name: &str) -> Option<String> {
    let is_scope = |folder: &Path| folder.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with('@'));
    Path::new(from).ancestors().filter(|folder| !is_scope(folder)).find_map(|folder| keys.get(folder.join(modules).join(name).to_str()?)).cloned()
}
