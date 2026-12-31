use core::fmt::{self, Debug};
use core::future::{pending, ready};
use core::{num::NonZero, ops::ControlFlow, pin::Pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;

use futures::future::{BoxFuture, OptionFuture, join_all};
use itertools::{Either, Itertools};
use tokio::sync::{Mutex, Semaphore, SemaphorePermit, SetOnce};
use tokio::time::{Instant, sleep, sleep_until};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::errors::{ChangeError, Fault, Pending, StepError};
use crate::graph::{Action, Change, Conflict, Graph, Wait, issued};
use crate::outputs::{Outputs, Reading};
use crate::record::{Record, Request};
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
    fn admit_change(&self) -> BoxFuture<'_, io::Result<()>> { Box::pin(async move { self.admit().await.map_err(Into::into) }) }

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

#[derive(Debug, strum::EnumTryAs)]
pub enum Unfinished<Address, E> {
    Failed(E),
    Withheld(BTreeMap<Address, Wait>),
}

#[derive(Debug)]
pub struct Execution<R: Resources, E> {
    pub completed: BTreeMap<R::Address, Outputs<R>>,
    pub unfinished: BTreeMap<R::Address, Unfinished<R::Address, E>>,
}

impl<R: Resources, E> Execution<R, E> {
    pub fn failures(&self) -> impl Iterator<Item = (&R::Address, &E)> { self.unfinished.iter().filter_map(|(address, unfinished)| Some((address, unfinished.try_as_failed_ref()?))) }

    pub fn withheld(&self) -> impl Iterator<Item = (&R::Address, &BTreeMap<R::Address, Wait>)> {
        self.unfinished.iter().filter_map(|(address, unfinished)| Some((address, unfinished.try_as_withheld_ref()?)))
    }
}

// --- [STEPS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Signal {
    Deadline,
    Stop,
    Drain,
}

pub struct Step<'run, R: Resources, E> {
    pub mut(self) change: &'run Change<R>,
    pub mut(crate) request: Box<Request<R>>,
    saved: Option<Box<Record<R>>>,
    pub mut(crate) record: Box<Record<R>>,
    scheduler: &'run Scheduler<'run, R, E>,
    pub(crate) deadline: Option<Instant>,
    pub patience: Option<Duration>,
    permit: Option<SemaphorePermit<'run>>,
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
            saved: Some(record.clone()),
            record,
            scheduler,
            deadline: deadline(change),
            patience: scheduler.run.patience,
            permit,
            #[cfg(feature = "suppliers")]
            calls: crate::supplier::Calls::default(),
        }
    }

    // --- [INPUTS]

    pub fn work<K: Resource<R>>(&self) -> Result<&'run K, ChangeError<R::Address>> { self.change.work_of::<K>().ok_or_else(|| self.refused(Fault::Invalid("its work is of another kind".to_owned()))) }

    pub fn input(&self, producer: &R::Address) -> Result<&R::Supplied, ChangeError<R::Address>> {
        self.request.inputs.get(producer).ok_or_else(|| self.refused(Fault::Unsupplied { producer: producer.to_string() }))
    }

    pub fn earlier(&self, address: &R::Address) -> Reading<R::Address, &Outputs<R>>
    where E: StepError<R::Address> {
        match self.change.earlier().find(|earlier| *earlier == address).and_then(|earlier| self.scheduler.outcome(earlier)) {
            None => Reading::Unknown,
            Some(Ok(outputs)) => Reading::Value(outputs),
            Some(Err(Unfinished::Failed(failure))) if failure.awaited().is_some() => Reading::Pending(BTreeMap::from([(address.clone(), Wait::End)])),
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

    pub fn perform<T>(&self, effect: impl Future<Output = T>) -> impl Future<Output = Result<T, ChangeError<R::Address>>> {
        let performing = self.bounded(effect);
        async move {
            self.admit().await?;
            performing.await
        }
    }

    pub fn remaining(&self) -> Result<Duration, ChangeError<R::Address>> { self.time(self.signal(), Some(Pending::Underway { until: None })) }

    pub(crate) fn time_to_answer(&self) -> Result<Duration, ChangeError<R::Address>> { self.time(self.signal(), None) }

    pub(crate) fn time_to_order(&self) -> Result<Duration, ChangeError<R::Address>> {
        self.require_saved()?;
        self.time(if self.request.is_open() { Signal::Drain } else { Signal::Stop }, Some(Pending::Unobserved))
    }

    pub(crate) fn time_to_wait(&self) -> Result<Duration, ChangeError<R::Address>> { self.time(Signal::Drain, Some(Pending::Underway { until: None })) }

    fn signal(&self) -> Signal { if self.request.is_sent() { Signal::Stop } else { Signal::Drain } }

    fn time(&self, by: Signal, settling: Option<Pending>) -> Result<Duration, ChangeError<R::Address>> {
        let remaining = self.deadline.map_or(Duration::MAX, |end| end.saturating_duration_since(Instant::now()));
        let obstacles = [settling.filter(|_| self.finding().is_some()), self.scheduler.is_interrupted(by).then_some(Pending::Stopped), remaining.is_zero().then_some(Pending::Expired)];
        obstacles.into_iter().flatten().next().map_or(Ok(remaining), |pending| Err(self.unfinished(pending)))
    }

    pub fn bounded<T>(&self, work: impl Future<Output = T>) -> impl Future<Output = Result<T, ChangeError<R::Address>>> { self.until(Signal::Stop, work) }

    pub fn unless_drained<T>(&self, preparing: impl Future<Output = T>) -> impl Future<Output = Result<T, ChangeError<R::Address>>> { self.until(Signal::Drain, preparing) }

    pub(crate) fn until<T>(&self, by: Signal, work: impl Future<Output = T>) -> impl Future<Output = Result<T, ChangeError<R::Address>>> {
        let work = Box::pin(work);
        async move {
            if by > Signal::Deadline {
                self.time_to_answer()?;
            }
            self.scheduler.until(self.deadline, by, work).await.map_err(|fault| self.refused(fault))
        }
    }

    // --- [WAITS]

    pub async fn pause(&mut self, wait: Duration, reason: &str) -> Result<(), ChangeError<R::Address>> {
        let wait = self.time_to_wait()?.min(wait);
        self.park(sleep(wait), Some(reason), Some(wait)).await
    }

    pub async fn idle<T>(&mut self, waiting: impl Future<Output = T>) -> Result<T, ChangeError<R::Address>> { self.park(waiting, None, None).await }

    async fn park<T>(&mut self, waiting: impl Future<Output = T>, reason: Option<&str>, retry_in: Option<Duration>) -> Result<T, ChangeError<R::Address>> {
        self.time_to_wait()?;
        self.scheduler.report(&self.change.address, Event::Waiting { needs: BTreeMap::new(), reason, retry_in });
        self.permit = None;
        let (waited, permit) = self.unless_drained(async { (waiting.await, self.scheduler.acquire_permit(self.change).await) }).await?;
        self.permit = Some(permit?);
        self.fence().await?;
        Ok(waited)
    }

    // --- [RECORDING]

    pub async fn submit(&mut self, receipt: impl Into<R::Receipt>) -> Result<(), ChangeError<R::Address>> {
        let receipt = receipt.into();
        self.keep(|request| request.receipt = Some(receipt)).await
    }

    pub async fn keep_secrets(&mut self, secrets: impl Into<R::Secrets>) -> Result<(), ChangeError<R::Address>> {
        let secrets = secrets.into();
        self.keep(|request| request.state.try_as_open_mut().map_or((), |open| open.secrets = Some(secrets))).await
    }

    pub(crate) async fn keep(&mut self, change: impl FnOnce(&mut Request<R>)) -> Result<(), ChangeError<R::Address>> {
        self.request.is_open().ok_or_else(|| self.refused(Fault::Stale))?;
        if self.request.is_sent() { self.write(change).await } else { self.commit(change).await }
    }

    pub(crate) async fn commit(&mut self, change: impl FnOnce(&mut Request<R>)) -> Result<(), ChangeError<R::Address>> {
        self.time_to_order()?;
        let former = (self.request.clone(), self.record.clone());
        self.write(change).await?;
        let Err(stopped) = self.time_to_order() else { return Ok(()) };
        (self.request, self.record) = former;
        self.write_record().await?;
        Err(stopped)
    }

    pub(crate) async fn write(&mut self, change: impl FnOnce(&mut Request<R>)) -> Result<(), ChangeError<R::Address>> {
        let former = (self.request.clone(), self.record.clone());
        change(&mut self.request);
        if !former.0.is_open() {
            return Ok(());
        }
        self.record.place(Request::clone(&self.request));
        let saved = self.write_record().await;
        if saved.is_err() {
            (self.request, self.record) = former;
        }
        saved
    }

    pub(crate) async fn reject(&mut self, reason: String) -> Result<ChangeError<R::Address>, ChangeError<R::Address>> {
        self.write(|request| request.end(Err(reason.clone()))).await?;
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

    async fn write_record(&mut self) -> Result<(), ChangeError<R::Address>> {
        let Some(records) = self.scheduler.records(self.change).filter(|_| self.saved.as_ref() != Some(&self.record)) else { return Ok(()) };
        let next = self.record.clone();
        self.saved = None;
        records.write(&self.change.address, Record::clone(&next)).await.map_err(|source| self.refused(Fault::Unrecorded(source.into())))?;
        self.saved = Some(next);
        Ok(())
    }

    fn require_saved(&self) -> Result<(), ChangeError<R::Address>> { self.saved.is_some().ok_or_else(|| self.unfinished(Pending::Underway { until: None })) }

    async fn conclude(mut self, result: Result<Outputs<R>, E>) -> Result<Outputs<R>, E>
    where E: From<ChangeError<R::Address>> {
        self.permit = None;
        let outputs = result?;
        self.require_saved()?;
        self.request.rejection().map_or(Ok(()), |reason| Err(self.refused(Fault::Rejected { reason: reason.to_owned(), waiting: None })))?;
        #[cfg(feature = "suppliers")]
        self.conclude_orders()?;
        if self.scheduler.records(self.change).is_some_and(|records| !self.is_recorded(records, &outputs)) {
            self.write(|request| request.end(Ok(outputs.clone()))).await?;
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

    pub fn refused(&self, fault: Fault) -> ChangeError<R::Address> { self.change.refused(Some(self.request.id), fault) }
}

// --- [SCHEDULER]

impl<Address, E: StepError<Address>> Unfinished<Address, E> {
    fn of(failure: E) -> Self {
        match failure.pending() {
            Some(Pending::Stopped) => Self::Withheld(BTreeMap::new()),
            Some(Pending::Awaiting(_) | Pending::Expired | Pending::Unobserved | Pending::Underway { .. }) | None => Self::Failed(failure),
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
        let former = changes.iter().filter(|change| change.conflict == Conflict::Supersede).filter_map(|change| Some(run.records?.read(&change.address)?.open()?.scope.clone()));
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

    async fn drop_open(&self, change: &Change<R>, record: Box<Record<R>>) -> Result<(), ChangeError<R::Address>> {
        let writable = self.records(change).filter(|_| self.run.settles.is_none() && !self.is_interrupted(Signal::Drain));
        let (Some(open), Some(records)) = (record.open().map(|open| open.id), writable) else { return Ok(()) };
        let (end, unrecorded) = (deadline(change), |source: io::Error| Fault::Unrecorded(source.into()));
        let dropping = async {
            self.until(end, Signal::Stop, records.admit_change()).await?.map_err(unrecorded)?;
            self.until(end, Signal::Deadline, records.write(&change.address, Record { latest: None, ..*record })).await?.map_err(unrecorded)
        };
        dropping.await.map_err(|fault| change.refused(Some(open), fault))
    }

    fn perform(&self, change: &Change<R>, apply: &impl AsyncFn(&mut Step<'_, R, E>) -> Result<Outputs<R>, E>) -> Pin<Box<impl Future<Output = Result<Outputs<R>, Unfinished<R::Address, E>>>>>
    where E: StepError<R::Address> {
        Box::pin(async move {
            let settled = self.wait(change).await;
            let needs = self.needs(change, &self.incomplete(change.required().chain(change.part_of.iter().filter(|_| settled.is_none()))));
            needs.is_empty().ok_or_else(|| Unfinished::Withheld(needs.into_iter().map(|(address, wait)| (address.clone(), wait)).collect()))?;
            let (mut record, mut planned) = (self.record(change), Box::new(Request::planned(change, self.inputs(change), self.run.release)));
            let supersedes = change.conflict == Conflict::Supersede && self.run.settles.is_none();
            if let Some(open) = record.open().filter(|open| supersedes && open.receipt.is_some() && !open.has_work_of(&planned)) {
                let (former, withdrawn) = open.superseded(change);
                let ended = self.apply(&former, record.clone(), withdrawn, apply).await;
                record = self.record(change);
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
            let permit = self.acquire_permit(change).await?;
            let mut step = Step::new(self, change, record, request, Some(permit));
            step.fence().await?;
            let performing = &mut step;
            let result = match performing.finding() {
                Some(Finding::Nothing(reason)) if performing.record.is_open(performing.request.id) && !performing.request.is_sent() => Err(performing.reject(reason.clone()).await?.into()),
                _ => boxed(move || apply(performing)).await,
            };
            step.conclude(result).await.map_err(Unfinished::of)
        })
    }

    async fn wait(&self, change: &Change<R>) -> Option<Result<Outputs<R>, E>> {
        let earlier = change.required().chain(&change.after).collect::<BTreeSet<_>>();
        let part = change.part_of.as_ref().and_then(|address| Some((self.nodes.get(address)?, self.nodes.get(&change.address)?)));
        let whole = change.part_of.iter().filter(|_| part.is_none_or(|(_, part)| !part.settled.initialized()));
        let awaited = earlier.iter().copied().chain(whole).filter(|address| self.nodes.get(*address).is_some_and(|node| !node.outcome.initialized()));
        let needs = self.needs(change, &awaited.collect());
        (!needs.is_empty()).then(|| self.report(&change.address, Event::Waiting { needs, reason: None, retry_in: None }));
        join_all(earlier.iter().filter_map(|address| self.nodes.get(address)).map(|node| node.outcome.wait())).await;
        let (whole, part) = part?;
        tokio::select! {
            biased;
            settled = part.settled.wait() => settled.lock().await.take(),
            _ = whole.outcome.wait() => None,
        }
    }

    fn needs<'change>(&'change self, change: &'change Change<R>, lacking: &BTreeSet<&R::Address>) -> BTreeMap<&'change R::Address, Wait> {
        issued(change.waits().into_iter().filter(|(address, _)| lacking.contains(address)), |part| self.nodes.get(part)?.parent)
    }

    fn is_interrupted(&self, by: Signal) -> bool { by >= Signal::Stop && self.run.stop.is_cancelled() || by >= Signal::Drain && self.drain.is_cancelled() }

    async fn until<T>(&self, end: Option<Instant>, by: Signal, work: impl Future<Output = T>) -> Result<T, Fault> {
        let (expired, ended) = (OptionFuture::from(end.map(sleep_until)), OptionFuture::from(self.run.records.map(Ledger::ended)));
        tokio::select! {
            biased;
            () = self.drain.cancelled(), if by >= Signal::Drain => Err(Fault::Unfinished(Pending::Stopped)),
            done = work => Ok(done),
            Some(()) = expired => Err(Fault::Unfinished(Pending::Expired)),
            () = self.run.stop.cancelled(), if by >= Signal::Stop => Err(Fault::Unfinished(Pending::Stopped)),
            Some(source) = ended, if by >= Signal::Stop => Err(Fault::Unrecorded(source.into())),
        }
    }

    async fn acquire_permit(&self, change: &Change<R>) -> Result<SemaphorePermit<'_>, ChangeError<R::Address>> {
        let stopped = || change.refused(None, Fault::Unfinished(Pending::Stopped));
        let scope = self.permits.get(&change.scope).filter(|_| !self.is_interrupted(Signal::Drain)).ok_or_else(stopped)?;
        if let Ok(permit) = scope.try_acquire() {
            return Ok(permit);
        }
        self.report(&change.address, Event::Waiting { needs: BTreeMap::new(), reason: None, retry_in: None });
        self.until(None, Signal::Drain, scope.acquire()).await.map_err(|fault| change.refused(None, fault))?.map_err(|_| stopped())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn deadline<R: Resources>(change: &Change<R>) -> Option<Instant> { Instant::now().checked_add(change.within?) }

pub(crate) fn boxed<F: Future>(making: impl FnOnce() -> F) -> Pin<Box<F>> { Box::pin(making()) }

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
        let address = self.address.clone();
        let refused = |fault| ChangeError { address: address.clone(), request: None, fault };
        let graph = Graph::new([self], run.records.and_then(|records| records.read(&address)).iter().map(|record| (&address, record)));
        let Execution { completed, unfinished } = graph.map_err(|invalid| refused(Fault::Invalid(invalid.to_string())))?.execute(run, apply).await;
        let failure = || unfinished.into_values().find_map(Unfinished::try_as_failed).unwrap_or_else(|| refused(Fault::Unfinished(Pending::Stopped)).into());
        completed.into_values().next().ok_or_else(failure)
    }
}
