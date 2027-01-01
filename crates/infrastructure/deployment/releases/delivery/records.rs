use core::{iter, num::NonZero, ops::ControlFlow, pin::pin};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::TryStreamExt;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::{Attempt, CommitState, CommitStatus, Deployment, DeploymentState, DeploymentStatus, DeploymentTier, GitHub, Publication, actions};
use zirbana_provisioning::errors::StepError;
use zirbana_state::{Claim, Document, Partition, Scope};

use super::preview::{Preview, Previews};
use super::{Candidate, Delivery, Superseded};
use crate::operator::Operator;
use crate::plan::Executable;
use crate::releases::{Outcome, Unfinished};
use crate::state::{DeploymentIdentity, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const FIRST: Publication = Publication::Pending(Attempt::First);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
pub enum Phase {
    #[display("planned")]
    Planned,
    #[display("under way")]
    Applying,
    #[display("ended before its release was complete")]
    Interrupted,
    #[display("waits: {_0}")]
    Waiting(String),
    #[display("failed: {_0}")]
    Failed(String),
    #[display("succeeded")]
    Succeeded(Option<Url>),
    #[display("succeeded")]
    Retired,
}

impl Phase {
    pub fn of(outcome: &Outcome, endpoint: Option<Url>) -> Self {
        let unfinished = outcome.unfinished.iter().map(|(address, unfinished)| match unfinished {
            Unfinished::Failed(error) if error.awaited().is_some() || error.is_cancelled() => (3, Self::Waiting(format!("{address}: {error}"))),
            Unfinished::Failed(error) => (0, Self::Failed(format!("{address}: {error}"))),
            Unfinished::Withheld(needs) if needs.is_empty() => (2, Self::Failed(format!("the run stopped before {address}"))),
            Unfinished::Rolling(rollout) => (3, Self::Waiting(format!("{address}: {rollout}"))),
            Unfinished::Withheld(needs) => (4, Self::Waiting(format!("{address} needs {}", needs.keys().format(", ")))),
        });
        let failures = outcome.failures.iter().map(|error| (1, Self::Failed(error.to_string())));
        unfinished.chain(failures).min_by_key(|(rank, _)| *rank).map_or(Self::Succeeded(endpoint), |(_, phase)| phase)
    }

    // --- [TRANSITIONS]

    pub fn corrected(&self, release: &ReleaseState) -> Self {
        match (self, release) {
            (Self::Succeeded(_), ReleaseState::Returned(_)) | (_, ReleaseState::Replaced) => Self::Retired,
            (Self::Retired | Self::Succeeded(_), _) => self.clone(),
            (_, ReleaseState::Serving(endpoint)) => Self::Succeeded(endpoint.clone()),
            (Self::Failed(_), _) | (Self::Waiting(_), ReleaseState::Open) | (Self::Interrupted, ReleaseState::Open | ReleaseState::Absent) => self.clone(),
            (_, ReleaseState::Returned(cause)) => Self::Failed(cause.clone()),
            (Self::Planned | Self::Applying | Self::Waiting(_), ReleaseState::Open | ReleaseState::Absent) => Self::Interrupted,
        }
    }

    // --- [STATUSES]

    const fn states(&self) -> (Option<DeploymentState>, Option<CommitState>) {
        match self {
            Self::Planned => (None, Some(CommitState::Pending)),
            Self::Applying => (Some(DeploymentState::InProgress), None),
            Self::Waiting(_) => (Some(DeploymentState::InProgress), Some(CommitState::Pending)),
            Self::Interrupted => (Some(DeploymentState::Error), Some(CommitState::Error)),
            Self::Failed(_) => (Some(DeploymentState::Failure), Some(CommitState::Failure)),
            Self::Succeeded(_) => (Some(DeploymentState::Success), Some(CommitState::Success)),
            Self::Retired => (Some(DeploymentState::Inactive), Some(CommitState::Success)),
        }
    }

    fn description(&self) -> String { format!("Delivery {self}").chars().take(GitHub::DESCRIPTION_LIMIT).collect() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseState {
    Open,
    Returned(String),
    Serving(Option<Url>),
    Replaced,
    Absent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Entry {
    pub workflow: actions::Run,
    pub plan: Url,
    pub source: Commit,
    pub target: Name,
    pub preview: Option<Preview>,
    text: Option<Arc<str>>,
    comments: BTreeMap<NonZero<u64>, Publication>,
    pub id: Uuid,
    is_complete: bool,
    context: Option<String>,
    pub phase: Phase = Phase::Planned,
    deployment: Publication<NonZero<u64>> = Publication::Pending(Attempt::First),
    reported: Publication,
}

impl Entry {
    pub(super) fn new(job: &actions::Context, candidate: &Candidate<'_>, approval: Option<Uuid>, pulls: BTreeSet<NonZero<u64>>, text: String) -> Self {
        let (production, preview) = (candidate.operator.name(), candidate.preview());
        let context = preview.map_or_else(|| format!("delivery/{production}"), |preview| format!("preview/{production}/{}", preview.pull));
        Self {
            workflow: job.run.clone(),
            plan: job.run.attempt_url(),
            source: job.commit,
            target: candidate.target().clone(),
            preview,
            text: (!pulls.is_empty()).then(|| text.into()),
            comments: pulls.into_iter().map(|pull| (pull, FIRST)).collect(),
            id: approval.unwrap_or_else(Uuid::new_v4),
            is_complete: approval.is_some(),
            context: approval.map(|_| context),
            reported: approval.map_or(Publication::Published(()), |_| FIRST),
            ..
        }
    }

    fn newest(entries: &zirbana_state::Snapshot<Uuid, Self>, run: NonZero<u64>) -> Option<&Self> {
        entries.iter().map(|(_, entry)| entry).filter(|entry| entry.workflow.id == run).max_by_key(|entry| entry.workflow.attempt)
    }

    pub(super) fn approval(&self) -> Option<Uuid> { self.is_complete.then_some(self.id) }

    fn pull(&self) -> Option<NonZero<u64>> { self.preview.map(|preview| preview.pull) }

    fn release(&self, state: &Snapshot, previews: &Previews<'_>) -> ReleaseState {
        let is_own = |release: &&DeploymentIdentity| release.revision.id == self.id;
        let (whole, pending) = (state.releases.whole().filter(is_own), state.releases.unfinished().map(|(_, release)| release).find(is_own));
        let cause = |release: &DeploymentIdentity| state.returned(release.revision.id).pop_first().map(|(app, cause)| format!("{app}: {cause}"));
        match self.preview {
            Some(preview) => previews.release(&self.target, preview, self.id),
            None if whole.is_some() && !state.is_stopped() && state.rollback_hold.is_none() => ReleaseState::Serving(None),
            None if let Some(cause) = whole.or(pending).and_then(cause) => ReleaseState::Returned(cause),
            None if state.releases.has_completed(self.id) => ReleaseState::Replaced,
            None if pending.is_some() => ReleaseState::Open,
            None => ReleaseState::Absent,
        }
    }

    fn is_over(&self, release: &ReleaseState) -> bool {
        let is_settled = self.text.is_none() && self.reported == Publication::Published(());
        is_settled && (!self.is_complete || matches!((&self.phase, release), (Phase::Retired, _) | (Phase::Interrupted | Phase::Failed(_) | Phase::Succeeded(_), ReleaseState::Absent)))
    }

    fn entering(self, phase: Phase) -> Self {
        let reported = if phase == self.phase { self.reported } else { FIRST };
        Self { phase, reported, ..self }
    }

    async fn save(&self, claim: &Claim<Uuid, Self>, change: impl FnOnce(Self) -> Self) -> Result<(), DeploymentError> {
        claim
            .try_update(|entries| {
                let entry = entries.get(&self.id).filter(|entry| entry.workflow.attempt == self.workflow.attempt).cloned().ok_or(Superseded::Plan)?;
                entries.set(self.id, Some(change(entry)));
                Ok(())
            })
            .await
    }

    async fn submit(&self, claim: &Claim<Uuid, Self>, github: &GitHub) -> Result<NonZero<u64>, DeploymentError> {
        let (task, tier) = (self.id.to_string(), self.preview.map(|_| DeploymentTier::Transient));
        let save = async |deployment| self.save(claim, |entry| Self { deployment, ..entry }).await;
        let deployment = Deployment { environment: self.target.as_ref(), task: &task, tier, .. };
        self.deployment.publish(save, async |attempt| Ok::<_, DeploymentError>(github.deployment(attempt, self.source, deployment).await?)).await
    }

    async fn report(&self, claim: &Claim<Uuid, Self>, github: &GitHub) -> Result<(), DeploymentError> {
        let save = async |reported| self.save(claim, |entry| Self { reported, ..entry }).await;
        let ((deployment, commit), description, log) = (self.phase.states(), self.phase.description(), Some(self.workflow.url.clone()));
        let reporting = async |attempt: Attempt| {
            let on_commit = async {
                let Some((context, state)) = self.context.clone().zip(commit) else { return Ok(()) };
                let status = CommitStatus { context, state, description: description.clone(), log: log.clone() };
                Ok::<_, DeploymentError>(github.commit_status(attempt, self.source, &status).await?)
            };
            let on_deployment = async {
                let Some(state) = deployment.filter(|_| self.deployment != Publication::Pending(Attempt::First)) else { return Ok(()) };
                let id = self.submit(claim, github).await?;
                let endpoint = if let Phase::Succeeded(endpoint) = &self.phase { endpoint.clone() } else { None };
                let status = DeploymentStatus { state, description: description.clone(), log: log.clone(), endpoint };
                github.deployment_status(attempt, id, &status).await?;
                if status.state == DeploymentState::Success {
                    github.deactivate(self.target.as_ref(), Some(id), log.as_ref()).await?;
                }
                Ok::<_, DeploymentError>(())
            };
            DeploymentError::collected::<_, ()>([on_commit.await, on_deployment.await])
        };
        self.reported.publish(save, reporting).await
    }
}

pub(super) struct Journal<'run> {
    pub operator: &'run Operator<'run>,
    records: Partition,
}

impl<'run> Journal<'run> {
    pub(super) async fn open(operator: &'run Operator<'run>, production: &Name) -> Result<Self, DeploymentError> {
        Ok(Self { operator, records: operator.store().await?.environment(production).child("deliveries") })
    }

    async fn claimed<T>(&self, work: impl AsyncFnOnce(&Claim<Uuid, Entry>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (run, holder) = (self.operator.run, self.operator.run.claimant("report GitHub delivery"));
        self.records.claim_until(Scope::everything(), &holder, run.interrupted()).await?.during(async |claim: &Claim<Uuid, Entry>| run.bounded(async || work(claim).await).await).await
    }

    pub(super) async fn publishing<T>(&self, github: &GitHub, work: impl AsyncFnOnce(&Claim<Uuid, Entry>, &GitHub) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.claimed(async |claim| work(claim, &github.clone().fenced(claim.fence())).await).await
    }

    // --- [PLANS]

    pub(super) async fn reviewed_plan(&self, release: Uuid) -> Result<Executable, DeploymentError> {
        let saved = self.operator.run.bounded(async || Ok::<_, DeploymentError>(self.plan(release).read().await?)).await?;
        Ok(saved.ok_or(Superseded::Plan)?)
    }

    pub(super) fn plan(&self, release: Uuid) -> Document<Executable> { self.records.child("plans").document(&release.to_string()) }

    // --- [ENTRIES]

    pub(super) async fn reviewed(&self, job: &actions::Context, pull: Option<NonZero<u64>>, approval: Option<Uuid>) -> Result<Option<Entry>, DeploymentError> {
        let attempt = job.run.attempt;
        self.claimed(async |claim| {
            let Some(entry) = Entry::newest(claim.found(), job.run.id) else { return Ok(None) };
            (entry.source == job.commit && entry.pull() == pull && entry.workflow.attempt <= attempt && (approval.is_none() || entry.approval() == approval)).ok_or(Superseded::Plan)?;
            let attempt = if entry.phase == Phase::Planned { attempt } else { entry.workflow.attempt };
            let entry = Entry { workflow: actions::Run { attempt, ..entry.workflow.clone() }, ..entry.clone() };
            claim.set(entry.id, Some(entry.clone())).await?;
            Ok(Some(entry))
        })
        .await
    }

    pub(super) async fn remember(&self, entry: &Entry) -> Result<(), DeploymentError> {
        self.claimed(async |claim| {
            let planned = Entry::newest(claim.found(), entry.workflow.id).filter(|prior| prior.phase == Phase::Planned);
            let is_same = |planned: &Entry| (planned.source, planned.pull(), planned.workflow.attempt) == (entry.source, entry.pull(), entry.workflow.attempt);
            planned.is_none_or(|planned| is_same(planned) && !planned.is_complete && planned.text.is_none()).ok_or(Superseded::Plan)?;
            let is_reported = |other: &&Entry| entry.context.is_some() && (other.source, &other.context) == (entry.source, &entry.context);
            let reported = claim.found().iter().map(|(_, other)| other).find(is_reported);
            let remembering = claim.update(|entries| {
                reported.into_iter().for_each(|other| entries.set(other.id, Some(Entry { context: None, ..other.clone() })));
                planned.into_iter().for_each(|planned| entries.set(planned.id, None));
                entries.set(entry.id, Some(entry.clone()));
            });
            Ok(remembering.await?)
        })
        .await
    }

    pub(super) async fn comment(&self, github: &GitHub, entry: &Entry) -> Result<(), DeploymentError> {
        let Some(text) = &entry.text else { return Ok(()) };
        self.publishing(github, async |claim, publisher| {
            let is_current = |recorded: &&Entry| recorded.source.repository == publisher.id() && recorded.workflow.attempt == entry.workflow.attempt;
            let recorded = claim.found().get(&entry.id).filter(is_current).ok_or(Superseded::Plan)?;
            let posting = recorded.comments.iter().map(async |(&pull, comment)| {
                let save = async |comment| entry.save(claim, |entry| Entry { comments: iter::chain(entry.comments, [(pull, comment)]).collect(), ..entry }).await;
                comment.publish(save, async |attempt| Ok::<_, DeploymentError>(publisher.comment(attempt, pull, text).await.map(drop)?)).await
            });
            DeploymentError::in_turn::<(), ()>(posting).await?;
            entry.save(claim, |entry| Entry { text: None, ..entry }).await
        })
        .await
    }

    pub(super) async fn begin(&self, github: &GitHub, planned: &Entry) -> Result<(Entry, NonZero<u64>), DeploymentError> {
        self.publishing(github, async |claim, publisher| {
            let is_ready = |entry: &&Entry| entry.workflow.attempt == planned.workflow.attempt && entry.phase == Phase::Planned && entry.is_complete && entry.text.is_none();
            let entry = claim.found().get(&planned.id).filter(is_ready).ok_or(Superseded::Plan)?;
            let id = entry.submit(claim, publisher).await?;
            let applying = Entry { deployment: Publication::Published(id), ..entry.clone().entering(Phase::Applying) };
            claim.set(applying.id, Some(applying.clone())).await?;
            if let Err(error) = applying.report(claim, publisher).await {
                tracing::warn!(run = %applying.workflow.id, %error, "could not publish GitHub deployment progress");
            }
            Ok((applying, id))
        })
        .await
    }

    pub(super) async fn publish(&self, github: &GitHub, judged: &Entry, phase: Phase) -> Result<Phase, DeploymentError> {
        self.publishing(github, async |claim, publisher| {
            let recorded = claim.found().get(&judged.id).unwrap_or(judged);
            (recorded.is_complete && recorded.source.repository == publisher.id()).ok_or(Superseded::Plan)?;
            let is_judged = recorded.workflow.attempt == judged.workflow.attempt && [&judged.phase, &Phase::Interrupted].contains(&&recorded.phase);
            let entry = recorded.clone().entering(if is_judged { phase } else { recorded.phase.clone() });
            claim.set(entry.id, Some(entry.clone())).await?;
            entry.report(claim, publisher).await?;
            Ok(entry.phase)
        })
        .await
    }

    pub(super) async fn keep_ready(&self, release: Uuid, endpoint: Option<Url>) -> Result<(), DeploymentError> {
        self.claimed(async |claim| {
            let Some(entry) = claim.found().get(&release) else { return Ok(()) };
            let phase = entry.phase.corrected(&ReleaseState::Serving(endpoint));
            Ok(claim.set(release, Some(entry.clone().entering(phase))).await?)
        })
        .await
    }

    // --- [RECOVERY]

    pub(super) async fn recover(&self, delivery: &Delivery<'_>, entry: &Entry) -> Result<Phase, DeploymentError> {
        let (state, previews) = self.observe().await?;
        self.publish(&delivery.github, entry, entry.phase.corrected(&entry.release(&state, &previews))).await
    }

    pub(super) async fn resume(&self, delivery: &Delivery<'_>, pull: Option<NonZero<u64>>, approval: Option<Uuid>) -> Result<ControlFlow<(), Option<Entry>>, DeploymentError> {
        let Some((job, approval)) = delivery.recorded.as_ref().zip(approval) else { return Ok(ControlFlow::Continue(None)) };
        let ended =
            |outcome: &str| DeploymentError::reported(FailureClass::Refused, format!("GitHub delivery {} {outcome}, and this job does not repeat it. Re-run all jobs to plan it again", job.run.id));
        let entry = self.reviewed(job, pull, Some(approval)).await?.ok_or_else(|| ended("is over"))?;
        let phase = match entry.phase {
            Phase::Planned => return Ok(ControlFlow::Continue(Some(entry))),
            Phase::Applying if job.run.attempt == entry.workflow.attempt => return Err(Superseded::Plan.into()),
            Phase::Applying | Phase::Interrupted | Phase::Waiting(_) | Phase::Failed(_) | Phase::Succeeded(_) | Phase::Retired => self.recover(delivery, &entry).await?,
        };
        match phase {
            Phase::Succeeded(_) if delivery.conclude(self.operator, &entry.target, entry.preview, entry.id).await? => Ok(ControlFlow::Break(())),
            Phase::Waiting(reason) => delivery.wait(self.operator.run, &entry.target, &reason).await.map(ControlFlow::Break),
            Phase::Planned | Phase::Applying => Err(Superseded::Plan.into()),
            Phase::Interrupted | Phase::Failed(_) | Phase::Succeeded(_) | Phase::Retired => Err(ended(&phase.to_string())),
        }
    }

    pub(super) async fn flush(&self, delivery: &Delivery<'_>) -> Result<(), DeploymentError> {
        let (run, github) = (self.operator.run, &delivery.github);
        let journal = run.bounded(async || Ok::<_, DeploymentError>(self.records.inspect::<Uuid, Entry>().await?.state)).await?;
        let (state, previews) = self.observe().await?;
        let releases = journal.iter().map(|(_, entry)| (entry, entry.release(&state, &previews)));
        let (over, current): (Vec<_>, Vec<_>) = releases.partition(|(entry, release)| entry.is_over(release));
        let mut failures = Vec::new();
        for (entry, release) in current.into_iter().filter(|(entry, _)| entry.source.repository == github.id()) {
            failures.extend(self.comment(github, entry).await.err());
            let has_ended = match entry.phase {
                Phase::Planned | Phase::Applying => {
                    let looking = async || Ok::<_, DeploymentError>(entry.is_complete && github.has_ended(&entry.workflow).await?);
                    run.bounded(looking).await.map_err(|error| failures.push(error)).unwrap_or_default()
                }
                Phase::Interrupted | Phase::Waiting(_) | Phase::Failed(_) | Phase::Succeeded(_) | Phase::Retired => true,
            };
            let phase = if has_ended { entry.phase.corrected(&release) } else { entry.phase.clone() };
            if phase != entry.phase || entry.reported != Publication::Published(()) {
                failures.extend(self.publish(github, entry, phase).await.err());
            }
        }
        failures.extend(self.announce(github, &state).await.err());
        let over = over.into_iter().map(|(entry, _)| entry.id).collect::<BTreeSet<_>>();
        failures.extend(run.bounded(async || self.forget(&journal, &over).await).await.err());
        DeploymentError::all(failures)
    }

    async fn forget(&self, entries: &zirbana_state::Snapshot<Uuid, Entry>, over: &BTreeSet<Uuid>) -> Result<(), DeploymentError> {
        const LONGEST_APPROVAL: SignedDuration = SignedDuration::from_hours(30 * 24);
        for (release, plan) in self.records.child("plans").documents::<Value>().await? {
            let is_over = match entries.addresses().find(|id| id.to_string() == release) {
                Some(id) => over.contains(id),
                None => plan.read_dated().await?.is_some_and(|(kept, _)| Timestamp::now().duration_since(kept) > LONGEST_APPROVAL),
            };
            if is_over {
                plan.remove().await?;
            }
        }
        if over.is_empty() {
            return Ok(());
        }
        self.claimed(async |claim| Ok(claim.update(|entries| over.iter().for_each(|id| entries.set(*id, None))).await?)).await
    }

    async fn observe(&self) -> Result<(Snapshot, Previews<'run>), DeploymentError> { Ok((self.operator.state().await?, Previews::read(self.operator).await?)) }

    async fn announce(&self, github: &GitHub, state: &Snapshot) -> Result<(), DeploymentError> {
        let whole = state.releases.whole();
        let since = state.releases.history().map(|committed| committed.release).take_while(|release| whole != Some(release));
        let newest = since.chain(whole.cloned()).find(|release| release.source.is_some());
        let restored = newest.filter(|release| release.restores.is_some() && !state.is_stopped());
        let Some((release, commit)) = restored.and_then(|release| Some((release.revision.id, release.source.filter(|commit| commit.repository == github.id())?))) else { return Ok(()) };
        let (environment, task) = (self.operator.name().as_ref(), release.to_string());
        self.publishing(github, async |_, publisher| {
            let newest = pin!(publisher.deployments(environment)).try_next().await?;
            if newest.is_some_and(|newest| newest.task == task && newest.status.state.is_final()) {
                return Ok(());
            }
            let id = publisher.deployment(Attempt::First, commit, Deployment { environment, task: &task, .. }).await?;
            let serving = DeploymentStatus { state: DeploymentState::Success, description: format!("Release {release} brought this commit back"), .. };
            publisher.deployment_status(Attempt::First, id, &serving).await?;
            Ok(publisher.deactivate(environment, Some(id), None).await?)
        })
        .await
    }
}
