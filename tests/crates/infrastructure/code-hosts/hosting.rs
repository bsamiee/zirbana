use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::{env, io};

use async_trait::async_trait;
use http::header::{AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, HOST, LOCATION, WWW_AUTHENTICATE};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use percent_encoding::percent_decode_str;
use secrecy::SecretString;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use walkdir::WalkDir;
use zirbana_accounts::Provider;
use zirbana_accounts::http::Client;
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Outcome, Reply, Request, connected, reply};
use zirbana_code_hosts::{Commit, GitHub, GitHubError};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const TOKEN: &str = "ghs_16C7e42F292c6912E7710c838347Ae178B4a";

pub(crate) const LOGIN: &str = "Basic eC1hY2Nlc3MtdG9rZW46Z2hzXzE2QzdlNDJGMjkyYzY5MTJFNzcxMGM4MzgzNDdBZTE3OEI0YQ==";

pub(crate) const ELSEWHERE: &str = "code.example";

// --- [TYPES] ---------------------------------------------------------------------------

type Logins = BTreeSet<(String, Option<String>)>;

#[derive(Debug)]
struct Host {
    repositories: PathBuf,
    logins: Arc<Mutex<Logins>>,
}

pub(crate) struct Hosted<'run> {
    pub internet: &'run Internet,
    pub github: GitHub,
    pub scratch: &'run Path,
    root: &'run Path,
    logins: Arc<Mutex<Logins>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Cloud for Host {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let host = header(request.headers(), &HOST).unwrap_or_default().to_owned();
        let login = header(request.headers(), &AUTHORIZATION).map(str::to_owned);
        if host == "api.github.com" {
            return self.described(request.uri().path());
        }
        let is_private = host == "github.com" && login.as_deref() != Some(LOGIN);
        self.logins().insert((host.clone(), login));
        if is_private {
            let mut refusal = reply(StatusCode::UNAUTHORIZED, "");
            refusal.headers_mut().insert(WWW_AUTHENTICATE, HeaderValue::from_static("Basic realm=\"GitHub\""));
            return refusal;
        }
        if request.uri().path().starts_with("/acme/moved.git/") {
            let mut moved = reply(StatusCode::MOVED_PERMANENTLY, "");
            let to = format!("https://{ELSEWHERE}{}", request.uri().to_string().replace("/acme/moved.git", "/far.git"));
            moved.headers_mut().extend(to.parse().ok().map(|to| (LOCATION, to)));
            return moved;
        }
        self.served(&host, request).await.unwrap_or_else(|error| reply(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))
    }

    async fn reset(&self) -> Outcome { Ok(()) }

    fn is_near(&self) -> bool { false }
}

impl Host {
    fn logins(&self) -> MutexGuard<'_, Logins> { self.logins.lock().unwrap_or_else(PoisonError::into_inner) }

    fn described(&self, path: &str) -> Reply {
        let path = path.split('/').skip(1).map(|part| percent_decode_str(part).decode_utf8_lossy()).collect::<Vec<_>>();
        let found = match path.iter().map(AsRef::as_ref).collect::<Vec<&str>>().as_slice() {
            ["repos", "acme", "store"] => {
                let moved = json!({ "message": "Moved Permanently", "url": "https://api.github.com/repositories/1296269", "documentation_url": "https://docs.github.com/rest" });
                return reply(StatusCode::MOVED_PERMANENTLY, moved.to_string());
            }
            ["repos", "acme", "shop"] | ["repositories", "1296269"] => Some(repository(1_296_269, "shop")),
            ["repos", "acme", "lib"] => Some(repository(1_296_270, "lib")),
            ["repos", "acme", "shop", "git", "ref", "heads", branch @ ..] => self.reference(&branch.join("/")),
            ["repos", "acme", "shop", "pulls", "1347"] => Some(json!({
                "merged": false,
                "state": "open",
                "merge_commit_sha": "e5bd3914e2e596debea16f433f57875b5b90bcd6",
                "created_at": "2011-01-26T19:01:12Z",
                "base": { "ref": "main", "sha": "6dcb09b5b57875f334f61aebed695e2e4193db5e", "repo": { "id": 1_296_269 } },
                "head": { "ref": "new-topic", "sha": "7638417db6d59f3c431d3e1f261cc637155684cd", "repo": null }
            })),
            _ => None,
        };
        let (status, body) = found.map_or_else(|| (StatusCode::NOT_FOUND, json!({ "message": "Not Found", "status": "404" })), |found| (StatusCode::OK, found));
        reply(status, body.to_string())
    }

    fn reference(&self, branch: &str) -> Option<Value> {
        let sha = fs_err::read_to_string(self.repositories.join("github.com/acme/shop.git/.git/refs/heads").join(branch)).ok()?;
        let kind = git(&self.repositories.join("github.com/acme/shop.git"), &["cat-file", "-t", sha.trim()]).ok()?;
        Some(json!({ "ref": format!("refs/heads/{branch}"), "object": { "type": kind, "sha": sha.trim() } }))
    }

    async fn served(&self, host: &str, request: Request<Bytes>) -> io::Result<Reply> {
        let stated = [("CONTENT_TYPE", CONTENT_TYPE.as_str()), ("HTTP_CONTENT_ENCODING", CONTENT_ENCODING.as_str()), ("GIT_PROTOCOL", "git-protocol")];
        let mut serving = Command::new("git")
            .arg("http-backend")
            .env_clear()
            .envs(env::var_os("PATH").map(|path| ("PATH", path)))
            .envs([("GIT_PROJECT_ROOT", self.repositories.as_os_str()), ("GIT_HTTP_EXPORT_ALL", "1".as_ref())])
            .env("REQUEST_METHOD", request.method().as_str())
            .env("PATH_INFO", format!("/{host}{}", request.uri().path()))
            .env("QUERY_STRING", request.uri().query().unwrap_or_default())
            .env("CONTENT_LENGTH", request.body().len().to_string())
            .envs(stated.into_iter().filter_map(|(name, field)| Some((name, request.headers().get(field)?.to_str().ok()?))))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        serving.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?.write_all(request.body()).await?;
        let mut answered = Bytes::from(serving.wait_with_output().await?.stdout);
        let end = answered.array_windows().position(|end| end == b"\r\n\r\n").ok_or(io::ErrorKind::UnexpectedEof)?;
        let fields = String::from_utf8_lossy(&answered.split_to(end)).lines().filter_map(|line| line.split_once(": ").map(|(name, value)| (name.to_owned(), value.to_owned()))).collect::<BTreeMap<_, _>>();
        let status = fields.get("Status").and_then(|status| status.get(..3)?.parse().ok()).unwrap_or(StatusCode::OK);
        let mut answer = reply(status, answered.slice(4..));
        answer.headers_mut().extend(fields.get("Content-Type").and_then(|kind| Some((CONTENT_TYPE, kind.parse().ok()?))));
        Ok(answer)
    }
}

impl Hosted<'_> {
    pub(crate) fn repository(&self, name: &str) -> PathBuf { self.root.join(name) }

    pub(crate) fn logins(&self) -> Logins { self.logins.lock().unwrap_or_else(PoisonError::into_inner).clone() }

    pub(crate) fn commit(&self, repository: &str, revision: &str) -> Outcome<Commit> { Ok(self.github.commit(&git(&self.repository(repository), &["rev-parse", revision])?)?) }

    pub(crate) async fn checkout(&self, source: Commit, token: Option<&str>) -> Result<TempDir, GitHubError> {
        self.github.checkout(source, token.map(SecretString::from).as_ref(), self.scratch, Duration::from_secs(5)).await
    }
}

fn header<'header>(headers: &'header HeaderMap, name: &HeaderName) -> Option<&'header str> { headers.get(name)?.to_str().ok() }

fn repository(id: u64, name: &str) -> Value {
    json!({ "id": id, "name": name, "owner": { "login": "acme" }, "default_branch": "main", "clone_url": format!("https://github.com/acme/{name}.git") })
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn git(folder: &Path, arguments: &[&str]) -> Outcome<String> {
    fs_err::create_dir_all(folder)?;
    let identity = ["-c", "user.name=Acme", "-c", "user.email=team@acme.example", "-c", "init.defaultBranch=main"];
    let output = std::process::Command::new("git").env_clear().envs(env::var_os("PATH").map(|path| ("PATH", path))).current_dir(folder).args(identity).args(arguments).output()?;
    output.status.success().ok_or_else(|| format!("git {arguments:?} in {}: {}", folder.display(), String::from_utf8_lossy(&output.stderr)))?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

pub(crate) fn committed(folder: &Path, files: &[(&str, &str)], submodules: &[(&str, &str, &str)]) -> Outcome<String> {
    git(folder, &["init", "--quiet"])?;
    files.iter().try_for_each(|(path, text)| fs_err::write(folder.join(path), text))?;
    for (path, url, _) in submodules {
        for (setting, value) in [("path", path), ("url", url)] {
            git(folder, &["config", "--file", ".gitmodules", &format!("submodule.{path}.{setting}"), value])?;
        }
    }
    git(folder, &["add", "--all"])?;
    for (path, _, commit) in submodules {
        git(folder, &["update-index", "--add", "--cacheinfo", &format!("160000,{commit},{path}")])?;
    }
    git(folder, &["commit", "--quiet", "--message", "Change"])?;
    git(folder, &["rev-parse", "HEAD"])
}

pub(crate) fn files(root: &Path) -> Outcome<BTreeMap<PathBuf, Vec<u8>>> {
    let entries = WalkDir::new(root).into_iter().collect::<Result<Vec<_>, _>>()?;
    entries.into_iter().filter(|entry| entry.file_type().is_file()).map(|entry| Ok((entry.path().strip_prefix(root)?.to_owned(), fs_err::read(entry.path())?))).collect()
}

pub(crate) fn hosted(variables: impl IntoIterator<Item = (&'static str, OsString)>, run: impl AsyncFnOnce(Hosted<'_>) -> Outcome) -> Outcome {
    let (root, scratch, logins) = (TempDir::new()?, TempDir::new()?, Arc::<Mutex<Logins>>::default());
    let base = committed(&root.path().join("github.com/acme/base.git"), &[("word", "base\n")], &[])?;
    let lib = committed(&root.path().join("github.com/acme/lib.git"), &[("word", "lib\n")], &[("base", "../base.git", &base)])?;
    let far = committed(&root.path().join("code.example/far.git"), &[("word", "far\n")], &[])?;
    let shop = root.path().join("github.com/acme/shop.git");
    committed(&shop, &[("word", "first\n")], &[("base", "../base.git", &base), ("lib", "git@github.com:acme/lib.git", &lib), ("far", &format!("https://{ELSEWHERE}/far.git"), &far)])?;
    committed(&shop, &[("word", "second\n")], &[])?;
    connected(Host { repositories: root.path().to_owned(), logins: Arc::clone(&logins) }, |internet, runtime| {
        let trusted = env::var_os("SSL_CERT_FILE").map(|file| ("GIT_SSL_CAINFO", file));
        temp_env::with_vars(iter::chain(trusted, variables).map(|(name, value)| (name, Some(value))).collect::<Vec<_>>(), || {
            runtime.block_on(async {
                let github = GitHub::open(Client::hosted(Provider::Github, "https://api.github.com")?, "acme", "shop").await?;
                run(Hosted { internet, github, scratch: scratch.path(), root: &root.path().join("github.com/acme"), logins }).await
            })
        })
    })
}
