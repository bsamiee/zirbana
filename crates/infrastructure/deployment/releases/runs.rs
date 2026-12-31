use core::fmt;
use core::future::ready;
use core::iter;
use core::marker::ConstParamTy;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{Seek, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::nonpoison::Mutex;

use futures::future::OptionFuture;
use futures::{Stream, StreamExt, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::{Child, Command};
use tokio::sync::mpsc::unbounded_channel;
use tokio::time::{sleep, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::diagnostics::SourceMap;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::Address;
use zirbana_state::{Blob, Claim, Partition, Scope, StateFailure};

use self::source::Source;
use super::reviews::{ApplyReport, Rendered, Saved};
use crate::definition::target::{Apps, Target};
use crate::errors::Recovery;
use crate::host::progress::{Activity, Phase, Progress, RunEvent};
use crate::host::{Attempt, Run};
use crate::operator::{Context, Operator};
use crate::state::controllers::installed;
use crate::state::{Snapshot, environment_address};
use crate::{Cancel, DeploymentError, Failure, FailureClass, RunHandle, SuggestedCall};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod source;

// --- [VALUES] --------------------------------------------------------------------------

const POLL: Duration = Duration::from_secs(1);

const EVENT_PAGE: u16 = 128;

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
        #[schemars(with = "ApplyReport")]
        result: Value,
    },
    #[display("failed: {}", failure.message)]
    Failed {
        #[schemars(with = "Failure<ApplyReport>")]
        failure: Failure<Value>,
    },
    #[display("cancelled{}", failure.as_ref().map_or_default(|cause| format!(": {}", cause.message)))]
    Cancelled {
        #[schemars(with = "Option<Failure<ApplyReport>>")]
        failure: Option<Failure<Value>>,
    },
}

impl RunState {
    const fn is_terminal(&self) -> bool { matches!(self, Self::Succeeded { .. } | Self::Failed { .. } | Self::Cancelled { .. }) }

    fn ended(run: &RunHandle, outcome: Result<(), DeploymentError>, stopped: Option<Stop>, result: Option<Value>) -> Result<Self, DeploymentError> {
        let failed = |error: &DeploymentError, result| Failure { run: Some(run.clone()), ..Failure::new(error, result) };
        match (outcome, stopped) {
            (Ok(()), _) => Ok(Self::Succeeded { result: result.unwrap_or_default() }),
            (Err(error), Some(Stop::Lost(lost))) => Err(error.cleanup(lost)),
            (Err(error), Some(Stop::Worker(Cancel::Signal(_) | Cancel::Requested))) => Err(error),
            (Err(error), Some(Stop::Requested | Stop::Worker(Cancel::Timeout(_))) | None) if error.needs_group() => Err(error),
            (Err(error), Some(Stop::Requested)) => Ok(Self::Cancelled { failure: Some(Failure { cancelled: true, ..failed(&error, result) }) }),
            (Err(error), Some(Stop::Worker(Cancel::Timeout(_))) | None) => Ok(Self::Failed { failure: failed(&error, result) }),
        }
    }

    fn in_directory(self, directory: Option<&Path>) -> Self {
        match self {
            Self::Failed { failure } => Self::Failed { failure: failure.in_directory(directory) },
            Self::Cancelled { failure } => Self::Cancelled { failure: failure.map(|failure| failure.in_directory(directory)) },
            Self::Queued | Self::Running { .. } | Self::Cancelling | Self::Succeeded { .. } => self,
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
        let failure = match &self.status {
            RunState::Failed { failure } => Some(failure),
            RunState::Cancelled { failure } => failure.as_ref(),
            RunState::Queued | RunState::Running { .. } | RunState::Cancelling | RunState::Succeeded { .. } => None,
        };
        failure.and_then(|failure| failure.next.as_ref()).iter().try_for_each(|call| writeln!(out, "Run `zirbana {call}` next"))
    }
}

// --- [REQUESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, ConstParamTy, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Action {
    Follow,
    Resume,
    Cancel,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Submission {
    Follow,
    Detach,
    Handoff,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Payload {
    Deploy(Apps),
    Saved(Saved),
}

impl Payload {
    fn replaces(&self, address: &Address) -> bool {
        match self {
            Self::Deploy(apps) => apps.is_empty() || *address == environment_address() || apps.iter().any(|app| Address::from(app) == *address),
            Self::Saved(_) => false,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Request {
    document: Document,
    positions: Option<SourceMap>,
    payload: Payload,
    source: Source,
    parallel: Option<NonZero<usize>>,
    timeout: Option<quantities::Duration>,
}

// --- [RECORDS]

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    state: RunState,
    attempt: u64,
    at: Timestamp,
    submitted: Timestamp,
    supersedes: Option<Uuid>,
    rendered: Option<String>,
    release: Option<Uuid>,
    handoff: bool,
    resumed: bool,
    request: Blob,
}

impl Record {
    fn entering(self, state: RunState) -> Self { Self { state, at: Timestamp::now(), ..self } }

    fn is_due(&self, lease: Duration) -> bool { !matches!(self.state, RunState::Queued) || self.handoff || Timestamp::now().duration_since(self.at).max(SignedDuration::ZERO).unsigned_abs() >= lease }
}

struct Performed {
    rendered: Option<Rendered<ApplyReport>> = None,
    release: Option<Uuid> = None,
    replaced: Option<(Timestamp, Uuid)> = None,
    failure: Option<DeploymentError>,
}

enum Stop {
    Worker(Cancel),
    Requested,
    Lost(StateFailure),
}

#[derive(Debug, thiserror::Error)]
#[error("{}, and the run stands as {state}", worker.map_or_else(|| "no worker holds it".to_owned(), |status| format!("its worker ended ({status})")))]
struct Unattended {
    state: RunState,
    worker: Option<ExitStatus>,
}

// --- [JOURNAL]

struct Journal<'run> {
    context: &'run Context<'run>,
    runs: Partition,
    main: Partition,
    handle: RunHandle,
}

impl<'run> Journal<'run> {
    fn new(context: &'run Context<'run>, main: Partition, id: Uuid) -> Self { Self { context, runs: main.child("runs"), main, handle: RunHandle { environment: context.name(), id } } }

    // --- [PLACES]

    fn folder(&self) -> Partition { self.runs.child(&self.handle.id.to_string()) }

    fn report(&self) -> zirbana_state::Document<Record> { self.folder().document("report") }

    fn cancellation(&self) -> zirbana_state::Document<Timestamp> { self.folder().document("cancel") }

    fn page(&self, number: u64) -> zirbana_state::Document<Vec<RunEvent>> { self.folder().child("events").document(&number.to_string()) }

    fn release(&self, attempt: u64) -> Uuid { Uuid::new_v5(&self.handle.id, &attempt.to_be_bytes()) }

    // --- [ANSWERS]

    fn receipt(&self) -> Result<Rendered<ApplyReport>, DeploymentError> { Rendered::new(&ApplyReport::Receipt(self.handle.clone())) }

    fn failed(&self, failure: Failure<Value>) -> DeploymentError { DeploymentError::Recorded(Box::new(Failure { run: Some(self.handle.clone()), ..failure })) }

    fn missing(&self) -> DeploymentError { DeploymentError::Destination { name: self.handle.id.to_string(), reason: format!("{} has no run with this identity", self.handle.environment) } }

    fn unattended(&self, state: RunState, worker: Option<ExitStatus>) -> DeploymentError {
        let next = if matches!(state, RunState::Cancelling) { SuggestedCall::RunCancel } else { SuggestedCall::RunResume };
        let recovery = Recovery { class: FailureClass::Retry, next: Some(next(self.handle.clone().into()).into()), .. };
        DeploymentError::raised(recovery, Unattended { state, worker })
    }

    fn answer(&self, Record { state, rendered, .. }: Record) -> Result<(Rendered<ApplyReport>, Option<DeploymentError>), DeploymentError> {
        let shown = |output| Rendered::recorded(output, rendered.unwrap_or_default());
        match state {
            RunState::Succeeded { result } => Ok((shown(result), None)),
            RunState::Failed { mut failure } | RunState::Cancelled { failure: Some(mut failure) } => {
                let result = failure.partial.take().map_or_else(|| self.receipt(), |partial| Ok(shown(partial)))?;
                Ok((result, Some(self.failed(failure))))
            }
            RunState::Cancelled { failure: None } => Err(self.context.run.ended(Cancel::Requested)),
            RunState::Queued | RunState::Running { .. } | RunState::Cancelling => Err(DeploymentError::reported(FailureClass::Retry, format!("run {} {state}", self.handle.id))),
        }
    }

    // --- [RECORDS]

    async fn claim(&self) -> Result<Option<Claim<Uuid, Record>>, StateFailure> {
        let holder = self.context.host.claimant(format_args!("run {}", self.handle.id));
        match self.runs.claim(Scope::write([self.handle.id]), &holder).await {
            Err(StateFailure::Held { .. }) => Ok(None),
            claimed => claimed.map(Some),
        }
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

    async fn conclude(&self, claim: &Claim<Uuid, Record>, record: Record) -> Result<(), DeploymentError> {
        claim.set(self.handle.id, Some(record.clone())).await?;
        self.report().revise(|_| Ok::<_, StateFailure>((record.clone(), ()))).await?;
        Ok(claim.set(self.handle.id, None).await?)
    }

    async fn save(&self, claim: &Claim<Uuid, Record>, payload: Payload, parallel: Option<NonZero<usize>>) -> Result<Blob, DeploymentError> {
        let (run, document) = (self.context.run, self.context.document);
        let saving = run.bounded(async || {
            let source = Source::capture(self.context, claim, self.handle.id).await?;
            let request = Request { document: document.clone(), positions: self.context.positions.cloned(), payload, source, parallel, timeout: run.time_limit() };
            Ok::<_, DeploymentError>(claim.attach(&self.handle.id, serde_json::to_vec(&request)?).await?)
        });
        saving.await
    }

    async fn cancel(&self) -> Result<(), DeploymentError> {
        let Some(claim) = self.claim().await? else { return Ok(self.cancellation().revise(|_| Ok::<_, StateFailure>((Timestamp::now(), ()))).await?) };
        let cancelling = claim.during(async |claim| {
            let pending = claim.found().get(&self.handle.id).filter(|record| !record.state.is_terminal()).cloned();
            let cancelled = pending.map(|record| self.conclude(claim, Record { rendered: None, ..record.entering(RunState::Cancelled { failure: None }) }));
            OptionFuture::from(cancelled).await.unwrap_or(Ok(()))
        });
        cancelling.await
    }

    async fn resume(&self) -> Result<(), DeploymentError> {
        let Some(claim) = self.claim().await? else { return Ok(()) };
        let resuming = claim.during(async |claim| {
            let pending = claim.found().get(&self.handle.id).cloned();
            let record = pending.or(self.report().read().await?).ok_or_else(|| self.missing())?;
            if matches!(record.state, RunState::Succeeded { .. }) {
                return Ok(false);
            }
            let handoff = record.handoff && self.context.document.state.is_some() && installed(&self.main).await?;
            let request = self.request(&record).await?;
            let newer = self.newer(&record).await?;
            let supersedes = newest(&newer, |address| request.payload.replaces(address)).map(|(_, release)| release);
            self.cancellation().remove().await?;
            claim.set(self.handle.id, Some(Record { supersedes, rendered: None, handoff, resumed: true, ..record.entering(RunState::Queued) })).await?;
            Ok::<_, DeploymentError>(!handoff)
        });
        let is_local = resuming.await?;
        is_local.then(|| self.start()).transpose().map(drop)
    }

    async fn request(&self, record: &Record) -> Result<Request, DeploymentError> { Ok(zirbana::decoding::read(&self.runs.open(&record.request).await?)?) }

    async fn newer(&self, record: &Record) -> Result<BTreeMap<Address, (Timestamp, Uuid)>, DeploymentError> {
        let state = self.main.read::<Address, Snapshot>(&Scope::everything()).await?;
        let own = (1..=record.attempt).map(|attempt| self.release(attempt)).chain(record.release).collect::<BTreeSet<_>>();
        let newer = state.iter().filter_map(|(address, part)| {
            let newest = part.releases.newest()?;
            let id = newest.release.revision.id;
            (newest.at > record.submitted && !own.contains(&id)).then(|| (address.clone(), (newest.at, id)))
        });
        Ok(newer.collect())
    }

    // --- [EVENTS]

    async fn append(&self, claim: &Claim<Uuid, Record>, page: &mut u64, mut events: Vec<RunEvent>) -> Result<(), DeploymentError> {
        while !events.is_empty() {
            claim.require_current().await?;
            let (document, start) = (self.page(*page), *page * u64::from(EVENT_PAGE));
            let appending = document.revise(|held| {
                let held = held.unwrap_or_default();
                let last = held.last().map_or(start, |event| event.sequence);
                let mut added = events.iter().cloned();
                let numbered = iter::zip(last + 1..=start + u64::from(EVENT_PAGE), added.by_ref()).map(|(sequence, event)| RunEvent { sequence, ..event });
                let next = held.into_iter().chain(numbered).collect::<Vec<_>>();
                Ok::<_, StateFailure>((next, added.collect::<Vec<_>>()))
            });
            events = appending.await?;
            *page += u64::from(!events.is_empty());
        }
        Ok(())
    }

    async fn events(&self, record: &Record, after: u64) -> Result<Vec<RunEvent>, DeploymentError> {
        let (mut events, mut page) = (Vec::new(), after / u64::from(EVENT_PAGE));
        loop {
            let recorded = self.page(page).read().await?.unwrap_or_default();
            let is_full = recorded.last().is_some_and(|event| event.sequence.is_multiple_of(EVENT_PAGE.into()));
            events.extend(recorded.into_iter().filter(|event| event.sequence > after && event.attempt <= record.attempt).map(|event| event.in_directory(self.context.run.directory())));
            if !is_full {
                break Ok(events);
            }
            page += 1;
        }
    }

    async fn replay(&self, record: &Record, after: u64) -> Result<Vec<RunEvent>, DeploymentError> {
        let events = self.events(record, after).await?;
        let RunHandle { environment, id } = &self.handle;
        events.iter().for_each(|event| self.context.run.progressed(Progress::RunEvent { environment: environment.clone(), id: *id, event: event.clone() }));
        Ok(events)
    }

    // --- [CLIENTS]

    fn start(&self) -> Result<Child, DeploymentError> {
        let Context { host, .. } = self.context;
        let mut input = tempfile::tempfile()?;
        self.context.document.write_json(&mut input)?;
        input.flush()?;
        input.rewind()?;
        let mut command = Command::new(&host.engine.path);
        command.as_std_mut().setsid(true);
        command.arg("--directory").arg(&host.root).arg("--home").arg(&host.home);
        command.args(["--definition", "-", "internal", "run", self.handle.environment.as_ref(), &self.handle.id.to_string()]);
        command.stdin(Stdio::from(input)).stdout(Stdio::null()).stderr(Stdio::null());
        command.spawn().map_err(|error| DeploymentError::from(error).during(format!("start the worker of run {}", self.handle.id)))
    }

    async fn follow(&self, after: u64, mut worker: Option<Child>) -> Result<(Record, Vec<RunEvent>), DeploymentError> {
        let (mut events, mut exit) = (Vec::<RunEvent>::new(), None::<ExitStatus>);
        let mut leaving = pin!(self.left());
        loop {
            let record = self.read().await?;
            events.extend(self.replay(&record, events.last().map_or(after, |event| event.sequence)).await?);
            match exit {
                _ if record.state.is_terminal() => {
                    OptionFuture::from(worker.as_mut().map(Child::wait)).await.transpose()?;
                    break Ok((record, events));
                }
                Some(status) if !status.success() || matches!(record.state, RunState::Queued) => break Err(self.unattended(record.state, Some(status))),
                _ => tokio::select! {
                    Some(ended) = OptionFuture::from(worker.as_mut().map(Child::wait)) => {
                        worker = None;
                        exit = Some(ended?);
                    }
                    state = &mut leaving, if worker.is_none() => break Err(self.unattended(state?, None)),
                    () = sleep(POLL) => (),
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
            let is_left = record.at == seen && !record.state.is_terminal() && record.is_due(self.runs.lease);
            match OptionFuture::from(is_left.then(|| installed(&self.main))).await.transpose()? {
                Some(false) => break Ok(record.state),
                Some(true) if awaited.replace(seen) != Some(seen) => {
                    let RunHandle { environment, id } = self.handle.clone();
                    self.context.run.progressed(Progress::Takeover { environment, id });
                }
                Some(true) | None => (),
            }
            sleep(POLL).await;
        }
    }

    // --- [WORKERS]

    async fn drive(&self, takes: impl Fn(&Record) -> bool) -> Result<bool, DeploymentError> {
        let Some(claim) = self.claim().await? else { return Ok(false) };
        let driving = claim.during(async |claim| {
            let Some(pending) = claim.found().get(&self.handle.id) else { return Ok(false) };
            let record = self.observed(pending).await?;
            if !takes(&record) {
                return Ok(false);
            }
            let ended = match record.state {
                RunState::Queued | RunState::Running { .. } => Box::pin(self.perform(claim, record)).await?,
                RunState::Cancelling => record.entering(RunState::Cancelled { failure: None }),
                RunState::Succeeded { .. } | RunState::Failed { .. } | RunState::Cancelled { .. } => record,
            };
            self.conclude(claim, ended).await.map(|()| true)
        });
        driving.await
    }

    async fn perform(&self, claim: &Claim<Uuid, Record>, record: Record) -> Result<Record, DeploymentError> {
        let (attempt, is_lost) = (record.attempt + 1, matches!(record.state, RunState::Running { .. }));
        let request = self.request(&record).await;
        let newer = OptionFuture::from((is_lost || record.resumed).then(|| self.newer(&record))).await.transpose()?.unwrap_or_default();
        let replaced = newest(&newer, |address| request.as_ref().is_ok_and(|request| request.payload.replaces(address)));
        let running = RunState::Running { worker: self.context.host.claimant("apply").host, attempt };
        let record = Record { attempt, supersedes: replaced.map(|(_, release)| release), rendered: None, ..record.entering(running) };
        claim.set(self.handle.id, Some(record.clone())).await?;

        let ((performed, written), stopped) = self.journaled(claim, attempt, async |run| self.execute(run, request?, &record, is_lost, &newer).await).await;
        let Performed { rendered, release, replaced: known, failure } = performed.unwrap_or_else(|error| Performed { failure: Some(error), .. });
        let (result, text) = rendered.map(|Rendered { output, text, .. }| (output, text)).unzip();
        let state = RunState::ended(&self.handle, DeploymentError::cleaned(failure.map_or(Ok(()), Err), written), stopped, result)?;
        Ok(Record { supersedes: replaced.max(known).map(|(_, release)| release), rendered: text, release: release.or(record.release), ..record.entering(state) })
    }

    async fn journaled<T>(&self, claim: &Claim<Uuid, Record>, attempt: u64, work: impl AsyncFnOnce(&Run) -> T) -> ((T, Result<(), DeploymentError>), Option<Stop>) {
        const PARTS: u64 = 100;
        let ((events, mut recorded), activities) = (unbounded_channel(), Mutex::new(BTreeMap::<Address, Activity>::new()));
        let (worker, stop, ended) = (self.context.run.unlimited(), CancellationToken::new(), events.clone());
        let run = self.context.run.renewed().with_cancellation(stop.clone()).with_progress(move |event| {
            let news = match event {
                Progress::Change { address, phase } => Some((address, phase)),
                Progress::Activity { address, activity: Some(activity) } if activity.is_news(activities.lock().get(&address), PARTS) => {
                    activities.lock().insert(address.clone(), activity.clone());
                    Some((address, Phase::Advanced { activity }))
                }
                _ => None,
            };
            news.into_iter().for_each(|(address, phase)| drop(events.send(Some(RunEvent { attempt, sequence: 0, at: Timestamp::now(), address, phase }))));
        });
        let working = async {
            let worked = Box::pin(work(&run)).await;
            drop(ended.send(None));
            worked
        };
        let writing = async {
            let batches = stream::poll_fn(|context| recorded.poll_recv(context)).take_while(|event| ready(event.is_some())).filter_map(ready).ready_chunks(EVENT_PAGE.into());
            let (mut batches, mut page) = (pin!(batches), 0);
            while let Some(events) = batches.next().await {
                self.append(claim, &mut page, events).await.inspect_err(|_| stop.cancel())?;
            }
            Ok(())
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

    async fn cancel_requested(&self) {
        let request = self.cancellation();
        let mut changes = pin!(request.changes(POLL));
        while !request.read().await.is_ok_and(|at| at.is_some()) {
            changes.next().await;
        }
    }

    async fn execute(&self, run: &Run, request: Request, record: &Record, is_lost: bool, newer: &BTreeMap<Address, (Timestamp, Uuid)>) -> Result<Performed, DeploymentError> {
        let Request { document, positions, payload, source, parallel, timeout } = request;
        let (document, target) = (self.context.reopened(document), self.handle.environment.as_ref().parse::<Target>()?);
        let attempt = match &payload {
            Payload::Deploy(_) => {
                let lost = (1..record.attempt).filter(|_| is_lost).map(|attempt| self.release(attempt));
                Some(Attempt { release: self.release(record.attempt), lost: lost.collect() })
            }
            Payload::Saved(saved) => saved.release().map(|release| Attempt { release, lost: is_lost.then_some(release).into_iter().collect() }),
        };
        let run = run.within(timeout).within(document.timeout).with_parallel(parallel).with_attempt(attempt);
        let checkout = run.bounded(async || source.open(&self.runs, self.context.host).await).await?;
        let performing = run.connected(async |run| {
            let context = Context::new(run, &checkout.host, &document).with_positions(positions.as_ref()).at(&target)?;
            let applying = async {
                match (payload, context.to_operator()) {
                    (Payload::Saved(saved), operator) => Box::pin(saved.apply(&operator.ok_or_else(|| self.missing())?)).await,
                    (Payload::Deploy(apps), Some(operator)) => ApplyReport::answered(Box::pin(operator.apply(&apps)).await),
                    (Payload::Deploy(apps), None) => {
                        target.selecting(&apps)?;
                        ApplyReport::answered(Box::pin(context.apply_checkout()).await)
                    }
                }
            };
            let report = applying.await.map_err(|error| context.located(error))?;
            let applied = report.applied();
            let plan = if let ApplyReport::PartialPlan(plan) = &report { Some(&**plan) } else { applied.map(|applied| &applied.plan) };
            let replaced = newest(newer, |address| plan.is_some_and(|plan| plan.selection.includes(address)));
            let (rendered, release) = (Rendered::new(&report)?, applied.and_then(|applied| Some(applied.outcome.release.as_ref()?.revision.id)));
            let failure = DeploymentError::all(report.into_failures()).err().map(|error| context.located(error));
            Ok(Performed { rendered: Some(rendered), release, replaced, failure })
        });
        performing.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn newest(newer: &BTreeMap<Address, (Timestamp, Uuid)>, replaces: impl Fn(&Address) -> bool) -> Option<(Timestamp, Uuid)> {
    newer.iter().filter(|(address, _)| replaces(address)).map(|(_, release)| *release).max()
}

pub(crate) fn changes(main: &Partition, interval: Duration) -> impl Stream<Item = Result<(), StateFailure>> + Send + use<> { main.child("runs").changes(&Scope::everything(), interval) }

impl Context<'_> {
    async fn journal(&self, id: Uuid) -> Result<Journal<'_>, DeploymentError> {
        let opening = self.run.bounded(async || {
            let main = self.partition().await?;
            main.location().await?;
            Ok::<_, DeploymentError>(main)
        });
        Ok(Journal::new(self, opening.await?, id))
    }

    pub(crate) async fn submit(&self, payload: Payload, parallel: Option<NonZero<usize>>, submission: Submission) -> Result<(Rendered<ApplyReport>, Option<DeploymentError>), DeploymentError> {
        const LAST_WORD: Duration = Duration::from_secs(5);
        let (run, handoff) = (self.run, matches!(submission, Submission::Handoff));
        let refused = |name: &str, reason: &str| DeploymentError::Destination { name: name.to_owned(), reason: reason.to_owned() };
        (!handoff || self.environment.is_some() && self.document.state.is_some()).ok_or_else(|| refused("handoff", "a controller needs a named environment with shared state"))?;
        if let Payload::Saved(saved) = &payload {
            saved.bucket_restores().for_each(|(address, conditions)| run.progressed(Progress::BucketRestore { address: address.clone(), conditions: conditions.clone() }));
        }
        let journal = self.journal(Uuid::now_v7()).await?;
        let Journal { main, handle, .. } = &journal;
        (!handoff || installed(main).await?).ok_or_else(|| refused(handle.environment.as_ref(), "install a controller before handing a run over"))?;
        if main.location().await?.is_none() {
            main.claim::<Address, Snapshot>(Scope::default(), &self.host.claimant("retain operation")).await?.release().await?;
        }
        let submitted = Timestamp::now();
        let claim = journal.claim().await?.ok_or_else(|| StateFailure::conflict(&handle.id, "is taken by another run"))?;
        let request = match journal.save(&claim, payload, parallel).await {
            Ok(request) => request,
            Err(error) => return claim.during(async |_| Err(error)).await,
        };
        run.progressed(Progress::Run { environment: handle.environment.clone(), id: handle.id });
        let record = Record { state: RunState::Queued, attempt: 0, at: Timestamp::now(), submitted, supersedes: None, rendered: None, release: None, handoff, resumed: false, request };
        let answering = async {
            claim.during(async |claim| Ok::<_, DeploymentError>(claim.set(handle.id, Some(record)).await?)).await?;
            let worker = match submission {
                Submission::Handoff => return Ok((journal.receipt()?, None)),
                Submission::Detach => return journal.start().and_then(|_| Ok((journal.receipt()?, None))),
                Submission::Follow => journal.start()?,
            };
            let following = async || {
                let following = journal.follow(0, Some(worker));
                match run.deadline().zip(run.time_limit()) {
                    Some((end, limit)) => timeout_at(end + LAST_WORD, following).await.unwrap_or_else(|_| Err(run.ended(Cancel::Timeout(limit)))),
                    None => following.await,
                }
            };
            match run.unlimited().bounded(following).await {
                Ok((record, _)) => journal.answer(record),
                Err(error @ DeploymentError::Ended { cancel: Cancel::Requested, .. }) => DeploymentError::cleaned(Err(error), journal.cancel().await),
                Err(error) => Err(error),
            }
        };
        answering.await.or_else(|error| Ok((journal.receipt()?, Some(journal.failed(Failure::from_error(&error, None))))))
    }

    pub async fn control_run(&self, id: Uuid, action: Action, after: Option<u64>) -> Result<RunReport, DeploymentError> {
        let journal = self.journal(id).await?;
        let start = after.unwrap_or_default();
        let controlling = async {
            match action {
                Action::Follow => {
                    self.run.progressed(Progress::Run { id, environment: self.name() });
                    return self.run.bounded(async || journal.follow(start, None).await).await;
                }
                Action::Resume => journal.resume().await?,
                Action::Cancel => journal.cancel().await?,
            }
            let record = journal.read().await?;
            let events = OptionFuture::from(after.map(|after| journal.replay(&record, after))).await.transpose()?.unwrap_or_default();
            Ok((record, events))
        };
        let reading = async {
            let (record, events) = controlling.await?;
            let last = events.last().map(|event| event.sequence);
            let later = OptionFuture::from(record.state.is_terminal().then(|| journal.events(&record, last.unwrap_or_default()))).await.transpose()?;
            let end = later.map(|later| later.last().map(|event| event.sequence).or(last).unwrap_or_default());
            Ok::<_, DeploymentError>((record, events, last.unwrap_or(start).min(end.unwrap_or(u64::MAX)), end))
        };
        let (Record { state, at, supersedes, .. }, events, cursor, end) = reading.await.map_err(|error| journal.failed(Failure::from_error(&error, None)))?;
        Ok(RunReport { run: journal.handle, status: state.in_directory(self.run.directory()), updated_at: at, supersedes, cursor, end, events })
    }

    pub async fn work(&self, id: Uuid) -> Result<(), DeploymentError> { Box::pin(self.journal(id).await?.drive(|_| true)).await.map(drop) }

    fn reopened(&self, mut retained: Document) -> Document {
        retained.state.clone_from(&self.document.state);
        retained.secrets.state.clone_from(&self.document.secrets.state);
        if let Some(current) = self.environment {
            retained.environments.iter_mut().filter(|named| named.id == current.id).for_each(|named| named.secrets.state.clone_from(&current.secrets.state));
        }
        retained
    }
}

impl Operator<'_> {
    pub(crate) async fn drive_pending_runs(&self, main: &Partition) -> Result<Option<RunHandle>, DeploymentError> {
        let pending = main.child("runs").inspect::<Uuid, Record>().await?.state;
        let is_due = |record: &Record| record.is_due(main.lease);
        let listed = pending.iter().filter(|(_, record)| is_due(record)).sorted_unstable_by_key(|(id, record)| (record.submitted, **id)).map(|(id, _)| *id);
        let driving = stream::iter(listed).take_until(self.run.interrupted()).filter_map(async |id| {
            let journal = Journal::new(self, main.clone(), id);
            let driven = Box::pin(journal.drive(is_due)).await.inspect_err(|error| tracing::warn!(%id, error = %Report::new(error), "could not advance pending run"));
            driven.is_ok_and(core::convert::identity).then_some(journal.handle)
        });
        Ok(pin!(driving).next().await)
    }
}
