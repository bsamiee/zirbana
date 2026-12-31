use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use http::StatusCode;
use http::header::{AUTHORIZATION, HOST, HeaderValue, WWW_AUTHENTICATE};
use percent_encoding::percent_decode_str;
use serde_json::json;
use zirbana_accounts_tests::{Bytes, Cloud, Objects, Outcome, Reply, Request, Shelf, reply};

use crate::repositories::{git, http_backend};

// --- [VALUES] --------------------------------------------------------------------------

pub const TOKEN: &str = "ghs_16C7e42F292c6912E7710c838347Ae178B4a";

pub const LOGIN: &str = "Basic eC1hY2Nlc3MtdG9rZW46Z2hzXzE2QzdlNDJGMjkyYzY5MTJFNzcxMGM4MzgzNDdBZTE3OEI0YQ==";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CodeHosts {
    folder: PathBuf,
    pub github: Arc<Shelf>,
    logins: Arc<Mutex<BTreeSet<(String, Option<String>)>>>,
}

impl CodeHosts {
    pub fn new(folder: &Path, prepare: impl Fn(&mut Objects) + Send + Sync + 'static) -> Self { Self { folder: folder.to_owned(), github: Arc::new(Shelf::github(prepare)), logins: Arc::default() } }

    pub fn repository(&self, name: &str) -> PathBuf { self.folder.join(format!("github.com/{name}.git")) }

    pub fn logins(&self) -> BTreeSet<(String, Option<String>)> { self.logins.lock().clone() }

    fn tip(&self, path: &str) -> Option<Reply> {
        let (repository, branch) = path.strip_prefix('/')?.split_once("/git/ref/heads/")?;
        let name = self.github.change(|objects| objects.get(repository)?.get("full_name")?.as_str().map(str::to_owned))?;
        let reference = format!("refs/heads/{}", percent_decode_str(branch).decode_utf8_lossy());
        let sha = git(&self.repository(&name), &["rev-parse", "--verify", &reference]).ok()?;
        Some(reply(StatusCode::OK, json!({ "ref": reference, "object": { "type": "commit", "sha": sha } }).to_string()))
    }
}

#[async_trait]
impl Cloud for CodeHosts {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let header = |name| request.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_owned);
        let (host, login) = (header(HOST).unwrap_or_default(), header(AUTHORIZATION));
        if host == "api.github.com" {
            return match self.tip(request.uri().path()) {
                Some(tip) => tip,
                None => self.github.answer(request).await,
            };
        }
        let is_welcome = host != "github.com" || login.as_deref() == Some(LOGIN);
        self.logins.lock().insert((host.clone(), login));
        if is_welcome {
            return http_backend(&self.folder, &host, &request).await.unwrap_or_else(|error| reply(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()));
        }
        let mut challenge = reply(StatusCode::UNAUTHORIZED, "");
        challenge.headers_mut().insert(WWW_AUTHENTICATE, HeaderValue::from_static("Basic realm=\"GitHub\""));
        challenge
    }

    async fn reset(&self) -> Outcome { self.github.reset().await }

    fn is_near(&self) -> bool { false }
}
