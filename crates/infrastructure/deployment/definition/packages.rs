use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::{env, io};

use itertools::Itertools;
use tokio::process::Command;
use zirbana_terminal::process::Group;

use super::Language;
use crate::accounts::credentials::DOPPLER_TOKEN;
use crate::host::Host;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

type Manager = (&'static str, &'static str, &'static [&'static str]);

pub(crate) struct Installed {
    pub(crate) path: OsString,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn install(root: &Path, host: &Host) -> Result<Installed, DeploymentError> {
    let (managers, unlocked): (&[Manager], Option<Manager>) = match Language::detect(root).await? {
        Language::TypeScript => (&[
            ("pnpm-lock.yaml", "pnpm", &["install", "--frozen-lockfile"]),
            ("package-lock.json", "npm", &["ci"]),
            ("bun.lock", "bun", &["install", "--frozen-lockfile"]),
            ("yarn.lock", "yarn", &["install", "--immutable"]),
        ], None),
        Language::Python => (&[("uv.lock", "uv", &["sync", "--locked"])], Some(("pyproject.toml", "uv", &["sync"]))),
    };
    let present = |file: &str| fs_err::exists(root.join(file));
    let locked = managers.iter().map(|manager| Ok::<_, io::Error>(present(manager.0)?.then_some(manager))).filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
    match (locked.as_slice(), &unlocked) {
        ([manager], _) => run(root, host, manager).await?,
        ([], Some(manager)) if present(manager.0)? => {
            run(root, host, manager).await?;
            managers.iter().try_for_each(|(lockfile, ..)| fs_err::remove_file(root.join(lockfile)))?;
        }
        ([], _) => tracing::warn!("the commit holds no {}, so its definition runs with the packages of this machine", managers.iter().map(|(file, ..)| file).join(" or ")),
        (several, _) => {
            let reason = format!("lockfiles name several, {}", several.iter().map(|(file, ..)| file).format(", "));
            return Err(DeploymentError::Destination { name: "package manager".to_owned(), reason });
        }
    }
    let path = env::join_paths(core::iter::once(root.join(".venv/bin")).chain(env::split_paths(&host.path)));
    Ok(Installed { path: path.map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during("add the installed packages to PATH"))? })
}

async fn run(root: &Path, host: &Host, (_, program, arguments): &Manager) -> Result<(), DeploymentError> {
    let mut command = Command::new(program);
    command.current_dir(root).args(*arguments).env("PATH", &host.path).env("YARN_NODE_LINKER", "node-modules").stdin(Stdio::null()).stdout(io::stderr());
    [crate::delivery::TOKEN, DOPPLER_TOKEN, zirbana_registry::AuthConfig::VARIABLE, "NODE_ENV", "UV_PROJECT_ENVIRONMENT"].into_iter().for_each(|variable| {
        command.env_remove(variable);
    });
    let running = async { Group::spawn(&mut command)?.wait().await };
    let ended = running.await.map_err(|source| DeploymentError::foreign(FailureClass::Unavailable, source));
    let installed = ended.and_then(|status| status.exit_ok().map_err(|source| DeploymentError::foreign(FailureClass::Refused, source)));
    installed.map_err(|error| error.during(format!("install the definition's packages with {program}")))
}
