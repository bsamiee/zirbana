use core::{future::ready, num::NonZero, ops::ControlFlow, pin::pin};

use futures::{Stream, TryStreamExt, stream};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use serde_with::{As, DefaultOnError, DefaultOnNull, NoneAsEmptyString};
use url::Url;

use super::actions::Run;
use super::api::Listing;
use super::publications::Attempt;
use super::{GitHub, GitHubError};
use crate::checkout::Commit;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentTier {
    Production,
    NonProduction,
    Transient,
}

impl Serialize for DeploymentTier {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map([("transient_environment", *self == Self::Transient), ("production_environment", *self == Self::Production)])
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Deployment<'deployment> {
    pub environment: &'deployment str,
    pub task: &'deployment str,
    #[serde(flatten)]
    pub tier: Option<DeploymentTier> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<&'deployment str> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<&'deployment Value> = None,
}

#[derive(Serialize)]
struct NewDeployment<'deployment> {
    #[serde(rename = "ref")]
    sha: &'deployment str,
    auto_merge: bool,
    required_contexts: [&'deployment str; 0],
    #[serde(flatten)]
    deployment: Deployment<'deployment>,
}

// --- [STATUSES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentState {
    Queued,
    Pending,
    InProgress,
    Success,
    Failure,
    Error,
    Inactive,
    #[serde(untagged)]
    Other(String),
}

impl DeploymentState {
    #[must_use]
    pub const fn is_final(&self) -> bool {
        match self {
            Self::Success | Self::Failure | Self::Error | Self::Inactive => true,
            Self::Queued | Self::Pending | Self::InProgress | Self::Other(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentStatus {
    pub state: DeploymentState,
    #[serde(default, with = "As::<DefaultOnNull>")]
    pub description: String = String::new(),
    #[serde(rename = "log_url", default, with = "As::<DefaultOnError<NoneAsEmptyString>>")]
    pub log: Option<Url> = None,
    #[serde(rename = "environment_url", default, with = "As::<DefaultOnError<NoneAsEmptyString>>")]
    pub endpoint: Option<Url> = None,
}

// --- [RECORDS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploymentRecord {
    pub id: NonZero<u64>,
    pub commit: Commit,
    pub task: String,
    pub latest: Option<DeploymentStatus>,
}

impl DeploymentRecord {
    fn has_ended(&self) -> bool { self.latest.as_ref().is_some_and(|latest| latest.state.is_final()) }

    fn is_inactive(&self) -> bool { self.latest.as_ref().is_some_and(|latest| latest.state == DeploymentState::Inactive) }

    fn has_failed(&self) -> bool { self.latest.as_ref().is_some_and(|latest| matches!(latest.state, DeploymentState::Failure | DeploymentState::Error)) }

    fn log(&self) -> Option<&Url> { self.latest.as_ref()?.log.as_ref() }
}

#[derive(Deserialize)]
struct Recorded {
    id: NonZero<u64>,
    sha: String,
    task: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl GitHub {
    pub async fn deployment(&self, attempt: Attempt, commit: Commit, deployment: Deployment<'_>) -> Result<NonZero<u64>, GitHubError> {
        let sha = self.sha(commit)?;
        let Deployment { environment, task, .. } = deployment;
        let path = ["deployments"];
        let listing = Listing { path: &path, filters: &[("sha", sha.as_str()), ("environment", environment), ("task", task)] };
        let request = NewDeployment { sha: &sha, auto_merge: false, required_contexts: [], deployment };
        let newest = |deployment: Recorded| ControlFlow::Break(Some(deployment));
        self.publish::<Vec<_>>(attempt, listing, newest, &path, &request).await.map(|deployment| deployment.id)
    }

    pub async fn deployment_status(&self, attempt: Attempt, deployment: NonZero<u64>, status: &DeploymentStatus) -> Result<(), GitHubError> {
        let id = deployment.to_string();
        let path = ["deployments", &id, "statuses"];
        let settled = |latest: DeploymentStatus| ControlFlow::Break((latest.state == DeploymentState::Inactive || latest == *status).then_some(latest));
        self.publish::<Vec<_>>(attempt, Listing { path: &path, .. }, settled, &path, status).await.map(drop)
    }

    // --- [RECORDS]

    pub fn deployments<'github>(&'github self, environment: &str) -> impl Stream<Item = Result<DeploymentRecord, GitHubError>> + Send + use<'github> { self.records(&[("environment", environment)]) }

    fn records<'github>(&'github self, filters: &[(&str, &str)]) -> impl Stream<Item = Result<DeploymentRecord, GitHubError>> + Send + use<'github> {
        self.api.rows::<Vec<Recorded>>(Listing { path: &["deployments"], filters }).map_err(GitHubError::from).and_then(move |recorded| self.record(recorded))
    }

    async fn record(&self, Recorded { id, sha, task }: Recorded) -> Result<DeploymentRecord, GitHubError> {
        let listing = Listing { path: &["deployments", &id.to_string(), "statuses"], .. };
        let latest = self.api.find::<Vec<DeploymentStatus>>(listing, |latest| ControlFlow::Break(Some(latest))).await?;
        Ok(DeploymentRecord { id, commit: self.commit(&sha)?, task, latest })
    }

    // --- [ENDS]

    pub async fn deactivate(&self, environment: &str, replacement: Option<NonZero<u64>>, log: Option<&Url>) -> Result<(), GitHubError> {
        let earlier = self.deployments(environment).try_filter(|record| ready(replacement.is_none_or(|replacement| record.id < replacement)));
        let since = earlier.try_take_while(|record| ready(Ok(!record.is_inactive())));
        let active = since.try_filter(|record| ready(!record.has_failed())).try_collect::<Vec<_>>().await?;
        let inactive = DeploymentStatus { state: DeploymentState::Inactive, log: log.cloned(), .. };
        stream::iter(active.into_iter().rev().map(Ok)).try_for_each(|record| self.deployment_status(Attempt::First, record.id, &inactive)).await
    }

    pub async fn reopen_deployment(&self, run: &Run, commit: Commit, environment: &str, description: &str) -> Result<NonZero<u64>, GitHubError> {
        let sha = self.sha(commit)?;
        let filters = [("sha", sha.as_str()), ("environment", environment)];
        let reopened = DeploymentStatus { state: DeploymentState::InProgress, description: description.to_owned(), log: Some(run.url.clone()), .. };
        let ended = Attempt::Repeated.look_up(|| self.ended_by(run, &filters)).await?;
        let id = ended.ok_or_else(|| GitHubError::NotEnded { run: run.url.clone(), environment: environment.to_owned() })?;
        self.deployment_status(Attempt::First, id, &reopened).await.map(|()| id)
    }

    async fn ended_by(&self, run: &Run, filters: &[(&str, &str)]) -> Result<Option<NonZero<u64>>, GitHubError> {
        let mut of_run = pin!(self.records(filters).try_filter(|record| ready(record.log().is_some_and(|log| run.has_logged(log)))));
        let newest = of_run.try_next().await?;
        Ok(newest.filter(|record| record.has_ended() || record.log() == Some(&run.url)).map(|record| record.id))
    }
}
