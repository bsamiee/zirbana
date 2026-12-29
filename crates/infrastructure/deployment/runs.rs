use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::{Seek, Write};
use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::sync::Arc;

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::{Child, Command};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::diagnostics::SourceMap;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::{Address, Id, Kind};
use zirbana_placement::selection::Role;
use zirbana_state::{Claim, Environment, Holder, Readers, Scope, Snapshot, StateFailure};

use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::{Apps, Target};
use crate::requests::releases::{Apply, ApplyReport, Saved, deployed};
use crate::requests::runs::Action;
use crate::requests::{Failure, Phase, Progress, Reply, SuggestedCall};
use crate::{Cancel, DeploymentError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod source;
mod spool;

// --- [VALUES] --------------------------------------------------------------------------

const POLL: Duration = Duration::from_secs(1);
const EVENT_PAGE: u64 = 128;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("run {id} in {environment}\n")]
pub struct RunHandle {
    pub environment: Name,
    pub id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "state", rename_all = "camelCase")]
#[schemars(rename = "RunState")]
pub enum RunState<C = SuggestedCall> {
    #[display("queued")]
    Queued,
    #[display("running on {worker} (attempt {attempt})")]
    Running { worker: String, attempt: u64 },
    #[display("cancelling")]
    Cancelling,
    #[display("succeeded")]
    Succeeded {
        #[schemars(with = "ApplyReport<'static>")]
        result: Value,
    },
    #[display("failed: {}", failure.message)]
    Failed {
        #[schemars(with = "Failure<ApplyReport<'static>, C>")]
        failure: Failure<Value, C>,
    },
    #[display("cancelled{}", failure.as_ref().map_or_default(|cause| format!(": {}", cause.message)))]
    Cancelled {
        #[schemars(with = "Option<Failure<ApplyReport<'static>, C>>")]
        failure: Option<Failure<Value, C>>,
    },
}

impl<C> RunState<C> {
    const fn is_terminal(&self) -> bool { matches!(self, Self::Succeeded { .. } | Self::Failed { .. } | Self::Cancelled { .. }) }

    fn map_next<D>(self, map: impl FnOnce(C) -> D) -> RunState<D> {
        match self {
            Self::Queued => RunState::Queued,
            Self::Running { worker, attempt } => RunState::Running { worker, attempt },
            Self::Cancelling => RunState::Cancelling,
            Self::Succeeded { result } => RunState::Succeeded { result },
            Self::Failed { failure } => RunState::Failed { failure: failure.map_next(map) },
            Self::Cancelled { failure } => RunState::Cancelled { failure: failure.map(|cause| cause.map_next(map)) },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "RunEvent")]
pub struct RunEvent<C = SuggestedCall> {
    pub attempt: u64,
    pub sequence: u64,
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub address: Address,
    pub phase: Phase<C>,
}

impl<C> RunEvent<C> {
    pub(crate) fn map_next<D>(self, map: impl FnOnce(C) -> D) -> RunEvent<D> { RunEvent { phase: self.phase.map_next(map), ..self } }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "RunReport")]
#[display("run {} in {} {status}\n{}", run.id, run.environment, supersedes.map_or_default(|id| format!("The retained definition can replace newer release {id}\n")))]
pub struct RunReport<C = SuggestedCall> {
    #[serde(flatten)]
    pub run: RunHandle,
    pub status: RunState<C>,
    #[schemars(with = "String")]
    pub updated_at: Timestamp,
    pub supersedes: Option<Uuid>,
    pub cursor: u64,
    pub end: Option<u64>,
    pub events: Vec<RunEvent<C>>,
}

impl<C> RunReport<C> {
    #[must_use]
    pub fn map_next<D>(self, mut map: impl FnMut(C) -> D) -> RunReport<D> {
        RunReport { status: self.status.map_next(&mut map), events: self.events.into_iter().map(|event| event.map_next(&mut map)).collect(), ..self }
    }
}

#[derive(Debug, Serialize, derive_more::Display)]
#[serde(transparent)]
#[display("{text}")]
pub struct Rendered {
    pub(crate) output: Value,
    #[serde(skip)]
    text: String,
}

impl Rendered {
    fn from_report(report: &ApplyReport<'_>) -> Result<Self, DeploymentError> { Ok(Self { output: serde_json::to_value(report)?, text: report.to_string() }) }
}

#[derive(Default)]
struct NewerReleases {
    selected: Option<(Timestamp, Uuid)>,
    others: Vec<(Address, (Timestamp, Uuid))>,
}

impl NewerReleases {
    fn latest(&self) -> Option<Uuid> { self.selected.map(|(_, id)| id) }
}

#[derive(Default)]
struct Captured {
    answer: Option<Rendered>,
    release: Option<Uuid>,
    newer: NewerReleases,
}

impl Reply<Apply> for Captured {
    fn send(&mut self, report: &ApplyReport<'_>) -> Result<(), DeploymentError> {
        let applied = match report {
            ApplyReport::Applied(applied) => Some(*applied),
            ApplyReport::Restored(restored) => Some(&restored.applied),
            ApplyReport::ServiceRestored(restored) => restored.applied.as_ref(),
            _ => None,
        };
        self.release = applied.and_then(|held| held.outcome.release.as_ref()).map(|release| release.revision.id);
        let plan = match report {
            ApplyReport::PartialPlan(plan) => Some(*plan),
            _ => applied.map(|held| &held.plan),
        };
        if let Some(crate::report::Scope::Named { selection, .. }) = plan.map(|plan| &plan.scope) {
            let included = self.newer.others.iter().filter(|(address, _)| selection.role(address) == Some(Role::Included));
            self.newer.selected = self.newer.selected.max(included.map(|(_, release)| *release).max());
        }
        self.answer = Some(Rendered::from_report(report)?);
        Ok(())
    }
}

// --- [RETAINED_INPUTS]

pub(crate) struct Deployed {
    pub(crate) document: Document,
    pub(crate) host: Host,
    pub(crate) revision: Uuid,
    _checkout: source::Checkout,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Payload {
    Deploy(Apps),
    RecoverMachine(Id<{ Kind::Machine }>),
    Saved(Box<Saved>),
}

#[derive(Clone, Copy)]
pub(crate) enum Submission {
    Follow,
    Detach,
    Handoff,
}

#[derive(Serialize, Deserialize)]
struct Work {
    document: Document,
    positions: Option<SourceMap>,
    payload: Payload,
    source: source::Source,
    parallel: Option<NonZero<usize>>,
    timeout: Option<quantities::Duration>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Retained {
    document: Document,
    source: source::Source,
}

// --- [JOURNAL]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
enum Slot {
    #[display("state")]
    State,
    #[display("cancel")]
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Entry {
    State(Box<Current>),
    Cancel(Timestamp),
}

enum Update {
    Unchanged,
    Queued { handoff: bool },
    Finished,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Current {
    state: RunState,
    attempt: u64,
    at: Timestamp,
    submitted: Timestamp,
    supersedes: Option<Uuid>,
    cursor: Option<u64>,
    rendered: Option<String>,
    handoff: bool,
    resumed: bool,
    release: Option<Uuid>,
}

impl Current {
    fn queued(handoff: bool) -> Self {
        let at = Timestamp::now();
        Self { state: RunState::Queued, attempt: 0, at, submitted: at, supersedes: None, cursor: Some(0), rendered: None, handoff, resumed: false, release: None }
    }

    fn observed(&self, snapshot: &Snapshot<Slot, Entry>) -> Self {
        match snapshot.get(&Slot::Cancel) {
            Some(Entry::Cancel(at)) if !self.state.is_terminal() => Self { state: RunState::Cancelling, at: *at, ..self.clone() },
            _ => self.clone(),
        }
    }

    fn cancelled(&self, cursor: u64) -> Self { Self { state: RunState::Cancelled { failure: None }, at: Timestamp::now(), cursor: Some(cursor), rendered: None, ..*self } }

    fn end(&self) -> Option<u64> { self.cursor.filter(|_| self.state.is_terminal()) }

    fn finished(&self) -> Option<(u64, Timestamp)> { self.state.is_terminal().then_some((self.attempt, self.at)) }

    fn answer(self, run: &Run, journal: &Journal) -> Result<(Rendered, Option<DeploymentError>), DeploymentError> {
        let rendered = |output| Rendered { output, text: self.rendered.unwrap_or_default() };
        match self.state {
            RunState::Succeeded { result } => Ok((rendered(result), None)),
            RunState::Failed { mut failure } | RunState::Cancelled { failure: Some(mut failure) } => {
                let result = failure.partial.take().map(rendered).map_or_else(|| journal.receipt(), Ok)?;
                Ok((result, Some(journal.failed(failure))))
            }
            RunState::Cancelled { failure: None } => Err(run.ended(Cancel::Requested)),
            state => Err(DeploymentError::Reported(format!("run {} {state}", journal.handle.id))),
        }
    }
}

struct Runs {
    main: Environment,
    name: Name,
}

impl Runs {
    async fn open(run: &Run, document: &Document, target: &Target, host: &Host) -> Result<Self, DeploymentError> {
        let operator = Operator::connecting(run, document, target.environment(document)?, host);
        let name = operator.name();
        run.bounded(async || {
            let main = operator.store().await?.environment(&name);
            main.location().await?;
            Ok(Self { main, name })
        })
        .await
    }

    fn journal(&self, id: Uuid) -> Journal {
        let root = self.main.partition("runs");
        Journal { main: self.main.clone(), environment: root.partition(&id.to_string()), handle: RunHandle { environment: self.name.clone(), id } }
    }
}

struct Journal {
    main: Environment,
    environment: Environment,
    handle: RunHandle,
}

impl Journal {
    fn receipt(&self) -> Result<Rendered, DeploymentError> { Rendered::from_report(&ApplyReport::Receipt(&self.handle)) }

    fn failed(&self, failure: Failure<Value>) -> DeploymentError {
        let failure = Failure { run: Some(self.handle.clone()), ..failure };
        DeploymentError::RunFailed { id: self.handle.id, failure: Box::new(failure) }
    }

    fn missing(&self) -> DeploymentError { DeploymentError::Destination { name: self.handle.id.to_string(), reason: format!("{} has no run with this identity", self.handle.environment) } }

    fn current<'state>(&self, snapshot: &'state Snapshot<Slot, Entry>) -> Result<&'state Current, DeploymentError> {
        match snapshot.get(&Slot::State) {
            Some(Entry::State(state)) => Ok(state),
            _ => Err(self.missing()),
        }
    }

    async fn work(&self) -> Result<Work, DeploymentError> {
        let bytes = source::read(&self.main.partition("runs"), &self.handle.id.to_string()).await?;
        Ok(zirbana::decoding::read(&bytes)?)
    }

    async fn read(&self, host: &Host) -> Result<Current, DeploymentError> {
        let snapshot = self.environment.read(&Scope::write([Slot::State, Slot::Cancel])).await?;
        let current = self.current(&snapshot)?.observed(&snapshot);
        match current.cursor {
            None if current.state.is_terminal() => Ok(Current { cursor: self.continuation(&current, host).await.ok(), ..current }),
            _ => Ok(current),
        }
    }

    async fn update(&self, host: &Host, scope: Scope, change: impl AsyncFnOnce(&Claim<Slot, Entry>) -> Result<Option<Current>, DeploymentError>) -> Result<Option<Update>, DeploymentError> {
        let id = self.handle.id;
        let holder = host.claimant(format_args!("run {id}"));
        let queue = self.main.partition("runs");
        let Some(pending) = available(queue.claim::<Uuid, Timestamp>(Scope::write([id]), &holder).await)? else { return Ok(None) };
        let claim = match available(self.environment.claim(scope, &holder).await) {
            Ok(Some(claim)) => claim,
            other => return DeploymentError::cleaned(other.map(|_| None).map_err(Into::into), pending.release().await.map_err(Into::into)),
        };
        let written = async {
            let Some(current) = change(&claim).await? else { return Ok(Some(Update::Unchanged)) };
            let queued = matches!(current.state, RunState::Queued).then_some(current.at);
            let (handoff, resumed) = (current.handoff, current.resumed);
            match queued {
                Some(at) if resumed => pending.set(id, Some(at)).await?,
                Some(_) => pending.require_current().await?,
                None => (),
            }
            claim
                .update(|draft| {
                    queued.map(|_| draft.set(Slot::Cancel, None)).transpose()?;
                    draft.set(Slot::State, Some(Entry::State(Box::new(current))))
                })
                .await?;
            OptionFuture::from(queued.filter(|_| !resumed).map(|at| pending.set(id, Some(at)))).await.transpose()?;
            Ok(Some(queued.map_or(Update::Finished, |_| Update::Queued { handoff })))
        }
        .await;
        let released = claim.release().await.map_err(Into::into);
        let finished = self.current(&claim.state()).ok().filter(|_| written.is_ok() || released.is_ok()).and_then(Current::finished);
        let result = DeploymentError::cleaned(written, released);
        drop(claim);
        let removed = OptionFuture::from(finished.map(|_| pending.set(id, None))).await.transpose().map(drop).map_err(Into::into);
        let cleanup = match (finished, DeploymentError::cleaned(removed, pending.release().await.map_err(Into::into))) {
            (Some(attempt), Err(error)) => {
                let submitted = pending.found().get(&id).copied();
                drop(pending);
                self.remove_finished(&queue, &holder, submitted, attempt).await.map_err(|retry| error.cleanup(retry))
            }
            (_, cleanup) => cleanup,
        };
        DeploymentError::cleaned(result, cleanup)
    }

    async fn remove_finished(&self, queue: &Environment, holder: &Holder, submitted: Option<Timestamp>, finished: (u64, Timestamp)) -> Result<(), DeploymentError> {
        let id = self.handle.id;
        let pending = queue.claim::<Uuid, Timestamp>(Scope::write([id]), holder).await?;
        let remove = async {
            let Some(queued) = pending.found().get(&id) else { return Ok(()) };
            if Some(*queued) == submitted && self.current(&self.environment.read(&Scope::write([Slot::State])).await?)?.finished() == Some(finished) {
                pending.set(id, None).await?;
            }
            Ok(())
        };
        DeploymentError::cleaned(remove.await, pending.release().await.map_err(Into::into))
    }

    async fn cancel(&self, host: &Host) -> Result<(), DeploymentError> {
        let recorded = self
            .update(host, Scope::everything(), async |claim| {
                let current = self.current(claim.found())?;
                if current.state.is_terminal() {
                    return Ok(None);
                }
                let cursor = self.continuation(current, host).await.map_err(|error| match error {
                    StateFailure::Held { .. } => DeploymentError::from(error).during("cancel the run. Retry once its progress writer releases the event page"),
                    other => other.into(),
                })?;
                Ok(Some(current.cancelled(cursor)))
            })
            .await?;
        if recorded.is_some() {
            return Ok(());
        }
        let holder = host.claimant(format_args!("cancel run {}", self.handle.id));
        let request = self.environment.claim::<Slot, Entry>(Scope::write([Slot::Cancel]), &holder).await?;
        let cancelling = async {
            let current = self.current(request.found())?;
            if current.state.is_terminal() {
                return Ok(());
            }
            let idle = || {
                let busy = StateFailure::conflict(&self.handle.id, "has no active worker. Retry cancellation when the queue is free");
                DeploymentError::foreign(crate::FailureClass::Retry, busy)
            };
            if matches!(current.state, RunState::Queued) {
                let observed = self.environment.inspect::<Slot, Entry>().await?;
                if !observed.claims.iter().any(|(_, scope)| scope.writes(&Slot::State)) {
                    return self.current(&observed.state)?.state.is_terminal().ok_or_else(idle);
                }
            }
            if let Some(state) = available(self.environment.claim::<Slot, Entry>(Scope::default().reading([Slot::State]), &holder).await)? {
                let finished = self.current(state.found()).and_then(|latest| latest.state.is_terminal().ok_or_else(idle));
                return DeploymentError::cleaned(finished, state.release().await.map_err(Into::into));
            }
            let cancel = request.found().get(&Slot::Cancel).is_none().then(|| request.set(Slot::Cancel, Some(Entry::Cancel(Timestamp::now()))));
            OptionFuture::from(cancel).await.transpose().map(drop).map_err(Into::into)
        };
        DeploymentError::cleaned(cancelling.await, request.release().await.map_err(Into::into))
    }

    async fn newer_releases(&self, current: &Current) -> Result<NewerReleases, DeploymentError> {
        let apps = match self.work().await?.payload {
            Payload::Saved(_) => return Ok(NewerReleases::default()),
            Payload::RecoverMachine(_) => BTreeSet::new(),
            Payload::Deploy(apps) => apps.iter().map(Address::from).collect::<BTreeSet<_>>(),
        };
        let state = self.main.read::<Address, crate::state::Snapshot>(&Scope::everything()).await?;
        let whole = crate::state::environment();
        let recent = || {
            state.iter().filter_map(|(address, part)| {
                let held = part.committed()?;
                let id = held.release.revision.id;
                (held.at > current.submitted && Some(id) != current.release).then_some((address, (held.at, id)))
            })
        };
        let selected = recent().filter(|(address, _)| apps.is_empty() || *address == &whole || apps.contains(*address)).map(|(_, release)| release).max();
        let others = recent().filter(|(_, release)| Some(*release) > selected).map(|(address, release)| (address.clone(), release)).collect();
        Ok(NewerReleases { selected, others })
    }

    async fn resume(&self, document: &Document, host: &Host) -> Result<(), DeploymentError> {
        let restart = self
            .update(host, Scope::everything(), async |claim| {
                let current = self.current(claim.found())?;
                if matches!(current.state, RunState::Succeeded { .. }) {
                    return Ok(None);
                }
                let Some(cursor) = available(self.continuation(current, host).await)? else { return Ok(None) };
                let handoff = current.handoff && document.state.is_some() && crate::controller::installed(&self.main).await?;
                Ok(Some(Current {
                    attempt: current.attempt,
                    submitted: current.submitted,
                    supersedes: self.newer_releases(current).await?.latest(),
                    cursor: Some(cursor),
                    resumed: true,
                    release: current.release,
                    ..Current::queued(handoff)
                }))
            })
            .await?;
        restart.filter(|update| matches!(update, Update::Queued { handoff: false })).map(|_| self.start(document, host)).transpose().map(drop)
    }

    fn page(&self, cursor: u64) -> Environment { self.environment.partition("events").partition(&(cursor / EVENT_PAGE).to_string()) }

    async fn continuation(&self, current: &Current, host: &Host) -> Result<u64, StateFailure> {
        if let Some(cursor) = current.cursor
            && !matches!(current.state, RunState::Running { .. } | RunState::Cancelling)
        {
            return Ok(cursor);
        }
        let mut cursor = current.cursor.unwrap_or_default();
        loop {
            let page = self.page(cursor);
            let recorded = page.inspect::<u64, RunEvent>().await?;
            let events = match recorded.claims.as_slice() {
                [] => recorded.state,
                [_, ..] => {
                    let writer = page.claim(Scope::everything(), &host.claimant("run progress")).await?;
                    let state = writer.state();
                    writer.release().await?;
                    state
                }
            };
            match events.iter().rfind(|(_, event)| event.attempt <= current.attempt) {
                Some((&last, _)) if last > cursor && last.is_multiple_of(EVENT_PAGE) => cursor = last,
                last => break Ok(last.map_or(cursor, |(&last, _)| last.max(cursor))),
            }
        }
    }

    async fn replay(&self, run: &Run, mut cursor: u64, mut events: Option<(u64, &mut Vec<RunEvent>)>, current: &Current, last: u64) -> Result<u64, DeploymentError> {
        let through = current.end();
        let limit = through.unwrap_or(last).min(last);
        while cursor < limit {
            let page = self.page(cursor).inspect::<u64, RunEvent>().await?.state;
            let start = cursor;
            for (&sequence, event) in page.iter().filter(|(sequence, _)| **sequence > start && **sequence <= limit).take_while(|(_, event)| event.attempt <= current.attempt) {
                (event.sequence == sequence && sequence == cursor + 1).ok_or_else(|| StateFailure::conflict(&self.environment, format!("lost event {}", cursor + 1)))?;
                run.progressed(Progress::RunEvent { environment: self.handle.environment.clone(), id: self.handle.id, event: event.clone() });
                events.iter_mut().filter(|(end, _)| sequence <= *end).for_each(|(_, events)| events.push(event.clone()));
                cursor = sequence;
            }
            if cursor <= start || !cursor.is_multiple_of(EVENT_PAGE) {
                break;
            }
        }
        (through.is_none() || cursor >= limit).then_some(cursor).ok_or_else(|| StateFailure::conflict(&self.environment, "has incomplete event history").into())
    }

    async fn follow(&self, run: &Run, host: &Host, after: u64, mut worker: Option<Child>) -> Result<(Current, Vec<RunEvent>), DeploymentError> {
        let (mut events, mut cursor) = (Vec::new(), after);
        let page = worker.is_none();
        let last = after.saturating_add(EVENT_PAGE);
        let mut exit = None::<std::process::ExitStatus>;
        loop {
            let current = self.read(host).await?;
            if current.cursor.is_some() {
                cursor = self.replay(run, cursor, page.then_some((last, &mut events)), &current, u64::MAX).await?;
            }
            match exit {
                _ if current.state.is_terminal() => {
                    OptionFuture::from(worker.as_mut().map(Child::wait)).await.transpose()?;
                    break Ok((current, events));
                }
                Some(status) if !status.success() || matches!(current.state, RunState::Queued) => {
                    break Err(DeploymentError::Reported(format!("worker for run {} ended ({status}). Resume the run to continue", self.handle.id)));
                }
                _ => tokio::select! {
                    Some(ended) = OptionFuture::from(worker.as_mut().map(Child::wait)) => {
                        worker = None;
                        exit = Some(ended?);
                    }
                    () = sleep(POLL) => (),
                },
            }
        }
    }

    async fn drive(&self, lifetime: &Run, bootstrap: &Document, host: &Host, owner: Owner) -> Result<bool, DeploymentError> {
        self.update(host, Scope::write([Slot::State]), async |claim| {
            let current = self.current(claim.found())?.observed(claim.found());
            Ok(match current.state {
                _ if !owner.accepts(&current, self.environment.lease) => None,
                RunState::Running { .. } | RunState::Queued => {
                    let Some(cursor) = available(self.continuation(&current, host).await)? else { return Ok(None) };
                    let attempt = current.attempt + 1;
                    let state = RunState::Running { worker: host.claimant("apply").host, attempt };
                    let newer = match current.state {
                        RunState::Queued if !current.resumed => NewerReleases::default(),
                        _ => self.newer_releases(&current).await?,
                    };
                    let active = Current { state, attempt, at: Timestamp::now(), supersedes: newer.latest(), cursor: Some(cursor), ..current };
                    claim.set(Slot::State, Some(Entry::State(Box::new(active.clone())))).await?;
                    Some(Box::pin(self.perform(lifetime, host, bootstrap, claim, &active, (cursor, newer))).await?)
                }
                RunState::Cancelling => available(self.continuation(&current, host).await)?.map(|cursor| current.cancelled(cursor)),
                RunState::Succeeded { .. } | RunState::Failed { .. } | RunState::Cancelled { .. } => None,
            })
        })
        .await
        .map(|next| matches!(next, Some(Update::Finished)))
    }

    async fn perform(
        &self,
        lifetime: &Run,
        host: &Host,
        bootstrap: &Document,
        claim: &Claim<Slot, Entry>,
        active: &Current,
        (after, candidates): (u64, NewerReleases),
    ) -> Result<Current, DeploymentError> {
        let spool = Arc::new(spool::Spool::open(active.attempt)?);
        let progress = Arc::clone(&spool);
        let stop = CancellationToken::new();
        let run = lifetime.renewed().with_cancellation(stop.clone()).with_progress(move |event| match event {
            Progress::Change { address, phase } => progress.push(address, phase),
            Progress::Run { .. } | Progress::RunEvent { .. } | Progress::Session { .. } | Progress::BucketRestore { .. } | Progress::SlackRetry(_) => (),
        });
        let operation = async {
            let mut reply = Captured { newer: candidates, ..Captured::default() };
            let result = Box::pin(self.execute(&run, host, bootstrap, &mut reply)).await;
            spool.close();
            (result, reply)
        };
        let writing = async { spool.persist(self, claim, &host.claimant("run progress"), after).await.inspect_err(|_| stop.cancel()) };
        let mut executing = Box::pin(async { tokio::join!(operation, writing) });
        let ownership = async {
            let fence = claim.fence();
            loop {
                match fence().await {
                    Ok(()) => sleep(POLL).await,
                    Err(error) => break error,
                }
            }
        };
        let cancellation = async {
            let scope = Scope::write([Slot::Cancel]);
            while self.environment.read::<Slot, Entry>(&scope).await?.get(&Slot::Cancel).is_none() {
                sleep(POLL).await;
            }
            Ok::<_, StateFailure>(())
        };
        let stop_reason = async {
            tokio::select! {
                biased;
                lost = ownership => Stop::Fault(lost),
                requested = cancellation => requested.map_or_else(Stop::Fault, |()| Stop::Requested),
                reason = lifetime.interrupted() => Stop::Worker(reason),
            }
        };
        let (outcome, interrupted) = tokio::select! {
            biased;
            reason = stop_reason => {
                stop.cancel();
                (executing.await, Some(reason))
            }
            outcome = &mut executing => (outcome, None),
        };
        let ((result, Captured { answer, release, newer }), written) = outcome;
        let (result, cursor) = match written {
            Ok(cursor) => (result, Some(cursor)),
            Err(error) => {
                let failure = match result {
                    Ok(()) => error,
                    Err(source) => source.cleanup(error),
                };
                match self.continuation(active, host).await {
                    Ok(cursor) => (Err(failure), Some(cursor)),
                    Err(recovery) => (Err(failure.cleanup(recovery)), None),
                }
            }
        };
        let (value, text) = answer.map(|Rendered { output, text }| (output, text)).unzip();
        let failed = |error: &DeploymentError, partial| Failure { run: Some(self.handle.clone()), ..Failure::new(error, partial, None) };
        let state = match (result, value, interrupted) {
            (Ok(()), Some(result), _) => Ok(RunState::Succeeded { result }),
            (Ok(()), None, _) =>
                Ok(RunState::Failed { failure: Failure { run: Some(self.handle.clone()), ..Failure::diagnostic(crate::FailureClass::Defect, "the operation ended without an answer".to_owned()) } }),
            (Err(error), ..) if error.needs_group() => Err(error),
            (Err(error), _, Some(Stop::Worker(Cancel::Signal(_) | Cancel::Requested))) => Err(error),
            (Err(error), value, Some(Stop::Fault(fault))) => Ok(RunState::Failed { failure: failed(&error.cleanup(fault), value) }),
            (Err(error), value, Some(Stop::Requested)) => Ok(RunState::Cancelled { failure: Some(Failure { cancelled: true, ..failed(&error, value) }) }),
            (Err(error), value, None | Some(Stop::Worker(Cancel::Timeout(_)))) => Ok(RunState::Failed { failure: failed(&error, value) }),
        }?;
        Ok(Current { state, at: Timestamp::now(), supersedes: newer.latest(), cursor, rendered: text, release: release.or(active.release), ..*active })
    }

    async fn execute(&self, lifetime: &Run, host: &Host, bootstrap: &Document, reply: &mut Captured) -> Result<(), DeploymentError> {
        let Work { document, positions, source, payload, parallel, timeout } = lifetime.bounded(async || self.work().await).await?;
        let document = reopened(document, bootstrap, &self.handle.environment);
        let target = self.handle.environment.as_ref().parse::<Target>()?;
        let mut configured = lifetime.within(timeout).within(document.timeout).with_parallel(parallel);
        let checkout = configured.bounded(async || source.open(&self.main.partition("runs"), host).await).await?;
        let prepared = checkout.host(host);
        configured.retained_source = source.is_portable().then_some(source);
        configured
            .connected(async |run| match payload {
                Payload::Saved(saved) => Box::pin(saved.apply(run, &document, &prepared, parallel, reply)).await,
                Payload::Deploy(apps) => deployed(Box::pin(crate::rollout::apply(run, &document, (&target, &apps), &prepared)).await, reply),
                Payload::RecoverMachine(machine) => {
                    let name = target.name().ok_or_else(|| DeploymentError::Destination { name: machine.to_string(), reason: "machine recovery needs a named environment".to_owned() })?;
                    Box::pin(crate::continuity::lost_machine::prepare(run, &document, name, &prepared, &machine)).await?;
                    deployed(Box::pin(crate::rollout::apply(run, &document, (&target, &Apps::new()), &prepared)).await, reply)
                }
            })
            .await
            .map_err(|error| {
                let error = match positions {
                    Some(positions) => crate::definition::locate_error(error, &document, &positions, target.name()),
                    None => error,
                };
                error.within(target.name().cloned())
            })
    }

    fn start(&self, document: &Document, host: &Host) -> Result<Child, DeploymentError> {
        let mut input = tempfile::tempfile()?;
        document.write_json(&mut input)?;
        input.flush()?;
        input.rewind()?;
        let mut command = Command::new(&host.engine.path);
        command.as_std_mut().setsid(true);
        command
            .arg("--directory")
            .arg(&host.root)
            .arg("--home")
            .arg(&host.home)
            .args(["internal", "run", self.handle.environment.as_ref(), &self.handle.id.to_string()])
            .stdin(Stdio::from(input))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| DeploymentError::from(error).during(format!("start the worker of run {}", self.handle.id)))
    }
}

// --- [WORKERS]

#[derive(Clone, Copy)]
enum Owner {
    Local,
    Controller,
}

impl Owner {
    fn accepts(self, current: &Current, lease: Duration) -> bool {
        match self {
            Self::Local => true,
            Self::Controller => !matches!(current.state, RunState::Queued) || current.handoff || Timestamp::now().duration_since(current.at).max(jiff::SignedDuration::ZERO).unsigned_abs() >= lease,
        }
    }
}

enum Stop {
    Worker(Cancel),
    Requested,
    Fault(StateFailure),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SUBMISSION]

fn reopened(mut retained: Document, current: &Document, environment: &Name) -> Document {
    retained.state.clone_from(&current.state);
    retained.secrets.state.clone_from(&current.secrets.state);
    retained.environments.iter_mut().filter(|named| named.id.name() == environment).for_each(|named| {
        named.secrets.state = current.environment(named.id.name()).and_then(|current| current.secrets.state.clone());
    });
    retained
}

pub(crate) async fn submit(
    run: &Run,
    (document, positions): (&Document, Option<&SourceMap>),
    (target, payload): (Target, Payload),
    host: &Host,
    parallel: Option<NonZero<usize>>,
    submission: Submission,
) -> Result<(Rendered, Option<DeploymentError>), DeploymentError> {
    let handoff = matches!(submission, Submission::Handoff);
    (!handoff || target.name().is_some() && document.state.is_some())
        .ok_or_else(|| DeploymentError::Destination { name: "handoff".to_owned(), reason: "a controller needs a named environment with shared state".to_owned() })?;
    let payload = match payload {
        Payload::Saved(saved) => {
            let opened = Box::pin(saved.opened(run, document, host)).await?;
            let resources = match &opened {
                Saved::ServiceRestoration(plan) => plan.resources.as_slice(),
                Saved::Data(plan) => core::slice::from_ref(plan.as_ref()),
                _ => &[],
            };
            resources.iter().filter_map(|resource| resource.bucket().map(|bucket| (resource.owner(), bucket.conditions()))).for_each(|(address, conditions)| {
                run.progressed(Progress::BucketRestore { address: address.clone(), conditions: conditions.clone() });
            });
            Payload::Saved(Box::new(opened))
        }
        operation => operation,
    };
    let runs = Runs::open(run, document, &target, host).await?;
    (!handoff || crate::controller::installed(&runs.main).await?)
        .ok_or_else(|| DeploymentError::Destination { name: runs.name.to_string(), reason: "install a controller before handing a run over".to_owned() })?;
    let initialize =
        (!runs.main.is_initialized().await?).then(async || runs.main.claim::<Address, crate::state::Snapshot>(Scope::default(), &host.claimant("retain operation")).await?.release().await);
    OptionFuture::from(initialize).await.transpose()?;
    let journal = runs.journal(Uuid::now_v7());
    let queued = Current::queued(handoff);
    let mut retained = false;
    let published = journal
        .update(host, Scope::everything(), async |_| {
            let root = runs.main.partition("runs");
            run.bounded(async || {
                let source = source::Source::capture(&root, &target, host, document).await?;
                let work = Work { document: document.clone(), positions: positions.cloned(), payload, source, parallel, timeout: run.time_limit() };
                source::retain(&root, &journal.handle.id.to_string(), serde_json::to_vec(&work)?).await.map_err(DeploymentError::from)
            })
            .await?;
            retained = true;
            Ok(Some(Current { at: Timestamp::now(), ..queued }))
        })
        .await
        .and_then(|current| current.ok_or_else(|| StateFailure::conflict(&journal.environment, "could not queue the run").into()));
    let published = match published {
        Err(error) if !retained => return Err(error),
        result => result,
    };
    run.progressed(Progress::Run { environment: journal.handle.environment.clone(), id: journal.handle.id });
    let result = async {
        published?;
        match submission {
            Submission::Handoff => Ok((journal.receipt()?, None)),
            Submission::Detach => {
                journal.start(document, host)?;
                Ok((journal.receipt()?, None))
            }
            Submission::Follow => match run.bounded(async || journal.follow(run, host, 0, Some(journal.start(document, host)?)).await).await {
                Ok((current, _)) => current.answer(run, &journal),
                Err(error @ DeploymentError::Ended { cancel: Cancel::Requested, .. }) => DeploymentError::cleaned(Err(error), journal.cancel(host).await),
                Err(error) => Err(error),
            },
        }
    }
    .await;
    match result {
        Ok(result) => Ok(result),
        Err(error) => Ok((journal.receipt()?, Some(journal.failed(Failure::from_error(&error, None, None))))),
    }
}

pub async fn operate(run: &Run, document: &Document, target: &Target, id: Uuid, host: &Host, action: Action, after: Option<u64>) -> Result<RunReport, DeploymentError> {
    let runs = Runs::open(run, document, target, host).await?;
    let journal = runs.journal(id);
    let cursor = after.unwrap_or_default();
    let observed = async {
        match action {
            Action::Follow => {
                run.progressed(Progress::Run { id, environment: runs.name.clone() });
                run.bounded(async || journal.follow(run, host, cursor, None).await).await
            }
            action => {
                let current = journal.read(host).await?;
                let current = match action {
                    Action::Cancel if !current.state.is_terminal() => {
                        journal.cancel(host).await?;
                        journal.read(host).await?
                    }
                    Action::Resume if !matches!(current.state, RunState::Succeeded { .. }) => {
                        journal.resume(document, host).await?;
                        journal.read(host).await?
                    }
                    _ => current,
                };
                let mut events = Vec::new();
                let last = cursor.saturating_add(EVENT_PAGE);
                OptionFuture::from(after.filter(|_| current.cursor.is_some()).map(|start| journal.replay(run, start, Some((last, &mut events)), &current, last))).await.transpose()?;
                Ok((current, events))
            }
        }
    }
    .await;
    let (current, events) = observed.map_err(|error| journal.failed(Failure::from_error(&error, None, None)))?;
    let end = current.end();
    Ok(RunReport {
        run: journal.handle,
        status: current.state,
        updated_at: current.at,
        supersedes: current.supersedes,
        cursor: events.last().map_or(cursor, |event| event.sequence).min(end.unwrap_or(u64::MAX)),
        end,
        events,
    })
}

// --- [WORKERS]

fn available<T>(result: Result<T, StateFailure>) -> Result<Option<T>, StateFailure> {
    match result {
        Err(StateFailure::Held { .. }) => Ok(None),
        result => result.map(Some),
    }
}

pub(crate) async fn drive_pending(
    run: &Run,
    document: &Document,
    environment: &Name,
    main: &Environment,
    host: &Host,
    ready: impl AsyncFnOnce() -> Result<bool, DeploymentError>,
) -> Result<Option<RunHandle>, DeploymentError> {
    let runs = Runs { main: main.clone(), name: environment.clone() };
    let pending = main.partition("runs").inspect::<Uuid, Timestamp>().await?.state;
    let active = !pending.is_empty() && ready().await?;
    let listed = pending.iter().filter(|_| active).sorted_unstable_by_key(|&(&id, &at)| (at, id));
    let available = stream::iter(listed)
        .map(async |(&id, _)| {
            let journal = runs.journal(id);
            let current = journal.read(host).await.inspect_err(|error| tracing::warn!(%id, error = %std::error::Report::new(error), "could not read pending run")).ok()?;
            Owner::Controller.accepts(&current, main.lease).then_some(journal)
        })
        .buffered(run.parallel.get());
    let driven = available.filter_map(core::future::ready).take_until(run.interrupted()).filter_map(async |journal| {
        let outcome = Box::pin(journal.drive(run, document, host, Owner::Controller)).await;
        outcome
            .inspect_err(|error| tracing::warn!(id = %journal.handle.id, error = %std::error::Report::new(error), "could not advance pending run"))
            .is_ok_and(core::convert::identity)
            .then_some(journal.handle)
    });
    Ok(core::pin::pin!(driven).next().await)
}

pub async fn work(run: &Run, document: &Document, target: &Target, id: Uuid, host: &Host) -> Result<(), DeploymentError> {
    let runs = Runs::open(run, document, target, host).await?;
    Box::pin(runs.journal(id).drive(run, document, host, Owner::Local)).await.map(drop)
}

// --- [DEPLOYED_RELEASES]

async fn active_release(main: &Environment) -> Result<Option<Uuid>, DeploymentError> {
    let address = crate::state::environment();
    let committed = main.read::<Address, crate::state::Snapshot>(&Scope::write([&address])).await?;
    Ok(committed.get(&address).filter(|state| state.is_operated()).and_then(crate::state::Snapshot::whole_release).map(|held| held.revision.id))
}

pub(crate) async fn deployment(document: &Document, environment: &Name, main: &Environment, host: &Host, cached: &mut Option<Arc<Deployed>>) -> Result<Option<Arc<Deployed>>, DeploymentError> {
    match active_release(main).await? {
        None => *cached = None,
        Some(revision) if cached.as_ref().is_none_or(|held| held.revision != revision) => {
            let root = main.partition("runs");
            let release = release_environment(&root, revision).inspect::<String, Retained>().await?;
            let held = release
                .state
                .get(&String::new())
                .ok_or_else(|| StateFailure::conflict(main, format!("has no retained inputs for release {revision}. Apply {environment} from its intended checkout")))?;
            let checkout = held.source.open(&root, host).await?;
            let deployed = Deployed { document: reopened(held.document.clone(), document, environment), host: checkout.host(host), revision, _checkout: checkout };
            *cached = Some(Arc::new(deployed));
        }
        Some(_) => (),
    }
    Ok(cached.clone())
}

fn release_environment(root: &Environment, id: Uuid) -> Environment { root.partition("releases").partition(&id.to_string()) }

pub(crate) async fn retain_deployment(run: &Run, operator: &Operator<'_>, deployment: &crate::state::Claim, id: Uuid, delivery: bool) -> Result<(), DeploymentError> {
    let retain = (run.retained_source.is_some() || delivery).then(async || {
        let (host, document, name) = (operator.host, operator.document, operator.name());
        let root = operator.store().await?.environment(&name).partition("runs");
        root.location().await?;
        let release = release_environment(&root, id);
        let claim = release.claim::<String, Retained>(Scope::everything(), &host.claimant("retain deployed context")).await?;
        let revision = String::new();
        let save = claim.found().get(&revision).is_none().then(async || {
            let source = match &run.retained_source {
                Some(source) => source.clone(),
                None => run.bounded(async || source::Source::capture(&root, &Target::Named(name), host, document).await).await?,
            };
            deployment.require_current().await?;
            claim.set(revision, Some(Retained { document: document.clone(), source })).await?;
            Ok::<_, DeploymentError>(())
        });
        DeploymentError::cleaned(OptionFuture::from(save).await.transpose().map(drop), claim.release().await.map_err(Into::into))
    });
    OptionFuture::from(retain).await.transpose().map(drop)
}

// --- [STATE]

pub(crate) async fn share(environment: &Environment, readers: &Readers, holder: &Holder, claim: Claim<Uuid, Timestamp>) -> Result<(), StateFailure> {
    let runs = environment.partition("runs");
    claim
        .share(readers, async |_| {
            for root in runs.stored().await? {
                let run = Environment { root, ..runs.clone() };
                run.share::<Slot, Entry>(readers, holder).await?;
                for page in run.partition("events").stored().await? {
                    (Environment { root: page, ..run.clone() }).share::<u64, RunEvent>(readers, holder).await?;
                }
            }
            let releases = runs.partition("releases");
            for root in releases.stored().await? {
                (Environment { root, ..releases.clone() }).share::<String, Retained>(readers, holder).await?;
            }
            source::share(&runs, readers).await
        })
        .await
}

pub(crate) async fn transfer(origin: &Environment, destination: &Environment, holder: &Holder, claim: Option<Claim<Uuid, Timestamp>>) -> Result<(), StateFailure> {
    let (from, to) = (origin.partition("runs"), destination.partition("runs"));
    let nested = async |queue: Snapshot<Uuid, Timestamp>| {
        let sources = source::transfer(&from, &to).await?;
        let journals = from.stored().await?;
        queue.iter().try_for_each(|(id, _)| journals.contains(&from.partition(&id.to_string()).root).ok_or_else(|| StateFailure::conflict(id, "is pending without a run journal")))?;
        let (former, next) = (from.partition("releases"), to.partition("releases"));
        for root in former.stored().await? {
            let name = root.filename().ok_or_else(|| StateFailure::conflict(&root, "has no retained release identity"))?;
            let retained = former.partition(name);
            match retained.inspect::<String, Retained>().await {
                Err(StateFailure::Moved { .. }) => (),
                entries => entries?.state.iter().try_for_each(|(_, held)| held.source.require(&sources))?,
            }
            retained.transfer::<String, Retained>(&next.partition(name), holder).await?;
        }
        for root in journals {
            let name = root.filename().ok_or_else(|| StateFailure::conflict(&root, "has no run identity"))?;
            let (run, target) = (from.partition(name), to.partition(name));
            if !sources.contains(name) {
                match run.inspect::<Slot, Entry>().await {
                    Err(StateFailure::Moved { .. }) => (),
                    entries => entries?.state.is_empty().ok_or_else(|| StateFailure::conflict(&root, "has no retained request"))?,
                }
            }
            run.transfer::<Slot, Entry>(&target, holder).await?;
            for page in run.partition("events").stored().await? {
                let number = page.filename().ok_or_else(|| StateFailure::conflict(&page, "has no event page number"))?;
                let moved = target.partition("events").partition(number);
                (Environment { root: page, ..run.clone() }).transfer::<u64, RunEvent>(&moved, holder).await?;
            }
        }
        Ok(())
    };
    match claim {
        Some(queue) => queue.transfer(&to, holder, nested).await?,
        None => from.transfer::<Uuid, Timestamp>(&to, holder).await?,
    }
    source::moved(&from).await
}
