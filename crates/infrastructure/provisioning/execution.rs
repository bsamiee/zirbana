use core::error::Error;
use core::fmt::{self, Debug, Display};
use core::{num::NonZero, ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{BoxFuture, OptionFuture, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer, de::DeserializeOwned};
use serde_json::Value;
use serde_with::{SerializeAs, serde_as};
use tokio::sync::{Mutex, Semaphore, SemaphorePermit, SetOnce};
use tokio::time::{Instant, sleep, sleep_until};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::graph::{Action, Change, Graph};
use crate::record::{Record, Request};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OUTPUTS]

#[derive(Debug)]
pub struct Exposed;

impl SerializeAs<SecretString> for Exposed {
    fn serialize_as<S: Serializer>(secret: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(secret.expose_secret()) }
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outputs {
    pub values: BTreeMap<String, Value>,
    #[serde_as(serialize_as = "BTreeMap<_, Exposed>")]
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
    fn read(&self, address: &Address) -> Option<Record<Address>>;

    fn write<'write>(&'write self, address: &'write Address, record: Record<Address>) -> BoxFuture<'write, Result<(), Box<dyn Error + Send + Sync>>>;
}

#[cfg(feature = "state")]
impl<Address: zirbana_state::Address> Ledger<Address> for zirbana_state::Claim<Address, Record<Address>> {
    fn read(&self, address: &Address) -> Option<Record<Address>> { self.state().get(address).cloned() }

    fn write<'write>(&'write self, address: &'write Address, record: Record<Address>) -> BoxFuture<'write, Result<(), Box<dyn Error + Send + Sync>>> {
        Box::pin(async move { self.set(address.clone(), Some(record)).await.map_err(Into::into) })
    }
}

// --- [RUNS]

#[derive(Debug)]
pub enum Event<'event, Address, E> {
    Started { request: Uuid, resumed: bool },
    Submitted { object: Option<&'event str> },
    Completed(&'event Outputs),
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

#[derive(derive_more::Debug)]
#[debug(bound(Address: Debug))]
pub struct Step<'run, Address, E> {
    pub change: &'run Change<Address>,
    pub request: Request<Address>,
    pub(crate) record: Record<Address>,
    #[debug(skip)]
    scheduler: &'run Scheduler<'run, Address, E>,
    pub(crate) deadline: Option<Instant>,
    permit: Option<SemaphorePermit<'run>>,
    #[cfg(feature = "suppliers")]
    pub(crate) calls: crate::supplier::Calls,
}

impl<Address: Clone + Ord, E> Step<'_, Address, E> {
    pub fn input<T: DeserializeOwned>(&self, name: &str) -> Result<T, ChangeError<Address>> {
        Fault::decoded(name, self.request.inputs.values.get(name)).map_err(|fault| self.refused(fault))?.ok_or_else(|| self.missing(name))
    }

    pub fn secret(&self, name: &str) -> Result<&SecretString, ChangeError<Address>> { self.request.inputs.secrets.get(name).ok_or_else(|| self.missing(name)) }

    fn missing(&self, name: &str) -> ChangeError<Address> { self.refused(Fault::Unusable { name: name.to_owned(), source: None }) }

    #[must_use]
    pub fn incomplete(&self) -> BTreeSet<&Address> { self.scheduler.incomplete(&self.change.after) }

    pub fn earlier<T: DeserializeOwned>(&self, address: &Address, name: &str) -> Result<Option<T>, ChangeError<Address>> {
        let output = self.change.after.get(address).and_then(|earlier| self.scheduler.outcome(earlier)?.as_ref().ok()?.values.get(name));
        Fault::decoded(name, output).map_err(|fault| self.refused(fault))
    }

    pub fn settle_part(&self, part: &Address, result: Result<Outputs, E>) { drop(self.scheduler.nodes.get(part).map(|part| part.settled.set(Mutex::new(Some(result))))); }

    pub fn submitted(&self, object: Option<&str>) { self.scheduler.report(&self.change.address, Event::Submitted { object }); }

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
        self.idle(sleep(wait)).await
    }

    pub async fn idle<T>(&mut self, waiting: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        self.remaining()?;
        self.permit = None;
        let (waited, permit) = self.bounded(async { (waiting.await, self.scheduler.acquire_permit(self.change).await) }).await?;
        self.permit = permit;
        Ok(waited)
    }

    pub async fn bounded<T>(&self, work: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        self.time_remaining()?;
        let expired = OptionFuture::from(self.deadline.map(sleep_until));
        tokio::select! {
            biased;
            worked = work => Ok(worked),
            () = self.scheduler.run.stop.cancelled() => Err(self.unfinished(Pending::Stopped)),
            Some(()) = expired => Err(self.unfinished(Pending::Expired)),
        }
    }

    pub(crate) fn unfinished(&self, pending: Pending) -> ChangeError<Address> { self.refused(Fault::Unfinished(pending)) }

    pub(crate) fn refused(&self, fault: Fault) -> ChangeError<Address> { self.change.refused(Some(self.request.id), fault) }

    pub(crate) async fn save(&self) -> Result<(), ChangeError<Address>> {
        let writing = self.scheduler.records(self.change).map(|records| records.write(&self.change.address, self.record.clone()));
        OptionFuture::from(writing).await.unwrap_or(Ok(())).map_err(|source| self.refused(Fault::Unrecorded(source)))
    }

    #[must_use]
    pub fn standing(&self) -> Option<&Outputs> { self.record.outputs() }

    pub fn receipt<T: DeserializeOwned>(&self) -> Result<Option<T>, ChangeError<Address>> { self.request.receipt().map_err(|fault| self.refused(fault)) }

    pub async fn submit(&mut self, receipt: &impl Serialize) -> Result<(), ChangeError<Address>> {
        self.request.submit(receipt).map_err(|fault| self.refused(fault))?;
        self.record.latest = Some(self.request.clone());
        self.save().await
    }

    fn is_unchanged(&self, outputs: &Outputs) -> bool {
        let Request { action, work, inputs, dependencies, scope, protected, receipt, .. } = &self.request;
        let is_same = |held: &Request<Address>| {
            (&held.work, &held.dependencies, &held.scope, held.protected) == (work, dependencies, scope, *protected)
                && (self.change.inputs.is_empty() || held.inputs == *inputs)
                && matches!(&held.outcome, Some(Ok(standing)) if standing == outputs)
        };
        let recorded = || self.scheduler.records(self.change)?.read(&self.change.address);
        receipt.is_none()
            && *action != Action::Remove
            && recorded().is_some_and(|record| record.latest.is_none() && record.left.len() == self.record.left.len() && record.standing.as_ref().is_some_and(is_same))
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
        let needs = scheduler.incomplete(dependencies.iter().copied());
        (is_settled || needs.is_empty()).ok_or_else(|| Either::Right(needs.into_iter().cloned().collect()))?;
        let record = scheduler.records(change).and_then(|records| records.read(&change.address)).unwrap_or_default();
        if change.action == Action::Keep {
            return Ok(ControlFlow::Break(record.outputs().cloned().unwrap_or_default()));
        }
        let work = serde_json::to_value(work).map_err(|source| failed(change.refused(None, Fault::unusable("work", source))))?;
        let inputs = (!change.inputs.is_empty()).then(|| {
            let supplied = change.inputs.iter().filter_map(|(name, input)| Some((name, scheduler.outcome(&input.producer)?.as_ref().ok()?.get(&input.name)?)));
            let (values, secrets) = supplied.partition_map(|(name, held)| held.map_either_with(name.clone(), |name, value| (name, value.clone()), |name, secret| (name, secret.clone())));
            Outputs { values, secrets }
        });
        let matching = record.matching_request(change, &work, inputs.as_ref()).map_err(failed)?;
        let open = match matching {
            Some(Request { outcome: Some(Ok(outputs)), .. }) if !is_settled && change.action != Action::Check => return Ok(ControlFlow::Break(outputs.clone())),
            held => held.filter(|held| held.outcome.is_none()).cloned(),
        };
        let is_sent = is_settled || open.as_ref().is_some_and(|open| open.receipt.is_some());
        let permit = if is_settled { None } else { scheduler.acquire_permit(change).await };
        if !is_sent && (scheduler.run.stop.is_cancelled() || scheduler.run.settles && change.recorded) {
            return Err(Either::Right(BTreeSet::new()));
        }
        let request = match open {
            Some(open) => Request { release: open.release.or(scheduler.run.release), inputs: inputs.unwrap_or(open.inputs), protected: change.protected, ..open },
            None => Request {
                id: Uuid::new_v4(),
                at: Timestamp::now(),
                release: scheduler.run.release,
                action: change.action,
                work,
                inputs: inputs.unwrap_or_default(),
                dependencies: dependencies.into_iter().cloned().collect(),
                scope: change.scope.clone(),
                protected: change.protected,
                basis: change.basis,
                ..
            },
        };
        Ok(ControlFlow::Continue(Self {
            change,
            request,
            record,
            scheduler,
            deadline: change.within.and_then(|within| Instant::now().checked_add(Duration::try_from(within).unwrap_or_default())),
            permit,
            #[cfg(feature = "suppliers")]
            calls: crate::supplier::Calls::default(),
        }))
    }

    async fn conclude(mut self, result: Result<Outputs, E>) -> Result<Outputs, E> {
        self.permit = None;
        let result = result.and_then(|outputs| match self.change.outputs.keys().find(|name| outputs.get(name).is_none()) {
            Some(name) => Err(self.missing(name).into()),
            None => Ok(outputs),
        });
        match &result {
            _ if self.request.outcome.is_some() => (),
            Ok(outputs) if !self.is_unchanged(outputs) => self.settle(Ok(outputs.clone())).await?,
            Err(failure) if self.request.receipt.is_none() => drop(self.settle(Err(Report::new(failure).to_string())).await),
            _ => (),
        }
        result
    }
}

// --- [SCHEDULER]

struct Scheduler<'run, Address, E> {
    run: &'run Run<'run, Address, E>,
    permits: BTreeMap<&'run Option<String>, Semaphore>,
    nodes: BTreeMap<&'run Address, Node<Address, E>>,
}

struct Node<Address, E> {
    outcome: SetOnce<Result<Outputs, Either<E, BTreeSet<Address>>>>,
    settled: SetOnce<Mutex<Option<Result<Outputs, E>>>>,
}

impl<Address: Clone + Ord, E> Scheduler<'_, Address, E> {
    fn report(&self, address: &Address, event: Event<'_, Address, E>) { self.run.events.map_or((), |events| events(address, event)) }

    fn records(&self, change: &Change<Address>) -> Option<&dyn Ledger<Address>> { self.run.records.filter(|_| change.recorded) }

    fn outcome(&self, address: &Address) -> Option<&Result<Outputs, Either<E, BTreeSet<Address>>>> { self.nodes.get(address)?.outcome.get() }

    fn incomplete<'held>(&self, earlier: impl IntoIterator<Item = &'held Address>) -> BTreeSet<&'held Address>
    where Address: 'held {
        earlier.into_iter().filter(|earlier| self.outcome(earlier).is_some_and(Result::is_err)).collect()
    }

    async fn settled(&self, change: &Change<Address>) -> Option<Result<Outputs, E>> {
        let (whole, part) = (self.nodes.get(change.part_of.as_ref()?)?, self.nodes.get(&change.address)?);
        tokio::select! {
            biased;
            settled = part.settled.wait() => settled.lock().await.take(),
            _ = whole.outcome.wait() => None,
        }
    }

    async fn acquire_permit(&self, change: &Change<Address>) -> Option<SemaphorePermit<'_>> { self.permits.get(&change.scope)?.acquire().await.ok() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address: Clone, Work> Change<Address, Work> {
    pub(crate) fn refused(&self, request: Option<Uuid>, fault: Fault) -> ChangeError<Address> { ChangeError { address: self.address.clone(), request, fault } }
}

impl<Address: Clone + Debug + Display + Ord, Work: Serialize> Graph<Address, Work> {
    pub async fn execute<E: Error + From<ChangeError<Address>>>(self, run: &Run<'_, Address, E>, apply: impl AsyncFn(&mut Step<'_, Address, E>, Work) -> Result<Outputs, E>) -> Execution<Address, E> {
        let (changes, works): (Vec<Change<Address>>, Vec<Work>) = self.0.into_iter().map(|change| (Change { work: (), ..change }, change.work)).unzip();
        let capacity = |scope| run.limits.get(scope).unwrap_or(&run.limit).get().min(Semaphore::MAX_PERMITS);
        let scheduler = Scheduler {
            run,
            permits: changes.iter().map(|Change { scope, .. }| (scope, Semaphore::new(capacity(scope)))).collect(),
            nodes: changes.iter().map(|change| (&change.address, Node { outcome: SetOnce::new(), settled: SetOnce::new() })).collect(),
        };
        let executing = changes.iter().zip(works).map(async |(change, work)| {
            let dependencies = change.needs();
            let earlier = dependencies.iter().copied().filter(|needed| change.part_of.as_ref() != Some(*needed)).chain(&change.after);
            join_all(earlier.filter_map(|earlier| scheduler.nodes.get(earlier)).map(|node| node.outcome.wait())).await;
            let settled = scheduler.settled(change).await;
            let started = Step::begin(&scheduler, change, &work, dependencies, settled.is_some()).await;
            let outcome = match (started, settled) {
                (Ok(ControlFlow::Continue(mut step)), settled) => {
                    scheduler.report(&change.address, Event::Started { request: step.request.id, resumed: step.request.receipt.is_some() });
                    let result = match settled {
                        Some(settled) => settled,
                        None => apply(&mut step, work).await,
                    };
                    step.conclude(result).await.map_err(Either::Left)
                }
                (_, Some(Err(failure))) => Err(Either::Left(failure)),
                (Ok(ControlFlow::Break(outputs)), _) => Ok(outputs),
                (Err(incomplete), _) => Err(incomplete),
            };
            let event = match &outcome {
                Ok(outputs) => Event::Completed(outputs),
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
