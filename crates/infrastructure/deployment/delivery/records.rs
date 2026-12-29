use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, future::OptionFuture, stream};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_accounts::ProviderError;
use zirbana_code_hosts::{Commit, CommitState, DeploymentState, GitHub, GitHubError, PublicationAttempt};
use zirbana_state::records::Fingerprint;
use zirbana_state::{Claim, Environment, Holder, Readers, Scope, StateFailure};

use super::{
    Delivery, Prepared, ReconcileError,
    hosting::Approval,
    preview::{Active, Preview},
};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::requests::Reply;
use crate::rollout::Applied;
use crate::state::ClaimStore;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PUBLICATION]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct WorkflowRun {
    pub id: NonZero<u64>,
    pub attempt: NonZero<u64>,
    pub log: Url,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Submission {
    Due,
    Submitted,
}

impl Submission {
    async fn begin(self, save: impl AsyncFnOnce(Self) -> Result<(), DeploymentError>) -> Result<PublicationAttempt, DeploymentError> {
        match self {
            Self::Due => {
                save(Self::Submitted).await?;
                Ok(PublicationAttempt::Initial)
            }
            Self::Submitted => Ok(PublicationAttempt::Recovery),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) enum Comment {
    Pending { pull: NonZero<u64>, body: Arc<str>, submission: Submission },
    Published { pull: NonZero<u64>, id: NonZero<u64>, digest: Fingerprint },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Status {
    Pending(Submission),
    Settled,
}

impl Status {
    async fn publish(self, save: impl AsyncFn(Self) -> Result<(), DeploymentError>, post: impl AsyncFnOnce(PublicationAttempt) -> Result<(), GitHubError>) -> Result<(), DeploymentError> {
        let Self::Pending(submission) = self else { return Ok(()) };
        let attempt = submission.begin(async |next| save(Self::Pending(next)).await).await?;
        post(attempt).await?;
        save(Self::Settled).await
    }
}

// --- [DELIVERIES]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Entry {
    pub action: WorkflowRun,
    pub summary_attempt: NonZero<u64>,
    pub source: Commit,
    pub target: Name,
    pub preview: Option<Preview>,
    pub approval: Option<Approval>,
    pub comment: Option<Comment>,
    supersedes: BTreeSet<NonZero<u64>>,
    pub(super) publication: Uuid,
    context: String,
    phase: Phase,
    deployment: Deployment,
    commit_status: Option<Status>,
    deployment_status: Status,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum Deployment {
    Pending,
    Active(NonZero<u64>),
    Inactive(NonZero<u64>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    Planned(Submission),
    Applying,
    Finished(ResultStatus),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum ResultStatus {
    Success(Option<Url>),
    Failed,
    Interrupted,
}

impl Entry {
    pub(super) fn new(
        action: WorkflowRun,
        source: Commit,
        (production, target): (&Name, Name),
        preview: Option<Preview>,
        supersedes: BTreeSet<NonZero<u64>>,
        approval: Option<Approval>,
        comment: Option<(NonZero<u64>, String)>,
    ) -> Self {
        let summary_attempt = action.attempt;
        let commit_status = approval.as_ref().map(|_| Status::Pending(Submission::Due));
        Self {
            action,
            summary_attempt,
            source,
            target,
            preview,
            approval,
            comment: comment.map(|(pull, body)| Comment::Pending { pull, body: body.into(), submission: Submission::Due }),
            supersedes,
            publication: Uuid::new_v4(),
            context: preview.map_or_else(|| format!("delivery/{production}"), |preview| format!("preview/{production}/{}", preview.pull)),
            phase: Phase::Planned(Submission::Due),
            deployment: Deployment::Pending,
            commit_status,
            deployment_status: Status::Settled,
        }
    }

    fn pull(&self) -> Option<NonZero<u64>> { self.preview.map(|preview| preview.pull) }

    const fn pending_comment(&self) -> bool { matches!(self.comment, Some(Comment::Pending { .. })) }

    fn pending(&self) -> bool { self.pending_comment() || self.approval.is_some() && (!matches!(self.phase, Phase::Finished(_)) || self.reporting()) }

    fn reporting(&self) -> bool {
        self.commit_status.is_some_and(|status| status != Status::Settled)
            || self.deployment_status != Status::Settled
            || matches!(self.phase, Phase::Finished(ResultStatus::Success(_))) && !self.supersedes.is_empty()
    }

    fn finished(self, result: ResultStatus) -> Self {
        let deployment_status = match (&self.phase, self.deployment) {
            (Phase::Planned(Submission::Submitted) | Phase::Applying, Deployment::Pending | Deployment::Active(_)) => Status::Pending(Submission::Due),
            _ => self.deployment_status,
        };
        Self {
            supersedes: match result {
                ResultStatus::Success(_) => self.supersedes,
                ResultStatus::Failed | ResultStatus::Interrupted => BTreeSet::new(),
            },
            phase: Phase::Finished(result),
            commit_status: self.commit_status.map(|_| Status::Pending(Submission::Due)),
            deployment_status,
            ..self
        }
    }

    async fn save(&self, claim: &Claim<NonZero<u64>, Self>, change: impl FnOnce(Self) -> Self) -> Result<(), DeploymentError> {
        claim
            .update(|draft| {
                let key = self.action.id;
                let held = draft.get(&key).filter(|held| held.publication == self.publication && held.action.attempt == self.action.attempt).ok_or(ReconcileError::PlanAdvanced)?;
                Ok(draft.set(key, Some(change(held.clone())))?)
            })
            .await
    }

    async fn post_comment(&self, claim: &Claim<NonZero<u64>, Self>, github: &GitHub) -> Result<(), DeploymentError> {
        let Some(Comment::Pending { pull, body, submission }) = &self.comment else { return Ok(()) };
        let digest = Fingerprint::of(body)?;
        let attempt = submission
            .begin(async |next| {
                let comment = Comment::Pending { pull: *pull, body: Arc::clone(body), submission: next };
                self.save(claim, |entry| Self { comment: Some(comment), ..entry }).await
            })
            .await?;
        let id = github.comment(attempt, *pull, body).await?;
        let comment = Comment::Published { pull: *pull, id, digest };
        self.save(claim, |entry| Self { comment: Some(comment), ..entry }).await
    }

    async fn submit(&self, claim: &Claim<NonZero<u64>, Self>, github: &GitHub, attempt: PublicationAttempt) -> Result<NonZero<u64>, DeploymentError> {
        let id = github.deployment(attempt, self.source, self.target.as_ref(), self.preview.is_some(), Some(&self.publication.to_string())).await?;
        self.save(claim, |entry| Self { deployment: Deployment::Active(id), ..entry }).await?;
        Ok(id)
    }

    async fn report_commit(&self, claim: &Claim<NonZero<u64>, Self>, github: &GitHub) -> Result<(), DeploymentError> {
        let Some(progress) = self.commit_status else { return Ok(()) };
        progress
            .publish(
                async |status| self.save(claim, |held| Self { commit_status: Some(status), ..held }).await,
                async |attempt| {
                    let (status, description) = match self.phase {
                        Phase::Planned(_) | Phase::Applying => (CommitState::Pending, "Delivery planned"),
                        Phase::Finished(ResultStatus::Success(_)) => (CommitState::Success, "Deployment succeeded"),
                        Phase::Finished(ResultStatus::Failed) => (CommitState::Failure, "Deployment did not complete"),
                        Phase::Finished(ResultStatus::Interrupted) => (CommitState::Error, "Delivery was interrupted"),
                    };
                    github.commit_status(attempt, self.source, &self.context, status, description, &self.action.log).await
                },
            )
            .await
    }

    async fn report_deployment(&self, claim: &Claim<NonZero<u64>, Self>, github: &GitHub) -> Result<(), DeploymentError> {
        let (state, endpoint) = match &self.phase {
            _ if self.deployment_status == Status::Settled => return Ok(()),
            _ if matches!(self.deployment, Deployment::Inactive(_)) => (DeploymentState::Inactive, None),
            Phase::Finished(ResultStatus::Success(endpoint)) => (DeploymentState::Success, endpoint.as_ref()),
            Phase::Finished(ResultStatus::Failed) => (DeploymentState::Failure, None),
            Phase::Finished(ResultStatus::Interrupted) => (DeploymentState::Error, None),
            Phase::Planned(_) | Phase::Applying => return Ok(()),
        };
        let id = match self.deployment {
            Deployment::Active(id) | Deployment::Inactive(id) => id,
            Deployment::Pending => self.submit(claim, github, PublicationAttempt::Recovery).await?,
        };
        self.deployment_status
            .publish(
                async |deployment_status| self.save(claim, |entry| Self { deployment_status, ..entry }).await,
                async |attempt| github.deployment_status(attempt, id, state, Some(&self.action.log), endpoint).await,
            )
            .await
    }
}

// --- [JOURNAL]

pub(super) struct Journal {
    storage: ClaimStore,
    holder: Holder,
    production: Name,
}

impl Journal {
    pub(super) async fn open(Prepared { run, definition, host, .. }: &Prepared, production: &Name) -> Result<Self, DeploymentError> {
        let document = definition.document();
        let named = crate::plan::environment(document, production)?;
        let storage = run.bounded(async || ClaimStore::declared(document, host, Some(named)).await).await?;
        Ok(Self::stored(storage, production, host))
    }

    pub(super) fn stored(storage: ClaimStore, production: &Name, host: &Host) -> Self { Self { storage, holder: host.claimant("report GitHub delivery"), production: production.clone() } }

    fn state(&self) -> Environment { partition(&self.storage.environment(&self.production)) }

    async fn claimed<T>(&self, run: &Run, work: impl AsyncFnOnce(&Claim<NonZero<u64>, Entry>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let state = self.state();
        let acquire = || state.claim(Scope::everything(), &self.holder);
        let retry = ExponentialBuilder::default().with_jitter().without_max_times().with_total_delay(Some(state.lease.saturating_mul(2)));
        let claim = run.bounded(async || Ok::<_, DeploymentError>(acquire.retry(retry).when(|error| matches!(error, StateFailure::Held { .. })).await?)).await?;
        let result = run.bounded(async || work(&claim).await).await;
        DeploymentError::cleaned(result, claim.release().await.map_err(Into::into))
    }

    async fn publishing<T>(&self, run: &Run, github: &GitHub, work: impl AsyncFnOnce(&Claim<NonZero<u64>, Entry>, &GitHub) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.claimed(run, async |claim| work(claim, &github.clone().fenced(claim.fence())).await).await
    }

    pub(super) async fn reviewed(&self, run: &Run, action: &WorkflowRun, source: Option<Commit>, pull: Option<NonZero<u64>>, approval: Option<&Approval>) -> Result<Option<Entry>, DeploymentError> {
        self.claimed(run, async |claim| {
            let Some(entry) = claim.found().get(&action.id) else { return Ok(None) };
            (Some(entry.source) == source && entry.pull() == pull && entry.action.attempt <= action.attempt && approval.is_none_or(|basis| entry.approval.as_ref() == Some(basis)))
                .ok_or(ReconcileError::PlanAdvanced)?;
            if matches!(entry.phase, Phase::Planned(_)) && entry.action.attempt < action.attempt {
                let action = WorkflowRun { attempt: action.attempt, ..entry.action.clone() };
                let updated = Entry { action, ..entry.clone() };
                claim.set(updated.action.id, Some(updated.clone())).await?;
                return Ok(Some(updated));
            }
            Ok(Some(entry.clone()))
        })
        .await
    }

    pub(super) async fn remember(&self, run: &Run, entry: Entry) -> Result<Entry, DeploymentError> {
        self.claimed(run, async |claim| {
            let prior = claim.found().get(&entry.action.id);
            if let Some(saved) = prior {
                (saved.source == entry.source && saved.pull() == entry.pull() && saved.action.attempt == entry.action.attempt).ok_or(ReconcileError::PlanAdvanced)?;
                if saved.approval.is_some() {
                    (saved.approval == entry.approval).ok_or(ReconcileError::PlanAdvanced)?;
                    return Ok(saved.clone());
                }
                (!saved.pending_comment()).ok_or(ReconcileError::PlanAdvanced)?;
            }
            let comment = match (prior.and_then(|held| held.comment.as_ref()), &entry.comment) {
                (Some(previous @ Comment::Published { pull, digest, .. }), Some(Comment::Pending { pull: number, body, .. })) if pull == number && *digest == Fingerprint::of(body)? =>
                    Some(previous.clone()),
                _ => entry.comment,
            };
            let entry = Entry { comment, ..entry };
            let previous = entry
                .commit_status
                .and_then(|_| claim.found().iter().find(|(_, held)| held.commit_status.is_some() && held.source == entry.source && held.context.eq_ignore_ascii_case(&entry.context)));
            claim
                .update(|draft| {
                    if let Some((&key, held)) = previous {
                        draft.set(key, Some(Entry { commit_status: None, ..held.clone() }))?;
                    }
                    draft.set(entry.action.id, Some(entry.clone()))
                })
                .await?;
            Ok(entry)
        })
        .await
    }

    pub(super) async fn comment(&self, run: &Run, github: &GitHub, entry: &Entry) -> Result<(), DeploymentError> {
        if !entry.pending_comment() {
            return Ok(());
        }
        self.publishing(run, github, async |claim, publisher| {
            let current = claim
                .found()
                .get(&entry.action.id)
                .filter(|held| held.source.repository == publisher.id() && held.publication == entry.publication && held.action.attempt == entry.action.attempt)
                .ok_or(ReconcileError::PlanAdvanced)?;
            current.post_comment(claim, publisher).await
        })
        .await
    }

    pub(super) async fn execute(
        &self,
        run: &Run,
        github: &GitHub,
        (entry, action): (Entry, WorkflowRun),
        work: impl AsyncFnOnce(Uuid, NonZero<u64>) -> Result<(Applied, Option<Active>), DeploymentError>,
        reply: &mut dyn Reply<crate::requests::releases::Delivery>,
    ) -> Result<Option<Active>, DeploymentError> {
        let key = entry.action.id;
        let (entry, id) = self
            .publishing(run, github, async |claim, publisher| {
                let held = claim
                    .found()
                    .get(&key)
                    .filter(|saved| saved.publication == entry.publication && saved.action.attempt == action.attempt && saved.approval.is_some() && !saved.pending_comment())
                    .ok_or(ReconcileError::PlanAdvanced)?;
                let Phase::Planned(submission) = held.phase else { return Err(ReconcileError::PlanAdvanced.into()) };
                let attempt = submission.begin(async |next| held.save(claim, |current| Entry { phase: Phase::Planned(next), ..current }).await).await?;
                let (id, progress) = match held.deployment {
                    Deployment::Active(id) => (id, attempt),
                    Deployment::Pending => (held.submit(claim, publisher, attempt).await?, PublicationAttempt::Initial),
                    Deployment::Inactive(_) => return Err(ReconcileError::PlanAdvanced.into()),
                };
                match publisher.deployment_status(progress, id, DeploymentState::InProgress, Some(&held.action.log), None).await {
                    Err(error @ GitHubError::GitHub(ProviderError::NotSent(_))) => return Err(error.into()),
                    Err(error) => tracing::warn!(run = %key, %error, "could not publish GitHub deployment progress"),
                    Ok(()) => {}
                }
                let applying = Entry { phase: Phase::Applying, deployment: Deployment::Active(id), ..held.clone() };
                claim.set(key, Some(applying.clone())).await?;
                Ok((applying, id))
            })
            .await?;
        let applied = work(entry.publication, id).await;
        let result = match &applied {
            Ok((applied, preview)) if applied.outcome.failures.is_empty() && applied.outcome.withheld.is_empty() => ResultStatus::Success(preview.as_ref().and_then(Active::endpoint)),
            Ok(_) | Err(_) => ResultStatus::Failed,
        };
        let reported = self.publish(run, github, &entry, Some(result)).await.map(drop);
        DeploymentError::cleaned(super::released(applied, reply), reported)
    }

    pub(super) async fn publish_commit(&self, run: &Run, github: &GitHub, key: NonZero<u64>) -> Result<(), DeploymentError> {
        self.publishing(run, github, async |claim, publisher| {
            let entry = claim.found().get(&key).filter(|entry| entry.approval.is_some() && entry.source.repository == publisher.id()).ok_or(ReconcileError::PlanAdvanced)?;
            entry.report_commit(claim, publisher).await
        })
        .await
    }

    async fn publish(&self, run: &Run, github: &GitHub, observed: &Entry, result: Option<ResultStatus>) -> Result<Phase, DeploymentError> {
        self.publishing(run, github, async |claim, publisher| {
            let key = observed.action.id;
            let held = claim
                .found()
                .get(&key)
                .filter(|entry| entry.publication == observed.publication && entry.approval.is_some() && entry.source.repository == publisher.id())
                .ok_or(ReconcileError::PlanAdvanced)?;
            let finished;
            let entry = match result {
                Some(result) if held.action.attempt == observed.action.attempt && !matches!(held.phase, Phase::Finished(_)) && held.phase == observed.phase => {
                    finished = held.clone().finished(result);
                    claim.set(key, Some(finished.clone())).await?;
                    &finished
                }
                _ => held,
            };
            let retired = async {
                if matches!(entry.phase, Phase::Finished(ResultStatus::Success(_))) && !entry.supersedes.is_empty() {
                    Self::inactivate(claim, publisher, &entry.supersedes, Some(&entry.action.log)).await?;
                    entry.save(claim, |current| Entry { supersedes: BTreeSet::new(), ..current }).await?;
                }
                Ok::<_, DeploymentError>(())
            };
            let retired = retired.await;
            let commit = entry.report_commit(claim, publisher).await;
            let reported = entry.report_deployment(claim, publisher).await;
            DeploymentError::all([commit, reported, retired].into_iter().filter_map(Result::err))?;
            Ok(entry.phase.clone())
        })
        .await
    }

    pub(super) async fn retire(&self, run: &Run, github: &GitHub, deployments: &BTreeSet<NonZero<u64>>, log: Option<&Url>) -> Result<(), DeploymentError> {
        self.publishing(run, github, async |claim, publisher| Self::inactivate(claim, publisher, deployments, log).await).await
    }

    pub(super) async fn keep_ready(&self, run: &Run, publication: Uuid, endpoint: Option<Url>) -> Result<(), DeploymentError> {
        self.claimed(run, async |claim| {
            let held = claim.found().iter().find(|(_, entry)| entry.publication == publication && matches!(entry.phase, Phase::Applying));
            match held {
                Some((&key, entry)) => Ok(claim.set(key, Some(entry.clone().finished(ResultStatus::Success(endpoint)))).await?),
                None => Ok(()),
            }
        })
        .await
    }

    async fn inactivate(claim: &Claim<NonZero<u64>, Entry>, github: &GitHub, deployments: &BTreeSet<NonZero<u64>>, log: Option<&Url>) -> Result<(), DeploymentError> {
        let entries = claim
            .found()
            .iter()
            .filter_map(|(&key, held)| {
                let (Deployment::Active(id) | Deployment::Inactive(id)) = held.deployment else { return None };
                (held.source.repository == github.id() && deployments.contains(&id)).then_some((id, (key, held)))
            })
            .collect::<BTreeMap<_, _>>();
        claim
            .update(|draft| {
                entries
                    .iter()
                    .filter(|(_, (_, entry))| matches!(entry.deployment, Deployment::Active(_)))
                    .try_for_each(|(&id, &(key, entry))| draft.set(key, Some(Entry { deployment: Deployment::Inactive(id), deployment_status: Status::Pending(Submission::Due), ..entry.clone() })))
            })
            .await?;
        let inactive = claim.state();
        let publish = async |&id: &NonZero<u64>| match entries.get(&id).and_then(|(key, _)| inactive.get(key)) {
            Some(entry) => entry.report_deployment(claim, github).await,
            None => Ok(github.deployment_status(PublicationAttempt::Recovery, id, DeploymentState::Inactive, log, None).await?),
        };
        let failures = stream::iter(deployments).then(publish).filter_map(async |result| result.err()).collect::<Vec<_>>().await;
        DeploymentError::all(failures)
    }

    pub(super) async fn resume(&self, delivery: &Delivery<'_>, prepared: &Prepared, entry: &Entry, action: &WorkflowRun) -> Result<bool, DeploymentError> {
        match &entry.phase {
            Phase::Planned(_) => Ok(false),
            Phase::Applying if entry.action.attempt == action.attempt => Err(ReconcileError::PlanAdvanced.into()),
            Phase::Applying | Phase::Finished(_) => match self.recover(delivery, prepared, entry).await? {
                Phase::Finished(ResultStatus::Success(_)) => Ok(true),
                Phase::Finished(ResultStatus::Failed) => Err(ReconcileError::Ended { run: action.id, outcome: "failed" }.into()),
                Phase::Finished(ResultStatus::Interrupted) => Err(ReconcileError::Ended { run: action.id, outcome: "was interrupted" }.into()),
                Phase::Planned(_) | Phase::Applying => Err(ReconcileError::PlanAdvanced.into()),
            },
        }
    }

    async fn recover(&self, delivery: &Delivery<'_>, prepared: &Prepared, entry: &Entry) -> Result<Phase, DeploymentError> {
        let (run, github) = (&prepared.run, &delivery.github);
        let result = match &entry.phase {
            Phase::Finished(_) => None,
            Phase::Planned(_) => Some(ResultStatus::Interrupted),
            Phase::Applying => Some(match entry.preview {
                Some(preview) => delivery.state(prepared).await?.ready(&entry.target, preview, entry.publication).map_or(ResultStatus::Interrupted, |held| ResultStatus::Success(held.endpoint())),
                None => {
                    let state = run.bounded(async || Ok::<_, DeploymentError>(self.storage.read(&self.production).await?)).await?;
                    if state.published(entry.source, entry.publication) { ResultStatus::Success(None) } else { ResultStatus::Interrupted }
                }
            }),
        };
        self.publish(run, github, entry, result).await
    }

    pub(super) async fn flush(&self, delivery: &Delivery<'_>, prepared: &Prepared) -> Result<(), DeploymentError> {
        let (run, github) = (&prepared.run, &delivery.github);
        let state = run.bounded(async || Ok::<_, DeploymentError>(self.state().inspect::<NonZero<u64>, Entry>().await?.state)).await?;
        let mut failures = Vec::new();
        for (_, entry) in state.iter().filter(|(_, entry)| entry.pending() && entry.source.repository == github.id()) {
            failures.extend(self.comment(run, github, entry).await.err());
            if entry.approval.is_none() {
                continue;
            }
            let ended = match entry.phase {
                Phase::Finished(_) => Ok(false),
                Phase::Planned(_) | Phase::Applying => run.bounded(async || Ok::<_, DeploymentError>(github.workflow_finished(entry.action.id, entry.action.attempt).await?)).await,
            };
            match ended {
                Ok(true) => failures.extend(self.recover(delivery, prepared, entry).await.err()),
                active => {
                    failures.extend(active.err());
                    if entry.reporting() {
                        failures.extend(self.publish(run, github, entry, None).await.err());
                    }
                }
            }
        }
        DeploymentError::all(failures)
    }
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
