use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::{env, io};

use tokio::process::Command;
use zirbana_build::ecosystems::PackageManager;
use zirbana_terminal::process::Group;

use super::Language;
use crate::accounts::credentials::DOPPLER_TOKEN;
use crate::host::Host;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Installed {
    pub(crate) path: OsString,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn install(root: &Path, host: &Host) -> Result<Installed, DeploymentError> {
    let present = |file: &str| fs_err::exists(root.join(file));
    let missing = || tracing::warn!("the commit holds no lockfile, so its definition runs with the packages of this machine");
    match Language::detect(root).await? {
        Language::TypeScript => match PackageManager::of(root)? {
            Some(manager) => {
                let arguments: &[&str] = match manager {
                    PackageManager::Pnpm | PackageManager::Bun => &["install", "--frozen-lockfile"],
                    PackageManager::Yarn => &["install", "--immutable"],
                    PackageManager::Npm => &["ci"],
                };
                run(root, host, &manager.to_string(), arguments).await?;
            }
            None => missing(),
        },
        Language::Python if present("uv.lock")? => run(root, host, "uv", &["sync", "--locked"]).await?,
        Language::Python if present("pyproject.toml")? => {
            run(root, host, "uv", &["sync"]).await?;
            fs_err::remove_file(root.join("uv.lock"))?;
        }
        Language::Python => missing(),
    }
    let path = env::join_paths(core::iter::once(root.join(".venv/bin")).chain(env::split_paths(&host.path)));
    Ok(Installed { path: path.map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during("add the installed packages to PATH"))? })
}

async fn run(root: &Path, host: &Host, program: &str, arguments: &[&str]) -> Result<(), DeploymentError> {
    let mut command = Command::new(program);
    command.current_dir(root).args(arguments).env("PATH", &host.path).env("YARN_NODE_LINKER", "node-modules").stdin(Stdio::null()).stdout(io::stderr());
    [crate::delivery::TOKEN, DOPPLER_TOKEN, zirbana_registry::AuthConfig::VARIABLE, "NODE_ENV", "UV_PROJECT_ENVIRONMENT"].into_iter().for_each(|variable| {
        command.env_remove(variable);
    });
    let running = async { Group::spawn(&mut command)?.wait().await };
    let ended = running.await.map_err(|source| DeploymentError::foreign(FailureClass::Unavailable, source));
    let installed = ended.and_then(|status| status.exit_ok().map_err(|source| DeploymentError::foreign(FailureClass::Refused, source)));
    installed.map_err(|error| error.during(format!("install the definition's packages with {program}")))
}
