use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reqwest::Url;
use secrecy::{ExposeSecret, SecretString};
use tempfile::{TempDir, tempdir_in};
use tokio::process::Command;
use zirbana_state::journal::ReleaseSource;

use super::GitHubError;

// --- [CHECKOUT] -------------------------------------------------------------------------

pub(super) async fn clone(url: &Url, source: ReleaseSource, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
    let checkout = tempdir_in(scratch)?;
    let header = credential.filter(|_| url.scheme() == "https").map(|credential| {
        let encoded = STANDARD.encode(format!("x-access-token:{}", credential.expose_secret()));
        (format!("http.{}/.extraHeader", url.origin().ascii_serialization()), format!("Authorization: Basic {encoded}"))
    });
    let run = async |arguments: &[&str]| {
        let mut git = Command::new("git");
        git.kill_on_drop(true).current_dir(checkout.path()).args(arguments).env("GIT_TERMINAL_PROMPT", "0");
        header.iter().for_each(|(key, value)| {
            git.env("GIT_CONFIG_COUNT", "1").env("GIT_CONFIG_KEY_0", key).env("GIT_CONFIG_VALUE_0", value);
        });
        let response = git.output().await?;
        response.status.success().then_some(()).ok_or_else(|| GitHubError::Clone {
            commit: source.commit,
            status: response.status,
            stderr: String::from_utf8_lossy(&response.stderr).trim().to_owned(),
        })
    };
    let commit = source.commit.to_string();
    run(&["init", "--quiet"]).await?;
    run(&["remote", "add", "origin", url.as_str()]).await?;
    run(&["fetch", "--quiet", "--no-tags", "--depth=1", "origin", &commit]).await?;
    run(&["checkout", "--quiet", "--detach", "FETCH_HEAD"]).await?;
    run(&["submodule", "update", "--init", "--recursive", "--depth=1", "--quiet"]).await?;
    Ok(checkout)
}
