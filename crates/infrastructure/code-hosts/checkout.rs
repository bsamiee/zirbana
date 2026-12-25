use core::future::pending;
use core::time::Duration;
use std::io;
use std::path::Path;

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

const INHERITED: [&str; 12] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn clone(url: &Url, commit: ObjectId, credential: Option<&SecretString>, scratch: &Path, stop_within: Duration) -> Result<TempDir, GitHubError> {
    let checkout = tempdir_in(scratch)?;
    let header = credential.filter(|_| url.scheme() == "https").map(|credential| {
        let encoded = Zeroizing::new(STANDARD.encode(Zeroizing::new(format!("x-access-token:{}", credential.expose_secret())).as_bytes()));
        (format!("http.{}/.extraHeader", url.origin().ascii_serialization()), Zeroizing::new(format!("Authorization: Basic {}", encoded.as_str())))
    });
    let run = async |arguments: &[&str], is_remote: bool| {
        let mut git = Command::new("git");
        INHERITED.into_iter().for_each(|variable| _ = git.env_remove(variable));
        git.current_dir(checkout.path()).args(arguments).env("GIT_TERMINAL_PROMPT", "0").env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
        if let Some((key, value)) = header.as_ref().filter(|_| is_remote) {
            git.env("GIT_CONFIG_COUNT", "1").env("GIT_CONFIG_KEY_0", key).env("GIT_CONFIG_VALUE_0", value.as_str());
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
