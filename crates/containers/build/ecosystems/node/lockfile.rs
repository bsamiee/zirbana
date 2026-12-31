// --- [MODULES] -------------------------------------------------------------------------

mod bun;
mod npm;
mod pnpm;
mod yarn;

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;

use itertools::Itertools;
use serde::Deserialize;
use serde_with::{As, FromInto, MapSkipError, PickFirst, Same};

use super::package_manager::PackageManager;
use crate::ecosystems::{EcosystemError, Marker, Project, closure, join, join_within};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DEPENDENCIES]

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Group {
    Production,
    Development,
}

impl Group {
    pub(super) const ALL: [Self; 2] = [Self::Production, Self::Development];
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
    package: Package,
    dependencies: Vec<(Group, String)>,
}

impl Entry {
    fn requires(&self, groups: &[Group]) -> impl Iterator<Item = &String> { self.dependencies.iter().filter(|(group, _)| groups.contains(group)).map(|(_, key)| key) }
}

// --- [LOCKFILES]

pub(super) struct Lockfile {
    pub(super) manager: PackageManager,
    pub(super) release: Option<String>,
    pub(super) root: Option<String>,
    application: String,
    entries: BTreeMap<String, Entry>,
    members: BTreeMap<String, String>,
}

impl Lockfile {
    pub(super) fn read(project: &Project<'_>, include_root: bool, lock: &Marker<'_, PackageManager>) -> Result<Self, EcosystemError> {
        let Project { path, root, .. } = project;
        let (release, entries) = match lock.tool {
            PackageManager::Pnpm => pnpm::read(root, lock)?,
            PackageManager::Bun => (None, bun::read(root, lock)?),
            PackageManager::Yarn => (None, yarn::read(project, lock)?),
            PackageManager::Npm => (None, npm::read(root, lock)?),
        };
        let members = entries.iter().filter_map(|(key, entry)| Some((entry.package.member()?.to_owned(), key.clone()))).collect::<BTreeMap<_, _>>();
        let application = members.get(path).cloned().ok_or_else(|| project.unlisted())?;
        let is_installed = root != path && members.contains_key(root) && (include_root || lock.tool != PackageManager::Pnpm);
        Ok(Self { manager: lock.tool, release, root: is_installed.then(|| root.clone()), application, entries, members })
    }

    pub(super) fn members(&self) -> impl Iterator<Item = &str> { self.members.keys().map(String::as_str) }

    pub(super) fn name(&self, folder: &str) -> Option<&str> { self.entries.get(self.members.get(folder)?)?.package.name() }

    // --- [CLOSURES]

    pub(super) fn reached(&self, groups: &[Group]) -> Vec<&Package> {
        let root = self.root.as_ref().and_then(|root| self.entries.get(self.members.get(root)?));
        self.closure(iter::once(&self.application).chain(root.into_iter().flat_map(|root| root.requires(groups))), groups)
    }

    pub(super) fn levels<'member>(&self, members: &BTreeSet<&'member str>) -> BTreeMap<usize, Vec<&'member str>> {
        let needs = |key| self.closure(iter::once(key), &Group::ALL).into_iter().filter_map(|package| members.get(package.member()?).copied()).collect::<BTreeSet<_>>();
        let libraries = members.iter().filter_map(|&member| Some((member, needs(self.members.get(member)?))));
        libraries.sorted_by_key(|(_, needs)| needs.len()).fold(BTreeMap::<_, Vec<_>>::new(), |mut levels, (member, needs)| {
            let level = levels.iter().rfind(|(_, built)| built.iter().any(|library| needs.contains(library))).map_or(0, |(level, _)| level + 1);
            levels.entry(level).or_default().push(member);
            levels
        })
    }

    fn closure<'lock>(&'lock self, start: impl Iterator<Item = &'lock String>, groups: &[Group]) -> Vec<&'lock Package> {
        let required = |key: &'lock String| {
            let entry = self.entries.get(key);
            let original = entry.and_then(|entry| if let Package::Copied(folder) = &entry.package { self.members.get(folder) } else { None });
            entry.into_iter().flat_map(|entry| entry.requires(groups)).chain(original).collect::<Vec<_>>()
        };
        let Ok(reached) = closure(start, |&key| Ok::<_, !>(required(key)), Vec::clone);
        reached.into_keys().filter_map(|key| Some(&self.entries.get(key)?.package)).collect()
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
