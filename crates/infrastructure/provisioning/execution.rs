use core::error::Error;
use core::fmt::{self, Debug, Display};
use core::num::NonZero;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{BoxFuture, OptionFuture, join_all};
use itertools::{Either, Itertools};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use serde_with::{SerializeAs, serde_as};
use tokio::sync::{Semaphore, SemaphorePermit, SetOnce, mpsc};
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
        let is_same = |(name, secret): (&String, &SecretString)| other.secrets.get(name).is_some_and(|held| held.expose_secret() == secret.expose_secret());
        self.values == other.values && self.secrets.len() == other.secrets.len() && self.secrets.iter().all(is_same)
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

pub trait Records<Address, E>: Ledger<Address> {
    fn reason(&self, failure: &E) -> String;
}

impl<Address, E: Error, L: Ledger<Address>> Records<Address, E> for L {
    fn reason(&self, failure: &E) -> String { std::error::Report::new(failure).to_string() }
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
    pub records: Option<&'run dyn Records<Address, E>> = None,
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

struct Scheduler<'run, Address, E> {
    run: &'run Run<'run, Address, E>,
    places: BTreeMap<&'run Option<String>, Semaphore>,
    finished: BTreeMap<&'run Address, SetOnce<Result<Outputs, Either<E, BTreeSet<Address>>>>>,
    parts: BTreeMap<&'run Address, Option<mpsc::Sender<Result<Outputs, E>>>>,
}

#[derive(derive_more::Debug)]
#[debug(bound(Address: Debug))]
pub struct Step<'run, Address, E> {
    pub change: &'run Change<Address>,
    pub request: Request<Address>,
    pub(crate) standing: Option<Request<Address>>,
    #[debug(skip)]
    scheduler: &'run Scheduler<'run, Address, E>,
    pub(crate) deadline: Option<Instant>,
    permit: Option<SemaphorePermit<'run>>,
    #[cfg(feature = "suppliers")]
    pub(crate) calls: crate::supplier::Calls,
}

impl<Address: Clone + Ord, E> Step<'_, Address, E> {
    pub fn input<T: DeserializeOwned>(&self, name: &str) -> Result<T, ChangeError<Address>> { self.decoded(name, self.request.inputs.values.get(name))?.ok_or_else(|| self.missing(name)) }

    pub fn secret(&self, name: &str) -> Result<&SecretString, ChangeError<Address>> { self.request.inputs.secrets.get(name).ok_or_else(|| self.missing(name)) }

    pub(crate) fn decoded<T: DeserializeOwned>(&self, name: &str, value: Option<&Value>) -> Result<Option<T>, ChangeError<Address>> {
        value.map(serde_path_to_error::deserialize).transpose().map_err(|source| self.refused(Fault::unusable(name, source)))
    }

    fn missing(&self, name: &str) -> ChangeError<Address> { self.refused(Fault::Unusable { name: name.to_owned(), source: None }) }

    #[must_use]
    pub fn incomplete(&self) -> BTreeSet<&Address> { self.scheduler.incomplete(&self.change.after) }

    pub fn earlier<T: DeserializeOwned>(&self, address: &Address, name: &str) -> Result<Option<T>, ChangeError<Address>> {
        let finished = self.scheduler.finished.get(address).filter(|_| self.change.after.contains(address)).and_then(SetOnce::get);
        self.decoded(name, finished.and_then(|outcome| outcome.as_ref().ok()?.values.get(name)))
    }

    pub fn settle_part(&self, part: &Address, result: Result<Outputs, E>) { drop(self.scheduler.parts.get(part).and_then(Option::as_ref).map(|part| part.try_send(result))); }

    pub fn submitted(&self, object: Option<&str>) { self.scheduler.report(&self.change.address, Event::Submitted { object }); }

    pub fn remaining(&self) -> Result<Duration, ChangeError<Address>> {
        (!self.scheduler.run.settles).ok_or_else(|| self.unfinished(Pending::Unobserved))?;
        self.left()
    }

    fn left(&self) -> Result<Duration, ChangeError<Address>> {
        let left = self.deadline.map_or(Duration::MAX, |end| end.saturating_duration_since(Instant::now()));
        match (self.scheduler.run.stop.is_cancelled(), left) {
            (true, _) => Err(self.unfinished(Pending::Stopped)),
            (false, Duration::ZERO) => Err(self.unfinished(Pending::Expired)),
            (false, left) => Ok(left),
        }
    }

    pub async fn pause(&mut self, wait: Duration) -> Result<(), ChangeError<Address>> {
        let wait = self.remaining()?.min(wait);
        self.idle(sleep(wait)).await
    }

    pub async fn idle<T>(&mut self, waiting: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        self.remaining()?;
        self.permit = None;
        let (waited, permit) = self.bounded(async { (waiting.await, self.scheduler.place(self.change).await) }).await?;
        self.permit = permit;
        Ok(waited)
    }

    pub async fn bounded<T>(&self, work: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        self.left()?;
        let expired = OptionFuture::from(self.deadline.map(sleep_until));
        tokio::select! {
            biased;
            worked = work => Ok(worked),
            () = self.scheduler.run.stop.cancelled() => Err(self.unfinished(Pending::Stopped)),
            Some(()) = expired => Err(self.unfinished(Pending::Expired)),
        }
    }

    pub(crate) fn unfinished(&self, pending: Pending) -> ChangeError<Address> { self.refused(Fault::Unfinished(pending)) }

    pub(crate) fn refused(&self, fault: Fault) -> ChangeError<Address> { ChangeError { address: self.change.address.clone(), request: Some(self.request.id), fault } }

    async fn save(&self, record: Record<Address>) -> Result<(), ChangeError<Address>> {
        match self.scheduler.records(self.change) {
            Some(records) => records.write(&self.change.address, record).await.map_err(|source| self.refused(Fault::Unrecorded(source))),
            None => Ok(()),
        }
    }

    #[must_use]
    pub fn standing(&self) -> Option<&Outputs> { self.standing.as_ref()?.outcome.as_ref()?.as_ref().ok() }

    pub fn receipt<T: DeserializeOwned>(&self) -> Result<Option<T>, ChangeError<Address>> { self.decoded("receipt", self.request.receipt.as_ref()) }

    pub async fn submit(&mut self, receipt: &impl Serialize) -> Result<(), ChangeError<Address>> {
        self.request.receipt = Some(serde_json::to_value(receipt).map_err(|source| self.refused(Fault::unusable("receipt", source)))?);
        self.save(Record { standing: self.standing.clone(), latest: Some(self.request.clone()) }).await
    }

    fn is_unchanged(&self, outputs: &Outputs) -> bool {
        let Request { action, work, inputs, dependencies, scope, protected, receipt, .. } = &self.request;
        let is_same = |held: &Request<Address>| {
            (&held.work, &held.dependencies, &held.scope, held.protected) == (work, dependencies, scope, *protected)
                && (self.change.inputs.is_empty() || held.inputs == *inputs)
                && matches!(&held.outcome, Some(Ok(standing)) if standing == outputs)
        };
        let recorded = || self.scheduler.records(self.change)?.read(&self.change.address);
        receipt.is_none() && *action != Action::Remove && recorded().is_some_and(|record| record.latest.is_none() && record.standing.as_ref().is_some_and(is_same))
    }

    pub(crate) async fn settle(&mut self, outcome: Result<Outputs, String>, stands: bool) -> Result<(), ChangeError<Address>> {
        let is_removed = outcome.is_ok() && !stands;
        self.request.settle(outcome);
        let request = self.request.clone();
        let earlier = self.standing.as_ref().filter(|_| !is_removed);
        let record = if stands { Record { standing: Some(request), latest: None } } else { Record { standing: earlier.cloned(), latest: Some(request) } };
        self.save(record).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address: Clone + Debug + Display + Ord, Work: Serialize> Graph<Address, Work> {
    pub async fn execute<E: From<ChangeError<Address>>>(self, run: &Run<'_, Address, E>, apply: impl AsyncFn(&mut Step<'_, Address, E>, Work) -> Result<Outputs, E>) -> Execution<Address, E> {
        let split = |change: Change<Address, Work>| {
            let work = change.work;
            (Change { work: (), ..change }, work)
        };
        let (changes, works): (Vec<Change<Address>>, Vec<Work>) = self.0.into_iter().map(split).unzip();
        let places = |scope| Semaphore::new(run.limits.get(scope).unwrap_or(&run.limit).get().min(Semaphore::MAX_PERMITS));
        let (parts, settling): (_, Vec<_>) = changes
            .iter()
            .map(|change| {
                let (settle, settled) = change.part_of.as_ref().map(|_| mpsc::channel(1)).unzip();
                ((&change.address, settle), settled)
            })
            .unzip();
        let scheduler = Scheduler {
            run,
            places: changes.iter().map(|Change { scope, .. }| (scope, places(scope))).collect(),
            finished: changes.iter().map(|change| (&change.address, SetOnce::new())).collect(),
            parts,
        };
        let perform = async |change: &Change<Address>, work: Work, part| {
            let earlier = change.needs().into_iter().filter(|needed| change.part_of.as_ref() != Some(*needed)).chain(&change.after);
            join_all(earlier.filter_map(|earlier| scheduler.finished.get(earlier)).map(SetOnce::wait)).await;
            let settled = scheduler.settled(change, part).await;
            let needs = scheduler.incomplete(change.needs());
            (settled.is_some() || needs.is_empty()).ok_or_else(|| Either::Right(needs.into_iter().cloned().collect::<BTreeSet<_>>()))?;
            let mut step = match scheduler.prepare(change, &work, settled.is_some()).await {
                Ok(ControlFlow::Continue(step)) => step,
                Ok(ControlFlow::Break(held)) => return settled.transpose().map_err(Either::Left).and_then(|_| held.ok_or_else(|| Either::Right(BTreeSet::new()))),
                Err(error) => return Err(Either::Left(settled.and_then(Result::err).unwrap_or_else(|| error.into()))),
            };
            scheduler.report(&change.address, Event::Started { request: step.request.id, resumed: step.request.receipt.is_some() });
            let result = match settled {
                Some(settled) => settled,
                None => apply(&mut step, work).await,
            };
            step.conclude(result).await.map_err(Either::Left)
        };
        let executing = changes.iter().zip(works).zip(settling).map(async |((change, work), part)| {
            let outcome = perform(change, work, part).await;
            let event = match &outcome {
                Ok(outputs) => Event::Completed(outputs),
                Err(Either::Left(failure)) => Event::Failed(failure),
                Err(Either::Right(needs)) => Event::Withheld { needs },
            };
            scheduler.report(&change.address, event);
            drop(scheduler.finished.get(&change.address).map(|finished| finished.set(outcome)));
        });
        join_all(executing).await;
        let finished = scheduler.finished.into_iter().filter_map(|(address, finished)| Some((address.clone(), finished.into_inner()?)));
        let (completed, incomplete): (_, Vec<_>) = finished.partition_map(|(address, outcome)| match outcome {
            Ok(outputs) => Either::Left((address, outputs)),
            Err(incomplete) => Either::Right(incomplete.map_either_with(address, |address, failure| (address, failure), |address, needs| (address, needs))),
        });
        let (failed, withheld) = incomplete.into_iter().partition_map(core::convert::identity);
        Execution { completed, failed, withheld }
    }
}

impl<Address: Clone + Ord, E> Scheduler<'_, Address, E> {
    fn report(&self, address: &Address, event: Event<'_, Address, E>) { self.run.events.map_or((), |events| events(address, event)) }

    fn records(&self, change: &Change<Address>) -> Option<&dyn Records<Address, E>> { self.run.records.filter(|_| change.recorded) }

    fn incomplete<'held>(&self, earlier: impl IntoIterator<Item = &'held Address>) -> BTreeSet<&'held Address>
    where Address: 'held {
        earlier.into_iter().filter(|earlier| self.finished.get(*earlier).and_then(SetOnce::get).is_some_and(Result::is_err)).collect()
    }

    async fn settled(&self, change: &Change<Address>, part: Option<mpsc::Receiver<Result<Outputs, E>>>) -> Option<Result<Outputs, E>> {
        let (mut part, ended) = part.zip(self.finished.get(change.part_of.as_ref()?))?;
        tokio::select! {
            biased;
            settled = part.recv() => settled,
            _ = ended.wait() => part.try_recv().ok(),
        }
    }

    async fn place(&self, change: &Change<Address>) -> Option<SemaphorePermit<'_>> { self.places.get(&change.scope)?.acquire().await.ok() }

    async fn prepare<'step>(
        &'step self,
        change: &'step Change<Address>,
        work: &impl Serialize,
        is_settled: bool,
    ) -> Result<ControlFlow<Option<Outputs>, Step<'step, Address, E>>, ChangeError<Address>> {
        let refused = |(request, fault)| ChangeError { address: change.address.clone(), request, fault };
        let record = self.records(change).and_then(|records| records.read(&change.address)).unwrap_or_default();
        if change.action == Action::Keep {
            let outputs = record.standing.and_then(|standing| standing.outcome?.ok());
            return Ok(ControlFlow::Break(Some(outputs.unwrap_or_default())));
        }
        let work = serde_json::to_value(work).map_err(|source| refused((None, Fault::unusable("work", source))))?;
        let supplied = change.inputs.iter().filter_map(|(name, input)| Some((name.clone(), self.finished.get(&input.producer)?.get()?.as_ref().ok()?.get(&input.name)?)));
        let (values, secrets) = supplied.partition_map(|(name, supplied)| match supplied {
            Either::Left(value) => Either::Left((name, value.clone())),
            Either::Right(secret) => Either::Right((name, secret.clone())),
        });
        let inputs = Outputs { values, secrets };
        let held = record.answer(change, &work, Some(&inputs)).map_err(refused)?;
        let applied = held.filter(|_| !is_settled && change.action != Action::Check).and_then(|held| held.outcome.as_ref()?.as_ref().ok());
        if let Some(outputs) = applied {
            return Ok(ControlFlow::Break(Some(outputs.clone())));
        }
        let open = held.filter(|held| held.outcome.is_none()).cloned();
        let is_sent = is_settled || open.as_ref().is_some_and(|open| open.receipt.is_some());
        let permit = if is_settled { None } else { self.place(change).await };
        if !is_sent && (self.run.stop.is_cancelled() || self.run.settles && change.recorded) {
            return Ok(ControlFlow::Break(None));
        }
        let request = match open {
            Some(open) => Request { inputs: if change.inputs.is_empty() { open.inputs } else { inputs }, protected: change.protected, ..open },
            None => Request {
                inputs,
                dependencies: change.needs().into_iter().cloned().collect(),
                scope: change.scope.clone(),
                protected: change.protected,
                ..Request::<Address>::opened(change.action, work, change.basis)
            },
        };
        Ok(ControlFlow::Continue(Step {
            change,
            request,
            standing: record.standing,
            scheduler: self,
            deadline: change.within.and_then(|within| Instant::now().checked_add(Duration::try_from(within).unwrap_or_default())),
            permit,
            #[cfg(feature = "suppliers")]
            calls: crate::supplier::Calls::default(),
        }))
    }
}

impl<Address: Clone + Ord, E: From<ChangeError<Address>>> Step<'_, Address, E> {
    async fn conclude(mut self, result: Result<Outputs, E>) -> Result<Outputs, E> {
        self.permit = None;
        let result = result.and_then(|outputs| match self.change.outputs.keys().find(|name| outputs.get(name).is_none()) {
            Some(name) => Err(self.missing(name).into()),
            None => Ok(outputs),
        });
        match (&result, &self.request) {
            (Ok(outputs), Request { outcome: None, action, .. }) if !self.is_unchanged(outputs) => {
                let stands = *action != Action::Remove;
                self.settle(Ok(outputs.clone()), stands).await?;
            }
            (Err(failure), Request { outcome: None, receipt: None, .. }) => {
                let reason = self.scheduler.records(self.change).map_or_default(|records| records.reason(failure));
                drop(self.settle(Err(reason), false).await);
            }
            _ => (),
        }
        result
    }
}
