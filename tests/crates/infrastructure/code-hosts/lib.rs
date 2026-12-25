#![feature(nonpoison_mutex, sync_nonpoison)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::{env, io};

use async_trait::async_trait;
use http::header::{AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, HOST, LOCATION, WWW_AUTHENTICATE};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, reply};

// --- [VALUES] --------------------------------------------------------------------------

pub const TOKEN: &str = "ghs_16C7e42F292c6912E7710c838347Ae178B4a";

pub const LOGIN: &str = "Basic eC1hY2Nlc3MtdG9rZW46Z2hzXzE2QzdlNDJGMjkyYzY5MTJFNzcxMGM4MzgzNDdBZTE3OEI0YQ==";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct State {
    pub repositories: Vec<(&'static str, u64)>,
    pub pulls: BTreeMap<u64, VecDeque<Value>>,
    pub spent: Option<u64>,
    pub redirects: BTreeMap<&'static str, &'static str>,
    pub logins: BTreeSet<(String, Option<String>)>,
}

#[derive(Debug, Clone)]
pub struct CodeHosts {
    folder: PathBuf,
    state: Arc<Mutex<State>>,
}

impl CodeHosts {
    #[must_use]
    pub fn new(folder: &Path, state: State) -> Self { Self { folder: folder.to_owned(), state: Arc::new(Mutex::new(state)) } }

    pub fn state(&self) -> MutexGuard<'_, State> { self.state.lock() }

    #[must_use]
    pub fn repository(&self, name: &str) -> PathBuf { self.folder.join(format!("github.com/{name}.git")) }

    fn described(&self, path: &str) -> Reply {
        let path = path.split('/').skip(1).map(|part| percent_decode_str(part).decode_utf8_lossy()).collect::<Vec<_>>();
        let repositories = self.state().repositories.clone();
        let renamed = |id: u64| repositories.iter().find(|(_, held)| *held == id).map(|(name, _)| *name);
        let identity = |owner: &str, name: &str| repositories.iter().find(|(held, _)| held.split_once('/') == Some((owner, name))).map(|(_, id)| *id);
        let found = match path.iter().map(AsRef::as_ref).collect::<Vec<&str>>().as_slice() {
            ["repos", owner, name] => match identity(owner, name) {
                Some(id) if renamed(id).and_then(|held| held.split_once('/')) != Some((owner, name)) => {
                    let moved = json!({ "message": "Moved Permanently", "url": format!("https://api.github.com/repositories/{id}"), "documentation_url": "https://docs.github.com/rest" });
                    let mut answer = reply(StatusCode::MOVED_PERMANENTLY, moved.to_string());
                    answer.headers_mut().extend(format!("https://api.github.com/repositories/{id}").parse().ok().map(|to| (LOCATION, to)));
                    return answer;
                }
                id => id.and_then(|id| repository(id, &format!("{owner}/{name}"))),
            },
            ["repositories", id] => id.parse().ok().and_then(|id| repository(id, renamed(id)?)),
            ["repositories", id, "git", "ref", "heads", branch @ ..] => id.parse().ok().and_then(renamed).and_then(|name| reference(&self.repository(name), &branch.join("/"))),
            ["repositories", _, "pulls", number] if self.state().spent.is_some_and(|spent| number.parse() == Ok(spent)) => {
                let mut limited = reply(StatusCode::FORBIDDEN, json!({ "message": "API rate limit exceeded for installation ID 1." }).to_string());
                limited
                    .headers_mut()
                    .extend([("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "1798172769")].map(|(name, value)| (HeaderName::from_static(name), HeaderValue::from_static(value))));
                return limited;
            }
            ["repositories", _, "pulls", number] => number.parse().ok().and_then(|number: u64| {
                let mut state = self.state();
                let answers = state.pulls.get_mut(&number)?;
                if answers.len() > 1 { answers.pop_front() } else { answers.front().cloned() }
            }),
            _ => None,
        };
        let (status, body) = found.map_or_else(|| (StatusCode::NOT_FOUND, json!({ "message": "Not Found", "status": "404" })), |found| (StatusCode::OK, found));
        reply(status, body.to_string())
    }

    async fn served(&self, host: &str, request: Request<Bytes>) -> io::Result<Reply> {
        let stated = [("CONTENT_TYPE", CONTENT_TYPE.as_str()), ("HTTP_CONTENT_ENCODING", CONTENT_ENCODING.as_str()), ("GIT_PROTOCOL", "git-protocol")];
        let mut serving = Command::new("git")
            .arg("http-backend")
            .env_clear()
            .envs(env::var_os("PATH").map(|path| ("PATH", path)))
            .envs([("GIT_PROJECT_ROOT", self.folder.as_os_str()), ("GIT_HTTP_EXPORT_ALL", "1".as_ref())])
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
        let fields =
            String::from_utf8_lossy(&answered.split_to(end)).lines().filter_map(|line| line.split_once(": ").map(|(name, value)| (name.to_owned(), value.to_owned()))).collect::<BTreeMap<_, _>>();
        let status = fields.get("Status").and_then(|status| status.get(..3)?.parse().ok()).unwrap_or(StatusCode::OK);
        let mut answer = reply(status, answered.slice(4..));
        answer.headers_mut().extend(fields.get("Content-Type").and_then(|kind| Some((CONTENT_TYPE, kind.parse().ok()?))));
        Ok(answer)
    }
}

#[async_trait]
impl Cloud for CodeHosts {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let host = header(request.headers(), &HOST).unwrap_or_default().to_owned();
        let login = header(request.headers(), &AUTHORIZATION).map(str::to_owned);
        if host == "api.github.com" {
            return self.described(request.uri().path());
        }
        let is_private = host == "github.com" && login.as_deref() != Some(LOGIN);
        self.state().logins.insert((host.clone(), login));
        if is_private {
            let mut refusal = reply(StatusCode::UNAUTHORIZED, "");
            refusal.headers_mut().insert(WWW_AUTHENTICATE, HeaderValue::from_static("Basic realm=\"GitHub\""));
            return refusal;
        }
        let asked = format!("https://{host}{}", request.uri());
        let redirect = self.state().redirects.iter().find_map(|(from, to)| Some(format!("{to}{}", asked.strip_prefix(from)?)));
        if let Some(location) = redirect.and_then(|to| to.parse().ok()) {
            let mut moved = reply(StatusCode::MOVED_PERMANENTLY, "");
            moved.headers_mut().insert(LOCATION, location);
            return moved;
        }
        self.served(&host, request).await.unwrap_or_else(|error| reply(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))
    }

    async fn reset(&self) -> Outcome { Ok(()) }

    fn is_near(&self) -> bool { false }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn header<'header>(headers: &'header HeaderMap, name: &HeaderName) -> Option<&'header str> { headers.get(name)?.to_str().ok() }

fn repository(id: u64, name: &str) -> Option<Value> {
    let (owner, short) = name.split_once('/')?;
    Some(json!({ "id": id, "name": short, "owner": { "login": owner }, "default_branch": "main", "clone_url": format!("https://github.com/{name}.git") }))
}

fn reference(repository: &Path, branch: &str) -> Option<Value> {
    let sha = fs_err::read_to_string(repository.join(".git/refs/heads").join(branch)).ok()?;
    let kind = git(repository, &["cat-file", "-t", sha.trim()]).ok()?;
    Some(json!({ "ref": format!("refs/heads/{branch}"), "object": { "type": kind, "sha": sha.trim() } }))
}

#[must_use]
pub fn pull(head: &str, repository: Option<u64>) -> Value {
    json!({
        "merged": false,
        "state": "open",
        "merge_commit_sha": "e5bd3914e2e596debea16f433f57875b5b90bcd6",
        "created_at": "2011-01-26T19:01:12Z",
        "base": { "ref": "main", "sha": "6dcb09b5b57875f334f61aebed695e2e4193db5e", "repo": { "id": 1_296_269 } },
        "head": { "ref": "new-topic", "sha": head, "repo": repository.map(|id| json!({ "id": id })) }
    })
}

pub fn git(folder: &Path, arguments: &[&str]) -> Outcome<String> {
    fs_err::create_dir_all(folder)?;
    let identity = ["-c", "user.name=Acme", "-c", "user.email=team@acme.example", "-c", "init.defaultBranch=main"];
    let output = std::process::Command::new("git").env_clear().envs(env::var_os("PATH").map(|path| ("PATH", path))).current_dir(folder).args(identity).args(arguments).output()?;
    output.status.success().ok_or_else(|| format!("git {arguments:?} in {}: {}", folder.display(), String::from_utf8_lossy(&output.stderr)))?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

pub fn committed(folder: &Path, files: &[(&str, &str)], submodules: &[(&str, &str, &str)]) -> Outcome<String> {
    git(folder, &["init", "--quiet"])?;
    for (path, text) in files {
        fs_err::create_dir_all(folder.join(path).parent().ok_or("a file has a folder")?)?;
        fs_err::write(folder.join(path), text)?;
    }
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
