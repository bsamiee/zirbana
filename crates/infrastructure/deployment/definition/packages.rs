use std::{env, ffi::OsString, io, path::Path, process::Stdio};

use tokio::process::Command;
use zirbana_build::ecosystems::PackageManager;
use zirbana_terminal::process::Group;

use super::Language;
use crate::{DeploymentError, FailureClass, accounts::credentials::DOPPLER_TOKEN, host::Host};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn install(root: &Path, host: &Host) -> Result<OsString, DeploymentError> {
    match Language::detect(root).await? {
        Language::Python if fs_err::tokio::try_exists(root.join("uv.lock")).await? => {
            run(root, host, "uv", &["sync", "--locked"]).await?;
            return env::join_paths(core::iter::once(root.join(".venv/bin")).chain(env::split_paths(&host.path)))
                .map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during("add the installed packages to PATH"));
        }
        Language::TypeScript if let Some(manager) = PackageManager::of(root)? => {
            let arguments: &[&str] = match manager {
                PackageManager::Pnpm | PackageManager::Bun => &["install", "--frozen-lockfile"],
                PackageManager::Yarn => &["install", "--immutable"],
                PackageManager::Npm => &["ci"],
            };
            run(root, host, &manager.to_string(), arguments).await?;
        }
        _ => tracing::warn!("no definition lockfile in the commit, using installed packages"),
    }
    Ok(host.path.clone())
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
