use core::future::pending;
use core::time::Duration;
use std::path::Path;
use std::{env, io};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use gix::ObjectId;
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use tempfile::{TempDir, tempdir_in};
use tokio::io::sink;
use tokio::process::Command;
use url::Url;
use zirbana_terminal::process::{ExitStatus, Group};

use crate::github::GitHubError;

// --- [VALUES] --------------------------------------------------------------------------

const KEPT: [&str; 4] = ["GIT_EXEC_PATH", "GIT_SSL_CAINFO", "GIT_SSL_CAPATH", "GIT_PROXY_SSL_CAINFO"];

const NOWHERE: &str = "/dev/null";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn clone(url: &Url, commit: ObjectId, credential: Option<&SecretString>, scratch: &Path, stop_within: Duration) -> Result<TempDir, GitHubError> {
    let checkout = tempdir_in(scratch)?;
    let origin = url.origin().ascii_serialization();
    let host = url.host_str().unwrap_or_default();
    let login = credential.filter(|_| url.scheme() == "https").into_iter().flat_map(|credential| {
        let encoded = Zeroizing::new(STANDARD.encode(Zeroizing::new(format!("x-access-token:{}", credential.expose_secret())).as_bytes()));
        [("extraHeader", Zeroizing::new(format!("Authorization: Basic {}", encoded.as_str()))), ("followRedirects", Zeroizing::new("false".to_owned()))].map(|(setting, value)| (format!("http.{origin}/.{setting}"), value))
    });
    let spelled = [format!("git@{host}:"), format!("ssh://git@{host}/")].map(|address| (format!("url.{origin}/.insteadOf"), Zeroizing::new(address)));
    let settings = login.chain(spelled).collect::<Vec<_>>();
    let caller = env::vars_os().map(|(name, _)| name).filter(|name| name.as_encoded_bytes().starts_with(b"GIT_") && !KEPT.into_iter().any(|kept| name == kept)).collect::<Vec<_>>();
    let run = async |arguments: &[&str], is_remote: bool| {
        let mut git = Command::new("git");
        caller.iter().for_each(|variable| _ = git.env_remove(variable));
        git.current_dir(checkout.path()).args(arguments).env_remove("SSH_ASKPASS").env_remove("XDG_CONFIG_HOME").env("HOME", NOWHERE).env("GIT_CONFIG_GLOBAL", NOWHERE);
        git.envs([("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_ATTR_NOSYSTEM", "1"), ("GIT_TERMINAL_PROMPT", "0"), ("GIT_ALLOW_PROTOCOL", "git:http:https")]);
        if is_remote {
            git.env("GIT_CONFIG_COUNT", settings.len().to_string());
            for (index, (key, value)) in settings.iter().enumerate() {
                git.env(format!("GIT_CONFIG_KEY_{index}"), key).env(format!("GIT_CONFIG_VALUE_{index}"), value.as_str());
            }
        }
        let mut stderr = Vec::new();
        let captured = Group::capture(&mut git, None, (sink(), &mut stderr), stop_within, pending::<()>()).await?;
        let status = captured.wait_error.map_or_else(|| captured.status.ok_or_else(|| io::Error::other("git exited without status")), Err)?;
        match (status, captured.stdout_error.or(captured.stderr_error)) {
            (ExitStatus::Exited(0), None) => Ok(()),
            (ExitStatus::Exited(0), Some(error)) => Err(error.into()),
            (status, _) => Err(GitHubError::Clone { commit, status, stderr: String::from_utf8_lossy(&stderr).trim().to_owned() }),
        }
    };
    let (id, format) = (commit.to_string(), format!("--object-format={}", commit.kind()));
    run(&["init", "--quiet", &format], false).await?;
    run(&["remote", "add", "origin", url.as_str()], false).await?;
    run(&["fetch", "--quiet", "--no-tags", "--depth=1", "origin", &id], true).await?;
    run(&["checkout", "--quiet", "--detach", &id], false).await?;
    run(&["submodule", "update", "--init", "--recursive", "--depth=1", "--quiet"], true).await?;
    Ok(checkout)
}
