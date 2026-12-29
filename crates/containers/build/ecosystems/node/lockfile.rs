use std::collections::{BTreeMap, BTreeSet};
use std::{io, path::Path};

use itertools::{Either, Itertools};
use jsonc_parser::ParseOptions;
use serde::{Deserialize, de::IgnoredAny};
use serde_with::{Map, serde_as};

use crate::ecosystems::{EcosystemError, Marker, decode, uncontested};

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
    pub(super) const LOCKFILES: [(&'static str, Self); 4] = [("pnpm-lock.yaml", Self::Pnpm), ("bun.lock", Self::Bun), ("yarn.lock", Self::Yarn), ("package-lock.json", Self::Npm)];

    pub fn of(folder: &Path) -> Result<Option<Self>, EcosystemError> {
        let present = Self::LOCKFILES.into_iter().filter_map(|named @ (lockfile, _)| fs_err::exists(folder.join(lockfile)).map(|exists| exists.then_some(named)).transpose());
        uncontested(folder, present.collect::<io::Result<Vec<_>>>().map_err(EcosystemError::malformed(folder.display().to_string()))?)
    }
}

#[derive(Deserialize)]
struct BunLockfile {
    workspaces: BTreeMap<String, Package>,
    #[serde(default)]
    packages: BTreeMap<String, Vec<serde_json::Value>>,
}

#[derive(Deserialize)]
struct NpmLockfile {
    packages: BTreeMap<String, Package>,
}

#[derive(Deserialize)]
struct Package {
    name: Option<String>,
    resolved: Option<String>,
    #[serde(default)]
    link: bool,
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(default)]
struct PnpmLockfile {
    #[serde(alias = "importers")]
    projects: BTreeMap<String, Importer>,
    #[serde_as(as = "Map<_, _>")]
    packages: Vec<(String, IgnoredAny)>,
    snapshots: BTreeMap<String, Importer>,
    overrides: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Importer {
    name: Option<String>,
    package_manager_dependencies: BTreeMap<String, Installed>,
    dependencies: BTreeMap<String, Installed>,
    dev_dependencies: BTreeMap<String, Installed>,
    optional_dependencies: BTreeMap<String, Installed>,
}

impl Importer {
    fn resolutions(self) -> BTreeMap<String, String> {
        [self.dependencies, self.dev_dependencies, self.optional_dependencies].into_iter().flatten().filter_map(|(name, item)| Some((name, item.resolution()?))).collect()
    }
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum Installed {
    Detailed { version: Option<String>, specifier: Option<String> },
    Direct(String),
}

impl Installed {
    fn resolution(self) -> Option<String> {
        match self {
            Self::Detailed { version, specifier } => version.or(specifier),
            Self::Direct(version) => Some(version),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct YarnEntry {
    resolution: String,
}

pub(super) enum Target {
    Workspace(String),
    External,
}

impl Target {
    fn from_locator(locator: &str) -> Self { locator.split_once("@workspace:").map_or(Self::External, |(_, path)| Self::Workspace(path.to_owned())) }
}

pub(super) enum Locations {
    Pnpm { importers: BTreeMap<String, BTreeMap<String, String>>, snapshots: BTreeMap<String, BTreeMap<String, String>> },
    Bun(BTreeMap<String, Target>),
    Yarn(BTreeMap<String, Target>),
    Npm(BTreeMap<String, Target>),
}

impl Locations {
    pub(super) fn importer(&self, at: &str) -> Option<&BTreeMap<String, String>> {
        match self {
            Self::Pnpm { importers, .. } => importers.get(at),
            Self::Bun(_) | Self::Yarn(_) | Self::Npm(_) => None,
        }
    }

    pub(super) fn snapshot(&self, name: &str, version: &str) -> Option<&BTreeMap<String, String>> {
        let Self::Pnpm { snapshots, .. } = self else { return None };
        snapshots.get(version).or_else(|| snapshots.get(&format!("{name}@{version}")))
    }

    pub(super) fn resolve(&self, at: &str, owner: &str, name: &str, specifier: &str) -> Option<&Target> {
        match self {
            Self::Pnpm { importers, .. } => importers.get(at)?.contains_key(name).then_some(&Target::External),
            Self::Bun(packages) if at == "." => packages.get(name),
            Self::Bun(packages) => packages.get(&format!("{owner}/{name}")).or_else(|| packages.get(name)),
            Self::Yarn(packages) => packages.get(&format!("{name}@npm:{specifier}")),
            Self::Npm(packages) => Path::new(at).ancestors().find_map(|parent| packages.get(parent.join("node_modules").join(name).to_str()?)),
        }
    }
}

pub(super) struct Lockfile {
    pub(super) members: Vec<String>,
    pub(super) copied: BTreeSet<String> = BTreeSet::new(),
    pub(super) names: BTreeMap<String, String> = BTreeMap::new(),
    pub(super) overrides: BTreeMap<String, String> = BTreeMap::new(),
    pub(super) manager_version: Option<String> = None,
    pub(super) locations: Locations,
}

impl Lockfile {
    pub(super) fn read(lock: &Marker<'_, PackageManager>) -> Result<Self, EcosystemError> {
        Ok(match lock.tool {
            PackageManager::Pnpm => {
                let mut documents = lock.read(|text| serde_saphyr::from_multiple_with_options::<PnpmLockfile>(text, serde_saphyr::options! { budget: None }))?;
                let PnpmLockfile { projects, packages, snapshots, overrides } = documents.pop().unwrap_or_default();
                let root = documents.first().and_then(|first| first.projects.get(".")).or_else(|| projects.get("."));
                let manager_version = root.and_then(|importer| importer.package_manager_dependencies.get("pnpm")?.clone().resolution());
                let names = projects.iter().filter_map(|(path, importer)| Some((path.clone(), importer.name.clone()?))).collect();
                let members = projects.keys().cloned().collect();
                let copied = packages.iter().filter_map(|(package, _)| package.split_once("@file:")).map(|(_, path)| path.split_once('(').map_or(path, |(path, _)| path).to_owned()).collect();
                let resolved = |(key, package): (String, Importer)| {
                    let dependencies = package.resolutions();
                    (!dependencies.is_empty()).then_some((key, dependencies))
                };
                let importers = projects.into_iter().filter_map(resolved).collect();
                let snapshots = snapshots.into_iter().filter_map(resolved).collect();
                Self { members, copied, names, overrides, manager_version, locations: Locations::Pnpm { importers, snapshots } }
            }
            PackageManager::Bun => {
                let BunLockfile { workspaces, packages } = lock.read(|text| jsonc_parser::parse_to_serde_value(text, &ParseOptions::default()))?;
                let names = workspaces.iter().filter_map(|(path, workspace)| Some((path.clone(), workspace.name.clone()?))).collect();
                let resolved = packages.into_iter().filter_map(|(name, entry)| Some((name, Target::from_locator(entry.first()?.as_str()?))));
                Self { members: workspaces.into_keys().collect(), names, locations: Locations::Bun(resolved.collect()), .. }
            }
            PackageManager::Yarn => {
                let refusal = "Yarn 1 wrote it, which is out of support. Run `yarn set version stable` and `yarn install`";
                lock.read(|text| (!text.starts_with("# THIS IS AN AUTOGENERATED FILE")).ok_or(refusal))?;
                let entries = lock.read(|text| serde_saphyr::from_str_with_options::<BTreeMap<String, YarnEntry>>(text, serde_saphyr::options! { budget: None }))?;
                let names = entries.values().filter_map(|entry| entry.resolution.split_once("@workspace:")).map(|(name, at)| (at.to_owned(), name.to_owned())).collect::<BTreeMap<_, _>>();
                let resolved = entries.iter().flat_map(|(descriptors, entry)| descriptors.split(", ").map(move |descriptor| (descriptor.to_owned(), Target::from_locator(&entry.resolution))));
                Self { members: names.keys().cloned().collect(), names, locations: Locations::Yarn(resolved.collect()), .. }
            }
            PackageManager::Npm => {
                let NpmLockfile { packages } = decode(lock.path, lock.text.as_bytes())?;
                let names =
                    packages.iter().filter(|(_, package)| package.link).filter_map(|(path, package)| Some((package.resolved.clone()?, path.strip_prefix("node_modules/")?.to_owned()))).collect();
                let (installed, members) = packages.into_iter().partition_map(|(at, package)| match package {
                    Package { link: true, resolved: Some(path), .. } => Either::Left((at, Target::Workspace(path))),
                    _ if Path::new(&at).iter().any(|folder| folder == "node_modules") => Either::Left((at, Target::External)),
                    _ => Either::Right(at),
                });
                Self { members, names, locations: Locations::Npm(installed), .. }
            }
        })
    }
}
