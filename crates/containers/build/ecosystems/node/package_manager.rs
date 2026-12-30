use core::iter;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::{env, io};

use itertools::Itertools;

use super::Workspace;
use crate::ecosystems::{EcosystemError, in_repository, join, uncontested};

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

    pub(super) const fn is_part_of_node(self) -> bool {
        match self {
            Self::Npm => true,
            Self::Pnpm | Self::Bun | Self::Yarn => false,
        }
    }

    // --- [INSTALLS]

    #[must_use]
    pub const fn frozen_install(self) -> &'static [&'static str] {
        match self {
            Self::Pnpm | Self::Bun => &["install", "--frozen-lockfile"],
            Self::Yarn => &["install", "--immutable"],
            Self::Npm => &["ci"],
        }
    }

    pub(super) const fn installs_root(self) -> bool {
        match self {
            Self::Pnpm => false,
            Self::Bun | Self::Yarn | Self::Npm => true,
        }
    }

    #[must_use]
    pub fn install_state(folders: &[&Path]) -> Vec<PathBuf> {
        const WRITTEN_LAST: [&str; 5] = ["node_modules/.package-lock.json", "node_modules/.modules.yaml", ".yarn/install-state.gz", ".yarn/ignore/install", "node_modules/.yarn-integrity"];
        const LINKED_INTO: [&str; 2] = ["node_modules", "node_modules/.bun"];
        let workspace = folders.iter().rposition(|folder| fs_err::exists(folder.join("bun.lock")).unwrap_or_default()).and_then(|root| folders.get(..=root)).unwrap_or_default();
        let named = iter::chain(folders.iter().cartesian_product(WRITTEN_LAST), workspace.iter().cartesian_product(LINKED_INTO));
        named.map(|(folder, name)| folder.join(name)).collect()
    }

    #[must_use]
    pub fn install_locks(folders: &[&Path]) -> Vec<PathBuf> {
        let is_nested = env::var_os("YARN_INSTALL_LOCK_HOLDER").is_some();
        let locks = iter::chain(["node_modules"], (!is_nested).then_some(".yarn/ignore/install.lock"));
        locks.cartesian_product(folders).map(|(name, folder)| folder.join(name)).collect()
    }
}

// --- [COMMANDS]

pub(super) enum Packaging {
    Prune(String),
    Deploy { command: String, folder: &'static str },
}

pub(super) struct Commands {
    pub(super) package: &'static str,
    pub(super) environment: Vec<(&'static str, String)> = Vec::new(),
    pub(super) downloads: &'static [&'static str],
    pub(super) install: String,
    pub(super) link: String,
    pub(super) packaging: Packaging,
    pub(super) runtime: Option<&'static str> = None,
}

impl Commands {
    pub(super) fn new(workspace: &Workspace<'_>) -> Result<Self, EcosystemError> {
        let Workspace { project, lockfile, reached, .. } = workspace;
        let manager = lockfile.manager;
        let frozen = format!("{manager} {}", manager.frozen_install().join(" "));
        let quoted = |text: &str| shlex::try_quote(text).map(Cow::into_owned);
        let app = format!("./{}", project.member().unwrap_or_default());
        Ok(match manager {
            PackageManager::Pnpm => {
                let app = quoted(&format!("{{{app}}}"))?;
                let root = lockfile.root().map_or_default(|_| "--filter '{.}...' ");
                let install = format!("{frozen} {root}--filter {app}...");
                Self {
                    package: "pnpm",
                    environment: vec![
                        ("PNPM_CONFIG_NPMRC_AUTH_FILE", join(&in_repository(&project.root), ".npmrc")),
                        ("PNPM_CONFIG_PM_ON_FAIL", "ignore".to_owned()),
                        ("PNPM_CONFIG_VIRTUAL_STORE_TYPE", "project".to_owned()),
                    ],
                    downloads: &["/root/.local/share/pnpm/store", "/root/.npm"],
                    install: install.clone(),
                    link: format!("{install} --prefer-offline --config.optimistic-repeat-install=false"),
                    packaging: match project.member() {
                        None => Packaging::Prune("pnpm prune --prod --ignore-scripts --config.confirm-modules-purge=false".to_owned()),
                        Some(_) => Packaging::Deploy { command: format!("pnpm --filter {app} --prod --config.deploy-all-files=true deploy /out --prefer-offline"), folder: "/out" },
                    },
                    ..
                }
            }
            PackageManager::Bun => {
                let member = project.member().map(|_| quoted(&app)).transpose()?.map_or_default(|app| format!(" --filter {app}..."));
                let install = format!("{frozen} --filter ./...{member}");
                let links = reached.iter().filter_map(|package| package.name()).map(|name| Ok(format!(" node_modules/{}", quoted(name)?))).collect::<Result<String, EcosystemError>>()?;
                Self {
                    package: "bun",
                    downloads: &["/root/.bun/install/cache", "/root/.npm"],
                    install: install.clone(),
                    link: format!("rm -f{links} && {install}"),
                    packaging: Packaging::Prune("bun prune --production".to_owned()),
                    runtime: Some("/usr/local/bin/bun"),
                    ..
                }
            }
            PackageManager::Yarn => {
                let name = |folder: &str| Ok::<_, EcosystemError>(quoted(lockfile.name(folder).ok_or_else(|| project.unlisted())?)?);
                let app = name(&project.path)?;
                let link = format!("yarn workspaces focus {} {app}", name(&project.root)?);
                Self {
                    package: "@yarnpkg/cli-dist",
                    environment: [("YARN_ENABLE_GLOBAL_CACHE", "1"), ("YARN_ENABLE_TELEMETRY", "0"), ("YARN_NODE_LINKER", "node-modules")].map(|(name, value)| (name, value.to_owned())).into(),
                    downloads: &["/root/.yarn/berry", "/root/.npm"],
                    install: format!("{frozen} --mode=skip-build && {link}"),
                    link,
                    packaging: Packaging::Prune(format!("yarn workspaces focus --production {app}")),
                    ..
                }
            }
            PackageManager::Npm => {
                let member = project.member().map(|_| quoted(&app)).transpose()?.map_or_default(|app| format!(" --workspace {app}"));
                let selected = format!("--no-audit --no-fund --include-workspace-root{member}");
                Self {
                    package: "npm",
                    downloads: &["/root/.npm"],
                    install: format!("{frozen} {selected}"),
                    link: format!("npm install --prefer-offline --no-save {selected}"),
                    packaging: Packaging::Prune(format!("npm prune --omit=dev --ignore-scripts {selected}")),
                    ..
                }
            }
        })
    }
}
