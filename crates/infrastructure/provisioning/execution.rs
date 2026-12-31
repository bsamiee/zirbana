use core::error::Error;
use core::fmt::{self, Debug, Display};
use core::future::{pending, ready};
use core::{num::NonZero, ops::ControlFlow, pin::Pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;

use futures::future::{BoxFuture, OptionFuture, join_all};
use itertools::{Either, Itertools};
use tokio::sync::{Mutex, Semaphore, SemaphorePermit, SetOnce};
use tokio::time::{Instant, sleep, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::errors::{ChangeError, Fault, Pending, StepError};
use crate::graph::{Action, Change, Graph, Wait, issued};
use crate::outputs::{Outputs, Reading};
use crate::record::{Outcome, Record, Request};
use crate::resources::{Resource, Resources};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECORDING]

pub trait Ledger<R: Resources>: Send + Sync {
    fn admit_change(&self) -> BoxFuture<'_, io::Result<()>> { Box::pin(ready(Ok(()))) }

    fn ended(&self) -> BoxFuture<'_, io::Error> { Box::pin(pending()) }

    fn read(&self, address: &R::Address) -> Option<Record<R>>;

    fn write<'write>(&'write self, address: &'write R::Address, record: Record<R>) -> BoxFuture<'write, io::Result<()>>;
}

#[cfg(feature = "state")]
impl<R: Resources> Ledger<R> for zirbana_state::Claim<R::Address, Record<R>> {
    fn admit_change(&self) -> BoxFuture<'_, io::Result<()>> { Box::pin(async move { self.fence()().await.map_err(Into::into) }) }

    fn ended(&self) -> BoxFuture<'_, io::Error> { Box::pin(async move { Self::ended(self).await.into() }) }

    fn read(&self, address: &R::Address) -> Option<Record<R>> { self.state().get(address).cloned() }

    fn write<'write>(&'write self, address: &'write R::Address, record: Record<R>) -> BoxFuture<'write, io::Result<()>> {
        Box::pin(async move { self.set(address.clone(), Some(record)).await.map_err(Into::into) })
    }
}

// --- [RUNS]

#[derive(Debug)]
pub enum Event<'event, Address, E> {
    Started { request: Uuid, resumed: bool },
    Waiting { needs: BTreeMap<&'event Address, Wait>, reason: Option<&'event str>, retry_in: Option<Duration> },
    Submitted { object: Option<&'event str> },
    Ended(Result<(), &'event Unfinished<Address, E>>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    Unknown,
    Object(String),
    Nothing(String),
}

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for all resources")]
pub struct Run<'run, R: Resources, E> {
    pub limit: NonZero<usize>,
    pub stop: CancellationToken,
    pub drain: Option<CancellationToken> = None,
    pub patience: Option<Duration> = None,
    pub limits: BTreeMap<Option<R::Scope>, NonZero<usize>> = BTreeMap::new(),
    pub records: Option<&'run dyn Ledger<R>> = None,
    pub release: Option<Uuid> = None,
    pub events: Option<&'run (dyn Fn(&R::Address, Event<'_, R::Address, E>) + Send + Sync)> = None,
    pub settles: Option<Finding> = None,
}

impl<R: Resources, E> Debug for Run<'_, R, E> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Run").field("limit", &self.limit).field("limits", &self.limits).finish_non_exhaustive() }
}

#[derive(Debug)]
pub enum Unfinished<Address, E> {
    Pending(E),
    Failed(E),
    Withheld(BTreeMap<Address, Wait>),
}

#[derive(Debug)]
pub struct Execution<R: Resources, E> {
    pub completed: BTreeMap<R::Address, Outputs<R>>,
    pub unfinished: BTreeMap<R::Address, Unfinished<R::Address, E>>,
}

impl<R: Resources, E> Execution<R, E> {
    pub fn map_failures<F>(self, map: impl Fn(E) -> F) -> Execution<R, F> {
        let unfinished = self.unfinished.into_iter().map(|(address, unfinished)| match unfinished {
            Unfinished::Pending(failure) => (address, Unfinished::Pending(map(failure))),
            Unfinished::Failed(failure) => (address, Unfinished::Failed(map(failure))),
            Unfinished::Withheld(needs) => (address, Unfinished::Withheld(needs)),
        });
        Execution { completed: self.completed, unfinished: unfinished.collect() }
    }
}

// --- [STEPS]

pub struct Step<'run, R: Resources, E> {
    pub mut(self) change: &'run Change<R>,
    pub mut(crate) request: Box<Request<R>>,
    pub(crate) record: Box<Record<R>>,
    scheduler: &'run Scheduler<'run, R, E>,
    pub(crate) deadline: Option<Instant>,
    pub patience: Option<Duration>,
    permit: Option<SemaphorePermit<'run>>,
    is_unsaved: bool,
    #[cfg(feature = "suppliers")]
    pub(crate) calls: crate::supplier::Calls,
}

impl<R: Resources, E> Debug for Step<'_, R, E> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Step").field("address", &self.change.address).field("request", &self.request.id).field("deadline", &self.deadline).finish_non_exhaustive()
    }
}

impl<'run, R: Resources, E> Step<'run, R, E> {
    fn new(scheduler: &'run Scheduler<'run, R, E>, change: &'run Change<R>, record: Box<Record<R>>, request: Box<Request<R>>, permit: Option<SemaphorePermit<'run>>) -> Self {
        scheduler.report(&change.address, Event::Started { request: request.id, resumed: record.is_open(request.id) });
        Self {
            change,
            request,
            record,
            scheduler,
            deadline: deadline(change),
            patience: scheduler.run.patience,
            permit,
            is_unsaved: false,
            #[cfg(feature = "suppliers")]
            calls: crate::supplier::Calls::default(),
        }
    }

    // --- [INPUTS]

    pub fn current(&self) -> Option<&Outputs<R>> { self.record.outputs() }

    pub fn outputs_of<K: Resource<R>>(&self) -> Option<&K::Outputs> { self.record.outputs_of::<K>() }

    pub fn secrets_of<K: Resource<R>>(&self) -> Option<&K::Secrets> { self.record.secrets_of::<K>() }

    pub fn input(&self, producer: &R::Address) -> Result<&R::Supplied, ChangeError<R::Address>> {
        self.request.inputs.get(producer).ok_or_else(|| self.refused(Fault::Unsupplied { producer: producer.to_string() }))
    }

    pub fn earlier(&self, address: &R::Address) -> Reading<R::Address, &Outputs<R>>
    where E: Error {
        match self.change.earlier().find(|earlier| *earlier == address).and_then(|earlier| self.scheduler.outcome(earlier)) {
            None => Reading::Unknown,
            Some(Ok(outputs)) => Reading::Value(outputs),
            Some(Err(Unfinished::Pending(_))) => Reading::Pending(BTreeMap::from([(address.clone(), Wait::End)])),
            Some(Err(Unfinished::Withheld(needs))) => Reading::Pending(needs.clone().into_iter().chain([(address.clone(), Wait::End)]).collect()),
            Some(Err(Unfinished::Failed(failure))) => Reading::Failed(BTreeMap::from([(address.clone(), Report::new(failure).to_string())])),
        }
    }

    pub const fn finding(&self) -> Option<&'run Finding> { self.scheduler.run.settles.as_ref() }

    pub fn incomplete(&self) -> BTreeSet<&R::Address> { self.scheduler.incomplete(&self.change.after) }

    pub fn settle_part(&self, part: &R::Address, result: Result<Outputs<R>, E>) {
        drop(self.scheduler.nodes.get(part).filter(|part| part.parent == Some(&self.change.address)).map(|part| part.settled.set(Mutex::new(Some(result)))));
    }

    // --- [TIME]

    pub async fn admit(&self) -> Result<Duration, ChangeError<R::Address>> {
        self.time_to_order()?;
        self.fence().await?;
        self.time_to_order()
    }

    pub fn remaining(&self) -> Result<Duration, ChangeError<R::Address>> { self.time(self.request.is_sent(), Some(Pending::Underway { until: None })) }

    pub(crate) fn time_to_answer(&self) -> Result<Duration, ChangeError<R::Address>> { self.time(self.request.is_sent(), None) }

    pub(crate) fn time_to_order(&self) -> Result<Duration, ChangeError<R::Address>> { self.require_saved().and_then(|()| self.time(self.request.outcome.is_some(), Some(Pending::Unobserved))) }

    pub(crate) fn time_to_wait(&self) -> Result<Duration, ChangeError<R::Address>> { self.time(false, Some(Pending::Underway { until: None })) }

    fn time(&self, outlasts_drain: bool, settling: Option<Pending>) -> Result<Duration, ChangeError<R::Address>> {
        let remaining = self.deadline.map_or(Duration::MAX, |end| end.saturating_duration_since(Instant::now()));
        let is_stopped = self.scheduler.run.stop.is_cancelled() || !outlasts_drain && self.scheduler.drain.is_cancelled();
        let obstacles = [settling.filter(|_| self.finding().is_some()), is_stopped.then_some(Pending::Stopped), remaining.is_zero().then_some(Pending::Expired)];
        obstacles.into_iter().flatten().next().map_or(Ok(remaining), |pending| Err(self.unfinished(pending)))
    }

    pub fn bounded<T>(&self, work: impl Future<Output = T>) -> impl Future<Output = Result<T, ChangeError<R::Address>>> {
        let work = Box::pin(work);
        async move {
            self.time_to_answer()?;
            self.scheduler.bounded(self.deadline, work).await.map_err(|fault| self.refused(fault))
        }
    }

    pub fn unless_drained<T>(&self, preparing: impl Future<Output = T>) -> impl Future<Output = Result<T, ChangeError<R::Address>>> {
        let prepared = self.bounded(self.scheduler.until_drained(preparing));
        async move { prepared.await?.ok_or_else(|| self.unfinished(Pending::Stopped)) }
    }

    #[cfg(feature = "suppliers")]
    pub(crate) async fn before_deadline<T>(&self, work: impl Future<Output = T>) -> Result<T, ChangeError<R::Address>> {
        before(self.deadline, work).await.ok_or_else(|| self.unfinished(Pending::Expired))
    }

    // --- [WAITS]

    pub async fn pause(&mut self, wait: Duration, reason: &str) -> Result<(), ChangeError<R::Address>> {
        let wait = self.time_to_wait()?.min(wait);
        self.park(sleep(wait), Some(reason), Some(wait)).await
    }

    pub async fn idle<T>(&mut self, waiting: impl Future<Output = T>) -> Result<T, ChangeError<R::Address>> {
        self.time_to_wait()?;
        self.park(waiting, None, None).await
    }

    pub(crate) async fn park<T>(&mut self, waiting: impl Future<Output = T>, reason: Option<&str>, retry_in: Option<Duration>) -> Result<T, ChangeError<R::Address>> {
        self.scheduler.report(&self.change.address, Event::Waiting { needs: BTreeMap::new(), reason, retry_in });
        self.permit = None;
        let (waited, permit) = self.unless_drained(async { (waiting.await, self.scheduler.acquire_permit(self.change).await) }).await?;
        self.permit = Some(permit.ok_or_else(|| self.unfinished(Pending::Stopped))?);
        self.fence().await?;
        Ok(waited)
    }

    // --- [RECORDING]

    pub const fn receipt(&self) -> Option<&R::Receipt> { self.request.receipt.as_ref() }

    pub async fn submit(&mut self, receipt: impl Into<R::Receipt>) -> Result<(), ChangeError<R::Address>> {
        let receipt = Some(receipt.into());
        let is_saved = self.request.receipt == receipt && self.record.open() == Some(&*self.request);
        if is_saved { Ok(()) } else { self.keep(|request| request.receipt = receipt).await }
    }

    pub const fn secrets(&self) -> Option<&R::Secrets> { self.request.secrets.as_ref() }

    pub async fn keep_secrets(&mut self, secrets: impl Into<R::Secrets>) -> Result<(), ChangeError<R::Address>> {
        let secrets = Some(secrets.into());
        self.keep(|request| request.secrets = secrets).await
    }

    async fn keep(&mut self, change: impl FnOnce(&mut Request<R>)) -> Result<(), ChangeError<R::Address>> {
        match &self.request.outcome {
            Some(_) => Err(self.refused(Fault::Stale)),
            None if self.request.is_sent() => self.write(|request, _| change(request)).await,
            None => self.commit(change).await,
        }
    }

    pub(crate) async fn commit(&mut self, change: impl FnOnce(&mut Request<R>)) -> Result<(), ChangeError<R::Address>> {
        self.time_to_order()?;
        let (request, record) = (self.request.clone(), self.record.clone());
        self.write(|request, _| change(request)).await?;
        if let Err(stopped) = self.time_to_order() {
            self.save(&record).await?;
            (self.request, self.record) = (request, record);
            return Err(stopped);
        }
        Ok(())
    }

    pub(crate) async fn write(&mut self, change: impl FnOnce(&mut Request<R>, &mut Record<R>)) -> Result<(), ChangeError<R::Address>> {
        let (mut request, mut record) = (self.request.clone(), self.record.clone());
        change(&mut request, &mut record);
        if self.request.outcome.is_none() {
            record.place(Request::clone(&request));
            self.save(&record).await?;
        }
        (self.request, self.record) = (request, record);
        Ok(())
    }

    pub(crate) async fn end_rejected(&mut self, reason: &impl Display) -> Result<ChangeError<R::Address>, ChangeError<R::Address>> {
        let reason = reason.to_string();
        self.write(|request, _| request.end(Err(reason.clone()))).await?;
        Ok(self.refused(Fault::Rejected { reason, waiting: None }))
    }

    #[cfg(feature = "suppliers")]
    pub(crate) fn submitted(&self, object: Option<&str>) { self.scheduler.report(&self.change.address, Event::Submitted { object }); }

    pub(crate) async fn fence(&self) -> Result<(), ChangeError<R::Address>> {
        if let Some(records) = self.scheduler.run.records {
            self.bounded(records.admit_change()).await?.map_err(|source| self.refused(Fault::Unrecorded(source.into())))?;
        }
        self.time_to_answer().map(drop)
    }

    async fn save(&mut self, record: &Record<R>) -> Result<(), ChangeError<R::Address>> {
        let Some(records) = self.scheduler.records(self.change) else { return Ok(()) };
        self.is_unsaved = true;
        writing(records, &self.change.address, record).await.map_err(|source| self.refused(Fault::Unrecorded(source.into())))?;
        self.is_unsaved = false;
        Ok(())
    }

    fn require_saved(&self) -> Result<(), ChangeError<R::Address>> { (!self.is_unsaved).ok_or_else(|| self.unfinished(Pending::Underway { until: None })) }

    async fn conclude(mut self, result: Result<Outputs<R>, E>) -> Result<Outputs<R>, E>
    where E: From<ChangeError<R::Address>> {
        self.permit = None;
        let outputs = result?;
        self.require_saved()?;
        if let Some(Outcome { result: Err(reason), .. }) = &self.request.outcome {
            return Err(self.refused(Fault::Rejected { reason: reason.clone(), waiting: None }).into());
        }
        #[cfg(feature = "suppliers")]
        self.conclude_orders()?;
        if self.scheduler.records(self.change).is_some_and(|records| !self.is_recorded(records, &outputs)) {
            self.write(|request, _| request.end(Ok(outputs.clone()))).await?;
        }
        Ok(outputs)
    }

    fn is_recorded(&self, records: &dyn Ledger<R>, outputs: &Outputs<R>) -> bool {
        let Request { action, work, inputs, scope, .. } = &*self.request;
        let is_same = |last: &Request<R>| {
            (&last.work, &last.scope) == (work, scope)
                && last.has_edges_of(&self.request)
                && (last.inputs == *inputs || *action == Action::Check && self.change.inputs.is_empty())
                && last.outputs() == Some(outputs)
        };
        !self.request.is_sent()
            && !matches!(action, Action::Remove | Action::Run)
            && records.read(&self.change.address).is_some_and(|record| record.latest.is_none() && record.abandoned.len() == self.record.abandoned.len() && record.last().is_some_and(is_same))
    }

    pub(crate) fn unfinished(&self, pending: Pending) -> ChangeError<R::Address> { self.refused(Fault::Unfinished(pending)) }

    pub(crate) fn refused(&self, fault: Fault) -> ChangeError<R::Address> { self.change.refused(Some(self.request.id), fault) }
}

// --- [SCHEDULER]

impl<Address, E: StepError<Address>> Unfinished<Address, E> {
    fn of(failure: E) -> Self {
        match failure.pending() {
            Some(Pending::Stopped) => Self::Withheld(BTreeMap::new()),
            Some(Pending::Awaiting(_)) => Self::Pending(failure),
            Some(Pending::Expired | Pending::Unobserved | Pending::Underway { .. }) | None => Self::Failed(failure),
        }
    }
}

impl<Address, E: StepError<Address>> From<ChangeError<Address>> for Unfinished<Address, E> {
    fn from(error: ChangeError<Address>) -> Self { Self::of(error.into()) }
}

struct Node<'run, R: Resources, E> {
    parent: Option<&'run R::Address>,
    outcome: SetOnce<Result<Outputs<R>, Unfinished<R::Address, E>>>,
    settled: SetOnce<Mutex<Option<Result<Outputs<R>, E>>>>,
}

struct Scheduler<'run, R: Resources, E> {
    run: &'run Run<'run, R, E>,
    drain: CancellationToken,
    permits: BTreeMap<Option<R::Scope>, Semaphore>,
    nodes: BTreeMap<&'run R::Address, Node<'run, R, E>>,
}

impl<'run, R: Resources, E> Scheduler<'run, R, E> {
    fn new(run: &'run Run<'run, R, E>, changes: &'run [Change<R>]) -> Self {
        let permits = |scope: &Option<R::Scope>| Semaphore::new(run.limits.get(scope).unwrap_or(&run.limit).get().min(Semaphore::MAX_PERMITS));
        let node = |part_of: &'run Option<R::Address>| Node { parent: part_of.as_ref(), outcome: SetOnce::new(), settled: SetOnce::new() };
        let former = changes.iter().filter(|change| change.supersedes).filter_map(|change| Some(run.records?.read(&change.address)?.open()?.scope.clone()));
        let scopes = changes.iter().map(|change| change.scope.clone()).chain(former);
        Self {
            run,
            drain: run.drain.clone().unwrap_or_default(),
            permits: scopes.map(|scope| (scope.clone(), permits(&scope))).collect(),
            nodes: changes.iter().map(|change| (&change.address, node(&change.part_of))).collect(),
        }
    }

    fn report(&self, address: &R::Address, event: Event<'_, R::Address, E>) { self.run.events.map_or((), |events| events(address, event)) }

    fn records(&self, change: &Change<R>) -> Option<&'run dyn Ledger<R>> { self.run.records.filter(|_| change.recorded) }

    fn outcome(&self, address: &R::Address) -> Option<&Result<Outputs<R>, Unfinished<R::Address, E>>> { self.nodes.get(address)?.outcome.get() }

    fn incomplete<'change>(&self, earlier: impl IntoIterator<Item = &'change R::Address>) -> BTreeSet<&'change R::Address> {
        earlier.into_iter().filter(|earlier| self.outcome(earlier).is_some_and(Result::is_err)).collect()
    }

    fn inputs(&self, change: &Change<R>) -> BTreeMap<R::Address, R::Supplied> {
        change.inputs.iter().filter_map(|producer| Some((producer.clone(), R::supplied(self.outcome(producer)?.as_ref().ok()?)?))).collect()
    }

    fn record(&self, change: &Change<R>) -> Box<Record<R>> { Box::new(self.records(change).and_then(|records| records.read(&change.address)).unwrap_or_default()) }

    async fn drop_open(&self, change: &Change<R>, mut record: Box<Record<R>>) -> Result<(), ChangeError<R::Address>> {
        let writable = self.records(change).filter(|_| self.run.settles.is_none() && !self.run.stop.is_cancelled() && !self.drain.is_cancelled());
        let (Some(open), Some(records)) = (record.open().map(|open| open.id), writable) else { return Ok(()) };
        let (end, unrecorded) = (deadline(change), |source: io::Error| Fault::Unrecorded(source.into()));
        record.latest = None;
        let dropping = async {
            self.bounded(end, records.admit_change()).await?.map_err(unrecorded)?;
            before(end, writing(records, &change.address, &record)).await.ok_or(Fault::Unfinished(Pending::Expired))?.map_err(unrecorded)
        };
        dropping.await.map_err(|fault| change.refused(Some(open), fault))
    }

    fn perform(&self, change: &Change<R>, apply: &impl AsyncFn(&mut Step<'_, R, E>) -> Result<Outputs<R>, E>) -> Pin<Box<impl Future<Output = Result<Outputs<R>, Unfinished<R::Address, E>>>>>
    where E: StepError<R::Address> {
        Box::pin(async move {
            let settled = self.wait(change).await;
            let incomplete = self.incomplete(change.required().chain(change.part_of.iter().filter(|_| settled.is_none())));
            let needs = change.waits().into_iter().filter(|(address, _)| incomplete.contains(address)).collect();
            incomplete.is_empty().ok_or_else(|| Unfinished::Withheld(self.issued(needs).into_iter().map(|(address, wait)| (address.clone(), wait)).collect()))?;
            let plan = || Box::new(Request::planned(change, self.inputs(change), self.run.release));
            let (mut record, mut planned) = (self.record(change), plan());
            if let Some(open) = record.open().filter(|open| change.supersedes && self.run.settles.is_none() && open.receipt.is_some() && !open.has_work_of(&planned)) {
                let (former, withdrawn) = open.superseded(change);
                let ended = self.apply(&former, record.clone(), withdrawn, apply).await;
                (record, planned) = (self.record(change), plan());
                record.open().is_none().ok_or_else(|| ended.err().unwrap_or_else(|| change.refused(None, Fault::Open).into()))?;
                planned.basis = if matches!(change.action, Action::Run | Action::Update) { record.basis() } else { change.basis };
            }
            match (record.admit(change, planned)?, settled) {
                (ControlFlow::Break(outputs), settled) => {
                    self.drop_open(change, record).await?;
                    settled.transpose().map(|_| outputs).map_err(Unfinished::of)
                }
                (ControlFlow::Continue(request), Some(result)) => Step::new(self, change, record, request, None).conclude(result).await.map_err(Unfinished::of),
                (ControlFlow::Continue(request), None) => {
                    (record.is_open(request.id) || !change.recorded || self.run.settles.is_none()).ok_or_else(|| Unfinished::Withheld(BTreeMap::new()))?;
                    self.apply(change, record, request, apply).await
                }
            }
        })
    }

    fn apply(
        &self,
        change: &Change<R>,
        record: Box<Record<R>>,
        request: Box<Request<R>>,
        apply: &impl AsyncFn(&mut Step<'_, R, E>) -> Result<Outputs<R>, E>,
    ) -> Pin<Box<impl Future<Output = Result<Outputs<R>, Unfinished<R::Address, E>>>>>
    where
        E: StepError<R::Address>,
    {
        Box::pin(async move {
            let permit = self.until_drained(self.acquire_permit(change)).await.flatten().ok_or_else(|| Unfinished::Withheld(BTreeMap::new()))?;
            let mut step = Step::new(self, change, record, request, Some(permit));
            step.fence().await?;
            let performing = &mut step;
            let result = match performing.finding() {
                Some(Finding::Nothing(reason)) if performing.record.is_open(performing.request.id) && !performing.request.is_sent() => Err(performing.end_rejected(reason).await?.into()),
                _ => boxed(move || apply(performing)).await,
            };
            step.conclude(result).await.map_err(Unfinished::of)
        })
    }

    async fn wait(&self, change: &Change<R>) -> Option<Result<Outputs<R>, E>> {
        let earlier = change.required().chain(&change.after).collect::<BTreeSet<_>>();
        let part = change.part_of.as_ref().and_then(|address| Some((self.nodes.get(address)?, self.nodes.get(&change.address)?)));
        let is_settled = part.is_some_and(|(_, part)| part.settled.initialized());
        let is_awaited = |address: &R::Address| (earlier.contains(address) || !is_settled) && self.nodes.get(address).is_some_and(|node| !node.outcome.initialized());
        let needs = change.waits().into_iter().filter(|(address, _)| is_awaited(address)).collect::<BTreeMap<_, _>>();
        (!needs.is_empty()).then(|| self.report(&change.address, Event::Waiting { needs: self.issued(needs), reason: None, retry_in: None }));
        join_all(earlier.iter().filter_map(|address| self.nodes.get(address)).map(|node| node.outcome.wait())).await;
        let (whole, part) = part?;
        tokio::select! {
            biased;
            settled = part.settled.wait() => settled.lock().await.take(),
            _ = whole.outcome.wait() => None,
        }
    }

    fn issued<'needs>(&'needs self, needs: BTreeMap<&'needs R::Address, Wait>) -> BTreeMap<&'needs R::Address, Wait> { issued(needs, |part| self.nodes.get(part)?.parent) }

    async fn bounded<T>(&self, end: Option<Instant>, work: impl Future<Output = T>) -> Result<T, Fault> {
        let ended = OptionFuture::from(self.run.records.map(Ledger::ended));
        tokio::select! {
            biased;
            worked = before(end, work) => worked.ok_or(Fault::Unfinished(Pending::Expired)),
            () = self.run.stop.cancelled() => Err(Fault::Unfinished(Pending::Stopped)),
            Some(source) = ended => Err(Fault::Unrecorded(source.into())),
        }
    }

    async fn until_drained<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = self.drain.cancelled() => None,
            done = work => Some(done),
        }
    }

    async fn acquire_permit(&self, change: &Change<R>) -> Option<SemaphorePermit<'_>> {
        let scope = self.permits.get(&change.scope)?;
        let acquiring = async {
            if let Ok(permit) = scope.try_acquire() {
                return Some(permit);
            }
            self.report(&change.address, Event::Waiting { needs: BTreeMap::new(), reason: None, retry_in: None });
            scope.acquire().await.ok()
        };
        tokio::select! {
            biased;
            () = self.run.stop.cancelled() => None,
            permit = acquiring => permit,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn deadline<R: Resources>(change: &Change<R>) -> Option<Instant> { Instant::now().checked_add(change.within?) }

pub(crate) fn boxed<F: Future>(making: impl FnOnce() -> F) -> Pin<Box<F>> { Box::pin(making()) }

fn writing<'write, R: Resources>(records: &'write dyn Ledger<R>, address: &'write R::Address, record: &Record<R>) -> BoxFuture<'write, io::Result<()>> { records.write(address, record.clone()) }

async fn before<T>(end: Option<Instant>, work: impl Future<Output = T>) -> Option<T> {
    match end {
        Some(end) => timeout_at(end, work).await.ok(),
        None => Some(work.await),
    }
}

impl<R: Resources> Graph<R> {
    pub async fn execute<E: StepError<R::Address>>(self, run: &Run<'_, R, E>, apply: impl AsyncFn(&mut Step<'_, R, E>) -> Result<Outputs<R>, E>) -> Execution<R, E> {
        let scheduler = Scheduler::new(run, &self.0);
        let performing = self.0.iter().map(async |change| {
            let outcome = scheduler.perform(change, &apply).await;
            scheduler.report(&change.address, Event::Ended(outcome.as_ref().map(|_| ())));
            drop(scheduler.nodes.get(&change.address).map(|node| node.outcome.set(outcome)));
        });
        join_all(performing).await;
        let ended = scheduler.nodes.into_iter().filter_map(|(address, node)| Some((address.clone(), node.outcome.into_inner()?)));
        let (completed, unfinished) = ended.partition_map(|(address, outcome)| match outcome {
            Ok(outputs) => Either::Left((address, outputs)),
            Err(unfinished) => Either::Right((address, unfinished)),
        });
        Execution { completed, unfinished }
    }
}

impl<R: Resources> Change<R> {
    pub async fn perform<E: StepError<R::Address>>(self, run: &Run<'_, R, E>, apply: impl AsyncFn(&mut Step<'_, R, E>) -> Result<Outputs<R>, E>) -> Result<Outputs<R>, E> {
        let stopped = self.refused(None, Fault::Unfinished(Pending::Stopped));
        let Execution { mut completed, mut unfinished } = self.alone(run)?.execute(run, apply).await;
        match (completed.pop_first(), unfinished.pop_first()) {
            (Some((_, outputs)), _) => Ok(outputs),
            (None, Some((_, Unfinished::Pending(failure) | Unfinished::Failed(failure)))) => Err(failure),
            (None, Some((_, Unfinished::Withheld(_))) | None) => Err(stopped.into()),
        }
    }

    fn alone<E>(&self, run: &Run<'_, R, E>) -> Result<Graph<R>, ChangeError<R::Address>> {
        let record = run.records.and_then(|records| records.read(&self.address));
        Graph::new([self.clone()], record.iter().map(|record| (&self.address, record))).map_err(|invalid| self.refused(None, Fault::Invalid(invalid.to_string())))
    }
}
