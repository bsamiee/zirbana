use core::iter;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::{env, io};

use itertools::Itertools;

use super::Workspace;
use crate::dockerfile::{FileCopy, Instruction};
use crate::ecosystems::recipe::from_build;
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

    // --- [INSTALLS]

    pub const fn frozen_install(self) -> &'static [&'static str] {
        match self {
            Self::Pnpm | Self::Bun => &["install", "--frozen-lockfile"],
            Self::Yarn => &["install", "--immutable"],
            Self::Npm => &["ci"],
        }
    }

    pub fn install_state(folders: &[&Path]) -> Vec<PathBuf> {
        const WRITTEN_LAST: [&str; 5] = ["node_modules/.package-lock.json", "node_modules/.modules.yaml", ".yarn/install-state.gz", ".yarn/ignore/install", "node_modules/.yarn-integrity"];
        const LINKED_INTO: [&str; 2] = ["node_modules", "node_modules/.bun"];
        let workspace = folders.iter().rposition(|folder| fs_err::exists(folder.join("bun.lock")).unwrap_or_default()).and_then(|root| folders.get(..=root)).unwrap_or_default();
        let named = iter::chain(folders.iter().cartesian_product(WRITTEN_LAST), workspace.iter().cartesian_product(LINKED_INTO));
        named.map(|(folder, name)| folder.join(name)).collect()
    }

    pub fn install_locks(folders: &[&Path]) -> Vec<PathBuf> {
        let is_nested = env::var_os("YARN_INSTALL_LOCK_HOLDER").is_some();
        let locks = iter::chain(["node_modules"], (!is_nested).then_some(".yarn/ignore/install.lock"));
        locks.cartesian_product(folders).map(|(name, folder)| folder.join(name)).collect()
    }
}

// --- [COMMANDS]

pub(super) struct Commands {
    pub(super) package: &'static str,
    pub(super) environment: Option<Instruction>,
    pub(super) downloads: &'static [&'static str],
    pub(super) install: String,
    pub(super) link: String,
    pub(super) packaging: String,
    pub(super) files: Vec<FileCopy>,
}

impl Commands {
    pub(super) fn new(workspace: &Workspace<'_>) -> Result<Self, EcosystemError> {
        let Workspace { project, lockfile, reached, .. } = workspace;
        let manager = lockfile.manager;
        let frozen = format!("{manager} {}", manager.frozen_install().join(" "));
        let quoted = |text: &str| shlex::try_quote(text).map(Cow::into_owned);
        let app = format!("./{}", project.member().unwrap_or_default());
        let pruned = |command: String| (format!("mkdir -p node_modules && {command}"), vec![workspace.released()]);
        Ok(match manager {
            PackageManager::Pnpm => {
                let app = quoted(&format!("{{{app}}}"))?;
                let root = lockfile.root.as_ref().map_or_default(|_| "--filter '{.}...' ");
                let install = format!("{frozen} {root}--filter {app}...");
                let (packaging, files) = match project.member() {
                    None => pruned("pnpm prune --prod --ignore-scripts --config.confirm-modules-purge=false".to_owned()),
                    Some(_) => {
                        let deployed = from_build("/out", &in_repository(&project.path));
                        (format!("pnpm --filter {app} --prod --config.deploy-all-files=true deploy /out --prefer-offline"), vec![deployed])
                    }
                };
                Self {
                    package: "pnpm",
                    environment: Some(Instruction::environment([
                        ("PNPM_CONFIG_NPMRC_AUTH_FILE", join(&in_repository(&project.root), ".npmrc").as_str()),
                        ("PNPM_CONFIG_PM_ON_FAIL", "ignore"),
                        ("PNPM_CONFIG_VIRTUAL_STORE_TYPE", "project"),
                    ])),
                    downloads: &["/root/.local/share/pnpm/store", "/root/.npm"],
                    install: install.clone(),
                    link: format!("{install} --prefer-offline --config.optimistic-repeat-install=false"),
                    packaging,
                    files,
                }
            }
            PackageManager::Bun => {
                let member = project.member().map(|_| quoted(&app)).transpose()?.map_or_default(|app| format!(" --filter {app}..."));
                let install = format!("{frozen} --filter ./...{member}");
                let links = reached.iter().filter_map(|package| package.name()).map(|name| Ok(format!(" node_modules/{}", quoted(name)?))).collect::<Result<String, EcosystemError>>()?;
                let (packaging, files) = pruned("bun prune --production".to_owned());
                Self {
                    package: "bun",
                    environment: None,
                    downloads: &["/root/.bun/install/cache", "/root/.npm"],
                    install: install.clone(),
                    link: format!("rm -f{links} && {install}"),
                    packaging,
                    files: files.into_iter().chain([from_build("/usr/local/bin/bun", "/usr/local/bin/bun")]).collect(),
                }
            }
            PackageManager::Yarn => {
                let name = |folder: &str| Ok::<_, EcosystemError>(quoted(lockfile.name(folder).ok_or_else(|| project.unlisted())?)?);
                let app = name(&project.path)?;
                let link = format!("yarn workspaces focus {} {app}", name(&project.root)?);
                let (packaging, files) = pruned(format!("yarn workspaces focus --production {app}"));
                Self {
                    package: "@yarnpkg/cli-dist",
                    environment: Some(Instruction::environment([("YARN_ENABLE_GLOBAL_CACHE", "1"), ("YARN_ENABLE_TELEMETRY", "0"), ("YARN_NODE_LINKER", "node-modules")])),
                    downloads: &["/root/.yarn/berry", "/root/.npm"],
                    install: format!("{frozen} --mode=skip-build && {link}"),
                    link,
                    packaging,
                    files,
                }
            }
            PackageManager::Npm => {
                let member = project.member().map(|_| quoted(&app)).transpose()?.map_or_default(|app| format!(" --workspace {app}"));
                let selected = format!("--no-audit --no-fund --include-workspace-root{member}");
                let (packaging, files) = pruned(format!("npm prune --omit=dev --ignore-scripts {selected}"));
                Self {
                    package: "npm",
                    environment: None,
                    downloads: &["/root/.npm"],
                    install: format!("{frozen} {selected}"),
                    link: format!("npm install --prefer-offline --no-save {selected}"),
                    packaging,
                    files,
                }
            }
        })
    }
}
