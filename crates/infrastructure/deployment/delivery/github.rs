use core::num::NonZero;
use std::path::Path;

use gix::ObjectId;
use gix::bstr::ByteSlice;
use gix::remote::Direction;
use gix::url::Scheme;
use hmac_sha256::Hash;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use url::Url;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::provider::github;
use zirbana::quantities::Duration;
use zirbana::reference::{Id, Kind};
use zirbana_accounts::ProviderError;
use zirbana_accounts::http::Client;
use zirbana_state::journal::ReleaseSource;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Preview {
    pub(crate) source: ReleaseSource,
    pub(crate) pull: NonZero<u64>,
    pub(crate) expires: Timestamp,
}

impl Preview {
    pub(crate) fn environment(self, production: &Name) -> Result<Id<{ Kind::Environment }>, InvalidValue> {
        Name::try_new(format!("pr-{}-{}", self.pull, preview_namespace(self.source.repository, production))).and_then(Id::try_from)
    }
}

#[derive(Debug)]
pub(crate) enum Pull {
    OtherBranch,
    OpenWithoutPreview,
    Stage(Preview),
    Retire(Result<Option<ReleaseSource>, GitHubError>),
}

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
pub(crate) struct GitHub {
    client: Client,
    repository: Repository,
}

impl GitHub {
    pub(crate) async fn open(client: Client, account: &str, name: &str) -> Result<Self, GitHubError> {
        let repository = client.get(["repos", account, name], &[]).await?;
        Ok(Self { client, repository })
    }

    #[must_use]
    pub(crate) const fn id(&self) -> NonZero<u64> { self.repository.id }

    pub(crate) fn branch<'branch>(&'branch self, stated: Option<&'branch str>) -> Result<&'branch str, GitHubError> {
        let branch = stated.unwrap_or(&self.repository.default_branch);
        github::valid_branch(branch).ok_or_else(|| GitHubError::InvalidBranch(branch.to_owned()))?;
        Ok(branch)
    }

    pub(crate) async fn head(&self, branch: &str) -> Result<ReleaseSource, GitHubError> {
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
        github::valid_branch(branch).ok_or_else(|| GitHubError::InvalidBranch(branch.to_owned()))?;
        match self.read(["git", "ref", "heads"].into_iter().chain(branch.split('/'))).await? {
            Reference { object: Object::Commit { sha } } => self.source(&sha),
            Reference { object: Object::Other } => Err(GitHubError::NotCommit(branch.to_owned())),
        }
    }

    pub(crate) async fn pull(&self, branch: &str, number: NonZero<u64>, previews: Option<Duration>, now: Timestamp) -> Result<Pull, GitHubError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum Status {
            Open,
            Closed,
        }
        #[derive(Deserialize)]
        struct Origin {
            id: NonZero<u64>,
        }
        #[derive(Deserialize)]
        struct Revision {
            r#ref: String,
            sha: String,
            repo: Option<Origin>,
        }
        #[derive(Deserialize)]
        struct PullRequest {
            state: Status,
            merged: bool,
            merge_commit_sha: Option<String>,
            created_at: Timestamp,
            base: Revision,
            head: Revision,
        }
        let pull: PullRequest = self.read(["pulls", &number.to_string()]).await?;
        match (pull.state, previews, pull.head.repo) {
            (Status::Closed, ..) => {
                let promotion = async {
                    match (pull.merged && pull.base.r#ref == branch, pull.merge_commit_sha) {
                        (true, Some(merge)) => {
                            let merged = self.source(&merge)?;
                            Ok((self.head(branch).await? == merged).then_some(merged))
                        }
                        (true, None) => Err(GitHubError::MissingMerge(number)),
                        (false, _) => Ok(None),
                    }
                }
                .await;
                Ok(Pull::Retire(promotion))
            }
            (Status::Open, ..) if pull.base.r#ref != branch => Ok(Pull::OtherBranch),
            (Status::Open, Some(lifetime), Some(origin)) if origin.id == self.repository.id => {
                let expires = pull.created_at.checked_add(*lifetime.as_ref())?;
                if now < expires { Ok(Pull::Stage(Preview { source: self.source(&pull.head.sha)?, pull: number, expires })) } else { Ok(Pull::Retire(Ok(None))) }
            }
            (Status::Open, ..) => Ok(Pull::OpenWithoutPreview),
        }
    }

    pub(crate) async fn checkout(&self, source: ReleaseSource, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
        (source.repository == self.repository.id).ok_or(GitHubError::WrongOrigin { source_id: source.repository, available: self.repository.id })?;
        super::checkout::clone(&self.repository.clone_url, source, credential, scratch).await
    }

    async fn read<'path, T>(&'path self, path: impl IntoIterator<Item = &'path str>) -> Result<T, GitHubError>
    where T: DeserializeOwned {
        let Repository { name, owner: Owner { login }, .. } = &self.repository;
        Ok(self.client.get(["repos", login, name].into_iter().chain(path), &[]).await?)
    }

    fn source(&self, sha: &str) -> Result<ReleaseSource, GitHubError> {
        let commit = ObjectId::from_hex(sha.as_bytes()).map_err(|source| GitHubError::Commit { sha: sha.to_owned(), source })?;
        Ok(ReleaseSource { repository: self.repository.id, commit })
    }
}

pub(crate) fn github_origin(root: &Path) -> Result<github::Repository, GitHubError> {
    let checkout = gix::discover(root)?;
    let origin = checkout.find_remote("origin")?;
    let url = origin
        .url(Direction::Fetch)
        .filter(|url| match url.host() {
            Some(host) if host.eq_ignore_ascii_case("github.com") => matches!(url.scheme, Scheme::Https | Scheme::Ssh | Scheme::Git),
            Some(host) if host.eq_ignore_ascii_case("ssh.github.com") => url.scheme == Scheme::Ssh,
            _ => false,
        })
        .ok_or(GitHubError::Origin)?;
    let path = url.path_query_fragment().path.to_str().map_err(|_| GitHubError::Origin)?.trim_matches('/');
    path.parse().map_err(|_| GitHubError::Origin)
}

#[derive(Debug, thiserror::Error)]
pub enum GitHubError {
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error("the origin remote must identify a GitHub owner and repository")]
    Origin,
    #[error(transparent)]
    GitHub(#[from] ProviderError),
    #[error("GitHub branch name {0} is invalid")]
    InvalidBranch(String),
    #[error("GitHub returned a non-commit object for {0}")]
    NotCommit(String),
    #[error("GitHub did not provide a merge commit for pull request {0}")]
    MissingMerge(NonZero<u64>),
    #[error("the commit {sha} has an invalid object ID")]
    Commit { sha: String, source: <ObjectId as core::str::FromStr>::Err },
    #[error("source belongs to repository {source_id}, but the selected repository is {available}")]
    WrongOrigin { source_id: NonZero<u64>, available: NonZero<u64> },
    #[error("Git could not check out {commit}: {stderr}")]
    Clone { commit: ObjectId, status: zirbana_terminal::process::ExitStatus, stderr: String },
    #[error("the preview expiry exceeds the timestamp range")]
    Expiry(#[from] jiff::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn preview_namespace(repository: NonZero<u64>, production: &Name) -> String {
    let mut scope = Hash::new();
    scope.update(repository.get().to_be_bytes());
    scope.update(production.as_ref().as_bytes());
    hex::encode(&scope.finalize()[..16])
}
