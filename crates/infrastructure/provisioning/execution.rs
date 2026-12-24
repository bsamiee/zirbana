use core::error::Error;
use core::fmt::{self, Debug, Display};
use core::num::NonZero;
use core::ops::ControlFlow;
use std::collections::{BTreeMap, BTreeSet};

use futures::StreamExt;
use futures::future::{BoxFuture, join_all};
use futures::stream::FuturesUnordered;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use tokio::sync::{Mutex, Semaphore, SemaphorePermit, SetOnce};
use tokio::task::yield_now;
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::graph::{Action, Change, Graph, Input};
use crate::record::{Record, Request};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OUTPUTS]

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outputs {
    pub values: BTreeMap<String, Value>,
    #[serde(serialize_with = "exposed")]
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

fn exposed<S: Serializer>(secrets: &BTreeMap<String, SecretString>, out: S) -> Result<S::Ok, S::Error> { out.collect_map(secrets.iter().map(|(name, secret)| (name, secret.expose_secret()))) }

// --- [ERRORS]

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("changed after the plan was made")]
    Stale,
    #[error("has a different open request. Finish or settle it first")]
    Open,
    #[error("is unfinished: {0}")]
    Unfinished(String),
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

trait Ledger<Address>: Send + Sync {
    fn read(&self, address: &Address) -> Option<Record<Address>>;

    fn write<'write>(&'write self, address: &'write Address, record: Record<Address>) -> BoxFuture<'write, Result<(), Box<dyn Error + Send + Sync>>>;
}

#[derive(derive_more::Debug)]
#[debug("Records")]
pub struct Records<'run, Address, E>(Option<(&'run dyn Ledger<Address>, fn(&E) -> String)>);

#[cfg(feature = "state")]
impl<Address: zirbana_state::Address> Ledger<Address> for zirbana_state::Claim<Address, Record<Address>> {
    fn read(&self, address: &Address) -> Option<Record<Address>> { self.state().get(address).cloned() }

    fn write<'write>(&'write self, address: &'write Address, record: Record<Address>) -> BoxFuture<'write, Result<(), Box<dyn Error + Send + Sync>>> {
        Box::pin(async move { self.set(address.clone(), Some(record)).await.map_err(Into::into) })
    }
}

#[cfg(feature = "state")]
impl<'run, Address: zirbana_state::Address, E: Error> From<&'run zirbana_state::Claim<Address, Record<Address>>> for Records<'run, Address, E> {
    fn from(claim: &'run zirbana_state::Claim<Address, Record<Address>>) -> Self { Self(Some((claim, |error| std::error::Report::new(error).to_string()))) }
}

// --- [RUNS]

#[derive(Debug)]
pub enum Event<'event, Address, E> {
    Started { request: Uuid, resumed: bool },
    Submitted { object: Option<&'event str> },
    Completed(&'event Outputs),
    Failed(&'event Failure<Address, E>),
    Withheld { needs: &'event BTreeSet<Address> },
}

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every address")]
pub struct Run<'run, Address, E> {
    pub limit: NonZero<usize>,
    pub stop: CancellationToken,
    pub limits: BTreeMap<Option<String>, NonZero<usize>> = BTreeMap::new(),
    pub records: Records<'run, Address, E> = Records(None),
    pub events: &'run (dyn Fn(&Address, Event<'_, Address, E>) + Send + Sync) = &|_, _| (),
}

impl<Address, E> Debug for Run<'_, Address, E> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Run").field("limit", &self.limit).field("limits", &self.limits).finish_non_exhaustive() }
}

#[derive(Debug)]
pub struct Execution<Address, E> {
    pub completed: BTreeMap<Address, Outputs>,
    pub failed: BTreeMap<Address, Failure<Address, E>>,
    pub withheld: BTreeMap<Address, BTreeSet<Address>>,
}

struct Scheduler<'run, Address> {
    stop: &'run CancellationToken,
    ledger: Option<&'run dyn Ledger<Address>>,
    #[cfg_attr(not(feature = "suppliers"), expect(dead_code, reason = "supplier calls alone submit"))]
    submitted: &'run (dyn Fn(&Address, Option<&str>) + Send + Sync),
    finished: BTreeMap<&'run Address, SetOnce<Option<Outputs>>>,
}

struct Queue<'run, Address, Work> {
    ready: Mutex<Vec<(&'run Change<Address>, Work)>>,
    places: Semaphore,
}

#[derive(derive_more::Debug)]
#[debug(bound(Address: Debug))]
pub struct Step<'run, Address> {
    pub change: &'run Change<Address>,
    pub request: Request<Address>,
    pub(crate) standing: Option<Request<Address>>,
    #[debug(skip)]
    scheduler: &'run Scheduler<'run, Address>,
    pub(crate) deadline: Option<Instant>,
    place: Option<(&'run Semaphore, Option<SemaphorePermit<'run>>)>,
    #[cfg(feature = "suppliers")]
    pub(crate) calls: crate::supplier::Calls,
}

impl<Address: Clone + Ord> Step<'_, Address> {
    pub fn input<T: DeserializeOwned>(&self, name: &str) -> Result<T, ChangeError<Address>> {
        match self.scheduler.supplied(self.change, name) {
            Some(Either::Left(value)) => serde_path_to_error::deserialize(value).map_err(|source| self.refused(Fault::unusable(name, source))),
            Some(Either::Right(_)) | None => Err(self.refused(Fault::Unusable { name: name.to_owned(), source: None })),
        }
    }

    pub fn secret(&self, name: &str) -> Result<&SecretString, ChangeError<Address>> {
        let secret = self.scheduler.supplied(self.change, name).and_then(Either::right);
        secret.ok_or_else(|| self.refused(Fault::Unusable { name: name.to_owned(), source: None }))
    }

    pub async fn idle<T>(&mut self, waiting: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        self.place = self.place.take().map(|(places, _)| (places, None));
        let waiting = self.scheduler.stop.run_until_cancelled(waiting);
        let waited = match self.deadline {
            Some(deadline) => timeout_at(deadline, waiting).await.map_err(|_| "its time limit passed"),
            None => Ok(waiting.await),
        };
        let waited = waited.and_then(|waited| waited.ok_or("the run stopped")).map_err(|reason| self.refused(Fault::Unfinished(reason.to_owned())))?;
        if let Some((places, permit)) = &mut self.place {
            *permit = places.acquire().await.ok();
        }
        Ok(waited)
    }

    #[cfg(feature = "suppliers")]
    pub(crate) fn submitted(&self, object: Option<&str>) { (self.scheduler.submitted)(&self.change.address, object); }

    pub(crate) fn refused(&self, fault: Fault) -> ChangeError<Address> { ChangeError { address: self.change.address.clone(), request: Some(self.request.id), fault } }

    pub(crate) async fn save(&self, record: Record<Address>) -> Result<(), ChangeError<Address>> {
        match self.scheduler.ledger {
            Some(ledger) => ledger.write(&self.change.address, record).await.map_err(|source| self.refused(Fault::Unrecorded(source))),
            None => Ok(()),
        }
    }

    pub(crate) async fn proceed(&self) -> Result<(), ChangeError<Address>> { self.save(Record { standing: self.standing.clone(), latest: Some(self.request.clone()) }).await }

    pub(crate) async fn settle(&mut self, outcome: Result<Outputs, String>, stands: bool) -> Result<(), ChangeError<Address>> {
        let is_removed = outcome.is_ok() && !stands;
        self.request.outcome = Some(outcome);
        let request = self.request.clone();
        let record = if stands { Record { standing: Some(request), latest: None } } else { Record { standing: self.standing.clone().filter(|_| !is_removed), latest: Some(request) } };
        self.save(record).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address: Clone + Debug + Display + Ord, Work> Graph<Address, Work> {
    pub async fn execute<E>(self, run: &Run<'_, Address, E>, apply: impl AsyncFn(&mut Step<'_, Address>, Work) -> Result<Outputs, E>) -> Execution<Address, E> {
        self.schedule(run, false, async |batch| {
            let mut applied = Vec::new();
            for (mut step, work) in batch {
                let result = apply(&mut step, work).await;
                applied.push((step, result));
            }
            applied
        })
        .await
    }

    pub async fn execute_batches<E>(self, run: &Run<'_, Address, E>, apply: impl AsyncFn(Vec<(Step<'_, Address>, Work)>) -> Vec<(Step<'_, Address>, Result<Outputs, E>)>) -> Execution<Address, E> {
        self.schedule(run, true, apply).await
    }

    async fn schedule<E>(
        self,
        run: &Run<'_, Address, E>,
        is_batched: bool,
        apply: impl AsyncFn(Vec<(Step<'_, Address>, Work)>) -> Vec<(Step<'_, Address>, Result<Outputs, E>)>,
    ) -> Execution<Address, E> {
        let split = |change: Change<Address, Work>| {
            let work = change.work;
            (Change { work: (), ..change }, work)
        };
        let (changes, works): (Vec<Change<Address>>, Vec<Work>) = self.0.into_iter().map(split).unzip();
        let places = |scope| Semaphore::new(run.limits.get(scope).unwrap_or(&run.limit).get().min(Semaphore::MAX_PERMITS));
        let queues = changes.iter().map(|Change { scope, .. }| (scope, Queue { ready: Mutex::new(Vec::new()), places: places(scope) })).collect::<BTreeMap<_, _>>();
        let submitted = |address: &Address, object: Option<&str>| (run.events)(address, Event::Submitted { object });
        let (ledger, describe) = run.records.0.unzip();
        let scheduler = Scheduler { stop: &run.stop, ledger, submitted: &submitted, finished: changes.iter().map(|change| (&change.address, SetOnce::new())).collect() };
        let finish = |address: &Address, outcome: Result<Outputs, Either<Failure<Address, E>, BTreeSet<Address>>>| {
            (run.events)(
                address,
                match &outcome {
                    Ok(outputs) => Event::Completed(outputs),
                    Err(Either::Left(failure)) => Event::Failed(failure),
                    Err(Either::Right(needs)) => Event::Withheld { needs },
                },
            );
            let (outputs, incomplete) = outcome.map_or_else(|incomplete| (None, Some(incomplete)), |outputs| (Some(outputs), None));
            scheduler.finished.get(address)?.set(outputs).ok()?;
            Some(incomplete?.map_either(|failure| (address.clone(), failure), |needs| (address.clone(), needs)))
        };
        let started = async |(change, work)| (scheduler.prepare(change).await, change, work);
        let executing = changes.iter().zip(works).map(async |own| {
            let Change { address, scope, .. } = own.0;
            let waiting = own.0.needs().into_iter().map(async |needed| scheduler.finished.get(needed)?.wait().await.is_none().then(|| needed.clone()));
            let needs = join_all(waiting).await.into_iter().flatten().collect::<BTreeSet<_>>();
            let Some(queue) = queues.get(scope).filter(|_| needs.is_empty()) else { return vec![finish(address, Err(Either::Right(needs)))] };
            queue.ready.lock().await.push(own);
            if is_batched {
                yield_now().await;
            }
            let mut permit = queue.places.acquire().await.ok();
            let mut ready = queue.ready.lock().await;
            let count = if is_batched { ready.len() } else { ready.len().min(1) };
            let taken = ready.drain(..count).collect::<Vec<_>>();
            drop(ready);
            let (mut finished, mut steps, mut open) = (Vec::new(), Vec::new(), BTreeMap::new());
            for (prepared, change, work) in join_all(taken.into_iter().map(started)).await {
                match prepared {
                    Ok(ControlFlow::Continue((step, resumed))) => {
                        (run.events)(&change.address, Event::Started { request: step.request.id, resumed });
                        open.insert(&change.address, step.request.id);
                        steps.push((Step { place: (!is_batched).then(|| (&queue.places, permit.take())), ..step }, work));
                    }
                    Ok(ControlFlow::Break(done)) => finished.push(finish(&change.address, done.ok_or(Either::Right(BTreeSet::new())))),
                    Err(error) => finished.push(finish(&change.address, Err(Either::Left(error.into())))),
                }
            }
            for (step, result) in if steps.is_empty() { Vec::new() } else { apply(steps).await } {
                let applied = &step.change.address;
                open.remove(applied);
                finished.push(finish(applied, step.conclude(result, describe).await.map_err(Either::Left)));
            }
            finished.extend(open.into_iter().map(|(dropped, request)| {
                let fault = Fault::Unfinished("its batch returned no result for it".to_owned());
                finish(dropped, Err(Either::Left(ChangeError { address: dropped.clone(), request: Some(request), fault }.into())))
            }));
            finished
        });
        let incomplete = executing.collect::<FuturesUnordered<_>>().collect::<Vec<_>>().await;
        let (failed, withheld) = incomplete.into_iter().flatten().flatten().partition_map(core::convert::identity);
        let completed = scheduler.finished.into_iter().filter_map(|(address, outputs)| Some((address.clone(), outputs.into_inner()??))).collect();
        Execution { completed, failed, withheld }
    }
}

impl<Address: Clone + Debug + Display + Ord> Scheduler<'_, Address> {
    async fn prepare<'step>(&'step self, change: &'step Change<Address>) -> Result<ControlFlow<Option<Outputs>, (Step<'step, Address>, bool)>, ChangeError<Address>> {
        let record = self.ledger.and_then(|ledger| ledger.read(&change.address)).unwrap_or_default();
        let inputs = change.inputs.iter().map(|(name, input)| match self.supplied(change, name) {
            Some(Either::Left(value)) => (name.clone(), value.clone()),
            Some(Either::Right(_)) | None => (name.clone(), Value::String(input.to_string())),
        });
        let inputs = Value::Object(inputs.collect());
        let refused = |request, fault| Err(ChangeError { address: change.address.clone(), request, fault });
        let open = record.latest.as_ref().filter(|request| request.outcome.is_none()).map(|request| request.id);
        let (resumed, request) = match record.answering(change).filter(|request| request.inputs == inputs) {
            Some(Request { outcome: Some(Ok(outputs)), .. }) => return Ok(ControlFlow::Break(Some(outputs.clone()))),
            Some(request) => (true, request.clone()),
            None if open.is_some() => return refused(open, Fault::Open),
            None if record.basis() != change.basis => return refused(None, Fault::Stale),
            None => {
                let Change { action, scope, protected, basis, .. } = change;
                let dependencies = change.needs().into_iter().cloned().collect();
                let (id, at) = (Uuid::new_v4(), Timestamp::now());
                (false, Request { id, at, action: *action, inputs, dependencies, scope: scope.clone(), protected: *protected, basis: *basis, receipt: None, outcome: None })
            }
        };
        if self.stop.is_cancelled() && request.receipt.is_none() {
            return Ok(ControlFlow::Break(None));
        }
        let step = Step {
            change,
            request,
            standing: record.standing,
            scheduler: self,
            deadline: change.within.and_then(|within| Instant::now().checked_add(within.unsigned_abs())),
            place: None,
            #[cfg(feature = "suppliers")]
            calls: crate::supplier::Calls::default(),
        };
        step.proceed().await?;
        Ok(ControlFlow::Continue((step, resumed)))
    }
}

impl<Address: Ord> Scheduler<'_, Address> {
    fn supplied<'value>(&'value self, change: &'value Change<Address>, name: &str) -> Option<Either<&'value Value, &'value SecretString>> {
        match change.inputs.get(name)? {
            Input::Known(value) => Some(Either::Left(value)),
            Input::Output { producer, name, .. } => self.finished.get(producer)?.get()?.as_ref()?.get(name),
        }
    }
}

impl<Address: Clone + Ord> Step<'_, Address> {
    async fn conclude<E>(mut self, result: Result<Outputs, E>, describe: Option<fn(&E) -> String>) -> Result<Outputs, Failure<Address, E>> {
        let result = result.map_err(Failure::Effect).and_then(|outputs| match self.change.outputs.keys().find(|name| outputs.get(name).is_none()) {
            Some(name) => Err(self.refused(Fault::Unusable { name: name.clone(), source: None }).into()),
            None => Ok(outputs),
        });
        match (&result, &self.request) {
            (Ok(outputs), Request { outcome: None, action, .. }) => {
                let stands = *action != Action::Remove;
                self.settle(Ok(outputs.clone()), stands).await?;
            }
            (Err(failure), Request { outcome: None, receipt: None, .. }) => {
                let reason = match failure {
                    Failure::Change(ChangeError { fault, .. }) => fault.to_string(),
                    Failure::Effect(error) => describe.map_or_default(|describe| describe(error)),
                };
                drop(self.settle(Err(reason), false).await);
            }
            _ => (),
        }
        result
    }
}
