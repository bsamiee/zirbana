use std::env;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;

use itertools::Itertools;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_terminal::process::Group;

use super::Language;
use crate::accounts::credentials::DOPPLER_TOKEN;
use crate::host::Host;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Installed {
    pub(crate) path: OsString,
    _environment: Option<TempDir>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn install(root: &Path, host: &Host) -> Result<Installed, DeploymentError> {
    let run = async |program: &'static str, arguments: &[&str], environment: Option<&Path>| {
        let mut command = Command::new(program);
        command
            .current_dir(root)
            .args(arguments)
            .env("PATH", &host.path)
            .env_remove(crate::delivery::triggers::TOKEN)
            .env_remove(DOPPLER_TOKEN)
            .env_remove(zirbana_registry::AuthConfig::VARIABLE)
            .stdin(Stdio::null())
            .stdout(std::io::stderr());
        environment.into_iter().for_each(|folder| {
            command.env("UV_PROJECT_ENVIRONMENT", folder);
        });
        let running = async { Group::spawn(&mut command)?.wait().await };
        let status = running.await.map_err(|source| DeploymentError::from(source).during(format!("run {program}")))?;
        status.exit_ok().map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during(format!("install the definition's packages with {program}")))
    };
    match Language::detect(root).await? {
        Language::TypeScript => {
            let managers: [(&str, &str, &[&str]); 4] = [
                ("pnpm-lock.yaml", "pnpm", &["install", "--frozen-lockfile"]),
                ("package-lock.json", "npm", &["ci"]),
                ("bun.lock", "bun", &["install", "--frozen-lockfile"]),
                ("yarn.lock", "yarn", &["install", "--immutable"]),
            ];
            let present = managers.into_iter().map(|manager| Ok::<_, std::io::Error>(fs_err::exists(root.join(manager.0))?.then_some(manager))).filter_map(Result::transpose);
            match present.collect::<Result<Vec<_>, _>>()?.as_slice() {
                [] => (),
                [(_, program, arguments)] => run(program, arguments, None).await?,
                several => {
                    let reason = format!("lockfiles name several, {}", several.iter().map(|(file, ..)| file).format(", "));
                    return Err(DeploymentError::Destination { name: "package manager".to_owned(), reason });
                }
            }
            Ok(Installed { path: host.path.clone(), _environment: None })
        }
        Language::Python => {
            let (locked, project) = (fs_err::exists(root.join("uv.lock"))?, fs_err::exists(root.join("pyproject.toml"))?);
            if !locked && !project {
                return Ok(Installed { path: host.path.clone(), _environment: None });
            }
            let environment = TempDir::new()?;
            let arguments: &[&str] = if locked { &["sync", "--locked"] } else { &["sync"] };
            run("uv", arguments, Some(environment.path())).await?;
            let path = env::join_paths(core::iter::once(environment.path().join("bin")).chain(env::split_paths(&host.path)))
                .map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during("add the installed packages to PATH"))?;
            Ok(Installed { path, _environment: Some(environment) })
        }
    }
}
