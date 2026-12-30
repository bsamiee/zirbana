use core::fmt;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Seek, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::{OptionFuture, join_all};
use futures::{Stream, StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::diagnostics::SourceMap;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::{Address, Id, Kind};
use zirbana_placement::selection::Role;
use zirbana_state::{Blob, Claim, Holder, Inspection, Partition, Scope, Snapshot, StateFailure};

use crate::definition::target::{Apps, Target};
use crate::development;
use crate::errors::{Recovery, Surrounding};
use crate::host::progress::{Activity, Phase, Progress, RunEvent};
use crate::host::{Attempt, Host, Run};
use crate::operator::Operator;
use crate::plan::report::locate;
use crate::releases::rollback;
use crate::requests::Reply;
use crate::requests::releases::{Apply, ApplyReport, Saved, deployed};
use crate::requests::runs::Action;
use crate::state::controllers::installed;
use crate::{Cancel, DeploymentError, Failure, FailureClass, RunHandle, SuggestedCall};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod source;
mod spool;

// --- [VALUES] --------------------------------------------------------------------------

const POLL: Duration = Duration::from_secs(1);
const LAST_WORD: Duration = Duration::from_secs(5);
const EVENT_PAGE: u64 = 128;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum RunState {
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
        #[schemars(with = "Failure<ApplyReport<'static>>")]
        failure: Failure<Value>,
    },
    #[display("cancelled{}", failure.as_ref().map_or_default(|cause| format!(": {}", cause.message)))]
    Cancelled {
        #[schemars(with = "Option<Failure<ApplyReport<'static>>>")]
        failure: Option<Failure<Value>>,
    },
}

impl RunState {
    const fn is_terminal(&self) -> bool { matches!(self, Self::Succeeded { .. } | Self::Failed { .. } | Self::Cancelled { .. }) }

    fn in_directory(self, directory: Option<&Path>) -> Self {
        match self {
            Self::Failed { failure } => Self::Failed { failure: failure.in_directory(directory) },
            Self::Cancelled { failure } => Self::Cancelled { failure: failure.map(|failure| failure.in_directory(directory)) },
            state => state,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunReport {
    #[serde(flatten)]
    pub run: RunHandle,
    pub status: RunState,
    #[schemars(with = "String")]
    pub updated_at: Timestamp,
    pub supersedes: Option<Uuid>,
    pub cursor: u64,
    pub end: Option<u64>,
    pub events: Vec<RunEvent>,
}

impl fmt::Display for RunReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "run {} in {} {}", self.run.id, self.run.environment, self.status)?;
        self.supersedes.iter().try_for_each(|release| writeln!(out, "The retained definition can replace newer release {release}"))?;
        match &self.status {
            RunState::Failed { failure: Failure { next: Some(call), .. } } | RunState::Cancelled { failure: Some(Failure { next: Some(call), .. }) } => writeln!(out, "Run `zirbana {call}` next"),
            RunState::Queued | RunState::Running { .. } | RunState::Cancelling | RunState::Succeeded { .. } | RunState::Failed { .. } | RunState::Cancelled { .. } => Ok(()),
        }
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

impl Captured {
    fn receive(&mut self, report: &ApplyReport<'_>) -> Result<(), DeploymentError> {
        let applied = match report {
            ApplyReport::Applied(applied) => Some(*applied),
            ApplyReport::Restored(restored) => Some(&restored.applied),
            ApplyReport::DataRestored(restored) => restored.applied.as_ref(),
            _ => None,
        };
        self.release = applied.and_then(|held| held.outcome.release.as_ref()).map(|release| release.revision.id);
        let plan = match report {
            ApplyReport::PartialPlan(plan) => Some(*plan),
            _ => applied.map(|held| &held.plan),
        };
        if let Some(crate::plan::report::Scope::Named { selection, .. }) = plan.map(|plan| &plan.scope) {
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
    running: BTreeMap<Id<{ Kind::App }>, Uuid>,
    waiting: BTreeMap<Address, Uuid>,
    _checkout: source::Checkout,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Payload {
    Deploy(Apps),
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

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    request: Blob,
}

impl Current {
    fn queued(handoff: bool, request: Blob) -> Self {
        let at = Timestamp::now();
        Self { state: RunState::Queued, attempt: 0, at, submitted: at, supersedes: None, cursor: Some(0), rendered: None, handoff, resumed: false, release: None, request }
    }

    fn observed(&self, snapshot: &Snapshot<Slot, Entry>) -> Self {
        match snapshot.get(&Slot::Cancel) {
            Some(Entry::Cancel(at)) if !self.state.is_terminal() => Self { state: RunState::Cancelling, at: *at, ..self.clone() },
            _ => self.clone(),
        }
    }

    fn cancelled(&self, cursor: u64) -> Self { Self { state: RunState::Cancelled { failure: None }, at: Timestamp::now(), cursor: Some(cursor), rendered: None, ..self.clone() } }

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
            state => Err(DeploymentError::reported(FailureClass::Retry, format!("run {} {state}", journal.handle.id))),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{}, and the run stands as {state}", worker.map_or_else(|| "no worker holds it".to_owned(), |status| format!("its worker ended ({status})")))]
struct Unattended {
    state: RunState,
    worker: Option<ExitStatus>,
}

struct Runs {
    main: Partition,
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
        let root = self.main.child("runs");
        Journal { main: self.main.clone(), environment: root.child(&id.to_string()), handle: RunHandle { environment: self.name.clone(), id } }
    }
}

struct Journal {
    main: Partition,
    environment: Partition,
    handle: RunHandle,
}

impl Journal {
    fn release(&self, attempt: u64) -> Uuid { Uuid::new_v5(&self.handle.id, &attempt.to_be_bytes()) }

    fn receipt(&self) -> Result<Rendered, DeploymentError> { Rendered::from_report(&ApplyReport::Receipt(&self.handle)) }

    fn unattended(&self, state: RunState, worker: Option<ExitStatus>) -> DeploymentError {
        let next = match state {
            RunState::Cancelling => SuggestedCall::RunCancel,
            _ => SuggestedCall::RunResume,
        };
        let recovery = Recovery { class: FailureClass::Retry, next: Some(next(self.handle.clone().into()).into()), .. };
        DeploymentError::raised(recovery, Unattended { state, worker })
    }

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

    async fn work(&self, request: &Blob) -> Result<Work, DeploymentError> { Ok(zirbana::decoding::read(&self.environment.open(request).await?)?) }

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
        let queue = self.main.child("runs");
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

    async fn remove_finished(&self, queue: &Partition, holder: &Holder, submitted: Option<Timestamp>, finished: (u64, Timestamp)) -> Result<(), DeploymentError> {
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
        let request = self.environment.claim_until::<Slot, Entry>(Scope::write([Slot::Cancel]), &holder, sleep(2 * self.environment.lease)).await?;
        let cancelling = async {
            let current = self.current(request.found())?;
            if current.state.is_terminal() {
                return Ok(());
            }
            let idle = || {
                let busy = StateFailure::conflict(&self.handle.id, "has no active worker. Retry cancellation when the queue is free");
                DeploymentError::foreign(FailureClass::Retry, busy)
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
        let apps = match self.work(&current.request).await?.payload {
            Payload::Saved(_) => return Ok(NewerReleases::default()),
            Payload::Deploy(apps) => apps.iter().map(Address::from).collect::<BTreeSet<_>>(),
        };
        let state = self.main.read::<Address, crate::state::Snapshot>(&Scope::everything()).await?;
        let whole = crate::state::environment_address();
        let own = (1..=current.attempt).map(|attempt| self.release(attempt)).chain(current.release).collect::<BTreeSet<_>>();
        let recent = || {
            state.iter().filter_map(|(address, part)| {
                let newest = part.releases.newest()?;
                let id = newest.release.revision.id;
                (newest.at > current.submitted && !own.contains(&id)).then_some((address, (newest.at, id)))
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
                let handoff = current.handoff && document.state.is_some() && installed(&self.main).await?;
                Ok(Some(Current {
                    attempt: current.attempt,
                    submitted: current.submitted,
                    supersedes: self.newer_releases(current).await?.latest(),
                    cursor: Some(cursor),
                    resumed: true,
                    release: current.release,
                    ..Current::queued(handoff, current.request.clone())
                }))
            })
            .await?;
        restart.filter(|update| matches!(update, Update::Queued { handoff: false })).map(|_| self.start(document, host)).transpose().map(drop)
    }

    fn page(&self, cursor: u64) -> Partition { self.environment.child("events").child(&(cursor / EVENT_PAGE).to_string()) }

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

    async fn replay(&self, run: &Run, mut cursor: u64, mut events: Option<&mut Vec<RunEvent>>, current: &Current) -> Result<u64, DeploymentError> {
        let through = current.end();
        let limit = through.unwrap_or(u64::MAX);
        while cursor < limit {
            let page = self.page(cursor).inspect::<u64, RunEvent>().await?.state;
            let start = cursor;
            for (&sequence, event) in page.iter().filter(|(sequence, _)| **sequence > start && **sequence <= limit).take_while(|(_, event)| event.attempt <= current.attempt) {
                (event.sequence == sequence && sequence == cursor + 1).ok_or_else(|| StateFailure::conflict(&self.environment, format!("lost event {}", cursor + 1)))?;
                let event = event.clone().in_directory(run.directory());
                run.progressed(Progress::RunEvent { environment: self.handle.environment.clone(), id: self.handle.id, event: event.clone() });
                events.iter_mut().for_each(|events| events.push(event.clone()));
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
        let is_reported = worker.is_none();
        let mut exit = None::<ExitStatus>;
        let mut left = pin!(self.left(run, host));
        loop {
            let current = self.read(host).await?;
            if current.cursor.is_some() {
                cursor = self.replay(run, cursor, is_reported.then_some(&mut events), &current).await?;
            }
            match exit {
                _ if current.state.is_terminal() => {
                    OptionFuture::from(worker.as_mut().map(Child::wait)).await.transpose()?;
                    break Ok((current, events));
                }
                Some(status) if !status.success() || matches!(current.state, RunState::Queued) => break Err(self.unattended(current.state, Some(status))),
                _ => tokio::select! {
                    Some(ended) = OptionFuture::from(worker.as_mut().map(Child::wait)) => {
                        worker = None;
                        exit = Some(ended?);
                    }
                    state = &mut left, if worker.is_none() => break Err(self.unattended(state?, None)),
                    () = sleep(POLL) => (),
                },
            }
        }
    }

    async fn left(&self, run: &Run, host: &Host) -> Result<RunState, DeploymentError> {
        let (worker, mut awaited) = (Scope::default().reading([Slot::State]), None);
        loop {
            let seen = self.read(host).await?.at;
            self.environment.abandoned(&worker).await?;
            let current = self.read(host).await?;
            let is_left = current.at == seen && !current.state.is_terminal() && Owner::Controller.accepts(&current, self.environment.lease);
            match OptionFuture::from(is_left.then(|| installed(&self.main))).await.transpose()? {
                Some(false) => break Ok(current.state),
                Some(true) if awaited.replace(seen) != Some(seen) => run.progressed(Progress::Takeover { environment: self.handle.environment.clone(), id: self.handle.id }),
                Some(true) | None => (),
            }
            sleep(POLL).await;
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
                    let is_taken_over = matches!(current.state, RunState::Running { .. });
                    let active = Current { state, attempt, at: Timestamp::now(), supersedes: newer.latest(), cursor: Some(cursor), ..current };
                    claim.set(Slot::State, Some(Entry::State(Box::new(active.clone())))).await?;
                    Some(Box::pin(self.perform(lifetime, host, bootstrap, claim, &active, (cursor, newer, is_taken_over))).await?)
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
        (after, candidates, is_taken_over): (u64, NewerReleases, bool),
    ) -> Result<Current, DeploymentError> {
        let spool = Arc::new(spool::Spool::open(active.attempt)?);
        let progress = Arc::clone(&spool);
        let stop = CancellationToken::new();
        let recorded = Mutex::new(BTreeMap::<Address, Activity>::new());
        let worker = lifetime.unlimited();
        let run = lifetime.renewed().with_cancellation(stop.clone()).with_progress(move |event| match event {
            Progress::Change { address, phase } => progress.push(address, phase),
            Progress::Activity { address, activity: Some(activity) } => {
                const PERCENT: u64 = 100;
                let mut recorded = recorded.lock();
                if activity.is_news(recorded.get(&address), PERCENT) {
                    recorded.insert(address.clone(), activity.clone());
                    progress.push(address, Phase::Advanced { activity });
                }
            }
            _ => (),
        });
        let operation = async {
            let mut captured = Captured { newer: candidates, ..Captured::default() };
            let result = Box::pin(self.execute(&run, host, bootstrap, (active, is_taken_over), &mut captured)).await;
            spool.close();
            (result, captured)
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
            while !self.environment.read::<Slot, Entry>(&scope).await.is_ok_and(|held| held.get(&Slot::Cancel).is_some()) {
                sleep(POLL).await;
            }
        };
        let stop_reason = async {
            tokio::select! {
                biased;
                lost = ownership => Stop::Fault(lost),
                () = cancellation => Stop::Requested,
                reason = worker.interrupted() => Stop::Worker(reason),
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
        let failed = |error: &DeploymentError, partial| Failure { run: Some(self.handle.clone()), ..Failure::new(error, partial) };
        let state = match (result, value, interrupted) {
            (Ok(()), Some(result), _) => Ok(RunState::Succeeded { result }),
            (Ok(()), None, _) =>
                Ok(RunState::Failed { failure: Failure { run: Some(self.handle.clone()), ..Failure::diagnostic(FailureClass::Defect, "the operation ended without an answer".to_owned()) } }),
            (Err(error), ..) if error.needs_group() => Err(error),
            (Err(error), _, Some(Stop::Worker(Cancel::Signal(_) | Cancel::Requested))) => Err(error),
            (Err(error), value, Some(Stop::Fault(fault))) => Ok(RunState::Failed { failure: failed(&error.cleanup(fault), value) }),
            (Err(error), value, Some(Stop::Requested)) => Ok(RunState::Cancelled { failure: Some(Failure { cancelled: true, ..failed(&error, value) }) }),
            (Err(error), value, None | Some(Stop::Worker(Cancel::Timeout(_)))) => Ok(RunState::Failed { failure: failed(&error, value) }),
        }?;
        Ok(Current { state, at: Timestamp::now(), supersedes: newer.latest(), cursor, rendered: text, release: release.or(active.release), ..active.clone() })
    }

    async fn execute(&self, lifetime: &Run, host: &Host, bootstrap: &Document, (active, is_taken_over): (&Current, bool), captured: &mut Captured) -> Result<(), DeploymentError> {
        let Work { document, positions, source, payload, parallel, timeout } = lifetime.bounded(async || self.work(&active.request).await).await?;
        let attempt = match &payload {
            Payload::Deploy(_) => {
                let lost = (1..active.attempt).filter(|_| is_taken_over).map(|attempt| self.release(attempt));
                Some(Attempt { release: self.release(active.attempt), lost: lost.collect() })
            }
            Payload::Saved(saved) => saved.release().map(|release| Attempt { release, lost: is_taken_over.then_some(release).into_iter().collect() }),
        };
        let document = reopened(document, bootstrap, &self.handle.environment);
        let target = self.handle.environment.as_ref().parse::<Target>()?;
        let configured = lifetime.within(timeout).within(document.timeout).with_parallel(parallel).with_attempt(attempt);
        let checkout = configured.bounded(async || source.open(&self.main.child("runs"), host).await).await?;
        let prepared = checkout.host(host);
        let mut receive = |report: &ApplyReport<'_>| captured.receive(report);
        let reply = Reply::<Apply>::new(&mut receive);
        configured
            .connected(async |run| match payload {
                Payload::Saved(saved) => Box::pin(saved.apply(run, &document, &prepared, parallel, reply)).await,
                Payload::Deploy(apps) => {
                    let applied = match target.selecting(&apps)? {
                        None => development::apply(run, &document, &prepared).await,
                        Some(name) => Box::pin(crate::releases::apply(run, &document, (name, &apps), &prepared)).await,
                    };
                    deployed(applied, reply)
                }
            })
            .await
            .map(drop)
            .map_err(|error| {
                let error = match positions {
                    Some(positions) => locate(error, &document, &positions, target.name()),
                    None => error,
                };
                error.within(target.name().map(|name| Surrounding::of(&document, name)))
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
            .args(["--definition", "-", "internal", "run", self.handle.environment.as_ref(), &self.handle.id.to_string()])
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
    if let Payload::Saved(saved) = &payload {
        saved.bucket_restores().for_each(|(address, conditions)| run.progressed(Progress::BucketRestore { address: address.clone(), conditions: conditions.clone() }));
    }
    let runs = Runs::open(run, document, &target, host).await?;
    (!handoff || installed(&runs.main).await?).ok_or_else(|| DeploymentError::Destination { name: runs.name.to_string(), reason: "install a controller before handing a run over".to_owned() })?;
    let initialize =
        (!runs.main.is_initialized().await?).then(async || runs.main.claim::<Address, crate::state::Snapshot>(Scope::default(), &host.claimant("retain operation")).await?.release().await);
    OptionFuture::from(initialize).await.transpose()?;
    let journal = runs.journal(Uuid::now_v7());
    let submitted = Timestamp::now();
    let mut retained = false;
    let published = journal
        .update(host, Scope::everything(), async |claim| {
            let root = runs.main.child("runs");
            let request = run
                .bounded(async || {
                    let source = source::Source::capture(&root, &target, host, document).await?;
                    let work = Work { document: document.clone(), positions: positions.cloned(), payload, source, parallel, timeout: run.time_limit() };
                    Ok::<_, DeploymentError>(claim.attachments(&Slot::State).save(serde_json::to_vec(&work)?).await?)
                })
                .await?;
            retained = true;
            Ok(Some(Current { submitted, ..Current::queued(handoff, request) }))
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
            Submission::Follow => {
                let following = async || {
                    let answering = journal.follow(run, host, 0, Some(journal.start(document, host)?));
                    match run.deadline().zip(run.time_limit()) {
                        Some((end, limit)) => timeout_at(end + LAST_WORD, answering).await.unwrap_or_else(|_| Err(run.ended(Cancel::Timeout(limit)))),
                        None => answering.await,
                    }
                };
                match run.unlimited().bounded(following).await {
                    Ok((current, _)) => current.answer(run, &journal),
                    Err(error @ DeploymentError::Ended { cancel: Cancel::Requested, .. }) => DeploymentError::cleaned(Err(error), journal.cancel(host).await),
                    Err(error) => Err(error),
                }
            }
        }
    }
    .await;
    match result {
        Ok(result) => Ok(result),
        Err(error) => Ok((journal.receipt()?, Some(journal.failed(Failure::from_error(&error, None))))),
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
                OptionFuture::from(after.filter(|_| current.cursor.is_some()).map(|start| journal.replay(run, start, Some(&mut events), &current))).await.transpose()?;
                Ok((current, events))
            }
        }
    }
    .await;
    let (current, events) = observed.map_err(|error| journal.failed(Failure::from_error(&error, None)))?;
    let end = current.end();
    Ok(RunReport {
        run: journal.handle,
        status: current.state.in_directory(run.directory()),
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

pub(crate) fn changes(main: &Partition, interval: Duration) -> impl Stream<Item = Result<(), StateFailure>> + Send + use<> { main.child("runs").changes(&Scope::everything(), interval) }

pub(crate) async fn drive_pending(run: &Run, document: &Document, environment: &Name, main: &Partition, host: &Host) -> Result<Option<RunHandle>, DeploymentError> {
    let runs = Runs { main: main.clone(), name: environment.clone() };
    let pending = main.child("runs").inspect::<Uuid, Timestamp>().await?.state;
    let listed = pending.iter().sorted_unstable_by_key(|&(&id, &at)| (at, id));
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
    Ok(pin!(driven).next().await)
}

pub async fn work(run: &Run, document: &Document, target: &Target, id: Uuid, host: &Host) -> Result<(), DeploymentError> {
    let runs = Runs::open(run, document, target, host).await?;
    Box::pin(runs.journal(id).drive(run, document, host, Owner::Local)).await.map(drop)
}

// --- [DEPLOYED_RELEASES]

pub(crate) async fn deployment(
    bootstrap: &Document,
    environment: &Name,
    main: &Partition,
    host: &Host,
    state: &crate::state::Snapshot,
    cached: &mut Option<Arc<Deployed>>,
) -> Result<Option<Arc<Deployed>>, DeploymentError> {
    let (running, waiting) = (state.running(), state.waiting.iter().map(|(app, release)| (app.clone(), release.request.id)).collect());
    match operated(state) {
        None => *cached = None,
        Some(revision) if cached.as_ref().is_none_or(|held| (held.revision, &held.running, &held.waiting) != (revision, &running, &waiting)) => {
            let missing = || StateFailure::conflict(main, format!("has no retained inputs for release {revision}. Apply {environment} from its intended checkout"));
            let held = retained(main, revision).await?.ok_or_else(missing)?;
            let checkout = held.source.open(&main.child("runs"), host).await?;
            let document = held.running(bootstrap, environment, state)?;
            *cached = Some(Arc::new(Deployed { document, host: checkout.host(host), revision, running, waiting, _checkout: checkout }));
        }
        Some(_) => (),
    }
    Ok(cached.clone())
}

pub(crate) async fn ensure_readable(bootstrap: &Document, environment: &Name, main: &Partition, state: &crate::state::Snapshot) -> Result<(), DeploymentError> {
    let runs = Runs { main: main.clone(), name: environment.clone() };
    let pending = main.child("runs").inspect::<Uuid, Timestamp>().await?.state;
    let journals = pending.iter().map(async |(id, _)| runs.journal(*id).environment.inspect::<Slot, Entry>().await.map(drop));
    DeploymentError::collected(join_all(journals).await.into_iter().map(|read| read.map_err(DeploymentError::from)))?;
    let held = OptionFuture::from(operated(state).map(|revision| retained(main, revision))).await.transpose()?.flatten();
    held.map(|held| held.running(bootstrap, environment, state)).transpose().map(drop)
}

fn operated(state: &crate::state::Snapshot) -> Option<Uuid> { state.releases.whole().filter(|_| state.is_operated()).map(|release| release.revision.id) }

async fn retained(main: &Partition, revision: Uuid) -> Result<Option<Retained>, StateFailure> {
    Ok(release_environment(&main.child("runs"), revision).inspect::<String, Retained>().await?.state.get(&String::new()).cloned())
}

impl Retained {
    fn running(&self, bootstrap: &Document, environment: &Name, state: &crate::state::Snapshot) -> Result<Document, DeploymentError> {
        rollback::standing(reopened(self.document.clone(), bootstrap, environment), environment, state)
    }
}

fn release_environment(root: &Partition, id: Uuid) -> Partition { root.child("releases").child(&id.to_string()) }

pub(crate) async fn retain_deployment(run: &Run, operator: &Operator<'_>, deployment: &crate::state::Claim, id: Uuid, delivery: bool) -> Result<(), DeploymentError> {
    let (host, document, name) = (operator.host, operator.document, operator.name());
    let retain = (host.retained.is_some() || delivery).then(async || {
        let root = operator.store().await?.environment(&name).child("runs");
        root.location().await?;
        let release = release_environment(&root, id);
        let claim = release.claim::<String, Retained>(Scope::everything(), &host.claimant("retain deployed context")).await?;
        let revision = String::new();
        let save = claim.found().get(&revision).is_none().then(async || {
            let source = match &host.retained {
                Some(archive) => source::Source::Portable { archive: archive.clone() },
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

pub(crate) async fn require_journals(environment: &Partition) -> Result<(), StateFailure> {
    let runs = environment.child("runs");
    let Inspection { state, .. } = runs.inspect::<Uuid, Timestamp>().await?;
    let journals = runs.stored().await?;
    let missing = state.iter().find(|(id, _)| !journals.contains(&runs.child(&id.to_string()).root));
    missing.map_or(Ok(()), |(id, _)| Err(StateFailure::conflict(id, "is pending without a run journal")))
}
