use core::{future::ready, iter, num::NonZero};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::{env, path::Path};

use futures::TryStreamExt;
use gix::{bstr::ByteSlice, remote::Direction, url::Scheme};
use http::StatusCode;
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use tempfile::TempDir;
use url::Url;
use zirbana_accounts::http::Client;
use zirbana_accounts::{Provider, ProviderError, present};

use self::api::{Api, Listing};
use crate::checkout::{CheckoutError, Commit, Remote};

// --- [MODULES] -------------------------------------------------------------------------

pub mod actions;
mod api;
mod deployments;
mod publications;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPOSITORIES]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{owner}/{name}")]
pub struct RepositoryName {
    pub owner: String,
    pub name: String,
}

impl RepositoryName {
    pub fn origin(folder: &Path) -> Result<Self, GitHubError> {
        let repository = gix::discover(folder)?;
        let remote = repository.find_remote("origin")?;
        remote.url(Direction::Fetch).and_then(Self::addressed).ok_or(GitHubError::Address)
    }

    pub fn from_address(address: &str) -> Result<Self, GitHubError> { gix::Url::try_from(address).ok().as_ref().and_then(Self::addressed).ok_or(GitHubError::Address) }

    fn addressed(url: &gix::Url) -> Option<Self> {
        let is_github = match url.host()? {
            host if host.eq_ignore_ascii_case("github.com") => matches!(url.scheme, Scheme::Https | Scheme::Ssh | Scheme::Git),
            host => host.eq_ignore_ascii_case("ssh.github.com") && url.scheme == Scheme::Ssh,
        };
        let (owner, name) = url.path_query_fragment().path.to_str().ok()?.trim_matches('/').split_once('/')?;
        let name = name.strip_suffix(".git").unwrap_or(name);
        (is_github && !name.is_empty() && !name.contains('/')).then(|| Self { owner: owner.to_owned(), name: name.to_owned() })
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Repository {
    id: NonZero<u64>,
    default_branch: String,
    clone_url: Url,
}

// --- [PULL_REQUESTS]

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
    #[serde(rename = "created_at")]
    pub created: Timestamp,
    pub base: Revision,
    pub head: Revision,
}

// --- [ERRORS]

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GitHubError {
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error("the remote names no owner and repository at github.com")]
    Address,
    #[error(transparent)]
    GitHub(ProviderError),
    #[error("GitHub takes no further requests from this caller until {until}")]
    Limited { until: Timestamp, source: ProviderError },
    #[error("the commit {sha} has an invalid object ID")]
    Commit { sha: String, source: gix::Error },
    #[error("the commit belongs to repository {commit}, and the selected one is {selected}")]
    OtherRepository { commit: NonZero<u64>, selected: NonZero<u64> },
    #[error("no job of {run} has ended a deployment to `{environment}`")]
    NotEnded { run: Url, environment: String },
    #[error(transparent)]
    Checkout(#[from] CheckoutError),
    #[error("`{0}` of this Actions job is missing or malformed")]
    Variable(&'static str),
    #[error("the payload of this Actions event is unreadable")]
    Event(#[source] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<ProviderError> for GitHubError {
    fn from(source: ProviderError) -> Self {
        let until = match source {
            ProviderError::Answered { status: StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS, after: Some(pause), .. } => Timestamp::now().checked_add(pause).ok(),
            _ => None,
        };
        match until {
            Some(until) => Self::Limited { until, source },
            None => Self::GitHub(source),
        }
    }
}

impl GitHubError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::GitHub(source) => source.kind(),
            Self::Limited { .. } | Self::NotEnded { .. } => ErrorKind::ResourceBusy,
            Self::Checkout(source) => source.kind(),
            Self::Io(source) => source.kind(),
            Self::Git(_) => ErrorKind::Other,
            Self::Address | Self::Commit { .. } | Self::OtherRepository { .. } | Self::Variable(_) | Self::Event(_) => ErrorKind::InvalidInput,
        }
    }
}

// --- [CLIENT]

#[derive(Debug, Clone)]
pub struct GitHub {
    api: Api,
    repository: Repository,
}

impl GitHub {
    pub fn client(token: Option<&SecretString>) -> Result<Client, ProviderError> {
        let address = env::var("GITHUB_API_URL").ok().filter(|address| !address.is_empty());
        let client = Client::hosted(Provider::Github, address.as_deref().unwrap_or("https://api.github.com"))?;
        match token {
            Some(token) => client.authorized("Bearer", token.expose_secret()),
            None => Ok(client),
        }
    }

    pub async fn open(client: Client, name: &RepositoryName) -> Result<Self, GitHubError> { Self::lookup(client, ["repos", &name.owner, &name.name]).await }

    pub async fn by_id(client: Client, id: NonZero<u64>) -> Result<Self, GitHubError> { Self::lookup(client, ["repositories", &id.to_string()]).await }

    async fn lookup<'path>(client: Client, path: impl IntoIterator<Item = &'path str>) -> Result<Self, GitHubError> {
        let api = Api::new(client);
        let repository = api.get::<Repository>(path).await?;
        Ok(Self { api: api.at(["repositories", &repository.id.to_string()])?, repository })
    }

    #[must_use]
    pub fn fenced<F>(self, fence: impl Fn() -> F + Send + Sync + 'static) -> Self
    where F: Future<Output = io::Result<()>> + Send + 'static {
        Self { api: self.api.fenced(fence), ..self }
    }

    #[must_use]
    pub const fn id(&self) -> NonZero<u64> { self.repository.id }

    #[must_use]
    pub fn default_branch(&self) -> &str { &self.repository.default_branch }

    // --- [COMMITS]

    pub fn commit(&self, sha: &str) -> Result<Commit, GitHubError> { commit(self.id(), sha) }

    fn require_repository(&self, Commit { repository: commit, .. }: Commit) -> Result<(), GitHubError> {
        let selected = self.id();
        (commit == selected).ok_or(GitHubError::OtherRepository { commit, selected })
    }

    fn sha(&self, commit: Commit) -> Result<String, GitHubError> { self.require_repository(commit).map(|()| commit.id.to_string()) }

    pub async fn checkout(&self, commit: Commit, token: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
        self.require_repository(commit)?;
        let url = &self.repository.clone_url;
        let ssh_addresses: &[&str] = match url.host_str() {
            Some("github.com") => &["ssh://git@ssh.github.com:443/"],
            Some(_) | None => &[],
        };
        Ok(Remote { url, login: token.map(|token| ("x-access-token", token)), ssh_addresses }.checkout(commit.id, scratch).await?)
    }

    pub async fn head(&self, branch: &str) -> Result<Commit, GitHubError> {
        #[derive(Deserialize)]
        struct Reference {
            object: Object,
        }
        #[derive(Deserialize)]
        struct Object {
            sha: String,
        }
        let Reference { object } = self.api.get(iter::chain(["git", "ref", "heads"], branch.split('/'))).await?;
        self.commit(&object.sha)
    }

    // --- [PULL_REQUESTS]

    pub async fn pull(&self, number: NonZero<u64>) -> Result<PullRequest, GitHubError> { Ok(self.api.get(["pulls", &number.to_string()]).await?) }

    pub async fn merged_pulls(&self, commits: impl IntoIterator<Item = Commit>, branch: &str) -> Result<BTreeSet<NonZero<u64>>, GitHubError> {
        const LOOKUPS: usize = 100;
        let mut open = commits.into_iter().map(|commit| self.sha(commit)).collect::<Result<Vec<_>, _>>()?;
        let mut pulls = BTreeSet::new();
        for _ in 0..LOOKUPS {
            let Some(sha) = open.pop() else { break };
            for pull in self.merged_with(&sha, branch).await? {
                if pulls.insert(pull) && !open.is_empty() {
                    let own = self.commits_of(pull).await?;
                    open.retain(|sha| !own.contains(sha));
                }
            }
        }
        Ok(pulls)
    }

    async fn merged_with(&self, sha: &str, branch: &str) -> Result<Vec<NonZero<u64>>, GitHubError> {
        #[derive(Deserialize)]
        struct Associated {
            number: NonZero<u64>,
            base: Revision,
            merged_at: Option<Timestamp>,
        }
        let associated = self.api.rows::<Vec<Associated>>(Listing { path: &["commits", sha, "pulls"], .. });
        let merged = associated.try_filter(|pull| ready(pull.merged_at.is_some() && pull.base.branch == branch));
        Ok(merged.map_ok(|pull| pull.number).try_collect().await?)
    }

    async fn commits_of(&self, pull: NonZero<u64>) -> Result<BTreeSet<String>, GitHubError> {
        #[derive(Deserialize)]
        struct Listed {
            sha: String,
        }
        let listed = self.api.rows::<Vec<Listed>>(Listing { path: &["pulls", &pull.to_string(), "commits"], .. });
        Ok(listed.map_ok(|commit| commit.sha).try_collect().await?)
    }

    // --- [WORKFLOW_RUNS]

    pub async fn has_ended(&self, run: &actions::Run) -> Result<bool, GitHubError> {
        #[derive(Deserialize)]
        struct Reported {
            conclusion: Option<String>,
        }
        let reported = present(self.api.get::<Reported>(["actions", "runs", &run.id.to_string(), "attempts", &run.attempt.to_string()]).await)?;
        Ok(reported.is_none_or(|reported| reported.conclusion.is_some()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn commit(repository: NonZero<u64>, sha: &str) -> Result<Commit, GitHubError> { sha.parse().map(|id| Commit { repository, id }).map_err(|source| GitHubError::Commit { sha: sha.to_owned(), source }) }

fn is_open<'de, D: serde::Deserializer<'de>>(state: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "lowercase")]
    enum State {
        Open,
        Closed,
    }
    State::deserialize(state).map(|state| matches!(state, State::Open))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use deployments::{Deployment, DeploymentRecord, DeploymentState, DeploymentStatus, DeploymentTier};
pub use publications::{Attempt, Check, CheckOutput, CheckState, Comment, CommitState, CommitStatus, Conclusion};
