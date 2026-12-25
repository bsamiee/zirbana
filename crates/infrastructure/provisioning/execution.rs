use core::error::Error;
use core::fmt::{self, Debug, Display};
use core::mem;
use core::num::NonZero;
use core::ops::ControlFlow;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::StreamExt;
use futures::future::{BoxFuture, OptionFuture, join, join_all, select};
use futures::stream::FuturesUnordered;
use itertools::{Either, Itertools};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use serde_with::{SerializeAs, serde_as};
use tokio::sync::{Semaphore, SemaphorePermit, SetOnce};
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

#[derive(derive_more::Debug)]
#[debug("Records")]
pub struct Records<'run, Address, E>(Option<(&'run dyn Ledger<Address>, fn(&E) -> String)>);

impl<'run, Address, E: Error, L: Ledger<Address>> From<&'run L> for Records<'run, Address, E> {
    fn from(ledger: &'run L) -> Self { Self(Some((ledger, |error| std::error::Report::new(error).to_string()))) }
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
    pub records: Records<'run, Address, E> = Records(None),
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

type Part<E> = SetOnce<Mutex<Option<Result<Outputs, E>>>>;

struct Scheduler<'run, Address, E> {
    stop: &'run CancellationToken,
    settles: bool,
    ledger: Option<&'run dyn Ledger<Address>>,
    #[cfg_attr(not(feature = "suppliers"), expect(dead_code, reason = "supplier calls alone submit"))]
    submitted: &'run (dyn Fn(&Address, Option<&str>) + Send + Sync),
    places: BTreeMap<&'run Option<String>, Semaphore>,
    finished: BTreeMap<&'run Address, SetOnce<Option<Outputs>>>,
    parts: BTreeMap<&'run Address, Part<E>>,
}

#[derive(derive_more::Debug)]
#[debug(bound(Address: Debug))]
pub struct Step<'run, Address, E> {
    pub change: &'run Change<Address>,
    pub request: Request<Address>,
    pub(crate) left: Vec<Request<Address>>,
    record: Record<Address>,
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

    fn decoded<T: DeserializeOwned>(&self, name: &str, value: Option<&Value>) -> Result<Option<T>, ChangeError<Address>> {
        value.map(serde_path_to_error::deserialize).transpose().map_err(|source| self.refused(Fault::unusable(name, source)))
    }

    fn missing(&self, name: &str) -> ChangeError<Address> { self.refused(Fault::Unusable { name: name.to_owned(), source: None }) }

    #[must_use]
    pub fn incomplete(&self) -> BTreeSet<&Address> {
        let has_outputs = |earlier: &&Address| self.scheduler.finished.get(earlier).and_then(SetOnce::get).is_none_or(Option::is_some);
        self.change.after.iter().filter(|earlier| !has_outputs(earlier)).collect()
    }

    pub fn earlier<T: DeserializeOwned>(&self, address: &Address, name: &str) -> Result<Option<T>, ChangeError<Address>> {
        let finished = self.scheduler.finished.get(address).filter(|_| self.change.after.contains(address)).and_then(SetOnce::get);
        self.decoded(name, finished.and_then(|outputs| outputs.as_ref()?.values.get(name)))
    }

    pub fn settle_part(&self, part: &Address, result: Result<Outputs, E>) {
        if let Some(settled) = self.scheduler.parts.get(part) {
            drop(settled.set(Mutex::new(Some(result))));
        }
    }

    pub fn remaining(&self) -> Result<Duration, ChangeError<Address>> {
        let left = self.deadline.map_or(Duration::MAX, |end| end.saturating_duration_since(Instant::now()));
        match (self.scheduler.settles, self.scheduler.stop.is_cancelled(), left) {
            (true, ..) => Err(self.unfinished(Pending::Unobserved)),
            (_, true, _) => Err(self.unfinished(Pending::Stopped)),
            (.., Duration::ZERO) => Err(self.unfinished(Pending::Expired)),
            _ => Ok(left),
        }
    }

    pub async fn pause(&mut self, wait: Duration) -> Result<(), ChangeError<Address>> {
        let wait = self.remaining()?.min(wait);
        self.idle(sleep(wait)).await
    }

    pub async fn idle<T>(&mut self, waiting: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        self.remaining()?;
        self.permit = None;
        let waited = self.bounded(waiting).await?;
        self.permit = self.scheduler.place(self.change).await;
        Ok(waited)
    }

    pub async fn bounded<T>(&self, work: impl Future<Output = T>) -> Result<T, ChangeError<Address>> {
        let expired = OptionFuture::from(self.deadline.map(sleep_until));
        tokio::select! {
            biased;
            worked = work => Ok(worked),
            () = self.scheduler.stop.cancelled() => Err(self.unfinished(Pending::Stopped)),
            Some(()) = expired => Err(self.unfinished(Pending::Expired)),
        }
    }

    pub(crate) fn unfinished(&self, pending: Pending) -> ChangeError<Address> { self.refused(Fault::Unfinished(pending)) }

    #[cfg(feature = "suppliers")]
    pub(crate) fn submitted(&self, object: Option<&str>) { (self.scheduler.submitted)(&self.change.address, object); }

    pub(crate) fn refused(&self, fault: Fault) -> ChangeError<Address> { ChangeError { address: self.change.address.clone(), request: Some(self.request.id), fault } }

    async fn save(&self) -> Result<(), ChangeError<Address>> {
        match self.scheduler.ledger(self.change) {
            Some(ledger) => ledger.write(&self.change.address, self.record.clone()).await.map_err(|source| self.refused(Fault::Unrecorded(source))),
            None => Ok(()),
        }
    }

    #[must_use]
    pub fn standing(&self) -> Option<&Outputs> { self.record.outputs() }

    pub fn receipt<T: DeserializeOwned>(&self) -> Result<Option<T>, ChangeError<Address>> { self.decoded("receipt", self.request.receipt.as_ref()) }

    pub async fn submit(&mut self, receipt: &impl Serialize) -> Result<(), ChangeError<Address>> {
        self.request.receipt = Some(serde_json::to_value(receipt).map_err(|source| self.refused(Fault::unusable("receipt", source)))?);
        self.record.latest = self.request.outcome.is_none().then(|| self.request.clone()).or_else(|| self.record.latest.take());
        self.save().await
    }

    fn is_unchanged(&self, outputs: &Outputs) -> bool {
        let Request { action, work, dependencies, scope, protected, receipt, .. } = &self.request;
        let is_same = |held: &Request<Address>| {
            (&held.work, &held.dependencies, &held.scope, held.protected) == (work, dependencies, scope, *protected) && matches!(&held.outcome, Some(Ok(standing)) if standing == outputs)
        };
        receipt.is_none() && *action != Action::Remove && self.record.beside.len() == self.left.len() && self.record.standing.as_ref().is_some_and(is_same)
    }

    pub(crate) async fn settle(&mut self, outcome: Result<Outputs, String>, stands: bool) -> Result<(), ChangeError<Address>> {
        if self.request.outcome.is_some() {
            return Ok(());
        }
        let Record { standing, beside, .. } = mem::take(&mut self.record);
        let kept = if outcome.is_ok() { mem::take(&mut self.left) } else { standing.into_iter().chain(beside).collect() };
        self.request.settle(outcome);
        let (made, latest) = if stands { (Some(self.request.clone()), None) } else { (None, Some(self.request.clone())) };
        let mut held = made.into_iter().chain(kept);
        self.record = Record { standing: held.next(), beside: held.collect(), latest };
        self.save().await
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
        let report = |address: &Address, event: Event<'_, Address, E>| run.events.map_or((), |events| events(address, event));
        let submitted = |address: &Address, object: Option<&str>| report(address, Event::Submitted { object });
        let (ledger, describe) = run.records.0.unzip();
        let places = |scope| Semaphore::new(run.limits.get(scope).unwrap_or(&run.limit).get().min(Semaphore::MAX_PERMITS));
        let scheduler = Scheduler {
            stop: &run.stop,
            settles: run.settles,
            ledger,
            submitted: &submitted,
            places: changes.iter().map(|Change { scope, .. }| (scope, places(scope))).collect(),
            finished: changes.iter().map(|change| (&change.address, SetOnce::new())).collect(),
            parts: changes.iter().filter(|change| change.part_of.is_some()).map(|change| (&change.address, SetOnce::new())).collect(),
        };
        let perform = async |change: &Change<Address>, work: Work| {
            let whole = change.part_of.as_ref();
            let waiting = change.needs().into_iter().filter(|needed| Some(*needed) != whole).map(async |needed| scheduler.finished.get(needed)?.wait().await.is_none().then(|| needed.clone()));
            let earlier = change.after.iter().filter_map(|earlier| scheduler.finished.get(earlier)).map(SetOnce::wait);
            let (needs, _) = join(join_all(waiting), join_all(earlier)).await;
            let needs = needs.into_iter().flatten().collect::<BTreeSet<_>>();
            needs.is_empty().ok_or(Either::Right(needs))?;
            let settled = scheduler.part(change).await.map_err(Either::Right)?;
            let (mut step, resumed) = match scheduler.prepare(change, &work, settled.is_some()).await.map_err(|error| Either::Left(error.into()))? {
                ControlFlow::Continue(prepared) => prepared,
                ControlFlow::Break(applied) => return applied.ok_or(Either::Right(BTreeSet::new())),
            };
            report(&change.address, Event::Started { request: step.request.id, resumed });
            let result = match settled {
                Some(settled) => settled,
                None => apply(&mut step, work).await,
            };
            step.conclude(result, describe).await.map_err(Either::Left)
        };
        let executing = changes.iter().zip(works).map(async |(change, work)| {
            let outcome = perform(change, work).await;
            let event = match &outcome {
                Ok(outputs) => Event::Completed(outputs),
                Err(Either::Left(failure)) => Event::Failed(failure),
                Err(Either::Right(needs)) => Event::Withheld { needs },
            };
            report(&change.address, event);
            let (outputs, incomplete) = outcome.map_or_else(|incomplete| (None, Some(incomplete)), |outputs| (Some(outputs), None));
            scheduler.finished.get(&change.address)?.set(outputs).ok()?;
            Some(incomplete?.map_either(|failure| (change.address.clone(), failure), |needs| (change.address.clone(), needs)))
        });
        let incomplete = executing.collect::<FuturesUnordered<_>>().collect::<Vec<_>>().await;
        let (failed, withheld) = incomplete.into_iter().flatten().partition_map(core::convert::identity);
        let completed = scheduler.finished.into_iter().filter_map(|(address, outputs)| Some((address.clone(), outputs.into_inner()??))).collect();
        Execution { completed, failed, withheld }
    }
}

impl<Address: Clone + Ord, E> Scheduler<'_, Address, E> {
    async fn part(&self, change: &Change<Address>) -> Result<Option<Result<Outputs, E>>, BTreeSet<Address>> {
        let Some((whole, part, ended)) = change.part_of.as_ref().and_then(|whole| Some((whole, self.parts.get(&change.address)?, self.finished.get(whole)?))) else { return Ok(None) };
        _ = select(pin!(part.wait()), pin!(ended.wait())).await;
        match (part.get(), ended.get()) {
            (Some(settled), _) => Ok(settled.lock().take()),
            (None, Some(Some(_))) => Ok(None),
            (None, _) => Err(BTreeSet::from([whole.clone()])),
        }
    }

    async fn prepare<'step>(
        &'step self,
        change: &'step Change<Address>,
        work: &impl Serialize,
        is_done: bool,
    ) -> Result<ControlFlow<Option<Outputs>, (Step<'step, Address, E>, bool)>, ChangeError<Address>> {
        let refused = |(request, fault)| ChangeError { address: change.address.clone(), request, fault };
        let permit = self.place(change).await;
        let work = serde_json::to_value(work).map_err(|source| refused((None, Fault::unusable("work", source))))?;
        let supplied = change.inputs.iter().filter_map(|(name, input)| Some((name.clone(), self.finished.get(&input.producer)?.get()?.as_ref()?.get(&input.name)?)));
        let (values, secrets) = supplied.partition_map(|(name, supplied)| match supplied {
            Either::Left(value) => Either::Left((name, value.clone())),
            Either::Right(secret) => Either::Right((name, secret.clone())),
        });
        let inputs = Outputs { values, secrets };
        let record = self.ledger(change).and_then(|ledger| ledger.read(&change.address)).unwrap_or_default();
        if change.action == Action::Keep {
            return Ok(ControlFlow::Break(Some(record.outputs().cloned().unwrap_or_default())));
        }
        let held = record.answer(change, &work, Some(&inputs)).map_err(refused)?.cloned();
        if let Some(Request { outcome: Some(Ok(outputs)), .. }) = &held {
            return Ok(ControlFlow::Break(Some(outputs.clone())));
        }
        let is_sent = is_done || held.as_ref().is_some_and(|held| held.receipt.is_some());
        if !is_sent && (self.stop.is_cancelled() || self.settles && change.recorded) {
            return Ok(ControlFlow::Break(None));
        }
        let resumed = held.is_some();
        let request = match held {
            Some(held) => Request { inputs: if change.inputs.is_empty() { held.inputs } else { inputs }, protected: change.protected, ..held },
            None => Request {
                inputs,
                dependencies: change.needs().into_iter().cloned().collect(),
                scope: change.scope.clone(),
                protected: change.protected,
                ..Request::<Address>::opened(change.action, work, change.basis)
            },
        };
        let step = Step {
            change,
            request,
            left: record.left().cloned().collect(),
            record,
            scheduler: self,
            deadline: change.within.and_then(|within| Instant::now().checked_add(within.unsigned_abs())),
            permit,
            #[cfg(feature = "suppliers")]
            calls: crate::supplier::Calls::default(),
        };
        Ok(ControlFlow::Continue((step, resumed)))
    }

    fn ledger(&self, change: &Change<Address>) -> Option<&dyn Ledger<Address>> { self.ledger.filter(|_| change.recorded) }

    async fn place(&self, change: &Change<Address>) -> Option<SemaphorePermit<'_>> { self.places.get(&change.scope)?.acquire().await.ok() }
}

impl<Address: Clone + Ord, E: From<ChangeError<Address>>> Step<'_, Address, E> {
    async fn conclude(mut self, result: Result<Outputs, E>, describe: Option<fn(&E) -> String>) -> Result<Outputs, E> {
        let result = result.and_then(|outputs| match self.change.outputs.keys().find(|name| outputs.get(name).is_none()) {
            Some(name) => Err(self.missing(name).into()),
            None => Ok(outputs),
        });
        match (&result, &self.request.receipt) {
            (Ok(outputs), _) if !self.is_unchanged(outputs) => {
                let stands = self.request.action != Action::Remove;
                self.settle(Ok(outputs.clone()), stands).await?;
            }
            (Err(failure), None) => {
                drop(self.settle(Err(describe.map_or_default(|describe| describe(failure))), false).await);
            }
            _ => (),
        }
        result
    }
}
