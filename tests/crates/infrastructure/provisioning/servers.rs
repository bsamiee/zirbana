use core::time::Duration;
use std::{collections::BTreeMap, sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana_accounts::{
    Comparison, Condition, Difference, Discovery, Guarantees, Idempotency, ObjectReference, Observation, Operation, Owner, Ownership, Progress, Provider, ProviderError, Refusal, Resource, Scope,
    Submission, Supplier,
};
use zirbana_faults::Failpoint;

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [SERVERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Server {
    pub(super) size: u32,
    pub(super) running: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(super) enum Update {
    Stop,
    ForceStop,
    Resize(u32),
    Start,
}

impl Server {
    pub(super) const fn new(size: u32) -> Self { Self { size, running: true } }

    pub(super) const fn updated(self, update: Update) -> Self {
        match update {
            Update::Stop | Update::ForceStop => Self { running: false, ..self },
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
        let updated = found.observed.updated(*update);
        let refusal = (matches!(update, Update::Resize(_)) && updated != found.observed && found.observed.running).then_some(Refusal::State("stop the server before resizing"));
        let differences = [
            (updated.size != found.observed.size).then(|| Difference::new("size", updated.size, found.observed.size)),
            (updated.running != found.observed.running).then(|| Difference::new("running", updated.running, found.observed.running)),
        ];
        Comparison { refusal, differences: differences.into_iter().flatten().collect(), ..Comparison::default() }
    }
}

// --- [SUPPLIER]

#[derive(Default)]
struct Inventory {
    objects: BTreeMap<String, (Observation<Server>, Instant)>,
    created: usize,
    failing: usize,
    sent: Vec<Instant>,
    read_error: Option<Refusal>,
    outcome: Option<(Progress, bool)>,
    remaining_reads: Option<usize>,
}

impl Inventory {
    fn observations(&self) -> Vec<Observation<Server>> {
        let now = Instant::now();
        let condition = |found: &Observation<Server>, ready_at: Instant| if found.is_ready() && now < ready_at { Condition::Pending } else { found.condition.clone() };
        self.objects.values().map(|(found, ready_at)| Observation { condition: condition(found, *ready_at), ..found.clone() }).collect()
    }

    fn insert(&mut self, server: Server, owner: Option<Owner>) -> ObjectReference {
        self.created += 1;
        let id = format!("object-{}", self.created);
        let found = Observation::new(id.clone(), format!("{id}-first"), owner, Condition::Ready, server);
        let recorded = ObjectReference::new::<Server>(found.identity.clone(), found.owning_request());
        self.objects.insert(id, (found, Instant::now()));
        recorded
    }
}

#[derive(Clone, derive_more::Debug)]
#[debug("Servers")]
pub(super) struct Servers {
    pub(super) idempotency: Idempotency,
    ownership: Ownership,
    reply_delay: Duration,
    completion_delay: Duration,
    update: fn(Server, Update) -> Result<Server, Refusal>,
    inventory: Arc<Mutex<Inventory>>,
    point: Arc<Failpoint>,
}

impl Servers {
    pub(super) fn new(idempotency: Idempotency) -> Self {
        Self {
            idempotency,
            ownership: Ownership::Writable,
            reply_delay: Duration::ZERO,
            completion_delay: Duration::ZERO,
            update: |server, update| Ok(server.updated(update)),
            inventory: Arc::default(),
            point: Failpoint::off(),
        }
    }

    pub(super) fn behind(&self, point: &Arc<Failpoint>) -> Self { Self { point: Arc::clone(point), ..self.clone() } }

    pub(super) fn delayed(&self, reply_delay: Duration, completion_delay: Duration) -> Self { Self { reply_delay, completion_delay, ..self.clone() } }

    pub(super) fn unmarked(&self) -> Self { Self { ownership: Ownership::Unrecorded, ..self.clone() } }

    pub(super) fn with_update(&self, update: fn(Server, Update) -> Result<Server, Refusal>) -> Self { Self { update, ..self.clone() } }

    pub(super) fn objects(&self) -> Vec<Observation<Server>> { self.inventory.lock().observations() }

    pub(super) fn first_order(&self) -> usize { usize::from(self.ownership != Ownership::Unrecorded) }

    pub(super) fn sent(&self) -> Vec<Instant> { self.inventory.lock().sent.clone() }

    pub(super) fn refuse_reads(&self, refusal: Option<Refusal>) { self.inventory.lock().read_error = refusal; }

    pub(super) fn set_outcome(&self, progress: Progress, takes_effect: bool) { self.inventory.lock().outcome = Some((progress, takes_effect)); }

    pub(super) fn fail_creations(&self, count: usize) { self.inventory.lock().failing = count; }

    pub(super) fn vanish_after(&self, reads: usize) { self.inventory.lock().remaining_reads = Some(reads); }

    pub(super) fn insert(&self, server: Server, owner: Option<Owner>) -> ObjectReference { self.inventory.lock().insert(server, owner) }

    pub(super) fn alter(&self, id: &str, change: impl FnOnce(&mut Observation<Server>)) {
        if let Some((found, _)) = self.inventory.lock().objects.get_mut(id) {
            change(found);
        }
    }

    async fn send<T: Send>(&self, effect: impl FnOnce() -> Result<T, Refusal> + Send) -> Result<(Option<T>, Operation), ProviderError> {
        let (takes_effect, operation) = {
            let mut inventory = self.inventory.lock();
            let is_followed = inventory.outcome.is_some() || !self.completion_delay.is_zero();
            let operation = if is_followed { Operation::new(inventory.sent.len()) } else { Operation::default() };
            inventory.sent.push(Instant::now());
            (inventory.outcome.as_ref().is_none_or(|(_, applies)| *applies), operation)
        };
        let request = async {
            let result = takes_effect.then(effect).transpose().map_err(|refusal| self.provider().refuse("the order", refusal))?;
            OptionFuture::from((!self.reply_delay.is_zero()).then(|| sleep(self.reply_delay))).await;
            Ok((result, operation))
        };
        self.point.call(request, || lost_reply().unconfirmed()).await
    }
}

#[async_trait]
impl Scope for Servers {
    fn provider(&self) -> Provider { Provider::Digitalocean }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn progress(&self, receipt: &serde_json::Value) -> Result<Progress, ProviderError> {
        let poll = async {
            let index = self.provider().decode::<usize>(receipt)?;
            let inventory = self.inventory.lock();
            let remaining = inventory.sent.get(index).map_or(Duration::ZERO, |sent| (*sent + self.reply_delay + self.completion_delay).saturating_duration_since(Instant::now()));
            Ok(match &inventory.outcome {
                Some((progress, _)) => progress.clone(),
                None if remaining.is_zero() => Progress::Finished,
                None => Progress::Pending { after: Some(remaining) },
            })
        };
        self.point.call(poll, lost_reply).await
    }
}

#[async_trait]
impl Supplier<Server> for Servers {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: self.ownership, idempotency: self.idempotency } }

    fn list(&self) -> Discovery<'_, Server> {
        let read = async {
            let mut inventory = self.inventory.lock();
            inventory.read_error.map_or(Ok(()), |refusal| Err(self.provider().refuse("the listing", refusal)))?;
            let is_marked = self.ownership != Ownership::Unrecorded;
            let found = inventory.observations().into_iter().map(|found| Observation { owner: found.owner.filter(|_| is_marked), ..found }).collect::<Vec<_>>();
            inventory.remaining_reads = inventory.remaining_reads.map(|left| left.saturating_sub(1));
            if inventory.remaining_reads == Some(0) {
                inventory.objects.clear();
            }
            Ok(found)
        };
        stream::once(self.point.call(read, lost_reply)).map_ok(|found| stream::iter(found.into_iter().map(Ok))).try_flatten().boxed()
    }

    async fn create(&self, size: <Server as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let create = || {
            let mut inventory = self.inventory.lock();
            let existing = match self.idempotency {
                Idempotency::Name | Idempotency::Token { .. } => inventory.objects.values().find(|(found, _)| found.is_owned_by(owner)).map(|(found, _)| found.identity.id.clone()),
                Idempotency::None => None,
            };
            if let Some(id) = existing {
                return Ok(id);
            }
            let id = inventory.insert(Server::new(size), Some(Owner::Request(owner))).identity.id;
            let failure = match &inventory.outcome {
                Some((Progress::Failed { reason }, _)) => Some(reason.clone()),
                _ => (inventory.failing > 0).then(|| "no capacity".to_owned()),
            };
            inventory.failing = inventory.failing.saturating_sub(1);
            if let Some((found, ready_at)) = inventory.objects.get_mut(&id) {
                (found.condition, *ready_at) = (failure.map_or(Condition::Ready, Condition::Failed), Instant::now() + self.reply_delay + self.completion_delay);
            }
            Ok(id)
        };
        self.send(create).await.map(|(id, operation)| Submission { id, operation })
    }

    async fn mark(&self, found: &Observation<Server>, owner: Uuid) -> Result<Operation, ProviderError> {
        let mark = || {
            self.alter(&found.identity.id, |server| server.owner = Some(Owner::Request(owner)));
            Ok(())
        };
        self.send(mark).await.map(|(_, operation)| operation)
    }

    async fn apply(&self, found: &Observation<Server>, update: &<Server as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let apply = || (self.update)(found.observed, *update).map(|observed| self.alter(&found.identity.id, |server| server.observed = observed));
        self.send(apply).await.map(|(_, operation)| operation)
    }

    async fn delete(&self, found: &Observation<Server>, _: Uuid) -> Result<Operation, ProviderError> {
        self.send(|| Ok(self.inventory.lock().objects.remove(&found.identity.id))).await.map(|(_, operation)| operation)
    }
}

fn lost_reply() -> ProviderError { Provider::Digitalocean.refuse("the request", "its reply was lost") }
