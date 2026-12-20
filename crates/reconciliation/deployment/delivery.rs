use core::num::NonZero;
use std::path::Path;

use gix::ObjectId;
use hmac_sha256::Hash;
use jiff::Timestamp;
use octocrab::Octocrab;
use octocrab::models::repos::{Object, Ref};
use octocrab::models::{IssueState, Repository, RepositoryId};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use zirbana_document::error::Refusal;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::measure::Duration;
use zirbana_document::names::Name;
use zirbana_state::journal::ReleaseSource;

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
    Retire(Result<Option<ReleaseSource>, DeliveryError>),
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
    pub async fn open(client: &'client Octocrab, owner: &str, name: &str) -> Result<Self, DeliveryError> {
        let repository = client.repos(owner, name).get().await?;
        let origin = NonZero::new(repository.id.0).ok_or(DeliveryError::MissingRepository)?;
        let owner = repository.owner.as_ref().ok_or(DeliveryError::MissingRepository)?.login.clone();
        Ok(Self { client, repository, origin, owner })
    }

    #[must_use]
    pub const fn id(&self) -> NonZero<u64> { self.origin }

    pub fn branch<'branch>(&'branch self, stated: Option<&'branch str>) -> Result<&'branch str, DeliveryError> {
        stated.or(self.repository.default_branch.as_deref()).ok_or(DeliveryError::MissingBranch(self.repository.id))
    }

    pub async fn head(&self, branch: &str) -> Result<ReleaseSource, DeliveryError> {
        let mut path = self.repository.url.clone();
        path.path_segments_mut().map_err(|()| DeliveryError::MissingRepository)?.pop_if_empty().extend(["git", "ref", "heads"]).extend(branch.split('/'));
        let reference: Ref = self.client.get(path.as_str(), None::<&()>).await?;
        match reference.object {
            Object::Commit { sha, .. } => self.source(&sha),
            _ => Err(DeliveryError::NotCommit(reference.ref_field)),
        }
    }

    pub async fn pull(&self, branch: &str, number: NonZero<u64>, previews: Option<Duration>, now: Timestamp) -> Result<Pull, DeliveryError> {
        let pull = self.client.pulls(&self.owner, &self.repository.name).get(number.get()).await?;
        match pull.state {
            Some(IssueState::Closed) => {
                let promotion = async {
                    match (pull.merged_at, pull.merge_commit_sha, pull.base.ref_field == branch) {
                        (Some(_), Some(merge), true) => {
                            let merged = self.source(&merge)?;
                            Ok((self.head(branch).await? == merged).then_some(merged))
                        }
                        (Some(_), None, true) => Err(DeliveryError::MissingMerge(number)),
                        _ => Ok(None),
                    }
                }
                .await;
                Ok(Pull::Retire(promotion))
            }
            Some(IssueState::Open) if pull.base.ref_field != branch => Ok(Pull::OtherBranch),
            Some(IssueState::Open) => match (previews, pull.head.repo.as_ref()) {
                (Some(lifetime), Some(origin)) if origin.id == self.repository.id => {
                    let started = pull.created_at.ok_or(DeliveryError::MissingPullDate(number))?;
                    let expires = started.checked_add(*lifetime.as_ref())?;
                    match now < expires {
                        true => Ok(Pull::Stage(Preview { source: self.source(&pull.head.sha)?, pull: number, expires })),
                        false => Ok(Pull::Retire(Ok(None))),
                    }
                }
                _ => Ok(Pull::OpenWithoutPreview),
            },
            _ => Err(DeliveryError::MissingPullState(number)),
        }
    }

    pub async fn checkout(&self, source: ReleaseSource, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, DeliveryError> {
        let url = self.repository.clone_url.as_ref().ok_or(DeliveryError::MissingClone(self.repository.id))?;
        (source.repository == self.origin).ok_or(DeliveryError::WrongOrigin { source_id: source.repository, available: self.origin })?;
        checkout::clone(url.as_str(), source, credential, scratch).await
    }

    fn source(&self, sha: &str) -> Result<ReleaseSource, DeliveryError> {
        let commit = ObjectId::from_hex(sha.as_bytes()).map_err(|source| DeliveryError::Commit { sha: sha.to_owned(), source })?;
        Ok(ReleaseSource { repository: self.origin, commit })
    }
}

// --- [ERRORS] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    #[error(transparent)]
    GitHub(#[from] octocrab::Error),
    #[error("GitHub did not identify the repository")]
    MissingRepository,
    #[error("GitHub did not provide the default branch for repository {0}")]
    MissingBranch(RepositoryId),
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

fn preview_namespace(repository: NonZero<u64>, production: &Name) -> String {
    let mut scope = Hash::new();
    scope.update(repository.get().to_be_bytes());
    scope.update(production.as_ref().as_bytes());
    hex::encode(&scope.finalize()[..16])
}

pub use preview::{ActivePreview, DeliveryState, PreviewError, apply_preview, delivery_state, retire_preview};
