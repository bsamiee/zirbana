use core::{iter, num::NonZero, pin::pin};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, sync::Arc};

use futures::future::OptionFuture;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::{self, Attempt, CommitStatus, DeploymentState, DeploymentStatus, DeploymentTier, GitHub, GitHubError, actions};
use zirbana_state::{Claim, Holder, Partition, Scope};

use super::{
    Delivery, Phase, Prepared, ReconcileError, ReleaseState,
    hosting::Approval,
    preview::{self, Active, Preview},
    with_claim,
};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::releases::Applied;
use crate::state::{ClaimStore, DeploymentIdentity, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PUBLICATION]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) enum Comment {
    Pending(Attempt),
    Published(Url),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Status {
    Pending(Attempt),
    Settled,
}

impl Status {
    async fn publish(self, save: impl AsyncFn(Self) -> Result<(), DeploymentError>, post: impl AsyncFnOnce(Attempt) -> Result<(), GitHubError>) -> Result<(), DeploymentError> {
        let Self::Pending(attempt) = self else { return Ok(()) };
        let attempt = attempt.begin(async |next| save(Self::Pending(next)).await).await?;
        post(attempt).await?;
        save(Self::Settled).await
    }
}

// --- [DELIVERIES]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Entry {
    pub workflow: actions::Run,
    pub plan: Url,
    pub source: Commit,
    pub target: Name,
    pub preview: Option<Preview>,
    pub approval: Option<Approval>,
    pub text: Option<Arc<str>>,
    pub comments: BTreeMap<NonZero<u64>, Comment>,
    pub(super) publication: Uuid,
    context: String,
    phase: Phase,
    deployment: Deployment,
    commit_status: Option<Status>,
    deployment_status: Status,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum Deployment {
    Pending(Attempt),
    Active(NonZero<u64>),
}

#[derive(Debug)]
pub(super) enum Resumed {
    Serving,
    Waiting(String),
}

impl Entry {
    pub(super) fn new(
        workflow: actions::Run,
        source: Commit,
        (production, target): (&Name, Name),
        preview: Option<Preview>,
        approval: Option<Approval>,
        (pulls, text): (BTreeSet<NonZero<u64>>, String),
    ) -> Self {
        let commit_status = approval.as_ref().map(|_| Status::Pending(Attempt::First));
        let plan = workflow.attempt_url();
        Self {
            workflow,
            plan,
            source,
            target,
            preview,
            approval,
            text: (!pulls.is_empty()).then(|| text.into()),
            comments: pulls.into_iter().map(|pull| (pull, Comment::Pending(Attempt::First))).collect(),
            publication: Uuid::new_v4(),
            context: preview.map_or_else(|| format!("delivery/{production}"), |preview| format!("preview/{production}/{}", preview.pull)),
            phase: Phase::Planned,
            deployment: Deployment::Pending(Attempt::First),
            commit_status,
            deployment_status: Status::Settled,
        }
    }

    fn pull(&self) -> Option<NonZero<u64>> { self.preview.map(|preview| preview.pull) }

    fn has_pending_status(&self) -> bool { self.commit_status.is_some_and(|status| status != Status::Settled) || self.deployment_status != Status::Settled }

    pub(super) fn is_spent(&self, attempt: NonZero<u64>) -> bool { self.workflow.attempt < attempt && self.phase != Phase::Planned }

    fn release(&self, state: &Snapshot, previews: &preview::State) -> ReleaseState {
        let is_own = |release: &&DeploymentIdentity| release.source == Some(self.source) && release.publication == Some(self.publication);
        let (whole, pending) = (state.releases.whole().filter(is_own), state.releases.unfinished().map(|(_, release)| release).find(is_own));
        let cause = |release: &DeploymentIdentity| state.returned(release.revision.id).pop_first().map(|(app, cause)| format!("{app}: {cause}"));
        match self.preview {
            Some(preview) => previews.release(&self.target, preview, self.publication),
            None if whole.is_some() && !state.is_stopped() && state.rollback_hold.is_none() => ReleaseState::Serving(None),
            None if let Some(cause) = whole.or(pending).and_then(cause) => ReleaseState::Returned(cause),
            None if state.releases.published(self.source, self.publication) => ReleaseState::Replaced,
            None if pending.is_some() => ReleaseState::Open,
            None => ReleaseState::Absent,
        }
    }

    fn is_over(&self, release: &ReleaseState) -> bool {
        let is_settled = self.text.is_none() && !self.has_pending_status();
        is_settled && (self.approval.is_none() || matches!((&self.phase, release), (Phase::Retired, _) | (Phase::Interrupted | Phase::Failed(_) | Phase::Succeeded(_), ReleaseState::Absent)))
    }

    fn entering(self, phase: Phase) -> Self {
        let deployment_status = match self.deployment {
            Deployment::Pending(Attempt::First) => Status::Settled,
            Deployment::Pending(Attempt::Repeated) | Deployment::Active(_) => Status::Pending(Attempt::First),
        };
        let shown = |phase: &Phase| (phase.commit(), phase.description());
        let unchanged = self.commit_status.filter(|_| shown(&self.phase) == shown(&phase));
        Self { phase, commit_status: unchanged.or(self.commit_status.map(|_| Status::Pending(Attempt::First))), deployment_status, ..self }
    }

    async fn save(&self, claim: &Claim<Uuid, Self>, change: impl FnOnce(Self) -> Self) -> Result<(), DeploymentError> {
        claim
            .update(|draft| {
                let entry = draft.get(&self.publication).filter(|entry| entry.workflow.attempt == self.workflow.attempt).ok_or(ReconcileError::PlanAdvanced)?;
                Ok(draft.set(self.publication, Some(change(entry.clone())))?)
            })
            .await
    }

    async fn post_comments(&self, claim: &Claim<Uuid, Self>, github: &GitHub) -> Result<(), DeploymentError> {
        let Some(text) = &self.text else { return Ok(()) };
        let pending = self.comments.iter().filter_map(|(&pull, comment)| match comment {
            Comment::Pending(attempt) => Some((pull, *attempt)),
            Comment::Published(_) => None,
        });
        let posting = stream::iter(pending).then(async |(pull, attempt)| {
            let keep = async |comment| self.save(claim, |entry| Self { comments: iter::chain(entry.comments, [(pull, comment)]).collect(), ..entry }).await;
            let attempt = attempt.begin(async |next| keep(Comment::Pending(next)).await).await?;
            let url = github.comment(attempt, pull, text).await?.url;
            keep(Comment::Published(url)).await
        });
        let failures = posting.filter_map(async |posted: Result<(), DeploymentError>| posted.err()).collect::<Vec<_>>().await;
        DeploymentError::all(failures)?;
        self.save(claim, |entry| Self { text: None, ..entry }).await
    }

    async fn submit(&self, claim: &Claim<Uuid, Self>, github: &GitHub) -> Result<NonZero<u64>, DeploymentError> {
        let attempt = match self.deployment {
            Deployment::Active(id) => return Ok(id),
            Deployment::Pending(attempt) => attempt,
        };
        let attempt = attempt.begin(async |next| self.save(claim, |entry| Self { deployment: Deployment::Pending(next), ..entry }).await).await?;
        let (task, tier) = (self.publication.to_string(), self.preview.map(|_| DeploymentTier::Transient));
        let id = github.deployment(attempt, self.source, github::Deployment { environment: self.target.as_ref(), task: &task, tier, .. }).await?;
        self.save(claim, |entry| Self { deployment: Deployment::Active(id), ..entry }).await?;
        Ok(id)
    }

    async fn report_commit(&self, claim: &Claim<Uuid, Self>, github: &GitHub) -> Result<(), DeploymentError> {
        let Some(progress) = self.commit_status else { return Ok(()) };
        let status = CommitStatus { context: self.context.clone(), state: self.phase.commit(), description: self.phase.description(), log: Some(self.workflow.url.clone()) };
        progress.publish(async |status| self.save(claim, |entry| Self { commit_status: Some(status), ..entry }).await, async |attempt| github.commit_status(attempt, self.source, &status).await).await
    }

    async fn report_deployment(&self, claim: &Claim<Uuid, Self>, github: &GitHub) -> Result<(), DeploymentError> {
        if self.deployment_status == Status::Settled {
            return Ok(());
        }
        let id = self.submit(claim, github).await?;
        let endpoint = if let Phase::Succeeded(endpoint) = &self.phase { endpoint.clone() } else { None };
        let status = DeploymentStatus { state: self.phase.deployment(), description: self.phase.description(), log: Some(self.workflow.url.clone()), endpoint };
        self.deployment_status
            .publish(
                async |deployment_status| self.save(claim, |entry| Self { deployment_status, ..entry }).await,
                async |attempt| {
                    github.deployment_status(attempt, id, &status).await?;
                    match self.phase {
                        Phase::Succeeded(_) => github.deactivate(self.target.as_ref(), Some(id), Some(&self.workflow.url)).await,
                        Phase::Planned | Phase::Applying | Phase::Interrupted | Phase::Waiting(_) | Phase::Failed(_) | Phase::Retired => Ok(()),
                    }
                },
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
        let named = crate::definition::target::environment(document, production)?;
        let storage = run.bounded(async || ClaimStore::declared(document, host, Some(named)).await).await?;
        Ok(Self::stored(storage, production, host))
    }

    pub(super) fn stored(storage: ClaimStore, production: &Name, host: &Host) -> Self { Self { storage, holder: host.claimant("report GitHub delivery"), production: production.clone() } }

    fn state(&self) -> Partition { partition(&self.storage.environment(&self.production)) }

    async fn claimed<T>(&self, run: &Run, work: impl AsyncFnOnce(&Claim<Uuid, Entry>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let claim = self.state().claim_until(Scope::everything(), &self.holder, run.interrupted()).await?;
        with_claim(claim, async |claim| run.bounded(async || work(claim).await).await).await
    }

    async fn publishing<T>(&self, run: &Run, github: &GitHub, work: impl AsyncFnOnce(&Claim<Uuid, Entry>, &GitHub) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.claimed(run, async |claim| {
            let fence = claim.fence();
            work(claim, &github.clone().fenced(move || fence().map_err(io::Error::from))).await
        })
        .await
    }

    pub(super) async fn reviewed(&self, run: &Run, job: &actions::Context, pull: Option<NonZero<u64>>, approval: Option<&Approval>) -> Result<Option<Entry>, DeploymentError> {
        let attempt = job.run.attempt;
        self.claimed(run, async |claim| {
            let Some(entry) = newest(claim.found(), job.run.id) else { return Ok(None) };
            (entry.source == job.commit && entry.pull() == pull && entry.workflow.attempt <= attempt && approval.is_none_or(|basis| entry.approval.as_ref() == Some(basis)))
                .ok_or(ReconcileError::PlanAdvanced)?;
            if entry.phase == Phase::Planned && entry.workflow.attempt < attempt {
                let workflow = actions::Run { attempt, ..entry.workflow.clone() };
                let updated = Entry { workflow, ..entry.clone() };
                claim.set(updated.publication, Some(updated.clone())).await?;
                return Ok(Some(updated));
            }
            Ok(Some(entry.clone()))
        })
        .await
    }

    pub(super) async fn remember(&self, run: &Run, entry: Entry) -> Result<Entry, DeploymentError> {
        self.claimed(run, async |claim| {
            let planned = newest(claim.found(), entry.workflow.id).filter(|prior| prior.phase == Phase::Planned);
            if let Some(planned) = planned {
                (planned.source == entry.source && planned.pull() == entry.pull() && planned.workflow.attempt == entry.workflow.attempt).ok_or(ReconcileError::PlanAdvanced)?;
                if planned.approval.is_some() {
                    (planned.approval == entry.approval).ok_or(ReconcileError::PlanAdvanced)?;
                    return Ok(planned.clone());
                }
                planned.text.is_none().ok_or(ReconcileError::PlanAdvanced)?;
            }
            let is_reported = |other: &&Entry| other.commit_status.is_some() && other.source == entry.source && other.context.eq_ignore_ascii_case(&entry.context);
            let reported = entry.commit_status.and_then(|_| claim.found().iter().map(|(_, other)| other).find(is_reported));
            claim
                .update(|draft| {
                    reported.map_or(Ok(()), |other| draft.set(other.publication, Some(Entry { commit_status: None, ..other.clone() })))?;
                    planned.map_or(Ok(()), |planned| draft.set(planned.publication, None))?;
                    draft.set(entry.publication, Some(entry.clone()))
                })
                .await?;
            Ok(entry)
        })
        .await
    }

    pub(super) async fn comment(&self, run: &Run, github: &GitHub, entry: &Entry) -> Result<(), DeploymentError> {
        if entry.text.is_none() {
            return Ok(());
        }
        self.publishing(run, github, async |claim, publisher| {
            let is_current = |current: &&Entry| current.source.repository == publisher.id() && current.workflow.attempt == entry.workflow.attempt;
            claim.found().get(&entry.publication).filter(is_current).ok_or(ReconcileError::PlanAdvanced)?.post_comments(claim, publisher).await
        })
        .await
    }

    pub(super) async fn execute(
        &self,
        run: &Run,
        delivery: &Delivery<'_>,
        planned: Entry,
        work: impl AsyncFnOnce(Uuid, NonZero<u64>) -> Result<(Applied, Option<Active>), DeploymentError>,
        send: &mut dyn FnMut(&super::Report<'_>) -> Result<(), DeploymentError>,
    ) -> Result<Option<Active>, DeploymentError> {
        let github = &delivery.github;
        let (applying, id) = self
            .publishing(run, github, async |claim, publisher| {
                let is_ready = |entry: &&Entry| entry.phase == Phase::Planned && entry.approval.is_some() && entry.text.is_none();
                let entry = claim.found().get(&planned.publication).filter(|entry| entry.workflow.attempt == planned.workflow.attempt).filter(is_ready).ok_or(ReconcileError::PlanAdvanced)?;
                let id = entry.submit(claim, publisher).await?;
                let applying = Entry { phase: Phase::Applying, deployment: Deployment::Active(id), deployment_status: Status::Pending(Attempt::First), ..entry.clone() };
                claim.set(applying.publication, Some(applying.clone())).await?;
                if let Err(error) = applying.report_deployment(claim, publisher).await {
                    tracing::warn!(run = %applying.workflow.id, %error, "could not publish GitHub deployment progress");
                }
                Ok((applying, id))
            })
            .await?;
        let applied = work(applying.publication, id).await;
        let phase = match &applied {
            Ok((applied, preview)) => Phase::of(&applied.outcome, preview.as_ref().and_then(Active::endpoint)),
            Err(error) => Phase::Failed(error.to_string()),
        };
        match (applied, self.publish(run, github, &applying, Some(phase)).await) {
            (Ok((applied, _)), Ok(Phase::Waiting(reason))) => {
                let sent = send(&super::Report::Applied(&applied));
                DeploymentError::cleaned(sent, delivery.wait(run, &applying.target, &reason).await).map(|()| None)
            }
            (applied, reported) => DeploymentError::cleaned(super::released(applied, send), reported.map(drop)),
        }
    }

    pub(super) async fn publish_commit(&self, run: &Run, github: &GitHub, job: NonZero<u64>) -> Result<(), DeploymentError> {
        self.publishing(run, github, async |claim, publisher| {
            let is_approved = |entry: &&Entry| entry.approval.is_some() && entry.source.repository == publisher.id();
            newest(claim.found(), job).filter(is_approved).ok_or(ReconcileError::PlanAdvanced)?.report_commit(claim, publisher).await
        })
        .await
    }

    async fn publish(&self, run: &Run, github: &GitHub, observed: &Entry, phase: Option<Phase>) -> Result<Phase, DeploymentError> {
        self.publishing(run, github, async |claim, publisher| {
            let is_approved = |entry: &&Entry| entry.approval.is_some() && entry.source.repository == publisher.id();
            let recorded = Some(claim.found().get(&observed.publication).unwrap_or(observed)).filter(is_approved).ok_or(ReconcileError::PlanAdvanced)?;
            let is_next = |phase: &Phase| recorded.workflow.attempt == observed.workflow.attempt && (recorded.phase == observed.phase || phase.overrides(&recorded.phase));
            let entry = match phase.filter(is_next) {
                Some(phase) => {
                    let entry = recorded.clone().entering(phase);
                    claim.set(entry.publication, Some(entry.clone())).await?;
                    entry
                }
                None => recorded.clone(),
            };
            let commit = entry.report_commit(claim, publisher).await;
            let deployment = entry.report_deployment(claim, publisher).await;
            DeploymentError::all([commit, deployment].into_iter().filter_map(Result::err))?;
            Ok(entry.phase)
        })
        .await
    }

    pub(super) async fn retire(&self, run: &Run, github: &GitHub, preview: &Name, log: Option<&Url>) -> Result<(), DeploymentError> {
        self.publishing(run, github, async |_, publisher| Ok(publisher.deactivate(preview.as_ref(), None, log).await?)).await
    }

    pub(super) async fn keep_ready(&self, run: &Run, publication: Uuid, endpoint: Option<Url>) -> Result<(), DeploymentError> {
        self.claimed(run, async |claim| {
            let ready = ReleaseState::Serving(endpoint);
            let corrected = |entry: &Entry| Some(entry.clone().entering(entry.phase.corrected(&ready)?));
            match claim.found().get(&publication).and_then(corrected) {
                Some(entry) => Ok(claim.set(publication, Some(entry)).await?),
                None => Ok(()),
            }
        })
        .await
    }

    // --- [RECOVERY]

    async fn observe(&self, delivery: &Delivery<'_>, prepared: &Prepared) -> Result<(Snapshot, preview::State), DeploymentError> {
        let state = prepared.run.bounded(async || Ok::<_, DeploymentError>(self.storage.read(&self.production).await?)).await?;
        Ok((state, delivery.state(prepared).await?))
    }

    pub(super) async fn recover(&self, delivery: &Delivery<'_>, prepared: &Prepared, entry: &Entry) -> Result<(Phase, ReleaseState), DeploymentError> {
        let (state, previews) = self.observe(delivery, prepared).await?;
        let release = entry.release(&state, &previews);
        let phase = self.publish(&prepared.run, &delivery.github, entry, entry.phase.corrected(&release)).await?;
        Ok((phase, release))
    }

    pub(super) async fn resume(&self, delivery: &Delivery<'_>, prepared: &Prepared, entry: &Entry) -> Result<Option<Resumed>, DeploymentError> {
        let is_under_way = || delivery.recorded.as_ref().is_some_and(|job| job.run.attempt == entry.workflow.attempt);
        match entry.phase {
            Phase::Planned => return Ok(None),
            Phase::Applying if is_under_way() => return Err(ReconcileError::PlanAdvanced.into()),
            Phase::Applying | Phase::Interrupted | Phase::Waiting(_) | Phase::Failed(_) | Phase::Succeeded(_) | Phase::Retired => {}
        }
        match self.recover(delivery, prepared, entry).await? {
            (Phase::Succeeded(_), ReleaseState::Serving(_)) => Ok(Some(Resumed::Serving)),
            (Phase::Waiting(reason), _) => Ok(Some(Resumed::Waiting(reason))),
            (Phase::Planned | Phase::Applying, _) => Err(ReconcileError::PlanAdvanced.into()),
            (ended @ (Phase::Interrupted | Phase::Failed(_) | Phase::Succeeded(_) | Phase::Retired), _) => Err(ReconcileError::Ended { run: entry.workflow.id, outcome: ended.to_string() }.into()),
        }
    }

    pub(super) async fn flush(&self, delivery: &Delivery<'_>, prepared: &Prepared) -> Result<(), DeploymentError> {
        let (run, github) = (&prepared.run, &delivery.github);
        let journal = run.bounded(async || Ok::<_, DeploymentError>(self.state().inspect::<Uuid, Entry>().await?.state)).await?;
        let (state, previews) = self.observe(delivery, prepared).await?;
        let releases = journal.iter().map(|(_, entry)| (entry, entry.release(&state, &previews)));
        let (over, current): (Vec<_>, Vec<_>) = releases.partition(|(entry, release)| entry.is_over(release));
        let mut failures = Vec::new();
        for (entry, release) in current.into_iter().filter(|(entry, _)| entry.source.repository == github.id()) {
            failures.extend(self.comment(run, github, entry).await.err());
            if entry.approval.is_none() {
                continue;
            }
            let has_ended = match entry.phase {
                Phase::Planned | Phase::Applying => run.bounded(async || Ok::<_, DeploymentError>(github.has_ended(&entry.workflow).await?)).await,
                Phase::Interrupted | Phase::Waiting(_) | Phase::Failed(_) | Phase::Succeeded(_) | Phase::Retired => Ok(true),
            };
            let has_ended = has_ended.unwrap_or_else(|error| {
                failures.push(error);
                false
            });
            let phase = has_ended.then(|| entry.phase.corrected(&release)).flatten();
            if phase.is_some() || entry.has_pending_status() {
                failures.extend(self.publish(run, github, entry, phase).await.err());
            }
        }
        failures.extend(self.announce(run, github, &state).await.err());
        let forgetting = (!over.is_empty()).then(|| self.forget(run, &over));
        failures.extend(OptionFuture::from(forgetting).await.and_then(Result::err));
        DeploymentError::all(failures)
    }

    async fn announce(&self, run: &Run, github: &GitHub, state: &Snapshot) -> Result<(), DeploymentError> {
        let whole = state.releases.whole();
        let since = state.releases.history().map(|committed| committed.release).take_while(|release| whole != Some(release));
        let newest = since.chain(whole.cloned()).find(|release| release.source.is_some());
        let restored = newest.filter(|release| release.publication.is_none() && !state.is_stopped());
        let Some((release, commit)) = restored.and_then(|release| Some((release.revision.id, release.source.filter(|commit| commit.repository == github.id())?))) else { return Ok(()) };
        let (environment, task) = (self.production.as_ref(), release.to_string());
        self.publishing(run, github, async |_, publisher| {
            let newest = pin!(publisher.deployments(environment)).try_next().await?;
            if newest.is_some_and(|newest| newest.task == task && newest.latest.is_some_and(|latest| latest.state.is_final())) {
                return Ok(());
            }
            let id = publisher.deployment(Attempt::First, commit, github::Deployment { environment, task: &task, .. }).await?;
            let serving = DeploymentStatus { state: DeploymentState::Success, description: format!("Release {release} brought this commit back"), .. };
            publisher.deployment_status(Attempt::First, id, &serving).await?;
            Ok(publisher.deactivate(environment, Some(id), None).await?)
        })
        .await
    }

    async fn forget(&self, run: &Run, over: &[(&Entry, ReleaseState)]) -> Result<(), DeploymentError> {
        self.claimed(run, async |claim| Ok(claim.update(|draft| over.iter().try_for_each(|(entry, _)| draft.set(entry.publication, None))).await?)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn partition(state: &Partition) -> Partition { state.child("deliveries") }

fn newest(deliveries: &zirbana_state::Snapshot<Uuid, Entry>, run: NonZero<u64>) -> Option<&Entry> {
    deliveries.iter().map(|(_, entry)| entry).filter(|entry| entry.workflow.id == run).max_by_key(|entry| entry.workflow.attempt)
}
