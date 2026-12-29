use std::{env, ffi::OsString, io, path::Path, process::Stdio};

use tokio::process::Command;
use zirbana_build::ecosystems::PackageManager;
use zirbana_filesystem::existing;
use zirbana_terminal::process::Group;

use super::Language;
use crate::{DeploymentError, FailureClass, accounts::credentials::DOPPLER_TOKEN, host::Host};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn install(root: &Path, host: &Host) -> Result<OsString, DeploymentError> {
    let language = Language::detect(root).await?;
    let run = async |program: &str, arguments: &[&str]| {
        let mut command = Command::new(program);
        command.current_dir(root).args(arguments).env("PATH", &host.path).env("YARN_NODE_LINKER", "node-modules").stdin(Stdio::null()).stdout(io::stderr());
        [crate::delivery::TOKEN, DOPPLER_TOKEN, zirbana_registry::AuthConfig::VARIABLE, "NODE_ENV", "UV_PROJECT_ENVIRONMENT"].into_iter().for_each(|variable| {
            command.env_remove(variable);
        });
        let running = async { Group::spawn(&mut command)?.wait().await };
        let ended = running.await.map_err(|source| DeploymentError::foreign(FailureClass::Unavailable, source));
        let installed = ended.and_then(|status| status.exit_ok().map_err(|source| DeploymentError::foreign(FailureClass::Refused, source)));
        installed.map_err(|error| error.during(format!("install the definition's packages with {program}")))
    };
    let directory = root.to_owned();
    match language {
        Language::Python if existing(fs_err::tokio::metadata(root.join("uv.lock")).await)?.is_some_and(|lock| lock.is_file()) => {
            let path = env::join_paths(core::iter::once(root.join(".venv/bin")).chain(env::split_paths(&host.path)))
                .map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during("add the installed packages to PATH"))?;
            run("uv", &["sync", "--locked"]).await?;
            Ok(path)
        }
        Language::TypeScript if let Some(manager) = tokio::task::spawn_blocking(move || PackageManager::of(&directory)).await.map_err(io::Error::from)?? => {
            let arguments: &[&str] = match manager {
                PackageManager::Pnpm | PackageManager::Bun => &["install", "--frozen-lockfile"],
                PackageManager::Yarn => &["install", "--immutable"],
                PackageManager::Npm => &["ci"],
            };
            run(&manager.to_string(), arguments).await?;
            Ok(host.path.clone())
        }
        Language::Python | Language::TypeScript => {
            tracing::warn!(definition = language.file(), "no definition lockfile in the commit, using installed packages");
            Ok(host.path.clone())
        }
    }
}
