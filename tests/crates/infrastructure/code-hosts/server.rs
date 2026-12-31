use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::nonpoison::{Mutex, MutexGuard};

use async_trait::async_trait;
use http::header::{AUTHORIZATION, HOST, LINK, LOCATION, WWW_AUTHENTICATE};
use http::{Method, Response, StatusCode};
use percent_encoding::percent_decode_str;
use serde_json::{Map, Value, json};
use url::form_urlencoded;
use zirbana_accounts::http::parse;
use zirbana_accounts_tests::{Bytes, Cloud, Reply, Request, reply};

use crate::repositories::{git, http_backend};

// --- [VALUES] --------------------------------------------------------------------------

const API: &str = "https://api.github.com";
const VERSION: &str = "2026-03-10";

pub const TOKEN: &str = "ghs_16C7e42F292c6912E7710c838347Ae178B4a";

pub const LOGIN: &str = "Basic eC1hY2Nlc3MtdG9rZW46Z2hzXzE2QzdlNDJGMjkyYzY5MTJFNzcxMGM4MzgzNDdBZTE3OEI0YQ==";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct State {
    pub repositories: Vec<(&'static str, u64)>,
    pub pulls: BTreeMap<u64, VecDeque<Value>>,
    pub merges: BTreeMap<String, Vec<Value>>,
    pub pull_commits: BTreeMap<u64, Vec<Value>>,
    pub conclusions: BTreeMap<u64, Option<&'static str>>,
    pub comments: BTreeMap<u64, Vec<Value>>,
    pub deployments: Vec<Value>,
    pub deployment_statuses: BTreeMap<u64, Vec<Value>>,
    pub commit_statuses: BTreeMap<String, Vec<Value>>,
    pub checks: BTreeMap<String, Vec<Value>>,
    pub stale_reads: usize,
    pub listed_latest: bool,
    pub links: Option<&'static str>,
    pub redirects: BTreeMap<&'static str, &'static str>,
    pub logins: BTreeSet<(String, Option<String>)>,
    pub is_private: bool,
}

impl State {
    fn publication(&mut self, subject: &[&str], request: &Request<Bytes>) -> Option<Reply> {
        let posted = parse::<Map<String, Value>>(request.body()).ok();
        if let Some(message) = posted.as_ref().and_then(|fields| refusal(subject, fields)) {
            return Some(reply(StatusCode::UNPROCESSABLE_ENTITY, json!({ "message": message, "status": "422" }).to_string()));
        }
        let history = match (request.method(), subject) {
            (&Method::PATCH, ["issues", "comments", id]) => return revised(self.comments.values_mut(), id, posted?),
            (&Method::PATCH, ["check-runs", id]) => return revised(self.checks.values_mut(), id, posted?),
            (&Method::GET, ["commits", sha, "pulls"]) => self.merges.entry((*sha).to_owned()).or_default(),
            (&Method::GET, ["pulls", pull, "commits"]) => self.pull_commits.entry(pull.parse().ok()?).or_default(),
            (&Method::GET, ["commits", sha, "check-runs"]) => self.checks.entry((*sha).to_owned()).or_default(),
            (&Method::POST, ["check-runs"]) => self.checks.entry(posted.as_ref()?.get("head_sha")?.as_str()?.to_owned()).or_default(),
            (_, ["issues", pull, "comments"]) => self.comments.entry(pull.parse().ok()?).or_default(),
            (_, ["deployments"]) => &mut self.deployments,
            (_, ["deployments", id, "statuses"]) => self.deployment_statuses.entry(id.parse().ok()?).or_default(),
            (&Method::GET, ["commits", sha, "statuses"]) | (&Method::POST, ["statuses", sha]) => self.commit_statuses.entry((*sha).to_owned()).or_default(),
            _ => return None,
        };
        match *request.method() {
            Method::POST => {
                let mut fields = posted?;
                let id = history.len() + 1;
                fields.insert("id".to_owned(), id.into());
                fields.insert("html_url".to_owned(), format!("https://github.com{}#{id}", request.uri().path()).into());
                let sha = fields.get("ref").cloned();
                fields.extend(sha.map(|sha| ("sha".to_owned(), sha)));
                let created = Value::Object(fields);
                let response = reply(StatusCode::CREATED, created.to_string());
                history.insert(0, created);
                self.listed_latest = false;
                Some(response)
            }
            Method::GET => {
                let visible = match history.as_slice() {
                    [_, earlier @ ..] if self.stale_reads > 0 => {
                        self.stale_reads -= 1;
                        earlier
                    }
                    all => all,
                };
                let mut filters = form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes()).collect::<BTreeMap<_, _>>();
                let limit = filters.remove("per_page")?.parse::<usize>().ok()?;
                let offset = filters.remove("after").map_or(Ok(0), |after| after.parse::<usize>()).ok()?;
                let field = |key: &str| if key == "check_name" { "name" } else { key }.to_owned();
                let matches = |post: &&Value| filters.iter().filter(|(key, _)| *key != "filter").all(|(key, value)| post.get(field(key)).and_then(Value::as_str) == Some(value.as_ref()));
                let selected = visible.iter().filter(matches).skip(offset).collect::<Vec<_>>();
                let (page, rest) = selected.split_at(selected.len().min(limit));
                let position = [("per_page", limit.to_string()), ("after", (offset + limit).to_string())];
                let next = || {
                    let query = form_urlencoded::Serializer::new(String::new()).extend_pairs(&filters).extend_pairs(&position).finish();
                    format!("<{API}{}?{query}>; rel=\"next\"", request.uri().path())
                };
                let links = self.links.take().map(str::to_owned).or_else(|| (!rest.is_empty()).then(next));
                let response = links.map_or_else(Response::builder, |links| Response::builder().header(LINK, links));
                let listing = match subject {
                    [.., "check-runs"] => json!({ "total_count": selected.len(), "check_runs": page }),
                    _ => json!(page),
                };
                self.listed_latest = history.first().is_some_and(|latest| page.first() == Some(&latest));
                response.body(listing.to_string().into()).ok()
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CodeHosts {
    folder: Option<PathBuf>,
    state: Arc<Mutex<State>>,
}

impl CodeHosts {
    pub fn new(folder: &Path, state: State) -> Self { Self { folder: Some(folder.to_owned()), ..Self::without_repositories(state) } }

    pub fn without_repositories(state: State) -> Self { Self { folder: None, state: Arc::new(Mutex::new(state)) } }

    pub fn state(&self) -> MutexGuard<'_, State> { self.state.lock() }

    pub fn repository(&self, name: &str) -> PathBuf { self.folder.iter().collect::<PathBuf>().join(format!("github.com/{name}.git")) }

    fn github(&self, request: &Request<Bytes>) -> Option<Reply> {
        let segments = request.uri().path().split('/').skip(1).map(|part| percent_decode_str(part).decode_utf8_lossy()).collect::<Vec<_>>();
        let current_name = |id: u64| self.state().repositories.iter().find_map(|&(name, candidate)| (candidate == id).then_some(name));
        match segments.iter().map(AsRef::as_ref).collect::<Vec<&str>>().as_slice() {
            ["repos", owner, name] => {
                let &(requested, id) = self.state().repositories.iter().find(|(full, _)| full.split_once('/') == Some((owner, name)))?;
                match current_name(id)? {
                    current if current == requested => repository(id, current),
                    _ => {
                        let url = format!("{API}/repositories/{id}");
                        let body = json!({ "message": "Moved Permanently", "url": url, "documentation_url": "https://docs.github.com/rest" });
                        Response::builder().status(StatusCode::MOVED_PERMANENTLY).header(LOCATION, url).body(body.to_string().into()).ok()
                    }
                }
            }
            ["repositories", id] => {
                let id = id.parse().ok()?;
                repository(id, current_name(id)?)
            }
            ["repositories", id, "git", "ref", "heads", branch @ ..] => {
                let repository = self.repository(current_name(id.parse().ok()?)?);
                let reference = format!("refs/heads/{}", branch.join("/"));
                let sha = fs_err::read_to_string(repository.join(".git").join(&reference)).ok()?;
                let kind = git(&repository, &["cat-file", "-t", sha.trim()]).ok()?;
                Some(reply(StatusCode::OK, json!({ "ref": reference, "object": { "type": kind, "sha": sha.trim() } }).to_string()))
            }
            ["repositories", id, "pulls", number] => {
                current_name(id.parse().ok()?)?;
                let mut state = self.state();
                let revisions = state.pulls.get_mut(&number.parse().ok()?)?;
                let body = match revisions.len() {
                    0 | 1 => revisions.front()?.to_string(),
                    _ => revisions.pop_front()?.to_string(),
                };
                Some(reply(StatusCode::OK, body))
            }
            ["repositories", id, "actions", "runs", run, "attempts", attempt] => {
                current_name(id.parse().ok()?)?;
                let conclusion = *self.state().conclusions.get(&run.parse().ok()?)?;
                Some(reply(StatusCode::OK, json!({ "run_attempt": attempt.parse::<u64>().ok()?, "conclusion": conclusion }).to_string()))
            }
            ["repositories", id, subject @ ..] => {
                current_name(id.parse().ok()?)?;
                self.state().publication(subject, request)
            }
            _ => None,
        }
    }
}

#[async_trait]
impl Cloud for CodeHosts {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let header = |name| request.headers().get(name)?.to_str().ok();
        let git_response = |host: &str| {
            let login = header(AUTHORIZATION);
            self.state().logins.insert((host.to_owned(), login.map(str::to_owned)));
            match host {
                "github.com" if login != Some(LOGIN) => Response::builder().status(StatusCode::UNAUTHORIZED).header(WWW_AUTHENTICATE, "Basic realm=\"GitHub\""),
                _ => {
                    let url = format!("https://{host}{}", request.uri());
                    let location = self.state().redirects.iter().find_map(|(from, to)| Some(format!("{to}{}", url.strip_prefix(from)?)))?;
                    Response::builder().status(StatusCode::MOVED_PERMANENTLY).header(LOCATION, location)
                }
            }
            .body(Bytes::new())
            .ok()
        };
        let is_hidden = || self.state().is_private && header(AUTHORIZATION).is_none();
        let is_stranger = || header(AUTHORIZATION).is_some_and(|login| login.strip_prefix("Bearer ") != Some(TOKEN));
        match (header(HOST).unwrap_or_default(), &self.folder) {
            ("api.github.com", _) if request.headers().get("x-github-api-version").is_none_or(|version| version != VERSION) =>
                reply(StatusCode::BAD_REQUEST, json!({ "message": "the stand-in answers one version", "status": "400" }).to_string()),
            ("api.github.com", _) if is_stranger() => reply(StatusCode::UNAUTHORIZED, json!({ "message": "Bad credentials", "status": "401" }).to_string()),
            ("api.github.com", _) if is_hidden() => reply(StatusCode::NOT_FOUND, json!({ "message": "Not Found", "status": "404" }).to_string()),
            ("api.github.com", _) => self.github(&request).unwrap_or_else(|| reply(StatusCode::NOT_FOUND, json!({ "message": "Not Found", "status": "404" }).to_string())),
            (host, _) if let Some(response) = git_response(host) => response,
            (host, Some(folder)) => http_backend(folder, host, &request).await.unwrap_or_else(|error| reply(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())),
            (_, None) => reply(StatusCode::NOT_FOUND, ""),
        }
    }

    fn is_near(&self) -> bool { self.folder.is_none() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn repository(id: u64, name: &str) -> Option<Reply> {
    let (owner, short) = name.split_once('/')?;
    let metadata = json!({ "id": id, "name": short, "owner": { "login": owner }, "default_branch": "main", "clone_url": format!("https://github.com/{name}.git") });
    Some(reply(StatusCode::OK, metadata.to_string()))
}

fn refusal(subject: &[&str], fields: &Map<String, Value>) -> Option<&'static str> {
    const DESCRIPTION_LIMIT: usize = 140;
    let stated = |field: &str| fields.get(field).and_then(Value::as_str).unwrap_or_default();
    let states: &[&str] = match subject {
        ["statuses", _] => &["error", "failure", "pending", "success"],
        ["deployments", _, "statuses"] => &["error", "failure", "inactive", "in_progress", "pending", "queued", "success"],
        ["deployments"] if stated("ref").is_empty() => return Some("a deployment needs a ref"),
        ["deployments"] if fields.get("required_contexts") != Some(&json!([])) => return Some("Conflict: Commit status checks failed for main."),
        ["deployments"] if fields.get("auto_merge") != Some(&json!(false)) => return Some("Conflict merging main into the ref"),
        _ => return None,
    };
    match stated("description").chars().count() {
        _ if !states.contains(&stated("state")) => Some("state is not included in the list"),
        ..=DESCRIPTION_LIMIT => None,
        _ => Some("description is too long (maximum is 140 characters)"),
    }
}

fn revised<'state>(histories: impl IntoIterator<Item = &'state mut Vec<Value>>, id: &str, fields: Map<String, Value>) -> Option<Reply> {
    let id = id.parse::<u64>().ok()?;
    let record = histories.into_iter().flatten().filter_map(Value::as_object_mut).find(|record| record.get("id").and_then(Value::as_u64) == Some(id))?;
    record.extend(fields);
    Some(reply(StatusCode::OK, Value::Object(record.clone()).to_string()))
}

pub fn comment(id: u64, body: &str) -> Value { json!({ "id": id, "body": body, "html_url": format!("https://github.com/acme/shop/pull/1#issuecomment-{id}") }) }

pub fn pull(head: &str, repository: Option<u64>) -> Value {
    json!({
        "number": 1,
        "state": "open",
        "created_at": "2011-01-26T19:01:12Z",
        "closed_at": null,
        "merged_at": null,
        "base": { "ref": "main", "sha": "6dcb09b5b57875f334f61aebed695e2e4193db5e", "repo": { "id": 1_296_269 } },
        "head": { "ref": "new-topic", "sha": head, "repo": repository.map(|id| json!({ "id": id })) }
    })
}
