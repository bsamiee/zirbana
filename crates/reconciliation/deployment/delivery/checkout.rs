use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use secrecy::{ExposeSecret, SecretString};
use tempfile::{TempDir, tempdir_in};
use tokio::process::Command;
use zirbana_state::journal::ReleaseSource;

use super::DeliveryError;

// --- [CHECKOUT] -------------------------------------------------------------------------

pub(super) async fn clone(url: &str, source: ReleaseSource, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, DeliveryError> {
    let checkout = tempdir_in(scratch)?;
    let mut git = Command::new("git");
    git.kill_on_drop(true)
        .arg("clone")
        .args(["--quiet", "--depth=1", "--recurse-submodules", "--revision"])
        .arg(source.commit.to_string())
        .args(["--", url])
        .arg(checkout.path())
        .env("GIT_TERMINAL_PROMPT", "0");
    credential.into_iter().for_each(|credential| {
        let value = STANDARD.encode(format!("x-access-token:{}", credential.expose_secret()));
        git.env("GIT_CONFIG_COUNT", "1").env("GIT_CONFIG_KEY_0", format!("http.{url}.extraHeader")).env("GIT_CONFIG_VALUE_0", format!("Authorization: Basic {value}"));
    });
    let response = git.output().await?;
    response.status.success().then_some(checkout).ok_or_else(|| DeliveryError::Clone {
        commit: source.commit,
        status: response.status,
        stderr: String::from_utf8_lossy(&response.stderr).trim().to_owned(),
    })
}
