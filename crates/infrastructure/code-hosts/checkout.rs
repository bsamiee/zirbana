use core::{iter, num::NonZero};
use std::io::{self, ErrorKind};
use std::{env, ffi::OsString, path::Path};

use gix::ObjectId;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::{As, DisplayFromStr};
use tempfile::{TempDir, tempdir_in};
use tokio::{io::empty, process::Command};
use url::Url;
use zirbana_terminal::process::{CommandError, Process, line};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    pub repository: NonZero<u64>,
    #[serde(rename = "commit", with = "As::<DisplayFromStr>")]
    #[schemars(with = "String")]
    pub id: ObjectId,
}

#[derive(Debug, thiserror::Error)]
pub enum CheckoutError {
    #[error("Git could not check out {commit}")]
    Git { commit: ObjectId, source: CommandError },
    #[error("Git does not start")]
    Start(#[source] io::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl CheckoutError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Git { .. } | Self::Start(_) => ErrorKind::Other,
            Self::Io(source) => source.kind(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Remote<'remote> {
    pub url: &'remote Url,
    pub login: Option<(&'remote str, &'remote SecretString)> = None,
    pub ssh_addresses: &'remote [&'remote str] = &[],
}

impl Remote<'_> {
    pub async fn checkout(&self, commit: ObjectId, scratch: &Path) -> Result<TempDir, CheckoutError> {
        let folder = tempdir_in(scratch)?;
        let revision = format!("--revision={commit}");
        let clone = ["clone", "--quiet", "--no-tags", "--depth=1", &revision, "--", self.url.as_str(), "."];
        let submodules = ["submodule", "update", "--init", "--recursive", "--checkout", "--depth=1", "--quiet"];
        for arguments in [&clone[..], &submodules] {
            let mut git = self.git(folder.path());
            git.args(arguments);
            let output = Process::<io::Error>::spawn(git).map_err(CheckoutError::Start)?.output(empty()).await?;
            output.success(line(iter::once("git").chain(arguments.iter().copied()))).map_err(|source| CheckoutError::Git { commit, source })?;
        }
        Ok(folder)
    }

    fn git(&self, folder: &Path) -> Command {
        const NULL_DEVICE: &str = "/dev/null";
        const INHERITED: [&str; 4] = ["GIT_EXEC_PATH", "GIT_SSL_CAINFO", "GIT_SSL_CAPATH", "GIT_PROXY_SSL_CAINFO"];
        let mut git = Command::new("git");
        let is_setting = |name: &OsString| name.as_encoded_bytes().starts_with(b"GIT_") && !INHERITED.iter().any(|inherited| name == inherited);
        env::vars_os().map(|(name, _)| name).filter(is_setting).chain(["SSH_ASKPASS", "XDG_CONFIG_HOME"].map(OsString::from)).for_each(|name| _ = git.env_remove(name));
        git.current_dir(folder).envs([("HOME", NULL_DEVICE), ("GIT_CONFIG_GLOBAL", NULL_DEVICE), ("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_ATTR_NOSYSTEM", "1")]);
        git.envs([("GIT_TERMINAL_PROMPT", "0"), ("GIT_ALLOW_PROTOCOL", "git:http:https")]);
        let settings = self.settings();
        git.env("GIT_CONFIG_COUNT", settings.len().to_string());
        git.envs(settings.into_iter().enumerate().flat_map(|(index, (key, value))| [(format!("GIT_CONFIG_KEY_{index}"), key), (format!("GIT_CONFIG_VALUE_{index}"), value)]));
        git.envs(self.encrypted_login().into_iter().flat_map(|(username, password)| [("CHECKOUT_USERNAME", username), ("CHECKOUT_PASSWORD", password.expose_secret())]));
        git
    }

    fn settings(&self) -> Vec<(String, String)> {
        const CREDENTIAL_HELPER: &str = r#"!login() { printf 'username=%s\npassword=%s\n' "$CHECKOUT_USERNAME" "$CHECKOUT_PASSWORD"; }; login"#;
        const LFS: [(&str, &str); 5] =
            [("filter.lfs.process", "git-lfs filter-process"), ("filter.lfs.required", "true"), ("lfs.fetchinclude", ""), ("lfs.fetchexclude", ""), ("lfs.skipdownloaderrors", "false")];
        let origin = self.url.origin().ascii_serialization();
        let host = self.url.host_str().unwrap_or_default();
        let authentication = self.encrypted_login().map(|_| {
            [
                (format!("credential.{origin}.helper"), CREDENTIAL_HELPER.to_owned()),
                (format!("http.{origin}/.proactiveAuth"), "basic".to_owned()),
                (format!("http.{origin}/.followRedirects"), "false".to_owned()),
            ]
        });
        let addresses = [format!("git@{host}:"), format!("ssh://git@{host}/"), format!("ssh://git@{host}:22/"), format!("git://{host}/")];
        let rewrites = addresses.into_iter().chain(self.ssh_addresses.iter().map(|&address| address.to_owned())).map(|address| (format!("url.{origin}/.insteadOf"), address));
        authentication.into_iter().flatten().chain(rewrites).chain(LFS.map(|(key, value)| (key.to_owned(), value.to_owned()))).collect()
    }

    fn encrypted_login(&self) -> Option<(&str, &SecretString)> { self.login.filter(|_| self.url.scheme() == "https") }
}
