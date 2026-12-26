use core::iter;
use std::{env, ffi::OsStr, path::Path};

use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use gix::{ObjectId, bstr::ByteSlice, remote::Direction, url::Scheme};
use secrecy::{ExposeSecret, SecretString, zeroize::Zeroizing};
use tempfile::{TempDir, tempdir_in};
use tokio::{io::empty, process::Command};
use url::Url;
use zirbana_terminal::process::{Process, line};

use crate::GitHubError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn origin(root: &Path) -> Result<(String, String), GitHubError> {
    let repository = gix::discover(root)?;
    let remote = repository.find_remote("origin")?;
    let is_github = |url: &&gix::Url| match url.host() {
        Some(host) if host.eq_ignore_ascii_case("github.com") => matches!(url.scheme, Scheme::Https | Scheme::Ssh | Scheme::Git),
        Some(host) if host.eq_ignore_ascii_case("ssh.github.com") => url.scheme == Scheme::Ssh,
        _ => false,
    };
    let url = remote.url(Direction::Fetch).filter(is_github).ok_or(GitHubError::Origin)?;
    let path = url.path_query_fragment().path.to_str().map_err(|_| GitHubError::Origin)?.trim_matches('/');
    let (owner, name) = path.split_once('/').ok_or(GitHubError::Origin)?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    (!name.is_empty() && !name.contains('/')).then(|| (owner.to_owned(), name.to_owned())).ok_or(GitHubError::Origin)
}

pub(crate) async fn create(url: &Url, commit: ObjectId, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
    const NULL_DEVICE: &str = "/dev/null";
    let checkout = tempdir_in(scratch)?;
    let origin = url.origin().ascii_serialization();
    let host = url.host_str().unwrap_or_default();
    let auth = credential.filter(|_| url.scheme() == "https").into_iter().flat_map(|token| {
        let login = Zeroizing::new(format!("x-access-token:{}", token.expose_secret()));
        let header = format!("Authorization: Basic {}", Base64Display::new(login.as_bytes(), &STANDARD));
        [("extraHeader", header), ("followRedirects", "false".to_owned())].map(|(key, value)| (format!("http.{origin}/.{key}"), value))
    });
    let rewrites = [format!("git@{host}:"), format!("ssh://git@{host}/"), format!("ssh://git@{host}:22/"), format!("git://{host}/")]
        .into_iter()
        .chain(host.eq_ignore_ascii_case("github.com").then(|| "ssh://git@ssh.github.com:443/".to_owned()))
        .map(|address| (format!("url.{origin}/.insteadOf"), address));
    let lfs = [("filter.lfs.process", "git-lfs filter-process"), ("filter.lfs.required", "true"), ("lfs.fetchinclude", ""), ("lfs.fetchexclude", ""), ("lfs.skipdownloaderrors", "false")]
        .map(|(key, value)| (key.to_owned(), value.to_owned()));
    let config = Zeroizing::new(
        auth.chain(rewrites).chain(lfs).enumerate().map(|(index, (key, value))| [(format!("GIT_CONFIG_KEY_{index}"), key), (format!("GIT_CONFIG_VALUE_{index}"), value)]).collect::<Vec<_>>(),
    );
    let count = config.len().to_string();
    let inherited = ["GIT_EXEC_PATH", "GIT_SSL_CAINFO", "GIT_SSL_CAPATH", "GIT_PROXY_SSL_CAINFO"].map(OsStr::new);
    let unset = env::vars_os().map(|(name, _)| name).filter(|name| name.as_encoded_bytes().starts_with(b"GIT_") && !inherited.contains(&name.as_os_str())).collect::<Vec<_>>();

    let run = async |arguments: &[&str]| {
        let mut git = Command::new("git");
        unset.iter().for_each(|name| _ = git.env_remove(name));
        git.current_dir(checkout.path()).args(arguments).env_remove("SSH_ASKPASS").env_remove("XDG_CONFIG_HOME").env("HOME", NULL_DEVICE).env("GIT_CONFIG_GLOBAL", NULL_DEVICE);
        git.envs([("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_ATTR_NOSYSTEM", "1"), ("GIT_TERMINAL_PROMPT", "0"), ("GIT_ALLOW_PROTOCOL", "git:http:https")]);
        git.env("GIT_CONFIG_COUNT", &count).envs(config.iter().flatten().map(|(name, value)| (name, value)));
        let output = Process::spawn(&mut git)?.output(empty()).await?;
        output.success(|| line(iter::once("git").chain(arguments.iter().copied()))).map(drop).map_err(|source| GitHubError::Clone { commit, source })
    };
    run(&["clone", "--quiet", "--no-tags", "--depth=1", &format!("--revision={commit}"), "--", url.as_str(), "."]).await?;
    run(&["submodule", "update", "--init", "--recursive", "--checkout", "--depth=1", "--quiet"]).await?;
    Ok(checkout)
}
