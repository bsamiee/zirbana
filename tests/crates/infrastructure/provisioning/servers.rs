use core::time::Duration;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana_accounts::{
    Comparison, Condition, Difference, Discovery, Guarantees, Idempotency, ObjectReference, Observation, Operation, Owner, Ownership, Progress, Provider, ProviderError, Refusal, Resource, Scope,
    Submission, Supplier,
};
use zirbana_faults::Failpoint;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const PROVIDER: Provider = Provider::Digitalocean;

pub(super) const NO_CAPACITY: &str = "no capacity";

pub(super) const SIGNATURE: &str = "a signature";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Server {
    pub(super) size: u32,
    pub(super) running: bool = true,
    pub(super) has_agent: bool = true,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(super) enum Update {
    Stop,
    ForceStop,
    Resize(u32),
    Start,
}

impl Server {
    const fn updated(self, update: Update) -> Self {
        match update {
            Update::Stop => Self { running: self.running && !self.has_agent, ..self },
            Update::ForceStop => Self { running: false, ..self },
            Update::Resize(size) => Self { size, ..self },
            Update::Start => Self { running: true, ..self },
        }
    }
}

impl Resource for Server {
    type Change<'input> = Update;
    type Request<'input> = u32;

    const KIND: &'static str = "server";

    fn compare(found: &Observation<Self>, update: &Update, (): ()) -> Comparison {
        let (observed, desired) = (found.observed, Self { has_agent: true, ..found.observed }.updated(*update));
        let refusal = (desired.size != observed.size && observed.running).then_some(Refusal::State("stop the server before resizing"));
        let fields = [Difference::new("size", desired.size, observed.size), Difference::new("running", desired.running, observed.running)];
        Comparison { refusal, differences: fields.into_iter().filter(|field| field.desired != field.observed).collect(), ..Comparison::default() }
    }
}

// --- [ACCOUNT]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    Done,
    After(Duration),
    Refused,
    Failed,
    Ignored,
    Expired,
    Awaiting(Duration),
    Vanishing(Duration),
}

struct Held {
    server: Observation<Server>,
    ordered: Instant,
    answer: Answer,
}

impl Held {
    fn observed(&self) -> Option<Observation<Server>> {
        let age = self.ordered.elapsed();
        let condition = match self.answer {
            Answer::Awaiting(delay) if age < delay / 2 => return None,
            Answer::Vanishing(delay) if age >= delay => return None,
            Answer::After(delay) | Answer::Awaiting(delay) if age < delay => Condition::Pending,
            Answer::Vanishing(_) => Condition::Pending,
            Answer::Done | Answer::After(_) | Answer::Refused | Answer::Failed | Answer::Ignored | Answer::Expired | Answer::Awaiting(_) => self.server.condition.clone(),
        };
        Some(Observation { condition, ..self.server.clone() })
    }
}

#[derive(Default)]
struct Account {
    held: BTreeMap<String, Held>,
    created: usize,
    capacity: Option<u32>,
    answers: VecDeque<Answer>,
    orders: Vec<(Instant, Answer)>,
    history: Vec<Vec<(String, Server)>>,
}

impl Account {
    fn has_room(&self, size: u32) -> bool { self.capacity.is_none_or(|capacity| size <= capacity) }

    fn insert(&mut self, size: u32, owner: Option<Owner>, answer: Answer) -> ObjectReference {
        self.created += 1;
        let id = format!("object-{}", self.created);
        let condition = if self.has_room(size) && answer != Answer::Failed { Condition::Ready } else { Condition::Failed(NO_CAPACITY.to_owned()) };
        let server = Observation::new(id.clone(), format!("{id}-first"), owner, condition, Server { size, .. });
        let reference = ObjectReference::new::<Server>(server.identity.clone(), server.owning_request());
        self.held.insert(id, Held { server, ordered: Instant::now(), answer });
        reference
    }

    fn note(&mut self) {
        let servers = self.held.iter().map(|(id, held)| (id.clone(), held.server.observed)).collect();
        if self.history.last() != Some(&servers) {
            self.history.push(servers);
        }
    }
}

// --- [SUPPLIER]

#[derive(Clone, derive_more::Debug)]
#[debug("Servers")]
pub(super) struct Servers {
    pub(super) guarantees: Guarantees,
    account: Arc<Mutex<Account>>,
    point: Arc<Failpoint>,
}

impl Servers {
    pub(super) fn new(guarantees: Guarantees) -> Self { Self { guarantees, account: Arc::default(), point: Failpoint::off() } }

    pub(super) fn behind(&self, point: &Arc<Failpoint>) -> Self { Self { point: Arc::clone(point), ..self.clone() } }

    // --- [SETTINGS]

    pub(super) fn answer(&self, answers: impl IntoIterator<Item = Answer>) { self.account.lock().answers = answers.into_iter().collect(); }

    pub(super) fn limit(&self, size: u32) { self.account.lock().capacity = Some(size); }

    pub(super) fn insert(&self, owner: Option<Owner>) -> ObjectReference { self.account.lock().insert(1, owner, Answer::Done) }

    pub(super) fn alter(&self, change: impl FnMut(&mut Observation<Server>)) {
        let mut account = self.account.lock();
        account.held.values_mut().map(|held| &mut held.server).for_each(change);
        account.note();
    }

    // --- [OBSERVATIONS]

    pub(super) fn objects(&self) -> Vec<Observation<Server>> { self.account.lock().held.values().filter_map(Held::observed).collect() }

    pub(super) fn observed(&self) -> Vec<Server> { self.objects().into_iter().map(|found| found.observed).collect() }

    pub(super) fn sent(&self) -> Vec<Instant> { self.account.lock().orders.iter().map(|(at, _)| *at).collect() }

    pub(super) fn history(&self) -> Vec<Vec<(String, Server)>> { self.account.lock().history.clone() }

    // --- [ORDERS]

    async fn send(&self, effect: impl FnOnce(&mut Account, Answer) -> Result<Option<String>, ProviderError> + Send) -> Result<Submission, ProviderError> {
        let receipt = {
            let mut account = self.account.lock();
            account.orders.push((Instant::now(), Answer::Done));
            account.orders.len() - 1
        };
        let arriving = async {
            let mut account = self.account.lock();
            let answer = account.answers.pop_front().unwrap_or(Answer::Done);
            account.orders.get_mut(receipt).into_iter().for_each(|order| order.1 = answer);
            let id = match answer {
                Answer::Refused => return Err(refused()),
                Answer::Ignored | Answer::Expired => None,
                Answer::Done | Answer::After(_) | Answer::Failed | Answer::Awaiting(_) | Answer::Vanishing(_) => effect(&mut account, answer)?,
            };
            account.note();
            Ok(Submission { id, operation: if answer == Answer::Done { Operation::default() } else { Operation::new(receipt) } })
        };
        self.point.call(arriving, || lost().unconfirmed()).await
    }
}

#[async_trait]
impl Scope for Servers {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> {
        let asking = async {
            let index = PROVIDER.decode::<usize>(receipt)?;
            let (at, answer) = self.account.lock().orders.get(index).copied().ok_or_else(lost)?;
            Ok(match answer {
                Answer::After(delay) if at.elapsed() < delay => Progress::Pending { after: delay.checked_sub(at.elapsed()) },
                Answer::Awaiting(delay) if at.elapsed() < delay => Progress::Awaiting(SIGNATURE.to_owned()),
                Answer::Failed => Progress::Failed { reason: NO_CAPACITY.to_owned() },
                Answer::Expired => Progress::Expired,
                Answer::Done | Answer::After(_) | Answer::Refused | Answer::Ignored | Answer::Awaiting(_) | Answer::Vanishing(_) => Progress::Finished,
            })
        };
        self.point.call(asking, lost).await
    }
}

#[async_trait]
impl Supplier<Server> for Servers {
    fn guarantees(&self) -> Guarantees { self.guarantees }

    fn list(&self) -> Discovery<'_, Server> {
        let is_marked = self.guarantees.ownership != Ownership::Unrecorded;
        let listing = async move { Ok(self.objects().into_iter().map(move |found| Ok(Observation { owner: found.owner.filter(|_| is_marked), ..found }))) };
        stream::once(self.point.call(listing, lost)).map_ok(stream::iter).try_flatten().boxed()
    }

    async fn create(&self, size: <Server as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let is_repeatable = self.guarantees.idempotency != Idempotency::None;
        let creating = |account: &mut Account, answer| {
            let known = account.held.iter().find(|(_, held)| is_repeatable && held.server.is_owned_by(owner)).map(|(id, _)| id.clone());
            Ok(Some(known.unwrap_or_else(|| account.insert(size, Some(Owner::Request(owner)), answer).identity.id)))
        };
        self.send(creating).await
    }

    async fn mark(&self, found: &Observation<Server>, owner: Uuid) -> Result<Operation, ProviderError> {
        let marking = |account: &mut Account, _| {
            account.held.get_mut(&found.identity.id).into_iter().for_each(|held| held.server.owner = (owner != Owner::NOBODY).then_some(Owner::Request(owner)));
            Ok(None)
        };
        self.send(marking).await.map(Operation::from)
    }

    async fn apply(&self, found: &Observation<Server>, update: &<Server as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let updating = |account: &mut Account, _| {
            let updated = account.held.get(&found.identity.id).map_or(found.observed, |held| held.server.observed).updated(*update);
            account.has_room(updated.size).ok_or_else(refused)?;
            account.held.get_mut(&found.identity.id).into_iter().for_each(|held| held.server.observed = updated);
            Ok(None)
        };
        self.send(updating).await.map(Operation::from)
    }

    async fn delete(&self, found: &Observation<Server>, _: Uuid) -> Result<Operation, ProviderError> {
        self.send(|account, _| Ok(account.held.remove(&found.identity.id).and(None))).await.map(Operation::from)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn lost() -> ProviderError { PROVIDER.refuse("the request", "its reply was lost") }

fn refused() -> ProviderError { PROVIDER.refuse("the order", Refusal::State(NO_CAPACITY)) }
