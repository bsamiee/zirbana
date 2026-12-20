use core::num::NonZero;
use std::path::Path;

use gix::ObjectId;
use gix::bstr::ByteSlice;
use gix::remote::Direction;
use gix::url::Scheme;
use hmac_sha256::Hash;
use jiff::Timestamp;
use octocrab::Octocrab;
use octocrab::models::repos::{Object, Ref};
use octocrab::models::{IssueState, Repository, RepositoryId};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use zirbana_document::delivery::valid_branch;
use zirbana_document::error::Refusal;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::measure::Duration;
use zirbana_document::names::Name;
use zirbana_state::journal::ReleaseSource;

pub fn github_origin(root: &Path) -> Result<String, GitHubError> {
    let checkout = gix::discover(root)?;
    let origin = checkout.find_remote("origin")?;
    let url = origin.url(Direction::Fetch)
        .filter(|url| match url.host() {
            Some(host) if host.eq_ignore_ascii_case("github.com") => matches!(url.scheme, Scheme::Https | Scheme::Ssh | Scheme::Git),
            Some(host) if host.eq_ignore_ascii_case("ssh.github.com") => url.scheme == Scheme::Ssh,
            _ => false,
        })
        .ok_or(GitHubError::Origin)?;
    let path = url.path_query_fragment().path.to_str().map_err(|_| GitHubError::Origin)?.trim_matches('/');
    let name = path.strip_suffix(".git").unwrap_or(path);
    match name.split_once('/') {
        Some((owner, repository)) if valid_repository_segment(owner) && valid_repository_segment(repository) => Ok(name.to_owned()),
        _ => Err(GitHubError::Origin),
    }
}

// --- [MODELS] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub source: ReleaseSource,
    pub pull: NonZero<u64>,
    pub expires: Timestamp,
}

impl Preview {
    pub fn environment(self, production: &Name) -> Result<Id<{ Kind::Environment }>, Refusal> {
        Name::try_new(format!("pr-{}-{}", self.pull, preview_namespace(self.source.repository, production))).and_then(Id::try_from)
    }
}

#[derive(Debug)]
pub enum Pull {
    OtherBranch,
    OpenWithoutPreview,
    Stage(Preview),
    Retire(Result<Option<ReleaseSource>, GitHubError>),
}

// --- [GITHUB] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct GitHub<'client> {
    client: &'client Octocrab,
    repository: Repository,
    origin: NonZero<u64>,
    owner: String,
}

impl<'client> GitHub<'client> {
    pub async fn open(client: &'client Octocrab, account: &str, name: &str) -> Result<Self, GitHubError> {
        let repository = client.repos(account, name).get().await?;
        let origin = NonZero::new(repository.id.0).ok_or(GitHubError::MissingRepository)?;
        let owner = repository.owner.as_ref().ok_or(GitHubError::MissingRepository)?.login.clone();
        Ok(Self { client, repository, origin, owner })
    }

    #[must_use]
    pub const fn id(&self) -> NonZero<u64> { self.origin }

    pub fn branch<'branch>(&'branch self, stated: Option<&'branch str>) -> Result<&'branch str, GitHubError> {
        let branch = stated.or(self.repository.default_branch.as_deref()).ok_or(GitHubError::MissingBranch(self.repository.id))?;
        valid_branch(branch).ok_or_else(|| GitHubError::InvalidBranch(branch.to_owned()))?;
        Ok(branch)
    }

    pub async fn head(&self, branch: &str) -> Result<ReleaseSource, GitHubError> {
        valid_branch(branch).ok_or_else(|| GitHubError::InvalidBranch(branch.to_owned()))?;
        let mut path = self.repository.url.clone();
        path.path_segments_mut().map_err(|()| GitHubError::MissingRepository)?.pop_if_empty().extend(["git", "ref", "heads"]).extend(branch.split('/'));
        let reference: Ref = self.client.get(path.path(), None::<&()>).await?;
        match reference.object {
            Object::Commit { sha, .. } => self.source(&sha),
            _ => Err(GitHubError::NotCommit(reference.ref_field)),
        }
    }

    pub async fn pull(&self, branch: &str, number: NonZero<u64>, previews: Option<Duration>, now: Timestamp) -> Result<Pull, GitHubError> {
        let pull = self.client.pulls(&self.owner, &self.repository.name).get(number.get()).await?;
        match pull.state {
            Some(IssueState::Closed) => {
                let promotion = async {
                    match (pull.merged_at.is_some() || pull.merged == Some(true), pull.merge_commit_sha, pull.base.ref_field == branch) {
                        (true, Some(merge), true) => {
                            let merged = self.source(&merge)?;
                            Ok((self.head(branch).await? == merged).then_some(merged))
                        }
                        (true, None, true) => Err(GitHubError::MissingMerge(number)),
                        _ => Ok(None),
                    }
                }
                .await;
                Ok(Pull::Retire(promotion))
            }
            Some(IssueState::Open) if pull.base.ref_field != branch => Ok(Pull::OtherBranch),
            Some(IssueState::Open) => match (previews, pull.head.repo.as_ref()) {
                (Some(lifetime), Some(origin)) if origin.id == self.repository.id => {
                    let started = pull.created_at.ok_or(GitHubError::MissingPullDate(number))?;
                    let expires = started.checked_add(*lifetime.as_ref())?;
                    if now < expires { Ok(Pull::Stage(Preview { source: self.source(&pull.head.sha)?, pull: number, expires })) } else { Ok(Pull::Retire(Ok(None))) }
                }
                _ => Ok(Pull::OpenWithoutPreview),
            },
            _ => Err(GitHubError::MissingPullState(number)),
        }
    }

    pub async fn checkout(&self, source: ReleaseSource, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
        let url = self.repository.clone_url.as_ref().ok_or(GitHubError::MissingClone(self.repository.id))?;
        (source.repository == self.origin).ok_or(GitHubError::WrongOrigin { source_id: source.repository, available: self.origin })?;
        checkout::clone(url, source, credential, scratch).await
    }

    fn source(&self, sha: &str) -> Result<ReleaseSource, GitHubError> {
        let commit = ObjectId::from_hex(sha.as_bytes()).map_err(|source| GitHubError::Commit { sha: sha.to_owned(), source })?;
        Ok(ReleaseSource { repository: self.origin, commit })
    }
}

// --- [ERRORS] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum GitHubError {
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error("the origin remote must identify a GitHub owner and repository")]
    Origin,
    #[error(transparent)]
    GitHub(#[from] octocrab::Error),
    #[error("GitHub did not identify the repository")]
    MissingRepository,
    #[error("GitHub did not provide the default branch for repository {0}")]
    MissingBranch(RepositoryId),
    #[error("GitHub branch name {0} is invalid")]
    InvalidBranch(String),
    #[error("GitHub did not provide a clone URL for repository {0}")]
    MissingClone(RepositoryId),
    #[error("GitHub returned a non-commit object for {0}")]
    NotCommit(String),
    #[error("GitHub did not provide a merge commit for pull request {0}")]
    MissingMerge(NonZero<u64>),
    #[error("GitHub did not provide the creation time for pull request {0}")]
    MissingPullDate(NonZero<u64>),
    #[error("GitHub did not provide the state of pull request {0}")]
    MissingPullState(NonZero<u64>),
    #[error("the commit {sha} has an invalid object ID")]
    Commit { sha: String, source: <ObjectId as core::str::FromStr>::Err },
    #[error("source belongs to repository {source_id}, but the selected repository is {available}")]
    WrongOrigin { source_id: NonZero<u64>, available: NonZero<u64> },
    #[error("Git could not check out {commit}: {stderr}")]
    Clone { commit: ObjectId, status: std::process::ExitStatus, stderr: String },
    #[error("the preview expiry exceeds the timestamp range")]
    Expiry(#[from] jiff::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

// --- [COMPOSITION] ----------------------------------------------------------------------

mod checkout;
mod preview;
pub mod workflow;

fn valid_repository_segment(segment: &str) -> bool {
    !matches!(segment, "" | "." | "..") && segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}


fn preview_namespace(repository: NonZero<u64>, production: &Name) -> String {
    let mut scope = Hash::new();
    scope.update(repository.get().to_be_bytes());
    scope.update(production.as_ref().as_bytes());
    hex::encode(&scope.finalize()[..16])
}

pub use preview::{ActivePreview, State, PreviewError, apply_preview, state, retire_preview};
