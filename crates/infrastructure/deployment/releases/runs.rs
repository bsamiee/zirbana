use core::fmt;
use core::future::ready;
use core::iter;
use core::num::NonZero;
use core::ops::Range;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitStatus;
use std::sync::nonpoison::Mutex;

use futures::future::OptionFuture;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Child;
use tokio::sync::mpsc::unbounded_channel;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::diagnostics::SourceMap;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::Address;
use zirbana_placement::selection::Selection;
use zirbana_state::{Blob, Claim, Partition, Scope, StateFailure, unless_held};

use super::reviews::{ApplyReport, Payload, Rendered};
use crate::definition::target::{Apps, Target};
use crate::errors::failure::report;
use crate::host::progress::{Phase, Progress, RunEvent};
use crate::host::{Attempt, Run};
use crate::operator::{Context, Operator};
use crate::state::controllers::installed;
use crate::state::{Snapshot, covered, covers, environment_address};
use crate::{Cancel, DeploymentError, Failure, FailureClass, RunHandle, SuggestedCall, during};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod source;

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Clone, derive_more::Display)]
#[serde(tag = "state")]
pub enum RunState {
    #[display("queued")]
    Queued,
    #[display("running on {worker} (attempt {attempt})")]
    Running { worker: String, attempt: u64 },
    #[display("cancelling")]
    Cancelling,
    #[display("succeeded")]
    Succeeded {
        #[schemars(with = "ApplyReport")]
        result: Value,
    },
    #[display("failed: {}", failure.message)]
    Failed {
        #[schemars(with = "Failure<ApplyReport>")]
        failure: Failure<Value>,
    },
    #[display("cancelled: {}", failure.message)]
    Cancelled {
        #[schemars(with = "Failure<ApplyReport>")]
        failure: Failure<Value>,
    },
}

impl RunState {
    fn ended(run: &RunHandle, outcome: Result<(), DeploymentError>, stopped: Option<Stop>, result: Option<Value>) -> Result<Self, DeploymentError> {
        let failed = |error: &DeploymentError, result| Failure { run: Some(run.clone()), ..Failure::new(error, result) };
        match (outcome, stopped) {
            (Ok(()), _) => Ok(Self::Succeeded { result: result.unwrap_or_default() }),
            (Err(error), Some(Stop::Lost(lost))) => Err(error.cleanup(lost)),
            (Err(error), Some(Stop::Worker(Cancel::Signal(_) | Cancel::Requested))) => Err(error),
            (Err(error), Some(Stop::Requested | Stop::Worker(Cancel::Timeout(_))) | None) if error.needs_group() => Err(error),
            (Err(error), Some(Stop::Requested)) => Ok(Self::Cancelled { failure: Failure { cancelled: true, ..failed(&error, result) } }),
            (Err(error), Some(Stop::Worker(Cancel::Timeout(_))) | None) => Ok(Self::Failed { failure: failed(&error, result) }),
        }
    }

    const fn is_terminal(&self) -> bool { matches!(self, Self::Succeeded { .. } | Self::Failed { .. } | Self::Cancelled { .. }) }

    fn in_directory(self, directory: Option<&Path>) -> Self {
        match self {
            Self::Failed { failure } => Self::Failed { failure: failure.in_directory(directory) },
            Self::Cancelled { failure } => Self::Cancelled { failure: failure.in_directory(directory) },
            Self::Queued | Self::Running { .. } | Self::Cancelling | Self::Succeeded { .. } => self,
        }
    }
}

#[report]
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
            RunState::Failed { failure } | RunState::Cancelled { failure } => failure.next.iter().try_for_each(|call| writeln!(out, "Run `zirbana {call}` next")),
            RunState::Queued | RunState::Running { .. } | RunState::Cancelling | RunState::Succeeded { .. } => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Action {
    Follow,
    Resume,
    Cancel,
}

#[report(Clone, Copy, Default, PartialEq, Eq)]
pub enum Submission {
    #[default]
    Follow,
    Detach,
    Handoff,
}

#[derive(Serialize, Deserialize)]
struct Request {
    document: Document,
    positions: Option<SourceMap>,
    payload: Payload,
    parallel: Option<NonZero<usize>>,
    timeout: Option<quantities::Duration>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    state: RunState,
    attempt: u64,
    at: Timestamp,
    submitted: Timestamp,
    deploys: Option<Apps>,
    supersedes: Option<Uuid>,
    rendered: Option<String>,
    release: Option<Uuid>,
    handoff: bool,
    archive: Option<Blob>,
    request: Blob,
}

impl Record {
    fn is_due(&self, lease: Duration) -> bool {
        let waited = Timestamp::now().duration_since(self.at).max(SignedDuration::ZERO).unsigned_abs();
        let starts = matches!(self.state, RunState::Queued) && !self.handoff && waited < lease;
        !(starts || self.state.is_terminal())
    }

    fn replaces(&self, address: &Address) -> bool { self.deploys.as_ref().is_some_and(|apps| *address == environment_address() || covers(&covered(apps), address)) }

    fn entering(self, state: RunState) -> Self { Self { state, at: Timestamp::now(), ..self } }
}

struct Performed {
    rendered: Option<Rendered<ApplyReport>> = None,
    release: Option<Uuid> = None,
    selection: Selection = Selection(BTreeMap::new()),
    failure: Option<DeploymentError>,
}

enum Stop {
    Worker(Cancel),
    Requested,
    Lost(StateFailure),
}

struct Journal<'run> {
    context: &'run Context<'run>,
    runs: Partition,
    main: Partition,
    handle: RunHandle,
}

impl<'run> Journal<'run> {
    const POLL: Duration = Duration::from_secs(1);
    const EVENT_PAGE: u16 = 128;

    fn new(context: &'run Context<'run>, main: Partition, id: Uuid) -> Self { Self { context, runs: main.child("runs"), main, handle: RunHandle { environment: context.name().clone(), id } } }

    // --- [PLACES]

    fn folder(&self) -> Partition { self.runs.child(&self.handle.id.to_string()) }
    fn report(&self) -> zirbana_state::Document<Record> { self.folder().document("report") }
    fn cancellation(&self) -> zirbana_state::Document<Timestamp> { self.folder().document("cancel") }
    fn page(&self, number: u64) -> zirbana_state::Document<Vec<RunEvent>> { self.folder().child("events").document(&number.to_string()) }
    fn release(&self, attempt: u64) -> Uuid { Uuid::new_v5(&self.handle.id, &attempt.to_be_bytes()) }

    // --- [ANSWERS]

    fn receipt(&self) -> Result<Rendered<ApplyReport>, DeploymentError> { Rendered::new(&ApplyReport::Receipt(self.handle.clone())) }
    fn failed(&self, failure: Failure<Value>) -> DeploymentError { Failure { run: Some(self.handle.clone()), ..failure }.into() }

    fn missing(&self) -> DeploymentError { DeploymentError::refused(self.handle.id, format!("{} has no run with this identity", self.handle.environment)) }

    fn unattended(&self, state: &RunState, worker: Option<ExitStatus>) -> DeploymentError {
        let next = if matches!(state, RunState::Cancelling) { SuggestedCall::RunCancel } else { SuggestedCall::RunResume };
        let worker = worker.map_or_else(|| "no worker holds it".to_owned(), |status| format!("its worker ended ({status})"));
        DeploymentError::reported(FailureClass::Retry, format!("{worker}, and the run stands as {state}")).suggesting(&next(self.handle.clone().into()))
    }

    fn answer(&self, Record { state, rendered, .. }: Record) -> Result<(Rendered<ApplyReport>, Option<DeploymentError>), DeploymentError> {
        let shown = |output| Rendered::recorded(output, rendered.unwrap_or_default());
        match state {
            RunState::Succeeded { result } => Ok((shown(result), None)),
            RunState::Failed { mut failure } | RunState::Cancelled { mut failure } => {
                let result = failure.partial.take().map_or_else(|| self.receipt(), |partial| Ok(shown(partial)))?;
                Ok((result, Some(self.failed(failure))))
            }
            RunState::Queued | RunState::Running { .. } | RunState::Cancelling => Err(DeploymentError::reported(FailureClass::Retry, format!("run {} {state}", self.handle.id))),
        }
    }

    // --- [RECORDS]

    async fn claim(&self) -> Result<Option<Claim<Uuid, Record>>, StateFailure> {
        let holder = self.context.run.claimant(format_args!("run {}", self.handle.id));
        unless_held(self.runs.claim(Scope::write([self.handle.id]), &holder).await)
    }

    async fn observed(&self, record: &Record) -> Result<Record, StateFailure> {
        let requested = if record.state.is_terminal() { None } else { self.cancellation().read().await? };
        Ok(requested.map_or_else(|| record.clone(), |at| Record { state: RunState::Cancelling, at, ..record.clone() }))
    }

    async fn read(&self) -> Result<Record, DeploymentError> {
        let pending = self.runs.read::<Uuid, Record>(&Scope::write([self.handle.id])).await?;
        match pending.get(&self.handle.id) {
            Some(record) => Ok(self.observed(record).await?),
            None => self.report().read().await?.ok_or_else(|| self.missing()),
        }
    }

    async fn save(&self, claim: &Claim<Uuid, Record>, payload: Payload, parallel: Option<NonZero<usize>>, handoff: bool) -> Result<Record, DeploymentError> {
        let (run, document, submitted) = (self.context.run, self.context.document, Timestamp::now());
        let deploys = if let Payload::Deploy(request) = &payload { Some(request.apps.clone()) } else { None };
        let saving = run.bounded(async || {
            let archive = self.context.capture(claim, self.handle.id).await?;
            let request = Request { document: document.clone(), positions: self.context.positions.cloned(), payload, parallel, timeout: run.timeout };
            let request = claim.attach(&self.handle.id, serde_json::to_vec(&request)?).await?;
            let at = Timestamp::now();
            Ok::<_, DeploymentError>(Record { state: RunState::Queued, attempt: 0, at, submitted, deploys, supersedes: None, rendered: None, release: None, handoff, archive, request })
        });
        saving.await
    }

    async fn cancel(&self) -> Result<Record, DeploymentError> {
        if !self.read().await?.state.is_terminal() {
            self.cancellation().write(&Timestamp::now()).await?;
            self.drive(|record| matches!(record.state, RunState::Cancelling)).await?;
        }
        self.read().await
    }

    async fn resume(&self) -> Result<Record, DeploymentError> {
        let Some(claim) = self.claim().await? else { return self.read().await };
        let resuming = claim.during(async |claim| {
            let pending = claim.found().get(&self.handle.id);
            let record = pending.cloned().or(self.report().read().await?).ok_or_else(|| self.missing())?;
            if matches!(record.state, RunState::Succeeded { .. }) {
                return Ok(false);
            }
            let replaced = || DeploymentError::refused(self.handle.id, "the whole environment was released since, so what this run needs is gone. Run `apply`");
            pending.ok_or_else(replaced)?;
            let handoff = record.handoff && self.context.document.state.is_some() && installed(&self.main).await?;
            let supersedes = newest(&self.newer(&record).await?, |address| record.replaces(address));
            self.cancellation().remove().await?;
            claim.set(self.handle.id, Some(Record { supersedes, rendered: None, handoff, ..record.entering(RunState::Queued) })).await?;
            Ok::<_, DeploymentError>(!handoff)
        });
        if resuming.await? {
            self.start()?;
        }
        self.read().await
    }

    async fn newer(&self, record: &Record) -> Result<BTreeMap<Address, (Timestamp, Uuid)>, DeploymentError> {
        let own = (1..=record.attempt).map(|attempt| self.release(attempt)).chain(record.release).collect::<BTreeSet<_>>();
        let state = self.context.state().await?;
        let newer = state.releases.since(record.submitted).map(|(address, newer)| (address.clone(), (newer.at, newer.release.revision.id)));
        Ok(newer.filter(|(_, (_, id))| !own.contains(id)).collect())
    }

    // --- [EVENTS]

    async fn append(&self, claim: &Claim<Uuid, Record>, attempt: u64, mut page: u64, mut events: Vec<RunEvent>) -> Result<u64, DeploymentError> {
        claim.require_current().await?;
        loop {
            let (document, start) = (self.page(page), page * u64::from(Self::EVENT_PAGE));
            let appending = document.try_revise(|held| {
                let (held, mut added) = (held.unwrap_or_default(), events.iter().cloned());
                let is_newest = held.last().is_none_or(|last| last.attempt <= attempt);
                is_newest.ok_or_else(|| StateFailure::conflict(&format_args!("run {}", self.handle.id), "goes on with another worker, which has taken over its events"))?;
                let next = held.last().map_or(start, |last| last.sequence) + 1;
                let numbered = iter::zip(next..=start + u64::from(Self::EVENT_PAGE), added.by_ref()).map(|(sequence, event)| RunEvent { sequence, ..event });
                let next = held.into_iter().chain(numbered).collect::<Vec<_>>();
                Ok::<_, StateFailure>((next, added.collect::<Vec<_>>()))
            });
            events = appending.await?;
            if events.is_empty() {
                break Ok(page);
            }
            page += 1;
        }
    }

    async fn events(&self, record: &Record, after: u64) -> Result<Vec<RunEvent>, DeploymentError> {
        let mut events = Vec::new();
        for page in after / u64::from(Self::EVENT_PAGE).. {
            let recorded = self.page(page).read().await?.unwrap_or_default();
            let is_last = recorded.last().is_none_or(|event| !event.sequence.is_multiple_of(Self::EVENT_PAGE.into()));
            events.extend(recorded.into_iter().filter(|event| event.sequence > after && event.attempt <= record.attempt).map(|event| event.in_directory(self.context.run.directory.as_deref())));
            if is_last {
                break;
            }
        }
        Ok(events)
    }

    fn replay(&self, events: &[RunEvent]) {
        let RunHandle { environment, id } = &self.handle;
        events.iter().for_each(|event| self.context.run.progressed(Progress::RunEvent { environment: environment.clone(), id: *id, event: event.clone() }));
    }

    // --- [CLIENTS]

    fn start(&self) -> Result<Child, DeploymentError> {
        let Context { host, .. } = self.context;
        let document = serde_json::to_vec(self.context.document)?;
        let mut command = host.engine.detached(&document)?;
        command.arg("--directory").arg(&host.root).arg("--home").arg(&host.home);
        command.args(["--definition", "-", "internal", "run", self.handle.environment.as_ref(), &self.handle.id.to_string()]);
        command.spawn().map_err(during(format_args!("start the worker of run {}", self.handle.id)))
    }

    async fn follow(&self, mut after: u64, mut worker: Option<Child>) -> Result<Record, DeploymentError> {
        let mut exit = None::<ExitStatus>;
        let mut leaving = pin!(self.left());
        loop {
            let record = self.read().await?;
            let events = self.events(&record, after).await?;
            after = events.last().map_or(after, |event| event.sequence);
            self.replay(&events);
            match exit {
                _ if record.state.is_terminal() => {
                    OptionFuture::from(worker.as_mut().map(Child::wait)).await.transpose()?;
                    break Ok(record);
                }
                Some(status) if !status.success() || matches!(record.state, RunState::Queued) => break Err(self.unattended(&record.state, Some(status))),
                _ => tokio::select! {
                    Some(ended) = OptionFuture::from(worker.as_mut().map(Child::wait)) => {
                        worker = None;
                        exit = Some(ended?);
                    }
                    state = &mut leaving, if worker.is_none() => break Err(self.unattended(&state?, None)),
                    () = sleep(Self::POLL) => (),
                },
            }
        }
    }

    async fn left(&self) -> Result<RunState, DeploymentError> {
        let (worker, mut awaited) = (Scope::default().reading([self.handle.id]), None);
        loop {
            let seen = self.read().await?.at;
            self.runs.abandoned(&worker).await?;
            let record = self.read().await?;
            let is_left = record.at == seen && record.is_due(self.runs.lease);
            match OptionFuture::from(is_left.then(|| installed(&self.main))).await.transpose()? {
                Some(false) => break Ok(record.state),
                Some(true) if awaited.replace(seen) != Some(seen) => {
                    let RunHandle { environment, id } = self.handle.clone();
                    self.context.run.progressed(Progress::Takeover { environment, id });
                }
                Some(true) | None => (),
            }
            sleep(Self::POLL).await;
        }
    }

    // --- [WORKERS]

    async fn drive(&self, takes: impl Fn(&Record) -> bool) -> Result<bool, DeploymentError> {
        let Some(claim) = self.claim().await? else { return Ok(false) };
        let driving = claim.during(async |claim| {
            let Some(pending) = claim.found().get(&self.handle.id) else { return Ok::<_, DeploymentError>(false) };
            let record = self.observed(pending).await?;
            if !takes(&record) {
                return Ok(false);
            }
            let ended = match record.state {
                RunState::Queued | RunState::Running { .. } => Box::pin(self.perform(claim, record)).await?,
                RunState::Cancelling => {
                    let error = DeploymentError::reported(FailureClass::Retry, "it was cancelled while no worker held it");
                    record.entering(RunState::ended(&self.handle, Err(error), Some(Stop::Requested), None)?)
                }
                RunState::Succeeded { .. } | RunState::Failed { .. } | RunState::Cancelled { .. } => return Ok(false),
            };
            claim.set(self.handle.id, Some(ended)).await?;
            Ok(true)
        });
        let ended = driving.await?;
        if ended {
            self.context.forget_inputs().await;
        }
        Ok(ended)
    }

    async fn perform(&self, claim: &Claim<Uuid, Record>, record: Record) -> Result<Record, DeploymentError> {
        let (newer, readable) = self.newer(&record).await.map_or_else(|unread| (BTreeMap::new(), Err(unread)), |newer| (newer, Ok(())));
        let attempt = record.attempt + 1;
        let lost = matches!(record.state, RunState::Running { .. }).then_some(1..attempt).unwrap_or_default();
        let running = RunState::Running { worker: self.context.run.claimant("apply").host, attempt };
        let supersedes = newest(&newer, |address| record.replaces(address));
        let record = Record { attempt, supersedes, rendered: None, ..record.entering(running) };
        claim.set(self.handle.id, Some(record.clone())).await?;

        let performing = async |run: &Run| {
            readable?;
            self.execute(run, &record, lost).await
        };
        let ((performed, written), stopped) = self.journaled(claim, attempt, performing).await;
        let Performed { rendered, release, selection, failure } = performed.unwrap_or_else(|error| Performed { failure: Some(error), .. });
        let (result, text) = rendered.map(|Rendered { output, text, .. }| (output, text)).unzip();
        let state = RunState::ended(&self.handle, DeploymentError::cleaned(failure.map_or(Ok(()), Err), written), stopped, result)?;
        let supersedes = newest(&newer, |address| record.replaces(address) || selection.includes(address));
        Ok(Record { supersedes, rendered: text, release: release.or(record.release), ..record.entering(state) })
    }

    async fn journaled<T>(&self, claim: &Claim<Uuid, Record>, attempt: u64, work: impl AsyncFnOnce(&Run) -> T) -> ((T, Result<(), DeploymentError>), Option<Stop>) {
        const PARTS: u64 = 100;
        let ((events, mut recorded), latest) = (unbounded_channel(), Mutex::new(BTreeMap::new()));
        let (worker, stop, ended) = (self.context.run.unlimited(), CancellationToken::new(), events.clone());
        let run = self.context.run.renewed().with_cancellation(stop.clone()).with_progress(move |event| {
            let Progress::Change { address, phase } = event else { return };
            let position = if let Phase::Advanced { activity } = &phase { Some(activity.as_ref().map(|activity| activity.position(PARTS))) } else { None };
            let former = latest.lock().insert(address.clone(), position.clone());
            (position.is_none() || former != Some(position)).then(|| drop(events.send(Some(RunEvent { attempt, sequence: 0, at: Timestamp::now(), address, phase }))));
        });
        let working = async {
            let worked = Box::pin(work(&run)).await;
            drop(ended.send(None));
            worked
        };
        let writing = async {
            let batches = stream::poll_fn(|context| recorded.poll_recv(context)).take_while(|event| ready(event.is_some())).filter_map(ready).ready_chunks(Self::EVENT_PAGE.into());
            let appending = batches.map(Ok).try_fold(0, async |page, events| self.append(claim, attempt, page, events).await);
            appending.await.map(drop).inspect_err(|_| stop.cancel())
        };
        let stopping = async {
            tokio::select! {
                biased;
                lost = claim.ended() => Stop::Lost(lost),
                () = self.cancel_requested() => Stop::Requested,
                reason = worker.interrupted() => Stop::Worker(reason),
            }
        };
        let mut executing = Box::pin(async { tokio::join!(working, writing) });
        tokio::select! {
            biased;
            reason = stopping => {
                stop.cancel();
                (executing.await, Some(reason))
            }
            ended = &mut executing => (ended, None),
        }
    }

    async fn cancel_requested(&self) { self.cancellation().changes(Self::POLL).any(async |at| at.is_ok_and(|at| at.is_some())).await; }

    async fn execute(&self, run: &Run, record: &Record, lost: Range<u64>) -> Result<Performed, DeploymentError> {
        let Request { document, positions, payload, parallel, timeout } = zirbana::decoding::read(&self.runs.open(&record.request).await?)?;
        let (document, target) = (self.context.reopened(document), self.handle.environment.as_ref().parse::<Target>()?);
        let made = |attempt| match &payload {
            Payload::Deploy(_) => Some(self.release(attempt)),
            Payload::Saved(saved) => saved.release(),
        };
        let attempt = made(record.attempt).map(|release| Attempt { release, lost: lost.filter_map(made).unique().collect() });
        let run = run.within(timeout).within(document.timeout).with_parallel(parallel).with_attempt(attempt);
        let (host, _folder) = run.bounded(async || self.context.host.unpacked(&self.runs, record.archive.as_ref()).await).await?;
        let performing = run.connected(async |run| {
            let context = Context::new(run, &host, &document).with_positions(positions.as_ref()).at(&target)?;
            let applying = async {
                match (payload, context.to_operator()) {
                    (Payload::Saved(saved), operator) => Box::pin(saved.apply(&operator.ok_or_else(|| self.missing())?)).await,
                    (Payload::Deploy(request), Some(operator)) => ApplyReport::answered(Box::pin(operator.apply(*request)).await),
                    (Payload::Deploy(request), None) => {
                        target.selecting(&request.apps)?;
                        ApplyReport::answered(Box::pin(context.apply_checkout()).await)
                    }
                }
            };
            let report = applying.await.map_err(|error| context.located(error))?;
            let applied = report.applied();
            let plan = if let ApplyReport::PartialPlan(plan) = &report { Some(&**plan) } else { applied.map(|applied| &applied.plan) };
            let selection = plan.map_or_default(|plan| plan.selection.clone());
            let (rendered, release) = (Rendered::new(&report)?, applied.and_then(|applied| Some(applied.outcome.release.as_ref()?.revision.id)));
            let failure = DeploymentError::all(report.into_failures()).err().map(|error| context.located(error));
            Ok(Performed { rendered: Some(rendered), release, selection, failure })
        });
        performing.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn changes(main: &Partition, interval: Duration) -> impl Stream<Item = Result<(), StateFailure>> + Send + use<> { main.child("runs").changes(&Scope::everything(), interval) }

fn newest(newer: &BTreeMap<Address, (Timestamp, Uuid)>, replaces: impl Fn(&Address) -> bool) -> Option<Uuid> {
    newer.iter().filter(|(address, _)| replaces(address)).map(|(_, release)| *release).max().map(|(_, release)| release)
}

impl Context<'_> {
    pub async fn control_run(&self, id: Uuid, action: Action, after: Option<u64>) -> Result<RunReport, DeploymentError> {
        let (journal, run, start) = (self.journal(id).await?, self.run, after.unwrap_or_default());
        let controlling = async {
            let (record, after) = match action {
                Action::Follow => {
                    run.progressed(Progress::Run { id, environment: self.name().clone() });
                    (run.bounded(async || journal.follow(start, None).await).await?, Some(start))
                }
                Action::Resume => (journal.resume().await?, after),
                Action::Cancel => (journal.cancel().await?, after),
            };
            let log = journal.events(&record, 0).await?;
            let end = record.state.is_terminal().then(|| log.last().map_or(0, |event| event.sequence));
            let events = log.into_iter().filter(|event| after.is_some_and(|after| event.sequence > after)).collect::<Vec<_>>();
            if action != Action::Follow {
                journal.replay(&events);
            }
            Ok::<_, DeploymentError>((record, events, end))
        };
        let (Record { state, at, supersedes, .. }, events, end) = controlling.await.map_err(|error| journal.failed(Failure::new(&error, None)))?;
        let cursor = events.last().map_or(start, |event| event.sequence).min(end.unwrap_or(u64::MAX));
        Ok(RunReport { run: journal.handle, status: state.in_directory(run.directory.as_deref()), updated_at: at, supersedes, cursor, end, events })
    }

    pub async fn work(&self, id: Uuid) -> Result<(), DeploymentError> { Box::pin(self.journal(id).await?.drive(|_| true)).await.map(drop) }

    pub(crate) async fn submit(&self, payload: Payload, parallel: Option<NonZero<usize>>, submission: Submission) -> Result<(Rendered<ApplyReport>, Option<DeploymentError>), DeploymentError> {
        const LAST_WORD: Duration = Duration::from_secs(5);
        let (run, handoff) = (self.run, matches!(submission, Submission::Handoff));
        if let Payload::Saved(saved) = &payload {
            saved.bucket_restores().for_each(|(address, conditions)| run.progressed(Progress::BucketRestore { address: address.clone(), conditions: conditions.clone() }));
        }
        let journal = self.journal(Uuid::now_v7()).await?;
        let Journal { main, handle, .. } = &journal;
        (!handoff || self.document.state.is_some() && installed(main).await?)
            .ok_or_else(|| DeploymentError::refused(&handle.environment, "handing a run over needs shared state and an installed controller"))?;
        if main.location().await?.is_none() {
            main.claim::<Address, Snapshot>(Scope::default(), &self.run.claimant("retain operation")).await?.release().await?;
        }
        let claim = journal.claim().await?.ok_or_else(|| StateFailure::conflict(&handle.id, "is taken by another run"))?;
        let record = match journal.save(&claim, payload, parallel, handoff).await {
            Ok(record) => record,
            Err(error) => return claim.during(async |_| Err(error)).await,
        };
        run.progressed(Progress::Run { environment: handle.environment.clone(), id: handle.id });
        let answering = async {
            claim.during(async |claim| Ok::<_, DeploymentError>(claim.set(handle.id, Some(record)).await?)).await?;
            let worker = (!handoff).then(|| journal.start()).transpose()?;
            let Some(worker) = worker.filter(|_| submission == Submission::Follow) else { return Ok((journal.receipt()?, None)) };
            match run.extended(LAST_WORD).bounded(async || journal.follow(0, Some(worker)).await).await {
                Ok(record) => journal.answer(record),
                Err(error) if matches!(error.cancel(), Some(Cancel::Requested)) => DeploymentError::cleaned(Err(error), journal.cancel().await.map(drop)),
                Err(error) => Err(error),
            }
        };
        answering.await.or_else(|error| Ok((journal.receipt()?, Some(journal.failed(Failure::new(&error, None))))))
    }

    async fn journal(&self, id: Uuid) -> Result<Journal<'_>, DeploymentError> {
        let opening = self.run.bounded(async || {
            let main = self.partition().await?;
            main.location().await?;
            Ok::<_, DeploymentError>(main)
        });
        Ok(Journal::new(self, opening.await?, id))
    }

    fn reopened(&self, mut retained: Document) -> Document {
        retained.state.clone_from(&self.document.state);
        retained.secrets.state.clone_from(&self.document.secrets.state);
        let current = self.environment;
        retained.environments.iter_mut().filter(|named| named.id == current.id).for_each(|named| named.secrets.state.clone_from(&current.secrets.state));
        retained
    }
}

impl Operator<'_> {
    pub(crate) async fn drive_pending_runs(&self, main: &Partition) -> Result<(), DeploymentError> {
        let pending = main.child("runs").inspect::<Uuid, Record>().await?.state;
        let is_due = |record: &Record| record.is_due(main.lease);
        let listed = pending.iter().filter(|(_, record)| is_due(record)).sorted_unstable_by_key(|(id, record)| (record.submitted, **id)).map(|(id, _)| *id);
        let driving = stream::iter(listed).take_until(self.run.interrupted()).any(async |id| {
            let journal = Journal::new(self, main.clone(), id);
            Box::pin(journal.drive(is_due)).await.inspect_err(|error| tracing::warn!(%id, %error, "could not advance pending run")).unwrap_or_default()
        });
        driving.await;
        Ok(())
    }
}
