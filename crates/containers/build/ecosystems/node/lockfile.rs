use std::{collections::BTreeMap, io, path::Path};

use jsonc_parser::ParseOptions;
use serde::Deserialize;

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

#[derive(Default, Deserialize)]
#[serde(default)]
struct PnpmLockfile {
    #[serde(alias = "importers")]
    projects: BTreeMap<String, Importer>,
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

#[derive(Deserialize)]
#[serde(untagged)]
enum Installed {
    Detailed { version: Option<String>, specifier: Option<String> },
    Direct(String),
}

impl Installed {
    fn resolution(&self) -> Option<&str> {
        match self {
            Self::Detailed { version, specifier } => version.as_deref().or(specifier.as_deref()),
            Self::Direct(version) => Some(version),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct YarnEntry {
    resolution: String,
}

pub(super) struct Lockfile {
    pub(super) members: Vec<String>,
    pub(super) names: BTreeMap<String, String> = BTreeMap::new(),
    pub(super) overrides: BTreeMap<String, String> = BTreeMap::new(),
    pub(super) manager_version: Option<String> = None,
    pub(super) locations: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new(),
}

impl Lockfile {
    pub(super) fn read(lock: &Marker<'_, PackageManager>) -> Result<Self, EcosystemError> {
        Ok(match lock.tool {
            PackageManager::Pnpm => {
                let mut documents = lock.read(|text| serde_saphyr::from_multiple_with_options::<PnpmLockfile>(text, serde_saphyr::options! { budget: None }))?;
                let PnpmLockfile { projects, overrides } = documents.pop().unwrap_or_default();
                let root = documents.first().and_then(|first| first.projects.get(".")).or_else(|| projects.get("."));
                let manager_version = root.and_then(|importer| importer.package_manager_dependencies.get("pnpm")?.resolution()).map(str::to_owned);
                let names = projects.iter().filter_map(|(path, importer)| Some((path.clone(), importer.name.clone()?))).collect();
                let locations = projects
                    .iter()
                    .filter_map(|(path, project)| {
                        let dependencies = [&project.dependencies, &project.dev_dependencies, &project.optional_dependencies].into_iter().flatten();
                        let local = dependencies
                            .filter_map(|(name, item)| {
                                let resolution = item.resolution()?;
                                let (scheme, _) = resolution.split_once(':')?;
                                matches!(scheme, "link" | "file" | "workspace").then(|| (name.clone(), resolution.to_owned()))
                            })
                            .collect::<BTreeMap<_, _>>();
                        (!local.is_empty()).then(|| (path.clone(), local))
                    })
                    .collect();
                Self { members: projects.into_keys().collect(), names, overrides, manager_version, locations }
            }
            PackageManager::Bun => {
                let BunLockfile { workspaces } = lock.read(|text| jsonc_parser::parse_to_serde_value(text, &ParseOptions::default()))?;
                let names = workspaces.iter().filter_map(|(path, workspace)| Some((path.clone(), workspace.name.clone()?))).collect();
                Self { members: workspaces.into_keys().collect(), names, .. }
            }
            PackageManager::Yarn => {
                let refusal = "Yarn 1 wrote it, which is out of support. Run `yarn set version stable` and `yarn install`";
                lock.read(|text| (!text.starts_with("# THIS IS AN AUTOGENERATED FILE")).ok_or(refusal))?;
                let entries = lock.read(|text| serde_saphyr::from_str_with_options::<BTreeMap<String, YarnEntry>>(text, serde_saphyr::options! { budget: None }))?;
                let names = entries.values().filter_map(|entry| entry.resolution.split_once("@workspace:")).map(|(name, at)| (at.to_owned(), name.to_owned())).collect::<BTreeMap<_, _>>();
                Self { members: names.keys().cloned().collect(), names, .. }
            }
            PackageManager::Npm => {
                let NpmLockfile { packages } = decode(lock.path, lock.text.as_bytes())?;
                let names =
                    packages.iter().filter(|(_, package)| package.link).filter_map(|(path, package)| Some((package.resolved.clone()?, path.strip_prefix("node_modules/")?.to_owned()))).collect();
                let members = packages.into_keys().filter(|at| !Path::new(at).iter().any(|folder| folder == "node_modules")).collect();
                Self { members, names, .. }
            }
        })
    }
}
