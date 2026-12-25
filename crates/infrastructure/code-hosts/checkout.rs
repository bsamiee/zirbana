use core::iter;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use gix::ObjectId;
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use tempfile::{TempDir, tempdir_in};
use tokio::io::empty;
use tokio::process::Command;
use url::Url;
use zirbana_terminal::process::{Process, line};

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

pub(crate) async fn clone(url: &Url, commit: ObjectId, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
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
        let ended = Process::spawn(&mut git)?.output(empty()).await?;
        ended.success(|| line(iter::once(&"git").chain(arguments))).map(drop).map_err(|source| GitHubError::Clone { commit, source })
    };
    let (id, format) = (commit.to_string(), format!("--object-format={}", commit.kind()));
    run(&["init", "--quiet", &format], false).await?;
    run(&["remote", "add", "origin", url.as_str()], false).await?;
    run(&["fetch", "--quiet", "--no-tags", "--depth=1", "origin", &id], true).await?;
    run(&["checkout", "--quiet", "--detach", &id], false).await?;
    run(&["submodule", "update", "--init", "--recursive", "--depth=1", "--quiet"], true).await?;
    Ok(checkout)
}
