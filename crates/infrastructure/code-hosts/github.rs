use core::{iter, num::NonZero};
use std::path::Path;

use gix::ObjectId;
use http::{Method, StatusCode};
use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_with::{As, DisplayFromStr};
use tempfile::TempDir;
use url::Url;
use zirbana_accounts::{ProviderError, http::Client};
use zirbana_terminal::process::CommandError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    pub repository: NonZero<u64>,
    #[serde(rename = "commit", with = "As::<DisplayFromStr>")]
    pub id: ObjectId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Origin {
    pub id: NonZero<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Revision {
    #[serde(rename = "ref")]
    pub branch: String,
    pub sha: String,
    #[serde(rename = "repo")]
    pub repository: Option<Origin>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullRequest {
    pub merged: bool,
    #[serde(rename = "state", deserialize_with = "is_open")]
    pub is_open: bool,
    #[serde(rename = "merge_commit_sha")]
    pub merge: Option<String>,
    #[serde(rename = "created_at")]
    pub created: Timestamp,
    pub base: Revision,
    pub head: Revision,
}

#[derive(Debug, Deserialize)]
struct Repository {
    id: NonZero<u64>,
    default_branch: String,
    clone_url: Url,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GitHubError {
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error("the origin remote must identify a GitHub owner and repository")]
    Origin,
    #[error(transparent)]
    GitHub(#[from] ProviderError),
    #[error("GitHub takes no further requests from this caller until {until}")]
    Limited { until: Timestamp, source: ProviderError },
    #[error("the commit {sha} has an invalid object ID")]
    Commit { sha: String, source: gix::Error },
    #[error("source belongs to repository {source_id}, but the selected repository is {available}")]
    WrongOrigin { source_id: NonZero<u64>, available: NonZero<u64> },
    #[error("Git could not check out {commit}")]
    Clone { commit: ObjectId, source: CommandError },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug)]
pub struct GitHub {
    client: Client,
    repository: Repository,
}

impl GitHub {
    pub async fn open(client: Client, owner: &str, name: &str) -> Result<Self, GitHubError> {
        let repository = get::<Repository>(&client, ["repos", owner, name]).await?;
        Ok(Self { client: client.at(["repositories", &repository.id.to_string()])?, repository })
    }

    #[must_use]
    pub const fn id(&self) -> NonZero<u64> { self.repository.id }

    #[must_use]
    pub fn default_branch(&self) -> &str { &self.repository.default_branch }

    pub async fn head(&self, branch: &str) -> Result<Commit, GitHubError> {
        #[derive(Deserialize)]
        struct Reference {
            object: Object,
        }
        #[derive(Deserialize)]
        struct Object {
            sha: String,
        }
        let Reference { object } = get(&self.client, iter::chain(["git", "ref", "heads"], branch.split('/'))).await?;
        self.commit(&object.sha)
    }

    pub async fn pull(&self, number: NonZero<u64>) -> Result<PullRequest, GitHubError> { get(&self.client, ["pulls", &number.to_string()]).await }

    pub fn commit(&self, sha: &str) -> Result<Commit, GitHubError> { sha.parse().map(|id| Commit { repository: self.id(), id }).map_err(|source| GitHubError::Commit { sha: sha.to_owned(), source }) }

    pub async fn checkout(&self, source: Commit, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
        let available = self.id();
        (source.repository == available).ok_or(GitHubError::WrongOrigin { source_id: source.repository, available })?;
        crate::checkout::create(&self.repository.clone_url, source.id, credential, scratch).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn get<'path, T: DeserializeOwned>(client: &Client, path: impl IntoIterator<Item = &'path str>) -> Result<T, GitHubError> {
    let response = client.send(client.request(Method::GET, path)?).await?;
    let header = |name: &str| response.headers.get(name)?.to_str().ok()?.parse::<i64>().ok();
    let reset = header("x-ratelimit-remaining").filter(|left| *left == 0).and_then(|_| Timestamp::from_second(header("x-ratelimit-reset")?).ok());
    response.decode().map_err(|source| {
        let until = source.retry_after().and_then(|after| Timestamp::now().checked_add(after).ok()).or(reset);
        match (source.status(), until) {
            (Some(StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS), Some(until)) => GitHubError::Limited { until, source },
            _ => source.into(),
        }
    })
}

fn is_open<'de, D: serde::Deserializer<'de>>(state: D) -> Result<bool, D::Error> { String::deserialize(state).map(|state| state == "open") }
