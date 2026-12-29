use core::error::Error;
use core::fmt::{self, Debug, Display};
use core::{num::NonZero, ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{BoxFuture, OptionFuture, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer, de::DeserializeOwned};
use serde_json::Value;
use serde_with::{SerializeAs, serde_as};
use tokio::sync::{Mutex, Semaphore, SemaphorePermit, SetOnce, TryAcquireError};
use tokio::time::{Instant, sleep, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::graph::{Action, Change, Graph, Output, Reason};
use crate::record::{Record, Request};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OUTPUTS]

#[derive(Debug)]
pub struct Exposed;

impl SerializeAs<SecretString> for Exposed {
    fn serialize_as<S: Serializer>(secret: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(secret.expose_secret()) }
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Outputs {
    pub values: BTreeMap<String, Value>,
    #[serde_as(serialize_as = "BTreeMap<_, Exposed>")]
    #[schemars(with = "BTreeMap<String, String>")]
    pub secrets: BTreeMap<String, SecretString>,
}

impl Outputs {
    pub fn with(mut self, name: impl Into<String>, value: &impl Serialize) -> Result<Self, serde_json::Error> {
        self.values.insert(name.into(), serde_json::to_value(value)?);
        Ok(self)
    }

    #[must_use]
    pub fn with_secret(mut self, name: impl Into<String>, value: SecretString) -> Self {
        self.secrets.insert(name.into(), value);
        self
    }

    #[must_use]
    pub fn unusable<'output>(&'output self, declarations: &'output BTreeMap<String, Output>) -> Option<&'output str> {
        let missing = || declarations.iter().find_map(|(name, output)| self.get(name).is_none_or(|value| value.is_right() != matches!(output, Output::Secret)).then_some(name));
        self.secrets.keys().find(|name| self.values.contains_key(*name)).or_else(missing).map(String::as_str)
    }

    fn get(&self, name: &str) -> Option<Either<&Value, &SecretString>> { self.values.get(name).map(Either::Left).or_else(|| self.secrets.get(name).map(Either::Right)) }
}

impl PartialEq for Outputs {
    fn eq(&self, other: &Self) -> bool {
        let [own, others] = [self, other].map(|held| held.secrets.iter().map(|(name, secret)| (name, secret.expose_secret())));
        self.values == other.values && own.eq(others)
    }
}

// --- [ERRORS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Pending {
    #[display("the run stopped")]
    Stopped,
    #[display("its time limit passed")]
    Expired,
    #[display("nothing shows its result yet")]
    Unobserved,
    #[display("{_0}")]
    Awaiting(String),
}

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("changed after the plan was made")]
    Stale,
    #[error("has another order that may exist at its supplier. Finish or settle it first")]
    Open,
    #[error("is unfinished: {0}")]
    Unfinished(Pending),
    #[error("has an unknown outcome: {0}. Settle the request as absent, or name its object, before ordering again")]
    Unresolved(String),
    #[error("was rejected: {0}")]
    Rejected(String),
    #[error("could not record its progress")]
    Unrecorded(#[source] Box<dyn Error + Send + Sync>),
    #[error("has no usable `{name}`")]
    Unusable { name: String, source: Option<Box<dyn Error + Send + Sync>> },
}

impl Fault {
    fn missing(name: &str) -> Self { Self::Unusable { name: name.to_owned(), source: None } }

    pub(crate) fn unusable(name: &str, source: impl Into<Box<dyn Error + Send + Sync>>) -> Self { Self::Unusable { name: name.to_owned(), source: Some(source.into()) } }

    pub(crate) fn decoded<T: DeserializeOwned>(name: &str, value: Option<&Value>) -> Result<Option<T>, Self> {
        value.map(serde_path_to_error::deserialize).transpose().map_err(|source| Self::unusable(name, source))
    }
}

#[derive(Debug, derive_more::Display)]
#[display("{address} {fault}{}", request.map_or_else(String::new, |request| format!(" (request {request})")))]
pub struct ChangeError<Address> {
    pub address: Address,
    pub request: Option<Uuid>,
    pub fault: Fault,
}

impl<Address: Debug + Display> Error for ChangeError<Address> {
    fn source(&self) -> Option<&(dyn Error + 'static)> { self.fault.source() }
}

#[derive(Debug, thiserror::Error)]
pub enum Failure<Address, E> {
    #[error(transparent)]
    Change(#[from] ChangeError<Address>),
    #[error(transparent)]
    Effect(E),
}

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
    Waiting { needs: Vec<&'event Address>, retry_in: Option<Duration> },
    Submitted { object: Option<&'event str> },
    Completed,
    Failed(&'event E),
    Withheld { needs: &'event BTreeSet<Address> },
}

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every address")]
pub struct Run<'run, Address, E> {
    pub limit: NonZero<usize>,
    pub stop: CancellationToken,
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
    pub withheld: BTreeMap<Address, BTreeSet<Address>>,
}

// --- [STEPS]

pub struct Step<'run, Address, E> {
    pub mut(self) change: &'run Change<Address>,
    pub mut(crate) request: Request<Address>,
    pub(crate) record: Record<Address>,
    scheduler: &'run Scheduler<'run, Address, E>,
    pub(crate) deadline: Option<Instant>,
    permit: Option<SemaphorePermit<'run>>,
    #[cfg(feature = "suppliers")]
    pub(crate) calls: crate::supplier::Calls,
}

impl<Address: Debug, E> Debug for Step<'_, Address, E> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Step").field("address", &self.change.address).field("request", &self.request.id).field("deadline", &self.deadline).finish_non_exhaustive()
    }
}

impl<Address: Clone + Ord, E> Step<'_, Address, E> {
    pub fn input<T: DeserializeOwned + JsonSchema>(&self, name: &str) -> Result<T, ChangeError<Address>> {
        self.change.inputs.get(name).is_none_or(|input| input.output == Output::of::<T>()).ok_or_else(|| self.missing(name))?;
        Fault::decoded(name, self.request.inputs.values.get(name)).map_err(|fault| self.refused(fault))?.ok_or_else(|| self.missing(name))
    }

    pub fn secret(&self, name: &str) -> Result<&SecretString, ChangeError<Address>> { self.request.inputs.secrets.get(name).ok_or_else(|| self.missing(name)) }

    fn missing(&self, name: &str) -> ChangeError<Address> { self.refused(Fault::missing(name)) }

    #[must_use]
    pub fn incomplete(&self) -> BTreeSet<&Address> { self.scheduler.incomplete(&self.change.after) }

    pub fn earlier<T: DeserializeOwned>(&self, address: &Address, name: &str) -> Result<Option<T>, ChangeError<Address>> {
        let output = self.change.after.get(address).and_then(|earlier| self.scheduler.outcome(earlier)?.as_ref().ok()?.values.get(name));
        Fault::decoded(name, output).map_err(|fault| self.refused(fault))
    }

    pub fn settle_part(&self, part: &Address, result: Result<Outputs, E>) {
        drop(self.scheduler.nodes.get(part).filter(|part| part.parent == Some(&self.change.address)).map(|part| part.settled.set(Mutex::new(Some(result)))));
    }

    #[cfg(feature = "suppliers")]
    pub(crate) fn submitted(&self, object: Option<&str>) { self.scheduler.report(&self.change.address, Event::Submitted { object }); }

    pub fn remaining(&self) -> Result<Duration, ChangeError<Address>> {
        (!self.scheduler.run.settles).ok_or_else(|| self.unfinished(Pending::Unobserved))?;
        self.time_remaining()
    }

    fn time_remaining(&self) -> Result<Duration, ChangeError<Address>> {
        let remaining = self.deadline.map_or(Duration::MAX, |end| end.saturating_duration_since(Instant::now()));
        (!self.scheduler.run.stop.is_cancelled()).ok_or_else(|| self.unfinished(Pending::Stopped))?;
        (!remaining.is_zero()).ok_or_else(|| self.unfinished(Pending::Expired)).map(|()| remaining)
    }

    pub async fn pause(&mut self, wait: Duration) -> Result<(), ChangeError<Address>> {
        let wait = self.remaining()?.min(wait);
        self.park(sleep(wait), Some(wait)).await
    }

    pub async fn idle<T>(&mut self, waiting: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        self.remaining()?;
        self.park(waiting, None).await
    }

    async fn park<T>(&mut self, waiting: impl Future<Output = T>, retry_in: Option<Duration>) -> Result<T, ChangeError<Address>> {
        self.scheduler.report(&self.change.address, Event::Waiting { needs: Vec::new(), retry_in });
        self.permit = None;
        let (waited, permit) = self.bounded(async { (waiting.await, self.scheduler.acquire_permit(self.change).await) }).await?;
        self.permit = Some(permit.ok_or_else(|| self.unfinished(Pending::Stopped))?);
        self.admit().await?;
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

    pub(crate) async fn before_deadline<T>(&self, work: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        match self.deadline {
            Some(end) => timeout_at(end, work).await.map_err(|_| self.unfinished(Pending::Expired)),
            None => Ok(work.await),
        }
    }

    pub(crate) fn unfinished(&self, pending: Pending) -> ChangeError<Address> { self.refused(Fault::Unfinished(pending)) }

    pub(crate) fn refused(&self, fault: Fault) -> ChangeError<Address> { self.change.refused(Some(self.request.id), fault) }

    pub(crate) async fn admit(&self) -> Result<(), ChangeError<Address>> {
        if let Some(records) = self.scheduler.run.records {
            self.bounded(records.admit_change()).await?.map_err(|source| self.refused(Fault::Unrecorded(source)))?;
        }
        self.time_remaining().map(drop)
    }

    pub(crate) async fn save(&self) -> Result<(), ChangeError<Address>> {
        let writing = self.scheduler.records(self.change).map(|records| records.write(&self.change.address, self.record.clone()));
        OptionFuture::from(writing).await.unwrap_or(Ok(())).map_err(|source| self.refused(Fault::Unrecorded(source)))
    }

    #[must_use]
    pub fn standing(&self) -> Option<&Outputs> { self.record.outputs() }

    pub fn receipt<T: DeserializeOwned>(&self) -> Result<Option<T>, ChangeError<Address>> { self.request.receipt().map_err(|fault| self.refused(fault)) }

    pub async fn submit(&mut self, receipt: &impl Serialize) -> Result<(), ChangeError<Address>> {
        self.request.outcome.is_none().ok_or_else(|| self.refused(Fault::Stale))?;
        self.request.submit(receipt).map_err(|fault| self.refused(fault))?;
        self.record.latest = Some(self.request.clone());
        self.save().await
    }

    fn is_unchanged(&self, outputs: &Outputs) -> bool {
        let Request { action, work, inputs, dependencies, scope, protected, receipt, .. } = &self.request;
        let is_same = |held: &Request<Address>| {
            (&held.work, &held.dependencies, &held.scope, held.protected) == (work, dependencies, scope, *protected)
                && (held.inputs == *inputs || *action == Action::Check && self.change.inputs.is_empty())
                && matches!(&held.outcome, Some(Ok(standing)) if standing == outputs)
        };
        let recorded = || self.scheduler.records(self.change)?.read(&self.change.address);
        receipt.is_none()
            && !matches!(action, Action::Remove | Action::Run)
            && recorded().is_some_and(|record| record.latest.is_none() && record.left.len() == self.record.left.len() && record.current().is_some_and(is_same))
    }

    pub(crate) async fn settle(&mut self, outcome: Result<Outputs, String>) -> Result<(), ChangeError<Address>> {
        self.request.settle(outcome);
        self.record.close(self.request.clone());
        self.save().await
    }
}

impl<'run, Address: Clone + Ord, E: Error + From<ChangeError<Address>>> Step<'run, Address, E> {
    async fn begin(
        scheduler: &'run Scheduler<'run, Address, E>,
        change: &'run Change<Address>,
        work: &impl Serialize,
        dependencies: BTreeSet<&Address>,
        is_settled: bool,
    ) -> Result<ControlFlow<Outputs, Self>, Either<E, BTreeSet<Address>>> {
        let failed = |error: ChangeError<Address>| Either::<E, _>::Left(error.into());
        let needs = scheduler.incomplete(dependencies.iter().copied().chain(change.part_of.iter().filter(|_| !is_settled)));
        needs.is_empty().ok_or_else(|| Either::Right(needs.into_iter().cloned().collect()))?;
        let record = scheduler.records(change).and_then(|records| records.read(&change.address)).unwrap_or_default();
        if change.action == Action::Keep {
            if let Some(open) = record.open() {
                return Err(failed(change.refused(Some(open.id), Fault::Open)));
            }
            let basis = record.basis();
            (basis == change.basis).ok_or_else(|| failed(change.refused(basis, Fault::Stale)))?;
            let outputs = record.standing.and_then(|request| request.outcome?.ok()).unwrap_or_default();
            return change.accept(outputs, basis).map(ControlFlow::Break).map_err(failed);
        }
        let work = serde_json::to_value(work).map_err(|source| failed(change.refused(None, Fault::unusable("work", source))))?;
        let inputs = scheduler.inputs(change).map_err(Either::Right)?;
        let dependencies = dependencies.into_iter().chain(&change.part_of).cloned().collect::<BTreeSet<_>>();
        let open = record.open();
        let resuming = change.reason == Reason::Unfinished && open.is_some();
        let detached = resuming && dependencies.is_empty();
        let intended = open.filter(|held| held.receipt.is_some() && scheduler.run.release.is_some_and(|release| held.release == Some(release)));
        let matches = |held: &Request<Address>| {
            let attaching = held.dependencies.is_empty() && (resuming || intended.is_some_and(|request| request.id == held.id));
            held.matches(change, &work) && (detached || held.inputs == inputs && (held.dependencies == dependencies || attaching))
        };
        if let Some(held) = open {
            matches(held).ok_or_else(|| failed(change.refused(Some(held.id), Fault::Open)))?;
        } else if change.action != Action::Check
            && let Some(held) = record.current()
            && let Some(Ok(outputs)) = &held.outcome
            && held.protected == change.protected
            && matches(held)
        {
            return change.accept(outputs.clone(), Some(held.id)).map(ControlFlow::Break).map_err(failed);
        }
        (record.basis() == change.basis).ok_or_else(|| failed(change.refused(record.basis(), Fault::Stale)))?;
        let permit = match open {
            _ if is_settled => None,
            held if scheduler.run.settles && change.recorded && held.is_none_or(|request| request.receipt.is_none()) => return Err(Either::Right(BTreeSet::new())),
            _ => Some(scheduler.acquire_permit(change).await.ok_or_else(|| Either::Right(BTreeSet::new()))?),
        };
        let resumed = open.is_some();
        let request = match open.cloned() {
            Some(open) if detached => open,
            Some(open) => Request { release: open.release.or(scheduler.run.release), inputs, dependencies, protected: change.protected, ..open },
            None => Request {
                id: Uuid::new_v4(),
                at: Timestamp::now(),
                release: scheduler.run.release,
                action: change.action,
                work,
                inputs,
                dependencies,
                scope: change.scope.clone(),
                protected: change.protected,
                basis: change.basis,
                ..
            },
        };
        scheduler.report(&change.address, Event::Started { request: request.id, resumed });
        let step = Self {
            change,
            request,
            record,
            scheduler,
            deadline: change.within.and_then(|within| Instant::now().checked_add(Duration::try_from(within).unwrap_or_default())),
            permit,
            #[cfg(feature = "suppliers")]
            calls: crate::supplier::Calls::default(),
        };
        if !is_settled {
            step.admit().await.map_err(failed)?;
        }
        Ok(ControlFlow::Continue(step))
    }

    async fn conclude(mut self, result: Result<Outputs, E>) -> Result<Outputs, E> {
        self.permit = None;
        let result = result.and_then(|outputs| {
            if let Some(Err(reason)) = &self.request.outcome {
                return Err(self.refused(Fault::Rejected(reason.clone())).into());
            }
            #[cfg(feature = "suppliers")]
            self.calls.next.is_some().ok_or_else(|| self.unfinished(Pending::Unobserved))?;
            self.change.accept(outputs, Some(self.request.id)).map_err(Into::into)
        });
        if let Ok(outputs) = &result
            && self.scheduler.records(self.change).is_some()
            && !self.is_unchanged(outputs)
        {
            self.settle(Ok(outputs.clone())).await?;
        }
        result
    }
}

// --- [SCHEDULER]

struct Scheduler<'run, Address, E> {
    run: &'run Run<'run, Address, E>,
    permits: BTreeMap<&'run Option<String>, Semaphore>,
    nodes: BTreeMap<&'run Address, Node<'run, Address, E>>,
}

struct Node<'run, Address, E> {
    parent: Option<&'run Address>,
    outcome: SetOnce<Result<Outputs, Either<E, BTreeSet<Address>>>>,
    settled: SetOnce<Mutex<Option<Result<Outputs, E>>>>,
}

impl<Address: Clone + Ord, E> Scheduler<'_, Address, E> {
    fn report(&self, address: &Address, event: Event<'_, Address, E>) { self.run.events.map_or((), |events| events(address, event)) }

    fn records(&self, change: &Change<Address>) -> Option<&dyn Ledger<Address>> { self.run.records.filter(|_| change.recorded) }

    fn outcome(&self, address: &Address) -> Option<&Result<Outputs, Either<E, BTreeSet<Address>>>> { self.nodes.get(address)?.outcome.get() }

    fn inputs(&self, change: &Change<Address>) -> Result<Outputs, BTreeSet<Address>> {
        let supplied = change.inputs.iter().map(|(name, input)| {
            let value = self.outcome(&input.producer).and_then(|outcome| outcome.as_ref().ok()).and_then(|outputs| outputs.get(&input.name));
            value.map(|value| (name, value)).ok_or_else(|| BTreeSet::from([input.producer.clone()]))
        });
        let (values, secrets) =
            supplied.process_results(|inputs| inputs.partition_map(|(name, held)| held.map_either_with(name.clone(), |name, value| (name, value.clone()), |name, secret| (name, secret.clone()))))?;
        Ok(Outputs { values, secrets })
    }

    fn incomplete<'held>(&self, earlier: impl IntoIterator<Item = &'held Address>) -> BTreeSet<&'held Address>
    where Address: 'held {
        earlier.into_iter().filter(|earlier| self.outcome(earlier).is_some_and(Result::is_err)).collect()
    }

    async fn wait(&self, change: &Change<Address>, required: &BTreeSet<&Address>) -> Option<Result<Outputs, E>> {
        let parent = change.part_of.as_ref().and_then(|address| Some((address, self.nodes.get(address)?, self.nodes.get(&change.address)?)));
        let earlier = required.iter().copied().merge(&change.after).dedup();
        let (mut needs, waiting): (Vec<_>, Vec<_>) = earlier
            .filter_map(|address| {
                let node = self.nodes.get(address)?;
                (!node.outcome.initialized()).then(|| (address, node.outcome.wait()))
            })
            .unzip();
        needs.extend(
            parent
                .and_then(|(address, whole, part)| (!whole.outcome.initialized() && !part.settled.initialized() && !required.contains(address) && !change.after.contains(address)).then_some(address)),
        );
        (!needs.is_empty()).then(|| self.report(&change.address, Event::Waiting { needs, retry_in: None }));
        join_all(waiting).await;
        let (_, whole, part) = parent?;
        tokio::select! {
            biased;
            settled = part.settled.wait() => settled.lock().await.take(),
            _ = whole.outcome.wait() => None,
        }
    }

    async fn acquire_permit(&self, change: &Change<Address>) -> Option<SemaphorePermit<'_>> {
        let scope = self.permits.get(&change.scope)?;
        let acquiring = async {
            match scope.try_acquire() {
                Ok(permit) => Some(permit),
                Err(TryAcquireError::Closed) => None,
                Err(TryAcquireError::NoPermits) => {
                    self.report(&change.address, Event::Waiting { needs: Vec::new(), retry_in: None });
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

impl<Address: Clone, Work> Change<Address, Work> {
    pub(crate) fn refused(&self, request: Option<Uuid>, fault: Fault) -> ChangeError<Address> { ChangeError { address: self.address.clone(), request, fault } }

    fn accept(&self, outputs: Outputs, request: Option<Uuid>) -> Result<Outputs, ChangeError<Address>> {
        match outputs.unusable(&self.outputs) {
            Some(name) => Err(self.refused(request, Fault::missing(name))),
            None => Ok(outputs),
        }
    }
}

impl<Address: Clone + Debug + Display + Ord, Work: Serialize> Graph<Address, Work> {
    pub async fn execute<E: Error + From<ChangeError<Address>>>(self, run: &Run<'_, Address, E>, apply: impl AsyncFn(&mut Step<'_, Address, E>, Work) -> Result<Outputs, E>) -> Execution<Address, E> {
        let (changes, works): (Vec<Change<Address>>, Vec<Work>) = self.0.into_iter().map(|change| (Change { work: (), ..change }, change.work)).unzip();
        let mut permits = BTreeMap::new();
        let nodes = changes
            .iter()
            .map(|Change { address, scope, part_of, .. }| {
                permits.entry(scope).or_insert_with(|| Semaphore::new(run.limits.get(scope).unwrap_or(&run.limit).get().min(Semaphore::MAX_PERMITS)));
                (address, Node { parent: part_of.as_ref(), outcome: SetOnce::new(), settled: SetOnce::new() })
            })
            .collect();
        let scheduler = Scheduler { run, permits, nodes };
        let executing = changes.iter().zip(works).map(async |(change, work)| {
            let dependencies = change.required().collect();
            let settled = scheduler.wait(change, &dependencies).await;
            let started = Step::begin(&scheduler, change, &work, dependencies, settled.is_some()).await;
            let outcome = match (started, settled) {
                (Ok(ControlFlow::Continue(mut step)), settled) => {
                    let result = match settled {
                        Some(settled) => settled,
                        None => apply(&mut step, work).await,
                    };
                    step.conclude(result).await.map_err(Either::Left)
                }
                (Err(incomplete), _) => Err(incomplete),
                (Ok(ControlFlow::Break(_)), Some(Err(failure))) => Err(Either::Left(failure)),
                (Ok(ControlFlow::Break(outputs)), _) => Ok(outputs),
            };
            let event = match &outcome {
                Ok(_) => Event::Completed,
                Err(Either::Left(failure)) => Event::Failed(failure),
                Err(Either::Right(needs)) => Event::Withheld { needs },
            };
            scheduler.report(&change.address, event);
            drop(scheduler.nodes.get(&change.address).map(|node| node.outcome.set(outcome)));
        });
        join_all(executing).await;
        let ended = scheduler.nodes.into_iter().filter_map(|(address, node)| Some((address.clone(), node.outcome.into_inner()?)));
        let (incomplete, completed): (Vec<_>, _) =
            ended.partition_map(|(address, outcome)| Either::from(outcome).map_either_with(address, |at, incomplete| (at, incomplete), |at, outputs| (at, outputs)));
        let (failed, withheld) = incomplete.into_iter().partition_map(|(address, incomplete)| incomplete.map_either_with(address, |at, failure| (at, failure), |at, needs| (at, needs)));
        Execution { completed, failed, withheld }
    }
}
