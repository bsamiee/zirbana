use core::num::NonZero;
use core::time::Duration;
use std::path::Path;

use gix::ObjectId;
use gix::bstr::ByteSlice;
use gix::remote::Direction;
use gix::url::Scheme;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use tempfile::TempDir;
use url::Url;
use zirbana_accounts::http::{Client, parse};
use zirbana_accounts::{Provider, ProviderError};
use zirbana_terminal::process::ExitStatus;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    pub repository: NonZero<u64>,
    #[serde_as(as = "DisplayFromStr")]
    #[serde(rename = "commit")]
    pub id: ObjectId,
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

#[derive(Debug, Clone, Deserialize)]
pub struct Revision {
    #[serde(rename = "ref")]
    pub branch: String,
    pub sha: String,
    #[serde(rename = "repo")]
    pub repository: Option<Origin>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Origin {
    pub id: NonZero<u64>,
}

fn is_open<'de, D: serde::Deserializer<'de>>(state: D) -> Result<bool, D::Error> { String::deserialize(state).map(|state| state == "open") }

#[derive(Debug, Deserialize)]
struct Repository {
    id: NonZero<u64>,
    name: String,
    owner: Owner,
    default_branch: String,
    clone_url: Url,
}

#[derive(Debug, Deserialize)]
struct Owner {
    login: String,
}

#[derive(Debug)]
pub struct GitHub {
    client: Client,
    repository: Repository,
}

#[derive(Debug, thiserror::Error)]
pub enum GitHubError {
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error("the origin remote must identify a GitHub owner and repository")]
    Origin,
    #[error(transparent)]
    GitHub(#[from] ProviderError),
    #[error("GitHub returned a non-commit object for {0}")]
    NotCommit(String),
    #[error("the commit {sha} has an invalid object ID")]
    Commit { sha: String, source: <ObjectId as core::str::FromStr>::Err },
    #[error("source belongs to repository {source_id}, but the selected repository is {available}")]
    WrongOrigin { source_id: NonZero<u64>, available: NonZero<u64> },
    #[error("Git could not check out {commit}: {stderr}")]
    Clone { commit: ObjectId, status: ExitStatus, stderr: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl GitHub {
    pub async fn open(client: Client, owner: &str, name: &str) -> Result<Self, GitHubError> {
        #[derive(Deserialize)]
        struct Moved {
            url: Url,
        }
        let repository = match client.get(["repos", owner, name], &[]).await {
            Err(ProviderError::Answered { status, body, .. }) if status.is_redirection() => {
                let Moved { url } = parse(body.as_bytes()).map_err(ProviderError::sdk(Provider::Github, "read where the repository moved"))?;
                client.get(["repositories", url.path_segments().and_then(|mut path| path.next_back()).unwrap_or_default()], &[]).await?
            }
            described => described?,
        };
        Ok(Self { client, repository })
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
        #[serde(tag = "type", rename_all = "lowercase")]
        enum Object {
            Commit {
                sha: String,
            },
            #[serde(other)]
            Other,
        }
        match self.read(["git", "ref", "heads"].into_iter().chain(branch.split('/'))).await? {
            Reference { object: Object::Commit { sha } } => self.commit(&sha),
            Reference { object: Object::Other } => Err(GitHubError::NotCommit(branch.to_owned())),
        }
    }

    pub async fn pull(&self, number: NonZero<u64>) -> Result<PullRequest, GitHubError> { self.read(["pulls", &number.to_string()]).await }

    pub fn commit(&self, sha: &str) -> Result<Commit, GitHubError> {
        let id = ObjectId::from_hex(sha.as_bytes()).map_err(|source| GitHubError::Commit { sha: sha.to_owned(), source })?;
        Ok(Commit { repository: self.repository.id, id })
    }

    pub async fn checkout(&self, source: Commit, credential: Option<&SecretString>, scratch: &Path, stop_within: Duration) -> Result<TempDir, GitHubError> {
        (source.repository == self.repository.id).ok_or(GitHubError::WrongOrigin { source_id: source.repository, available: self.repository.id })?;
        crate::checkout::clone(&self.repository.clone_url, source.id, credential, scratch, stop_within).await
    }

    async fn read<'path, T>(&'path self, path: impl IntoIterator<Item = &'path str>) -> Result<T, GitHubError>
    where T: DeserializeOwned {
        let Repository { name, owner: Owner { login }, .. } = &self.repository;
        Ok(self.client.get(["repos", login, name].into_iter().chain(path), &[]).await?)
    }
}

pub fn origin(root: &Path) -> Result<(String, String), GitHubError> {
    let checkout = gix::discover(root)?;
    let origin = checkout.find_remote("origin")?;
    let is_hosted = |url: &&gix::Url| match url.host() {
        Some(host) if host.eq_ignore_ascii_case("github.com") => matches!(url.scheme, Scheme::Https | Scheme::Ssh | Scheme::Git),
        Some(host) if host.eq_ignore_ascii_case("ssh.github.com") => url.scheme == Scheme::Ssh,
        _ => false,
    };
    let url = origin.url(Direction::Fetch).filter(is_hosted).ok_or(GitHubError::Origin)?;
    let path = url.path_query_fragment().path.to_str().map_err(|_| GitHubError::Origin)?.trim_matches('/');
    let (owner, name) = path.split_once('/').filter(|(_, name)| !name.contains('/')).ok_or(GitHubError::Origin)?;
    Ok((owner.to_owned(), name.strip_suffix(".git").unwrap_or(name).to_owned()))
}
