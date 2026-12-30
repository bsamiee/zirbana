use core::error::Error;
use core::fmt::{self, Debug};
use core::future::{pending, ready};
use core::{num::NonZero, ops::ControlFlow, pin::Pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;

use futures::future::{BoxFuture, OptionFuture, join_all};
use itertools::{Either, Itertools};
use tokio::sync::{Mutex, Semaphore, SemaphorePermit, SetOnce, TryAcquireError};
use tokio::time::{Instant, sleep, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::errors::{ChangeError, Fault, Pending, StepError};
use crate::graph::{Action, Change, Graph, Wait, issued};
use crate::outputs::{Outputs, Reading};
use crate::record::{Record, Request};
use crate::resources::Resources;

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
    Completed,
    Pending(&'event E),
    Failed(&'event E),
    Withheld { needs: &'event BTreeMap<Address, Wait> },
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
    pub settles: bool = false,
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
    #[must_use]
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
    deadline: Option<Instant>,
    patience: Option<Duration>,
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

    #[must_use]
    pub fn current(&self) -> Option<&Outputs<R>> { self.record.outputs() }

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

    #[must_use]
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

    pub fn remaining(&self) -> Result<Duration, ChangeError<R::Address>> { self.time_beyond(Pending::Underway) }

    fn time_beyond(&self, settled: Pending) -> Result<Duration, ChangeError<R::Address>> {
        (!self.scheduler.run.settles).ok_or_else(|| self.unfinished(settled))?;
        self.time_remaining()
    }

    pub(crate) fn time_remaining(&self) -> Result<Duration, ChangeError<R::Address>> {
        let remaining = self.deadline.map_or(Duration::MAX, |end| end.saturating_duration_since(Instant::now()));
        let is_sent = self.request.is_sent() || self.request.outcome.is_some();
        let is_stopped = self.scheduler.run.stop.is_cancelled() || !is_sent && self.scheduler.is_draining();
        (!is_stopped).ok_or_else(|| self.unfinished(Pending::Stopped))?;
        (!remaining.is_zero()).ok_or_else(|| self.unfinished(Pending::Expired)).map(|()| remaining)
    }

    pub(crate) fn time_to_order(&self) -> Result<Duration, ChangeError<R::Address>> {
        (self.request.outcome.is_some() || !self.scheduler.is_draining()).ok_or_else(|| self.unfinished(Pending::Stopped))?;
        self.time_beyond(Pending::Unobserved)
    }

    pub(crate) fn time_to_wait(&self) -> Result<Duration, ChangeError<R::Address>> {
        (!self.scheduler.is_draining()).ok_or_else(|| self.unfinished(Pending::Stopped))?;
        self.remaining()
    }

    pub(crate) fn time_to_perform(&self) -> Result<Duration, ChangeError<R::Address>> { if self.has_open_order() { self.time_remaining() } else { self.time_to_wait() } }

    pub(crate) fn restart_deadline(&mut self) { self.deadline = deadline(self.change); }

    pub(crate) const fn stop_deadline(&mut self) { self.deadline = None; }

    pub(crate) const fn patience(&self) -> Option<Duration> { self.patience }

    pub const fn limit_waits(&mut self, patience: Duration) { self.patience = Some(patience); }

    pub fn bounded<T>(&self, work: impl Future<Output = T>) -> impl Future<Output = Result<T, ChangeError<R::Address>>> {
        let work = Box::pin(work);
        async move {
            self.time_remaining()?;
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

    #[must_use]
    pub const fn receipt(&self) -> Option<&R::Receipt> { self.request.receipt.as_ref() }

    pub async fn submit(&mut self, receipt: impl Into<R::Receipt>) -> Result<(), ChangeError<R::Address>> {
        let receipt = Some(receipt.into());
        match (self.request.is_sent(), &self.request.outcome) {
            (_, Some(_)) => Err(self.refused(Fault::Stale)),
            (true, None) if self.request.receipt == receipt && self.record.open() == Some(&*self.request) => Ok(()),
            (true, None) => self.write(|request| request.receipt = receipt).await,
            (false, None) => self.commit(|request| request.receipt = receipt).await,
        }
    }

    #[must_use]
    pub const fn secrets(&self) -> Option<&R::Secrets> { self.request.secrets.as_ref() }

    pub async fn keep_secrets(&mut self, secrets: impl Into<R::Secrets>) -> Result<(), ChangeError<R::Address>> {
        let secrets = Some(secrets.into());
        match (self.request.is_sent(), &self.request.outcome) {
            (_, Some(_)) => Err(self.refused(Fault::Stale)),
            (true, None) => self.write(|request| request.secrets = secrets).await,
            (false, None) => self.commit(|request| request.secrets = secrets).await,
        }
    }

    pub(crate) fn has_open_order(&self) -> bool { !self.request.orders.is_answered() }

    pub(crate) async fn commit(&mut self, change: impl FnOnce(&mut Request<R>)) -> Result<(), ChangeError<R::Address>> {
        self.time_to_order()?;
        let (request, record) = (self.request.clone(), self.record.clone());
        self.write(change).await?;
        if let Err(stopped) = self.time_to_order() {
            (self.request, self.record) = (request, record);
            self.save().await?;
            return Err(stopped);
        }
        Ok(())
    }

    pub(crate) async fn write(&mut self, change: impl FnOnce(&mut Request<R>)) -> Result<(), ChangeError<R::Address>> {
        change(&mut self.request);
        self.place();
        self.save().await
    }

    fn place(&mut self) { self.record.place(Request::clone(&self.request)); }

    #[cfg(feature = "suppliers")]
    pub(crate) fn submitted(&self, object: Option<&str>) { self.scheduler.report(&self.change.address, Event::Submitted { object }); }

    pub(crate) async fn fence(&self) -> Result<(), ChangeError<R::Address>> {
        if let Some(records) = self.scheduler.run.records {
            self.bounded(records.admit_change()).await?.map_err(|source| self.refused(Fault::Unrecorded(source.into())))?;
        }
        self.time_remaining().map(drop)
    }

    pub(crate) async fn save(&self) -> Result<(), ChangeError<R::Address>> {
        let Some(records) = self.scheduler.records(self.change) else { return Ok(()) };
        writing(records, &self.change.address, &self.record).await.map_err(|source| self.refused(Fault::Unrecorded(source.into())))
    }

    async fn conclude(mut self, result: Result<Outputs<R>, E>) -> Result<Outputs<R>, E>
    where E: From<ChangeError<R::Address>> {
        self.permit = None;
        let outputs = result?;
        self.require_settled()?;
        #[cfg(feature = "suppliers")]
        self.conclude_orders()?;
        if self.scheduler.records(self.change).is_some_and(|records| !self.is_recorded(records, &outputs)) {
            self.write(|request| request.end(Ok(outputs.clone()))).await?;
        }
        Ok(outputs)
    }

    fn require_settled(&self) -> Result<(), ChangeError<R::Address>> {
        let rejection = self.request.outcome.as_ref().and_then(|outcome| outcome.result.as_ref().err());
        rejection.map_or(Ok(()), |reason| Err(self.refused(Fault::Rejected(reason.clone()))))
    }

    fn is_recorded(&self, records: &dyn Ledger<R>, outputs: &Outputs<R>) -> bool {
        let Request { action, work, inputs, dependencies, references, scope, protected, .. } = &*self.request;
        let is_same = |last: &Request<R>| {
            (&last.work, &last.dependencies, &last.references, &last.scope, last.protected) == (work, dependencies, references, scope, *protected)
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
            Some(Pending::Expired | Pending::Unobserved | Pending::Underway) | None => Self::Failed(failure),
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
    permits: BTreeMap<Option<R::Scope>, Semaphore>,
    nodes: BTreeMap<&'run R::Address, Node<'run, R, E>>,
}

impl<'run, R: Resources, E> Scheduler<'run, R, E> {
    fn new(run: &'run Run<'run, R, E>, changes: &'run [Change<R>]) -> Self {
        let permits = |scope: &Option<R::Scope>| Semaphore::new(run.limits.get(scope).unwrap_or(&run.limit).get().min(Semaphore::MAX_PERMITS));
        let node = |part_of: &'run Option<R::Address>| Node { parent: part_of.as_ref(), outcome: SetOnce::new(), settled: SetOnce::new() };
        let former = changes.iter().filter(|change| change.supersedes).filter_map(|change| Some(run.records?.read(&change.address)?.open()?.scope.clone()));
        let scopes = changes.iter().map(|change| change.scope.clone()).chain(former);
        Self { run, permits: scopes.map(|scope| (scope.clone(), permits(&scope))).collect(), nodes: changes.iter().map(|change| (&change.address, node(&change.part_of))).collect() }
    }

    fn report(&self, address: &R::Address, event: Event<'_, R::Address, E>) { self.run.events.map_or((), |events| events(address, event)) }

    fn is_draining(&self) -> bool { self.run.drain.as_ref().is_some_and(CancellationToken::is_cancelled) }

    fn records(&self, change: &Change<R>) -> Option<&'run dyn Ledger<R>> { self.run.records.filter(|_| change.recorded) }

    fn outcome(&self, address: &R::Address) -> Option<&Result<Outputs<R>, Unfinished<R::Address, E>>> { self.nodes.get(address)?.outcome.get() }

    fn incomplete<'change>(&self, earlier: impl IntoIterator<Item = &'change R::Address>) -> BTreeSet<&'change R::Address> {
        earlier.into_iter().filter(|earlier| self.outcome(earlier).is_some_and(Result::is_err)).collect()
    }

    fn inputs(&self, change: &Change<R>) -> BTreeMap<R::Address, R::Supplied> {
        change.inputs.iter().filter_map(|producer| Some((producer.clone(), R::supplied(self.outcome(producer)?.as_ref().ok()?)?))).collect()
    }

    fn record(&self, change: &Change<R>) -> Box<Record<R>> { Box::new(self.records(change).and_then(|records| records.read(&change.address)).unwrap_or_default()) }

    fn admitted(&self, change: &Change<R>, record: &Record<R>) -> Result<ControlFlow<Outputs<R>, Box<Request<R>>>, ChangeError<R::Address>> {
        record.admit(change, Request::planned(change, self.inputs(change), self.run.release))
    }

    async fn drop_open(&self, change: &Change<R>, mut record: Box<Record<R>>) -> Result<(), ChangeError<R::Address>> {
        let writable = self.records(change).filter(|_| !self.run.settles && !self.run.stop.is_cancelled() && !self.is_draining());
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
            let record = self.record(change);
            match record.open().filter(|open| change.supersedes && !self.run.settles && open.receipt.is_some() && !open.has_work_of(change)) {
                Some(open) => {
                    let (former, withdrawn) = open.superseded(change);
                    let ended = self.apply(&former, record.clone(), withdrawn, apply).await;
                    let record = self.record(change);
                    record.open().is_none().ok_or_else(|| ended.err().unwrap_or_else(|| change.refused(None, Fault::Open).into()))?;
                    let basis = if matches!(change.action, Action::Run | Action::Update) { record.basis() } else { change.basis };
                    self.admit(&change.with_basis(basis), record, settled, apply).await
                }
                None => self.admit(change, record, settled, apply).await,
            }
        })
    }

    fn admit(
        &self,
        change: &Change<R>,
        record: Box<Record<R>>,
        settled: Option<Result<Outputs<R>, E>>,
        apply: &impl AsyncFn(&mut Step<'_, R, E>) -> Result<Outputs<R>, E>,
    ) -> Pin<Box<impl Future<Output = Result<Outputs<R>, Unfinished<R::Address, E>>>>>
    where
        E: StepError<R::Address>,
    {
        Box::pin(async move {
            match (self.admitted(change, &record)?, settled) {
                (ControlFlow::Break(outputs), settled) => {
                    self.drop_open(change, record).await?;
                    settled.transpose().map(|_| outputs).map_err(Unfinished::of)
                }
                (ControlFlow::Continue(request), Some(result)) => Step::new(self, change, record, request, None).conclude(result).await.map_err(Unfinished::of),
                (ControlFlow::Continue(request), None) => {
                    (record.is_open(request.id) || !change.recorded || !self.run.settles).ok_or_else(|| Unfinished::Withheld(BTreeMap::new()))?;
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
            let result = boxed(move || apply(performing)).await;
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
            Some(()) = OptionFuture::from(self.run.drain.as_ref().map(CancellationToken::cancelled)) => None,
            done = work => Some(done),
        }
    }

    async fn acquire_permit(&self, change: &Change<R>) -> Option<SemaphorePermit<'_>> {
        let scope = self.permits.get(&change.scope)?;
        let acquiring = async {
            match scope.try_acquire() {
                Ok(permit) => Some(permit),
                Err(TryAcquireError::Closed) => None,
                Err(TryAcquireError::NoPermits) => {
                    self.report(&change.address, Event::Waiting { needs: BTreeMap::new(), reason: None, retry_in: None });
                    scope.acquire().await.ok()
                }
            }
        };
        tokio::select! {
            biased;
            () = self.run.stop.cancelled() => None,
            permit = acquiring => permit,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn deadline<R: Resources>(change: &Change<R>) -> Option<Instant> { Instant::now().checked_add(change.within?) }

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
            let event = match &outcome {
                Ok(_) => Event::Completed,
                Err(Unfinished::Pending(failure)) => Event::Pending(failure),
                Err(Unfinished::Failed(failure)) => Event::Failed(failure),
                Err(Unfinished::Withheld(needs)) => Event::Withheld { needs },
            };
            scheduler.report(&change.address, event);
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
