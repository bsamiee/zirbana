use core::iter;
use std::env;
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

const KEPT: [&str; 4] = ["GIT_EXEC_PATH", "GIT_SSL_CAINFO", "GIT_SSL_CAPATH", "GIT_PROXY_SSL_CAINFO"];

const NOWHERE: &str = "/dev/null";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn clone(url: &Url, commit: ObjectId, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
    let checkout = tempdir_in(scratch)?;
    let origin = url.origin().ascii_serialization();
    let host = url.host_str().unwrap_or_default();
    let login = credential.filter(|_| url.scheme() == "https").into_iter().flat_map(|credential| {
        let encoded = Zeroizing::new(STANDARD.encode(Zeroizing::new(format!("x-access-token:{}", credential.expose_secret())).as_bytes()));
        [("extraHeader", Zeroizing::new(format!("Authorization: Basic {}", encoded.as_str()))), ("followRedirects", Zeroizing::new("false".to_owned()))]
            .map(|(setting, value)| (format!("http.{origin}/.{setting}"), value))
    });
    let spelled = [format!("git@{host}:"), format!("ssh://git@{host}/"), format!("git://{host}/")].map(|address| (format!("url.{origin}/.insteadOf"), Zeroizing::new(address)));
    let large = [("process", "git-lfs filter-process"), ("required", "true")].map(|(setting, value)| (format!("filter.lfs.{setting}"), Zeroizing::new(value.to_owned())));
    let settings = login.chain(spelled).chain(large).collect::<Vec<_>>();
    let caller = env::vars_os().map(|(name, _)| name).filter(|name| name.as_encoded_bytes().starts_with(b"GIT_") && !KEPT.into_iter().any(|kept| name == kept)).collect::<Vec<_>>();
    let run = async |arguments: &[&str]| {
        let mut git = Command::new("git");
        caller.iter().for_each(|variable| _ = git.env_remove(variable));
        git.current_dir(checkout.path()).args(arguments).env_remove("SSH_ASKPASS").env_remove("XDG_CONFIG_HOME").env("HOME", NOWHERE).env("GIT_CONFIG_GLOBAL", NOWHERE);
        git.envs([("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_ATTR_NOSYSTEM", "1"), ("GIT_TERMINAL_PROMPT", "0"), ("GIT_ALLOW_PROTOCOL", "git:http:https")]);
        git.env("GIT_CONFIG_COUNT", settings.len().to_string())
            .envs(settings.iter().enumerate().flat_map(|(index, (key, value))| [(format!("GIT_CONFIG_KEY_{index}"), key), (format!("GIT_CONFIG_VALUE_{index}"), &**value)]));
        let ended = Process::spawn(&mut git)?.output(empty()).await?;
        ended.success(|| line(iter::once(&"git").chain(arguments))).map(drop).map_err(|source| GitHubError::Clone { commit, source })
    };
    let (id, format) = (commit.to_string(), format!("--object-format={}", commit.kind()));
    run(&["init", "--quiet", &format]).await?;
    run(&["remote", "add", "origin", url.as_str()]).await?;
    run(&["fetch", "--quiet", "--no-tags", "--depth=1", "origin", &id]).await?;
    run(&["checkout", "--quiet", "--detach", &id]).await?;
    run(&["submodule", "update", "--init", "--recursive", "--depth=1", "--quiet"]).await?;
    Ok(checkout)
}
