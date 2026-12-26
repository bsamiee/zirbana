use core::num::NonZero;
use std::collections::BTreeSet;

use backon::{ExponentialBuilder, Retryable};
use futures::future::OptionFuture;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_code_hosts::{Commit, CommitState, DeploymentState, GitHub};
use zirbana_state::{Claim, Environment, Holder, Readers, Scope, StateFailure};

use super::{
    Delivery, Prepared, ReconcileError,
    hosting::Approval,
    preview::{Preview, Summary},
};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::requests::Reply;
use crate::rollout::Applied;
use crate::state::ClaimStore;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct WorkflowRun {
    pub id: NonZero<u64>,
    pub attempt: NonZero<u64>,
    pub log: Url,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Entry {
    pub action: WorkflowRun,
    pub source: Commit,
    pub target: Name,
    pub preview: Option<Preview>,
    pub approval: Approval,
    pub supersedes: BTreeSet<NonZero<u64>>,
    pub publication: Uuid,
    began: Timestamp,
    phase: Phase,
    deployment: Option<NonZero<u64>>,
    reported: bool,
    #[serde(default)]
    inactive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Phase {
    Planned,
    Applying,
    Finished { result: ResultStatus, attempted: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum ResultStatus {
    Success(Option<Url>),
    Failed,
    Interrupted,
}

pub(super) struct Journal {
    storage: ClaimStore,
    holder: Holder,
    production: Name,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn partition(state: &Environment) -> Environment { state.partition("deliveries") }

pub(crate) async fn share(state: &Environment, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
    let state = partition(state);
    let shared = state.is_initialized().await?.then(|| state.share::<NonZero<u64>, Entry>(readers, holder));
    OptionFuture::from(shared).await.transpose().map(drop)
}

pub(crate) async fn transfer(from: &Environment, to: &Environment, holder: &Holder) -> Result<(), StateFailure> {
    let [from, to] = [from, to].map(partition);
    let moved = from.is_initialized().await?.then(|| from.transfer::<NonZero<u64>, Entry>(&to, holder));
    OptionFuture::from(moved).await.transpose().map(drop)
}

impl Entry {
    pub(super) fn new(action: WorkflowRun, source: Commit, target: Name, preview: Option<Preview>, supersedes: BTreeSet<NonZero<u64>>, approval: Approval) -> Self {
        Self { action, source, target, preview, approval, supersedes, publication: Uuid::new_v4(), began: Timestamp::now(), phase: Phase::Planned, deployment: None, reported: false, inactive: false }
    }

    fn pull(&self) -> Option<NonZero<u64>> { self.preview.map(|preview| preview.pull) }

    async fn deployment(&self, github: &GitHub) -> Result<NonZero<u64>, DeploymentError> {
        match self.deployment {
            Some(id) => Ok(id),
            None => Ok(github.deployment(self.source, self.target.as_ref(), self.preview.is_some(), Some(&self.publication.to_string())).await?),
        }
    }
}

impl Journal {
    pub(super) async fn open(run: &Run, document: &Document, production: &Name, host: &Host) -> Result<Self, DeploymentError> {
        let named = crate::plan::environment(document, production)?;
        let storage = run.bounded(async || ClaimStore::declared(document, host, Some(named)).await).await?;
        Ok(Self::stored(storage, production, host))
    }

    pub(super) fn stored(storage: ClaimStore, production: &Name, host: &Host) -> Self { Self { storage, holder: host.claimant("report GitHub delivery"), production: production.clone() } }

    fn state(&self) -> Environment { partition(&self.storage.environment(&self.production)) }

    async fn claimed<T>(&self, run: &Run, work: impl AsyncFnOnce(&Claim<NonZero<u64>, Entry>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let state = self.state();
        let acquire = || state.claim(Scope::everything(), &self.holder);
        let claim = run
            .bounded(async || Ok::<_, DeploymentError>(acquire.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|error| matches!(error, StateFailure::Held { .. })).await?))
            .await?;
        let result = Box::pin(work(&claim)).await;
        DeploymentError::cleaned(result, claim.release().await.map_err(Into::into))
    }

    pub(super) async fn get(&self, run: &Run, id: NonZero<u64>) -> Result<Option<Entry>, DeploymentError> { run.bounded(async || Ok(self.state().inspect().await?.state.get(&id).cloned())).await }

    pub(super) async fn reviewed(&self, run: &Run, action: &WorkflowRun, source: Option<Commit>, pull: Option<NonZero<u64>>) -> Result<Option<Approval>, DeploymentError> {
        self.claimed(run, async |claim| {
            let Some(entry) = claim.found().get(&action.id) else { return Ok(None) };
            (Some(entry.source) == source && entry.pull() == pull && entry.action.attempt <= action.attempt).ok_or(ReconcileError::PlanAdvanced)?;
            if matches!(entry.phase, Phase::Planned) && entry.action.attempt < action.attempt {
                claim.set(action.id, Some(Entry { action: action.clone(), ..entry.clone() })).await?;
            }
            Ok(Some(entry.approval.clone()))
        })
        .await
    }

    pub(super) async fn remember(&self, run: &Run, entry: Entry) -> Result<Entry, DeploymentError> {
        self.claimed(run, async |claim| match claim.found().get(&entry.action.id) {
            Some(saved) => {
                (saved.source == entry.source && saved.pull() == entry.pull() && saved.approval == entry.approval && saved.action.attempt == entry.action.attempt)
                    .ok_or(ReconcileError::PlanAdvanced)?;
                Ok(saved.clone())
            }
            None => {
                let later = claim.found().iter().map(|(_, saved)| saved.began).max().and_then(|last| last.checked_add(SignedDuration::from_nanos(1)).ok());
                let entry = Entry { began: later.map_or(entry.began, |later| later.max(entry.began)), ..entry };
                claim.set(entry.action.id, Some(entry.clone())).await?;
                Ok(entry)
            }
        })
        .await
    }

    pub(super) async fn execute(
        &self,
        run: &Run,
        github: &GitHub,
        (entry, action): (Entry, WorkflowRun),
        work: impl AsyncFnOnce(Uuid, NonZero<u64>) -> Result<(Applied, Option<Summary>), DeploymentError>,
        reply: &mut dyn Reply<crate::requests::releases::Delivery>,
    ) -> Result<(), DeploymentError> {
        let key = entry.action.id;
        let entry = self
            .claimed(run, async |claim| {
                let held = claim
                    .found()
                    .get(&key)
                    .filter(|saved| saved.publication == entry.publication && saved.action.attempt <= action.attempt && matches!(saved.phase, Phase::Planned))
                    .ok_or(ReconcileError::PlanAdvanced)?;
                let applying = Entry { action, phase: Phase::Applying, ..held.clone() };
                claim.set(key, Some(applying.clone())).await?;
                Ok(applying)
            })
            .await?;
        let id = run.bounded(async || entry.deployment(github).await).await?;
        let entry = self
            .claimed(run, async |claim| {
                let held = claim
                    .found()
                    .get(&key)
                    .filter(|held| held.publication == entry.publication && held.action.attempt == entry.action.attempt && matches!(held.phase, Phase::Applying))
                    .ok_or(ReconcileError::PlanAdvanced)?;
                let applying = Entry { deployment: Some(id), ..held.clone() };
                claim.set(key, Some(applying.clone())).await?;
                Ok(applying)
            })
            .await?;
        let started = run.bounded(async || Ok::<_, DeploymentError>(github.deployment_status(id, DeploymentState::InProgress, Some(&entry.action.log), None).await?)).await;
        if let Err(error) = started {
            tracing::warn!(run = %key, %error, "could not publish GitHub deployment progress");
        }
        let applied = work(entry.publication, id).await;
        let result = match &applied {
            Ok((applied, preview)) if applied.outcome.failures.is_empty() && applied.outcome.withheld.is_empty() =>
                ResultStatus::Success(preview.as_ref().and_then(|summary| summary.urls.first()?.parse().ok())),
            Ok(_) | Err(_) => ResultStatus::Failed,
        };
        let reported = async {
            self.finish(run, &entry, result, true).await?;
            self.publish(run, github, key).await
        };
        let reported = reported.await;
        DeploymentError::cleaned(super::released(applied, reply), reported)
    }

    async fn finish(&self, run: &Run, entry: &Entry, result: ResultStatus, attempted: bool) -> Result<Entry, DeploymentError> {
        let key = entry.action.id;
        self.claimed(run, async |claim| {
            let held = claim.found().get(&key).filter(|saved| saved.publication == entry.publication).ok_or(ReconcileError::PlanAdvanced)?;
            match (&held.phase, &entry.phase) {
                (Phase::Planned, Phase::Planned) | (Phase::Applying, Phase::Applying) if held.action.attempt == entry.action.attempt => {
                    let finished = Entry { phase: Phase::Finished { result, attempted }, reported: false, ..held.clone() };
                    claim.set(key, Some(finished.clone())).await?;
                    Ok(finished)
                }
                _ => Ok(held.clone()),
            }
        })
        .await
    }

    pub(super) async fn publish(&self, run: &Run, github: &GitHub, key: NonZero<u64>) -> Result<(), DeploymentError> {
        self.claimed(run, async |claim| {
            let entry = claim.found().get(&key).filter(|entry| !entry.reported && entry.source.repository == github.id());
            let Some(entry) = entry else { return Ok(()) };
            let (status, description, deployment) = match &entry.phase {
                Phase::Planned | Phase::Applying => (CommitState::Pending, "Delivery planned", None),
                Phase::Finished { result, attempted } => {
                    let (status, deployment, description, endpoint) = match result {
                        ResultStatus::Success(endpoint) => (CommitState::Success, DeploymentState::Success, "Deployment succeeded", endpoint.as_ref()),
                        ResultStatus::Failed => (CommitState::Failure, DeploymentState::Failure, "Deployment did not complete", None),
                        ResultStatus::Interrupted => (CommitState::Error, DeploymentState::Error, "Delivery was interrupted", None),
                    };
                    (status, description, attempted.then_some((deployment, endpoint)))
                }
            };
            let current = (entry.began, key);
            let superseded = claim.found().iter().any(|(&other, held)| (held.began, other) > current && held.source == entry.source && held.pull() == entry.pull());
            let replaces = status == CommitState::Success;
            if replaces && !entry.supersedes.is_empty() {
                Self::inactivate(claim, &entry.supersedes).await?;
            }
            let reporting = async {
                if let Some((state, endpoint)) = deployment {
                    let id = entry.deployment(github).await?;
                    let (state, endpoint) = if entry.inactive { (DeploymentState::Inactive, None) } else { (state, endpoint) };
                    github.deployment_status(id, state, Some(&entry.action.log), endpoint).await?;
                    if replaces {
                        for former in &entry.supersedes {
                            github.deployment_status(*former, DeploymentState::Inactive, Some(&entry.action.log), None).await?;
                        }
                    }
                }
                Ok::<_, DeploymentError>(())
            };
            let commit = async {
                if !superseded {
                    let context = entry.pull().map_or_else(|| format!("delivery/{}", self.production), |pull| format!("preview/{}/{pull}", self.production));
                    github.commit_status(entry.source, &context, status, description, &entry.action.log).await?;
                }
                Ok::<_, DeploymentError>(())
            };
            let (reported, commit) = run.bounded(async || Ok::<_, DeploymentError>(tokio::join!(reporting, commit))).await?;
            DeploymentError::cleaned(commit, reported)?;
            Ok(claim.set(key, Some(Entry { reported: true, ..entry.clone() })).await?)
        })
        .await
    }

    pub(super) async fn retire(&self, run: &Run, deployments: &BTreeSet<NonZero<u64>>, close: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let closing = (!deployments.is_empty()).then(|| {
            self.claimed(run, async |claim| {
                Self::inactivate(claim, deployments).await?;
                Box::pin(close()).await
            })
        });
        OptionFuture::from(closing).await.transpose().map(drop)
    }

    pub(super) async fn keep_ready(&self, run: &Run, publication: Uuid, endpoint: Option<Url>) -> Result<(), DeploymentError> {
        self.claimed(run, async |claim| {
            let held = claim.found().iter().find(|(_, entry)| entry.publication == publication && matches!(entry.phase, Phase::Applying));
            match held {
                Some((&key, entry)) => {
                    let phase = Phase::Finished { result: ResultStatus::Success(endpoint), attempted: true };
                    Ok(claim.set(key, Some(Entry { phase, reported: false, ..entry.clone() })).await?)
                }
                None => Ok(()),
            }
        })
        .await
    }

    async fn inactivate(claim: &Claim<NonZero<u64>, Entry>, deployments: &BTreeSet<NonZero<u64>>) -> Result<(), StateFailure> {
        let entries = claim.found().iter().filter(|(_, entry)| !entry.inactive && entry.deployment.is_some_and(|id| deployments.contains(&id)));
        claim.update(|draft| entries.map(|(key, entry)| (*key, Entry { inactive: true, ..entry.clone() })).try_for_each(|(key, entry)| draft.set(key, Some(entry)))).await
    }

    pub(super) async fn resume(&self, delivery: &Delivery<'_>, prepared: &Prepared, entry: &Entry, action: &WorkflowRun) -> Result<bool, DeploymentError> {
        (entry.action.attempt <= action.attempt).ok_or(ReconcileError::PlanAdvanced)?;
        match &entry.phase {
            Phase::Planned => Ok(false),
            Phase::Applying if entry.action.attempt == action.attempt => Err(ReconcileError::PlanAdvanced.into()),
            Phase::Applying | Phase::Finished { .. } => match self.recover(delivery, prepared, entry).await? {
                Phase::Finished { result: ResultStatus::Success(_), .. } => Ok(true),
                Phase::Finished { result: ResultStatus::Failed, .. } => Err(ReconcileError::Ended { run: action.id, outcome: "failed" }.into()),
                Phase::Finished { result: ResultStatus::Interrupted, .. } => Err(ReconcileError::Ended { run: action.id, outcome: "was interrupted" }.into()),
                Phase::Planned | Phase::Applying => Err(ReconcileError::PlanAdvanced.into()),
            },
        }
    }

    async fn recover(&self, delivery: &Delivery<'_>, prepared: &Prepared, entry: &Entry) -> Result<Phase, DeploymentError> {
        let (run, github) = (&prepared.run, &delivery.github);
        let settled = match &entry.phase {
            Phase::Finished { .. } => entry.clone(),
            Phase::Planned => self.finish(run, entry, ResultStatus::Interrupted, false).await?,
            Phase::Applying => {
                let result = match entry.preview {
                    Some(preview) => delivery.state(prepared).await?.ready(&entry.target, preview, entry.publication).map_or(ResultStatus::Interrupted, |held| ResultStatus::Success(held.endpoint())),
                    None => {
                        let state = run.bounded(async || Ok::<_, DeploymentError>(self.storage.read(&self.production).await?)).await?;
                        if state.published(entry.source, entry.publication) { ResultStatus::Success(None) } else { ResultStatus::Interrupted }
                    }
                };
                self.finish(run, entry, result, true).await?
            }
        };
        self.publish(run, github, entry.action.id).await?;
        Ok(settled.phase)
    }

    pub(super) async fn flush(&self, delivery: &Delivery<'_>, prepared: &Prepared) -> Result<(), DeploymentError> {
        let (run, github) = (&prepared.run, &delivery.github);
        let state = run.bounded(async || Ok::<_, DeploymentError>(self.state().inspect::<NonZero<u64>, Entry>().await?.state)).await?;
        let mut failures = Vec::new();
        for (_, entry) in state.iter().filter(|(_, entry)| (!entry.reported || !matches!(entry.phase, Phase::Finished { .. })) && entry.source.repository == github.id()) {
            let settled = async {
                match entry.phase {
                    Phase::Finished { .. } => self.publish(run, github, entry.action.id).await,
                    Phase::Planned | Phase::Applying =>
                        if run.bounded(async || Ok::<_, DeploymentError>(github.workflow_finished(entry.action.id, entry.action.attempt).await?)).await? {
                            self.recover(delivery, prepared, entry).await.map(drop)
                        } else {
                            self.publish(run, github, entry.action.id).await
                        },
                }
            };
            failures.extend(settled.await.err());
        }
        DeploymentError::all(failures)
    }
}
