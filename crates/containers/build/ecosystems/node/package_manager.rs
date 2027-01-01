use core::iter;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::{env, io};

use itertools::Itertools;

use super::lockfile::{Group, Package};
use super::{MANIFEST, Workspace};
use crate::dockerfile::Instruction;
use crate::ecosystems::recipe::{folders_from_build, from_build};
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

pub(super) struct Commands {
    pub(super) package: &'static str,
    pub(super) store: Option<&'static str> = None,
    pub(super) environment: Option<Instruction> = None,
    pub(super) install: String,
    pub(super) link: String,
    pub(super) prune: String,
    pub(super) files: Vec<Instruction>,
}

impl Commands {
    pub(super) fn new(workspace: &Workspace<'_>) -> Result<Self, EcosystemError> {
        let Workspace { project, manager, root: installed_root, .. } = workspace;
        let quoted = |text: &str| shlex::try_quote(text).map(Cow::into_owned);
        let member = |option: &str| project.member().map(|member| Ok::<_, EcosystemError>(format!(" {option} {}", quoted(&format!("./{member}"))?))).transpose();
        let frozen = |selected: &str| format!("{manager} {} {selected}", manager.frozen_install().join(" "));
        let folders = workspace.reached(Group::Production).into_iter().filter_map(Package::folder).map(str::to_owned);
        let released = folders_from_build(&folders.chain([MANIFEST, "node_modules"].map(|name| join(&project.root, name))).collect());
        Ok(match manager {
            PackageManager::Pnpm => {
                let app = quoted(&format!("{{./{}}}", project.member().unwrap_or_default()))?;
                let root = installed_root.as_ref().map_or_default(|_| "--filter '{.}...' ");
                let install = frozen(&format!("{root}--filter {app}..."));
                let link = format!("{install} --prefer-offline --config.optimistic-repeat-install=false");
                let login = join(&in_repository(&project.root), ".npmrc");
                let (prune, files) = match project.member() {
                    None => ("pnpm prune --prod --ignore-scripts --config.confirm-modules-purge=false".to_owned(), released),
                    Some(_) => (format!("pnpm --filter {app} --prod --config.deploy-all-files=true deploy /out --prefer-offline"), from_build("/out", &in_repository(&project.path))),
                };
                Self {
                    package: "pnpm",
                    store: Some("/root/.local/share/pnpm/store"),
                    environment: Some(Instruction::environment([("PNPM_CONFIG_NPMRC_AUTH_FILE", login.as_str()), ("PNPM_CONFIG_PM_ON_FAIL", "ignore"), ("PNPM_CONFIG_VIRTUAL_STORE_TYPE", "project")])),
                    install,
                    link,
                    prune,
                    files: vec![files],
                }
            }
            PackageManager::Bun => {
                let install = frozen(&format!("--filter ./...{}", member("--filter")?.map_or_default(|app| format!("{app}..."))));
                let names = workspace.reached(Group::Development).into_iter().filter_map(|package| package.name.as_deref());
                let links = names.map(|name| Ok(format!(" node_modules/{}", quoted(name)?))).collect::<Result<String, EcosystemError>>()?;
                let files = vec![released, from_build("/usr/local/bin/bun", "/usr/local/bin/bun")];
                let link = format!("rm -f{links} && {install}");
                Self { package: "bun", store: Some("/root/.bun/install/cache"), install, link, prune: "bun prune --production".to_owned(), files, .. }
            }
            PackageManager::Yarn => {
                let name = |folder: &str| Ok::<_, EcosystemError>(quoted(workspace.name(folder).ok_or_else(|| project.unlisted())?)?);
                let app = name(&project.path)?;
                let link = format!("yarn workspaces focus {} {app}", name(&project.root)?);
                Self {
                    package: "@yarnpkg/cli-dist",
                    store: Some("/root/.yarn/berry"),
                    environment: Some(Instruction::environment([("YARN_ENABLE_GLOBAL_CACHE", "1"), ("YARN_ENABLE_TELEMETRY", "0"), ("YARN_NODE_LINKER", "node-modules")])),
                    install: format!("{} && {link}", frozen("--mode=skip-build")),
                    link,
                    prune: format!("yarn workspaces focus --production {app}"),
                    files: vec![released],
                }
            }
            PackageManager::Npm => {
                let selected = format!("--no-audit --no-fund --include-workspace-root{}", member("--workspace")?.unwrap_or_default());
                Self {
                    package: "npm",
                    install: frozen(&selected),
                    link: format!("npm install --prefer-offline --no-save {selected}"),
                    prune: format!("npm prune --omit=dev --ignore-scripts {selected}"),
                    files: vec![released],
                    ..
                }
            }
        })
    }
}
