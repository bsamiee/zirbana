use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;

use itertools::Itertools;
use serde::Deserialize;
use serde_with::{As, FromInto, MapSkipError, PickFirst, Same};

use super::Workspace;
use super::package_manager::PackageManager;
use crate::ecosystems::{EcosystemError, Project, closure, join, join_within};

// --- [MODULES] -------------------------------------------------------------------------

mod bun;
mod npm;
mod pnpm;
mod yarn;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DEPENDENCIES]

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Group {
    Production,
    Development,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Reference {
    specifier: Option<String>,
    version: Option<String>,
    #[serde(with = "As::<MapSkipError<Same, Same>>")]
    with: BTreeMap<String, String>,
}

impl Reference {
    fn resolved(&self) -> Option<&str> { self.version.as_deref().or(self.specifier.as_deref()) }
}

impl From<String> for Reference {
    fn from(specifier: String) -> Self { Self { specifier: Some(specifier), ..Self::default() } }
}

#[serde_with::apply(BTreeMap<String, Reference> => #[serde(with = "As::<MapSkipError<Same, PickFirst<(Same, FromInto<String>)>>>")])]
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    Member,
    Linked,
    Copied,
    Packed,
    Registry,
}

pub(super) struct Package {
    pub(super) source: Source,
    pub(super) path: String,
    pub(super) name: Option<String> = None,
    dependencies: Vec<(Group, String)> = Vec::new(),
}

impl Package {
    pub(super) fn member(&self) -> Option<&str> { (self.source == Source::Member).then_some(&*self.path) }
    pub(super) fn folder(&self) -> Option<&str> { matches!(self.source, Source::Member | Source::Linked | Source::Copied).then_some(&*self.path) }

    fn requires(&self, installed: Group) -> impl Iterator<Item = &String> { self.dependencies.iter().filter(move |(group, _)| *group <= installed).map(|(_, key)| key) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DEPENDENCIES]

impl Workspace<'_> {
    pub(super) fn name(&self, folder: &str) -> Option<&str> { self.packages.get(self.members.get(folder)?)?.name.as_deref() }

    pub(super) fn reached(&self, installed: Group) -> Vec<&Package> {
        let root = self.root.as_ref().and_then(|root| self.packages.get(self.members.get(root)?));
        self.closure(self.members.get(&self.project.path).into_iter().chain(root.into_iter().flat_map(|root| root.requires(installed))), installed)
    }

    pub(super) fn levels<'member>(&self, members: &BTreeSet<&'member str>) -> BTreeMap<usize, Vec<&'member str>> {
        let needs = |key| self.closure(iter::once(key), Group::Development).into_iter().filter_map(|package| members.get(package.member()?).copied()).collect::<BTreeSet<_>>();
        let libraries = members.iter().filter_map(|&member| Some((member, needs(self.members.get(member)?))));
        libraries.sorted_by_key(|(_, needs)| needs.len()).fold(BTreeMap::<_, Vec<_>>::new(), |mut levels, (member, needs)| {
            let level = levels.iter().rfind(|(_, built)| built.iter().any(|library| needs.contains(library))).map_or(0, |(level, _)| level + 1);
            levels.entry(level).or_default().push(member);
            levels
        })
    }

    fn closure<'lock>(&'lock self, start: impl Iterator<Item = &'lock String>, installed: Group) -> Vec<&'lock Package> {
        let required = |key: &'lock String| {
            let package = self.packages.get(key);
            let original = package.filter(|package| package.source == Source::Copied).and_then(|package| self.members.get(&package.path));
            package.into_iter().flat_map(|package| package.requires(installed)).chain(original).collect::<Vec<_>>()
        };
        closure(start, |&key| required(key), Vec::clone).into_keys().filter_map(|key| self.packages.get(key)).filter(|package| package.source != Source::Registry).collect()
    }
}

// --- [LOCKFILES]

pub(super) fn read(project: &Project<'_>, manager: PackageManager) -> Result<(Option<String>, BTreeMap<String, Package>), EcosystemError> {
    Ok(match manager {
        PackageManager::Pnpm => pnpm::read(project)?,
        PackageManager::Bun => (None, bun::read(project)?),
        PackageManager::Yarn => (None, yarn::read(project)?),
        PackageManager::Npm => (None, npm::read(project)?),
    })
}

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
