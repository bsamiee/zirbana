use core::future::pending;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use tempfile::{TempDir, tempdir_in};
use tokio::io::sink;
use tokio::process::Command;
use url::Url;
use zirbana_document::process::Stop;
use zirbana_state::journal::ReleaseSource;
use zirbana_terminal::process::Group;

use super::GitHubError;

// --- [CHECKOUT] -------------------------------------------------------------------------

pub(super) async fn clone(url: &Url, source: ReleaseSource, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
    let checkout = tempdir_in(scratch)?;
    let header = credential.filter(|_| url.scheme() == "https").map(|credential| {
        let raw = Zeroizing::new(format!("x-access-token:{}", credential.expose_secret()));
        let encoded = Zeroizing::new(STANDARD.encode(raw.as_bytes()));
        (format!("http.{}/.extraHeader", url.origin().ascii_serialization()), Zeroizing::new(format!("Authorization: Basic {}", encoded.as_str())))
    });
    let run = async |arguments: &[&str], authenticated: bool| {
        let mut git = Command::new("git");
        git.current_dir(checkout.path())
            .args(arguments)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        [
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
        ]
        .into_iter()
        .for_each(|variable| {
            git.env_remove(variable);
        });
        header.as_ref().filter(|_| authenticated).into_iter().for_each(|(key, value)| {
            git.env("GIT_CONFIG_COUNT", "1").env("GIT_CONFIG_KEY_0", key).env("GIT_CONFIG_VALUE_0", value.as_str());
        });
        let mut stderr = Vec::new();
        let captured = Group::capture(&mut git, None, (sink(), &mut stderr), Stop::within().into(), pending::<()>()).await?;
        let status = match (captured.wait_error, captured.code, captured.signal) {
            (Some(error), _, _) => Err(error),
            (None, Some(code), _) => Ok(ExitStatus::from_raw((code & 0xff) << 8)),
            (None, None, Some(signal)) => Ok(ExitStatus::from_raw(signal & 0x7f)),
            (None, None, None) => Err(io::Error::other("git exited without status")),
        }?;
        match (status.success(), captured.stdout_error.or(captured.stderr_error)) {
            (true, None) => Ok(()),
            (true, Some(error)) => Err(error.into()),
            (false, _) => Err(GitHubError::Clone {
                commit: source.commit,
                status,
                stderr: String::from_utf8_lossy(&stderr).trim().to_owned(),
            }),
        }
    };
    let commit = source.commit.to_string();
    let format = format!("--object-format={}", source.commit.kind());
    run(&["init", "--quiet", &format], false).await?;
    run(&["remote", "add", "origin", url.as_str()], false).await?;
    run(&["fetch", "--quiet", "--no-tags", "--depth=1", "origin", &commit], true).await?;
    run(&["checkout", "--quiet", "--detach", &commit], false).await?;
    run(&["submodule", "update", "--init", "--recursive", "--depth=1", "--quiet"], true).await?;
    Ok(checkout)
}
