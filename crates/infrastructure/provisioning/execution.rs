use core::error::Error;
use core::fmt::{self, Debug, Display};
use core::{num::NonZero, ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{BoxFuture, OptionFuture, join_all};
use itertools::{Either, Itertools};
use schemars::JsonSchema;
use secrecy::SecretString;
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::{Mutex, Semaphore, SemaphorePermit, SetOnce, TryAcquireError};
use tokio::time::{Instant, sleep, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::errors::{ChangeError, Fault, Pending, StepError, Unusable};
use crate::graph::{Action, Change, Graph, Wait, issued};
use crate::outputs::{Output, Outputs, Reading};
use crate::record::{Record, Request};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECORDING]

pub trait Ledger<Address>: Send + Sync {
    fn admit_change(&self) -> BoxFuture<'_, Result<(), Box<dyn Error + Send + Sync>>> { Box::pin(core::future::ready(Ok(()))) }

    fn read(&self, address: &Address) -> Option<Record<Address>>;

    fn write<'write>(&'write self, address: &'write Address, record: Record<Address>) -> BoxFuture<'write, Result<(), Box<dyn Error + Send + Sync>>>;
}

#[cfg(feature = "state")]
impl<Address: zirbana_state::Address> Ledger<Address> for zirbana_state::Claim<Address, Record<Address>> {
    fn admit_change(&self) -> BoxFuture<'_, Result<(), Box<dyn Error + Send + Sync>>> { Box::pin(async move { self.fence()().await.map_err(Into::into) }) }

    fn read(&self, address: &Address) -> Option<Record<Address>> { self.state().get(address).cloned() }

    fn write<'write>(&'write self, address: &'write Address, record: Record<Address>) -> BoxFuture<'write, Result<(), Box<dyn Error + Send + Sync>>> {
        Box::pin(async move { self.set(address.clone(), Some(record)).await.map_err(Into::into) })
    }
}

// --- [RUNS]

#[derive(Debug)]
pub enum Event<'event, Address, E> {
    Started { request: Uuid, resumed: bool },
    Waiting { needs: BTreeMap<&'event Address, Wait>, retry_in: Option<Duration> },
    Submitted { object: Option<&'event str> },
    Completed,
    Failed(&'event E),
    Withheld { needs: &'event BTreeMap<Address, Wait> },
}

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every address")]
pub struct Run<'run, Address, E> {
    pub limit: NonZero<usize>,
    pub stop: CancellationToken,
    pub drain: Option<CancellationToken> = None,
    pub limits: BTreeMap<Option<String>, NonZero<usize>> = BTreeMap::new(),
    pub records: Option<&'run dyn Ledger<Address>> = None,
    pub release: Option<Uuid> = None,
    pub events: Option<&'run (dyn Fn(&Address, Event<'_, Address, E>) + Send + Sync)> = None,
    pub settles: bool = false,
}

impl<Address, E> Debug for Run<'_, Address, E> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Run").field("limit", &self.limit).field("limits", &self.limits).finish_non_exhaustive() }
}

#[derive(Debug)]
pub struct Execution<Address, E> {
    pub completed: BTreeMap<Address, Outputs>,
    pub failed: BTreeMap<Address, E>,
    pub withheld: BTreeMap<Address, BTreeMap<Address, Wait>>,
}

// --- [STEPS]

pub struct Step<'run, Address, E> {
    pub mut(self) change: &'run Change<Address>,
    pub mut(crate) request: Request<Address>,
    pub(crate) record: Record<Address>,
    scheduler: &'run Scheduler<'run, Address, E>,
    deadline: Option<Instant>,
    permit: Option<SemaphorePermit<'run>>,
    #[cfg(feature = "suppliers")]
    pub(crate) calls: crate::supplier::Calls,
}

impl<Address: Debug, E> Debug for Step<'_, Address, E> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Step").field("address", &self.change.address).field("request", &self.request.id).field("deadline", &self.deadline).finish_non_exhaustive()
    }
}

impl<Address: Clone + Ord, E: Error> Step<'_, Address, E> {
    pub fn earlier<T: DeserializeOwned>(&self, address: &Address, name: &str) -> Result<Reading<Address, T>, ChangeError<Address>> {
        match self.change.after.get(address).and_then(|earlier| self.scheduler.outcome(earlier)) {
            None => Ok(Reading::Unknown),
            Some(Ok(outputs)) => outputs.reading(name).map_err(|source| self.refused(Fault::malformed(name, source))),
            Some(Err(Interruption::Withheld(needs))) => Ok(Reading::Pending(needs.clone().into_iter().chain([(address.clone(), Wait::End)]).collect())),
            Some(Err(Interruption::Failed(failure))) => Ok(Reading::Failed(BTreeMap::from([(address.clone(), Report::new(failure).to_string())]))),
        }
    }
}

impl<'run, Address: Clone + Ord, E> Step<'run, Address, E> {
    fn new(scheduler: &'run Scheduler<'run, Address, E>, change: &'run Change<Address>, record: Record<Address>, request: Request<Address>, permit: Option<SemaphorePermit<'run>>) -> Self {
        scheduler.report(&change.address, Event::Started { request: request.id, resumed: record.open().is_some() });
        Self {
            change,
            request,
            record,
            scheduler,
            deadline: change.within.and_then(|within| Instant::now().checked_add(Duration::try_from(within).unwrap_or_default())),
            permit,
            #[cfg(feature = "suppliers")]
            calls: crate::supplier::Calls::default(),
        }
    }

    pub fn input<T: DeserializeOwned + JsonSchema>(&self, name: &str) -> Result<T, ChangeError<Address>> {
        let unusable = |source| self.refused(Fault::Unusable { name: name.to_owned(), source });
        self.change.inputs.get(name).is_none_or(|input| input.output == Output::of::<T>()).ok_or_else(|| unusable(Unusable::Type))?;
        let value = self.request.inputs.values.get(name).ok_or_else(|| unusable(Unusable::Missing))?;
        serde_path_to_error::deserialize(value).map_err(|source| self.refused(Fault::malformed(name, source)))
    }

    pub fn secret(&self, name: &str) -> Result<&SecretString, ChangeError<Address>> {
        self.request.inputs.secrets.get(name).ok_or_else(|| self.refused(Fault::Unusable { name: name.to_owned(), source: Unusable::Missing }))
    }

    #[must_use]
    pub fn current(&self) -> Option<&Outputs> { self.record.outputs() }

    pub fn receipt<T: DeserializeOwned>(&self) -> Result<Option<T>, ChangeError<Address>> { self.request.receipt().map_err(|source| self.refused(Fault::malformed("receipt", source))) }

    #[must_use]
    pub fn incomplete(&self) -> BTreeSet<&Address> { self.scheduler.incomplete(&self.change.after) }

    pub fn settle_part(&self, part: &Address, result: Result<Outputs, E>) {
        drop(self.scheduler.nodes.get(part).filter(|part| part.parent == Some(&self.change.address)).map(|part| part.settled.set(Mutex::new(Some(result)))));
    }

    pub async fn admit(&self) -> Result<Duration, ChangeError<Address>> {
        self.time_to_order()?;
        self.fence().await?;
        self.time_to_order()
    }

    pub fn remaining(&self) -> Result<Duration, ChangeError<Address>> { self.time_beyond(Pending::Underway) }

    fn time_beyond(&self, settled: Pending) -> Result<Duration, ChangeError<Address>> {
        (!self.scheduler.run.settles).ok_or_else(|| self.unfinished(settled))?;
        self.time_remaining()
    }

    pub(crate) fn time_remaining(&self) -> Result<Duration, ChangeError<Address>> {
        let remaining = self.deadline.map_or(Duration::MAX, |end| end.saturating_duration_since(Instant::now()));
        let is_sent = self.request.receipt.is_some() || self.request.outcome.is_some();
        let is_stopped = self.scheduler.run.stop.is_cancelled() || !is_sent && self.scheduler.is_draining();
        (!is_stopped).ok_or_else(|| self.unfinished(Pending::Stopped))?;
        (!remaining.is_zero()).ok_or_else(|| self.unfinished(Pending::Expired)).map(|()| remaining)
    }

    pub(crate) fn time_to_order(&self) -> Result<Duration, ChangeError<Address>> {
        (self.request.outcome.is_some() || !self.scheduler.is_draining()).ok_or_else(|| self.unfinished(Pending::Stopped))?;
        self.time_beyond(Pending::Unobserved)
    }

    fn time_to_wait(&self) -> Result<Duration, ChangeError<Address>> {
        (!self.scheduler.is_draining()).ok_or_else(|| self.unfinished(Pending::Stopped))?;
        self.remaining()
    }

    pub async fn pause(&mut self, wait: Duration) -> Result<(), ChangeError<Address>> {
        let wait = self.time_to_wait()?.min(wait);
        self.park(sleep(wait), Some(wait)).await
    }

    pub async fn idle<T>(&mut self, waiting: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        self.time_to_wait()?;
        self.park(waiting, None).await
    }

    async fn park<T>(&mut self, waiting: impl Future<Output = T>, retry_in: Option<Duration>) -> Result<T, ChangeError<Address>> {
        self.scheduler.report(&self.change.address, Event::Waiting { needs: BTreeMap::new(), retry_in });
        self.permit = None;
        let (waited, permit) = self.unless_drained(async { (waiting.await, self.scheduler.acquire_permit(self.change).await) }).await?;
        self.permit = Some(permit.ok_or_else(|| self.unfinished(Pending::Stopped))?);
        self.fence().await?;
        Ok(waited)
    }

    pub async fn bounded<T>(&self, work: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        self.time_remaining()?;
        tokio::select! {
            biased;
            worked = self.before_deadline(work) => worked,
            () = self.scheduler.run.stop.cancelled() => Err(self.unfinished(Pending::Stopped)),
        }
    }

    pub async fn unless_drained<T>(&self, preparing: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        let prepared = self.scheduler.until_drained(preparing);
        self.bounded(prepared).await?.ok_or_else(|| self.unfinished(Pending::Stopped))
    }

    pub(crate) async fn before_deadline<T>(&self, work: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        match self.deadline {
            Some(end) => timeout_at(end, work).await.map_err(|_| self.unfinished(Pending::Expired)),
            None => Ok(work.await),
        }
    }

    pub async fn submit(&mut self, receipt: &impl Serialize) -> Result<(), ChangeError<Address>> {
        match (&self.request.receipt, &self.request.outcome) {
            (_, Some(_)) => Err(self.refused(Fault::Stale)),
            (None, None) => self.commit(receipt).await,
            (Some(_), None) => self.write_receipt(receipt).await,
        }
    }

    pub(crate) async fn commit(&mut self, receipt: &impl Serialize) -> Result<(), ChangeError<Address>> {
        self.time_to_order()?;
        let (request, record) = (self.request.clone(), self.record.clone());
        self.write_receipt(receipt).await?;
        if let Err(stopped) = self.time_to_order() {
            (self.request, self.record) = (request, record);
            self.save().await?;
            return Err(stopped);
        }
        Ok(())
    }

    async fn write_receipt(&mut self, receipt: &impl Serialize) -> Result<(), ChangeError<Address>> {
        self.request.submit(receipt).map_err(|fault| self.refused(fault))?;
        self.record.place(self.request.clone());
        self.save().await
    }

    #[cfg(feature = "suppliers")]
    pub(crate) fn submitted(&self, object: Option<&str>) { self.scheduler.report(&self.change.address, Event::Submitted { object }); }

    async fn fence(&self) -> Result<(), ChangeError<Address>> {
        if let Some(records) = self.scheduler.run.records {
            self.bounded(records.admit_change()).await?.map_err(|source| self.refused(Fault::Unrecorded(source)))?;
        }
        self.time_remaining().map(drop)
    }

    pub(crate) async fn save(&self) -> Result<(), ChangeError<Address>> {
        let Some(records) = self.scheduler.records(self.change) else { return Ok(()) };
        records.write(&self.change.address, self.record.clone()).await.map_err(|source| self.refused(Fault::Unrecorded(source)))
    }

    async fn conclude(mut self, result: Result<Outputs, E>) -> Result<Outputs, E>
    where E: From<ChangeError<Address>> {
        self.permit = None;
        let outputs = self.accept(result?)?;
        if self.scheduler.records(self.change).is_some_and(|records| !self.is_recorded(records, &outputs)) {
            self.request.end(Ok(outputs.clone()));
            self.record.place(self.request.clone());
            self.save().await?;
        }
        Ok(outputs)
    }

    fn accept(&self, outputs: Outputs) -> Result<Outputs, ChangeError<Address>> {
        let rejection = self.request.outcome.as_ref().and_then(|outcome| outcome.result.as_ref().err());
        rejection.map_or(Ok(()), |reason| Err(self.refused(Fault::Rejected(reason.clone()))))?;
        #[cfg(feature = "suppliers")]
        self.calls.next.is_some().ok_or_else(|| self.unfinished(Pending::Underway))?;
        self.change.accept(outputs, Some(self.request.id))
    }

    fn is_recorded(&self, records: &dyn Ledger<Address>, outputs: &Outputs) -> bool {
        let Request { action, work, inputs, dependencies, references, scope, protected, receipt, .. } = &self.request;
        let is_same = |last: &Request<Address>| {
            (&last.work, &last.dependencies, &last.references, &last.scope, last.protected) == (work, dependencies, references, scope, *protected)
                && (last.inputs == *inputs || *action == Action::Check && self.change.inputs.is_empty())
                && last.outputs() == Some(outputs)
        };
        receipt.is_none()
            && !matches!(action, Action::Remove | Action::Run)
            && records.read(&self.change.address).is_some_and(|record| record.latest.is_none() && record.abandoned.len() == self.record.abandoned.len() && record.last().is_some_and(is_same))
    }

    pub(crate) fn unfinished(&self, pending: Pending) -> ChangeError<Address> { self.refused(Fault::Unfinished(pending)) }

    pub(crate) fn refused(&self, fault: Fault) -> ChangeError<Address> { self.change.refused(Some(self.request.id), fault) }
}

// --- [SCHEDULER]

enum Interruption<Address, E> {
    Failed(E),
    Withheld(BTreeMap<Address, Wait>),
}

impl<Address, E: StepError<Address>> Interruption<Address, E> {
    fn of(failure: E) -> Self { if failure.is_stopped() { Self::Withheld(BTreeMap::new()) } else { Self::Failed(failure) } }
}

impl<Address, E: StepError<Address>> From<ChangeError<Address>> for Interruption<Address, E> {
    fn from(error: ChangeError<Address>) -> Self { Self::of(error.into()) }
}

struct Node<'run, Address, E> {
    parent: Option<&'run Address>,
    outcome: SetOnce<Result<Outputs, Interruption<Address, E>>>,
    settled: SetOnce<Mutex<Option<Result<Outputs, E>>>>,
}

struct Scheduler<'run, Address, E> {
    run: &'run Run<'run, Address, E>,
    permits: BTreeMap<&'run Option<String>, Semaphore>,
    nodes: BTreeMap<&'run Address, Node<'run, Address, E>>,
}

impl<'run, Address: Clone + Ord, E> Scheduler<'run, Address, E> {
    fn new(run: &'run Run<'run, Address, E>, changes: &'run [Change<Address>]) -> Self {
        let permits = |scope: &Option<String>| Semaphore::new(run.limits.get(scope).unwrap_or(&run.limit).get().min(Semaphore::MAX_PERMITS));
        let node = |part_of: &'run Option<Address>| Node { parent: part_of.as_ref(), outcome: SetOnce::new(), settled: SetOnce::new() };
        Self { run, permits: changes.iter().map(|change| (&change.scope, permits(&change.scope))).collect(), nodes: changes.iter().map(|change| (&change.address, node(&change.part_of))).collect() }
    }

    fn report(&self, address: &Address, event: Event<'_, Address, E>) { self.run.events.map_or((), |events| events(address, event)) }

    fn is_draining(&self) -> bool { self.run.drain.as_ref().is_some_and(CancellationToken::is_cancelled) }

    fn records(&self, change: &Change<Address>) -> Option<&'run dyn Ledger<Address>> { self.run.records.filter(|_| change.recorded) }

    fn outcome(&self, address: &Address) -> Option<&Result<Outputs, Interruption<Address, E>>> { self.nodes.get(address)?.outcome.get() }

    fn incomplete<'change>(&self, earlier: impl IntoIterator<Item = &'change Address>) -> BTreeSet<&'change Address>
    where Address: 'change {
        earlier.into_iter().filter(|earlier| self.outcome(earlier).is_some_and(Result::is_err)).collect()
    }

    fn inputs(&self, change: &Change<Address>) -> Outputs {
        let supplied = change.inputs.iter().filter_map(|(name, input)| Some((name, &input.name, self.outcome(&input.producer)?.as_ref().ok()?)));
        let values = supplied.clone().filter_map(|(name, output, outputs)| Some((name.clone(), outputs.values.get(output)?.clone())));
        let secrets = supplied.filter_map(|(name, output, outputs)| Some((name.clone(), outputs.secrets.get(output)?.clone())));
        Outputs { values: values.collect(), secrets: secrets.collect() }
    }

    async fn perform<Work: Serialize>(
        &'run self,
        change: &'run Change<Address>,
        work: Work,
        apply: &impl AsyncFn(&mut Step<'_, Address, E>, Work) -> Result<Outputs, E>,
    ) -> Result<Outputs, Interruption<Address, E>>
    where
        E: StepError<Address>,
    {
        let settled = self.wait(change).await;
        let incomplete = self.incomplete(change.required().chain(change.part_of.iter().filter(|_| settled.is_none())));
        let needs = change.waits().into_iter().filter(|(address, _)| incomplete.contains(address)).collect();
        incomplete.is_empty().ok_or_else(|| Interruption::Withheld(self.issued(needs).into_iter().map(|(address, wait)| (address.clone(), wait)).collect()))?;
        let value = serde_json::to_value(&work).map_err(|source| change.refused(None, Fault::malformed("work", source)))?;
        let record = self.records(change).and_then(|records| records.read(&change.address)).unwrap_or_default();
        let planned = Request::planned(change, value, self.inputs(change), self.run.release);
        let concluded = match (record.admit(change, planned)?, settled) {
            (ControlFlow::Break(outputs), settled) => settled.transpose().map(|_| outputs),
            (ControlFlow::Continue(request), Some(result)) => Step::new(self, change, record, request, None).conclude(result).await,
            (ControlFlow::Continue(request), None) => {
                (record.open().is_some() || !change.recorded || !self.run.settles).ok_or_else(|| Interruption::Withheld(BTreeMap::new()))?;
                let permit = self.until_drained(self.acquire_permit(change)).await.flatten().ok_or_else(|| Interruption::Withheld(BTreeMap::new()))?;
                let mut step = Step::new(self, change, record, request, Some(permit));
                step.fence().await?;
                let result = apply(&mut step, work).await;
                step.conclude(result).await
            }
        };
        concluded.map_err(Interruption::of)
    }

    async fn wait(&self, change: &Change<Address>) -> Option<Result<Outputs, E>> {
        let earlier = change.required().chain(&change.after).collect::<BTreeSet<_>>();
        let part = change.part_of.as_ref().and_then(|address| Some((self.nodes.get(address)?, self.nodes.get(&change.address)?)));
        let is_settled = part.is_some_and(|(_, part)| part.settled.initialized());
        let is_awaited = |address: &Address| (earlier.contains(address) || !is_settled) && self.nodes.get(address).is_some_and(|node| !node.outcome.initialized());
        let needs = change.waits().into_iter().filter(|(address, _)| is_awaited(address)).collect::<BTreeMap<_, _>>();
        (!needs.is_empty()).then(|| self.report(&change.address, Event::Waiting { needs: self.issued(needs), retry_in: None }));
        join_all(earlier.iter().filter_map(|address| self.nodes.get(address)).map(|node| node.outcome.wait())).await;
        let (whole, part) = part?;
        tokio::select! {
            biased;
            settled = part.settled.wait() => settled.lock().await.take(),
            _ = whole.outcome.wait() => None,
        }
    }

    fn issued<'needs>(&'needs self, needs: BTreeMap<&'needs Address, Wait>) -> BTreeMap<&'needs Address, Wait> { issued(needs, |part| self.nodes.get(part)?.parent) }

    async fn until_drained<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            Some(()) = OptionFuture::from(self.run.drain.as_ref().map(CancellationToken::cancelled)) => None,
            done = work => Some(done),
        }
    }

    async fn acquire_permit(&self, change: &Change<Address>) -> Option<SemaphorePermit<'_>> {
        let scope = self.permits.get(&change.scope)?;
        let acquiring = async {
            match scope.try_acquire() {
                Ok(permit) => Some(permit),
                Err(TryAcquireError::Closed) => None,
                Err(TryAcquireError::NoPermits) => {
                    self.report(&change.address, Event::Waiting { needs: BTreeMap::new(), retry_in: None });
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

impl<Address: Clone + Debug + Display + Ord, Work: Serialize> Graph<Address, Work> {
    pub async fn execute<E: StepError<Address>>(self, run: &Run<'_, Address, E>, apply: impl AsyncFn(&mut Step<'_, Address, E>, Work) -> Result<Outputs, E>) -> Execution<Address, E> {
        let (changes, works): (Vec<Change<Address>>, Vec<Work>) = self.0.into_iter().map(|change| (Change { work: (), ..change }, change.work)).unzip();
        let scheduler = Scheduler::new(run, &changes);
        let performing = changes.iter().zip(works).map(async |(change, work)| {
            let outcome = scheduler.perform(change, work, &apply).await;
            let event = match &outcome {
                Ok(_) => Event::Completed,
                Err(Interruption::Failed(failure)) => Event::Failed(failure),
                Err(Interruption::Withheld(needs)) => Event::Withheld { needs },
            };
            scheduler.report(&change.address, event);
            drop(scheduler.nodes.get(&change.address).map(|node| node.outcome.set(outcome)));
        });
        join_all(performing).await;
        let ended = scheduler.nodes.into_iter().filter_map(|(address, node)| Some((address.clone(), node.outcome.into_inner()?)));
        let (completed, interrupted): (_, Vec<_>) = ended.partition_map(|(address, outcome)| match outcome {
            Ok(outputs) => Either::Left((address, outputs)),
            Err(interruption) => Either::Right((address, interruption)),
        });
        let (failed, withheld) = interrupted.into_iter().partition_map(|(address, interruption)| match interruption {
            Interruption::Failed(failure) => Either::Left((address, failure)),
            Interruption::Withheld(needs) => Either::Right((address, needs)),
        });
        Execution { completed, failed, withheld }
    }
}
