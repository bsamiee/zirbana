use core::{future::ready, iter, num::NonZero};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::{env, path::Path};

use futures::TryStreamExt;
use gix::{ObjectId, bstr::ByteSlice, remote::Direction, url::Scheme};
use http::StatusCode;
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_with::{As, DisplayFromStr};
use tempfile::TempDir;
use url::Url;
use zirbana_accounts::http::Client;
use zirbana_accounts::{Provider, ProviderError};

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

#[derive(Deserialize)]
struct Object {
    #[serde(with = "As::<DisplayFromStr>")]
    sha: ObjectId,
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
    #[serde(with = "As::<DisplayFromStr>")]
    pub sha: ObjectId,
    #[serde(rename = "repo")]
    pub repository: Option<Origin>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullRequest {
    pub number: NonZero<u64>,
    #[serde(rename = "created_at")]
    pub created: Timestamp,
    #[serde(rename = "closed_at")]
    pub closed: Option<Timestamp>,
    #[serde(rename = "merged_at")]
    pub merged: Option<Timestamp>,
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
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::GitHub(source) => source.kind(),
            Self::Limited { .. } | Self::NotEnded { .. } => ErrorKind::ResourceBusy,
            Self::Checkout(source) => source.kind(),
            Self::Io(source) => source.kind(),
            Self::Git(_) => ErrorKind::Other,
            Self::Address | Self::OtherRepository { .. } | Self::Variable(_) | Self::Event(_) => ErrorKind::InvalidInput,
        }
    }
}

// --- [CLIENT]

#[derive(Debug, Clone)]
pub struct GitHub {
    api: Client,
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
        let api = api::connect(client);
        let repository = api.get::<Repository>(path, &[]).await?;
        Ok(Self { api: api.at(["repositories", &repository.id.to_string()])?, repository })
    }

    pub fn fenced<F>(self, fence: impl Fn() -> F + Send + Sync + 'static) -> Self
    where F: Future<Output = io::Result<()>> + Send + 'static {
        Self { api: self.api.fenced(fence), ..self }
    }

    pub const fn id(&self) -> NonZero<u64> { self.repository.id }

    pub fn default_branch(&self) -> &str { &self.repository.default_branch }

    // --- [COMMITS]

    fn own(&self, Commit { repository: commit, id }: Commit) -> Result<ObjectId, GitHubError> {
        let selected = self.id();
        (commit == selected).then_some(id).ok_or(GitHubError::OtherRepository { commit, selected })
    }

    pub async fn checkout(&self, commit: Commit, token: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
        let id = self.own(commit)?;
        let url = &self.repository.clone_url;
        let ssh_addresses: &[&str] = match url.host_str() {
            Some("github.com") => &["ssh://git@ssh.github.com:443/"],
            Some(_) | None => &[],
        };
        Ok(Remote { url, login: token.map(|token| ("x-access-token", token)), ssh_addresses }.checkout(id, scratch).await?)
    }

    pub async fn head(&self, branch: &str) -> Result<Commit, GitHubError> {
        #[derive(Deserialize)]
        struct Reference {
            object: Object,
        }
        let Reference { object: Object { sha } } = self.api.get(iter::chain(["git", "ref", "heads"], branch.split('/')), &[]).await?;
        Ok(Commit { repository: self.id(), id: sha })
    }

    // --- [PULL_REQUESTS]

    pub async fn pull(&self, number: NonZero<u64>) -> Result<PullRequest, GitHubError> { Ok(self.api.get(["pulls", &number.to_string()], &[]).await?) }

    pub async fn merged_pulls(&self, commits: impl IntoIterator<Item = Commit>, branch: &str) -> Result<BTreeSet<NonZero<u64>>, GitHubError> {
        const LOOKUPS: usize = 100;
        let mut open = commits.into_iter().map(|commit| self.own(commit)).collect::<Result<Vec<_>, _>>()?;
        let mut pulls = BTreeSet::new();
        for _ in 0..LOOKUPS {
            let Some(sha) = open.pop() else { break };
            let associated = self.api.rows::<PullRequest>(["commits", &sha.to_string(), "pulls"], []);
            for PullRequest { number, .. } in associated.try_filter(|pull| ready(pull.merged.is_some() && pull.base.branch == branch)).try_collect::<Vec<_>>().await? {
                if pulls.insert(number) && !open.is_empty() {
                    let own = self.api.rows::<Object>(["pulls", &number.to_string(), "commits"], []).map_ok(|commit| commit.sha).try_collect::<BTreeSet<_>>().await?;
                    open.retain(|sha| !own.contains(sha));
                }
            }
        }
        Ok(pulls)
    }

    // --- [WORKFLOW_RUNS]

    pub async fn has_ended(&self, run: &actions::Run) -> Result<bool, GitHubError> {
        #[derive(Deserialize)]
        struct Reported {
            conclusion: Option<String>,
        }
        let reported = self.api.find::<Reported>(["actions", "runs", &run.id.to_string(), "attempts", &run.attempt.to_string()]).await?;
        Ok(reported.is_none_or(|reported| reported.conclusion.is_some()))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use deployments::{Deployment, DeploymentRecord, DeploymentState, DeploymentStatus, DeploymentTier};
pub use publications::{Attempt, Check, CheckOutput, CheckState, Comment, CommitState, CommitStatus, Conclusion, Publication};
