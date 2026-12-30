use core::fmt::Display;
use core::{future::ready, iter, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::{BoxFuture, FutureExt};
use futures::{StreamExt, TryStreamExt, stream};
use object_store::path::Path;
use tokio::sync::{Mutex, watch};
use tokio::time::sleep;
use uuid::Uuid;

use crate::changes::Notices;
use crate::encryption::{Readers, Seal, Vault};
use crate::errors::StateFailure;
use crate::head::{Active, ClaimRecord, Head};
use crate::journal::{Settled, Writer};
use crate::lease::{Fence, LeaseGuard};
use crate::object::Revision;
use crate::partition::{Loaded, MAX_CONCURRENT_REQUESTS, Partition, Superseded};
use crate::records::{Address, Change, Draft, Fingerprint, Snapshot, Value};
use crate::scope::{Holder, Scope};

// --- [VALUES] --------------------------------------------------------------------------

const SHORTEST_PAUSE: Duration = Duration::from_millis(100);

const CONTENTION: ExponentialBuilder = ExponentialBuilder::new().with_min_delay(SHORTEST_PAUSE).with_max_delay(Duration::from_secs(2)).without_max_times().with_jitter();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Changes<A, V> {
    scope: Scope,
    written: BTreeMap<u64, Vec<Change<A, V>>>,
    writer: Writer<(Vec<Change<A, V>>, Snapshot<A, V>)>,
}

impl<A, V> Changes<A, V> {
    fn since(&self, record: Option<&ClaimRecord>) -> Vec<&Change<A, V>> { self.written.range(record.map_or(0, |record| record.compacted) + 1..).flat_map(|(_, changes)| changes).collect() }
}

#[derive(Debug)]
#[must_use]
pub struct Claim<A, V> {
    fence: Fence,
    pub(crate) seal: Seal,
    initial: Snapshot<A, V>,
    state: watch::Sender<Snapshot<A, V>>,
    changes: Mutex<Changes<A, V>>,
    _guard: LeaseGuard,
}

impl<A: Address, V: Value> Claim<A, V> {
    fn new(partition: &Partition, ClaimRecord { id, scope, .. }: ClaimRecord, guard: LeaseGuard, seal: Seal, initial: Snapshot<A, V>) -> Self {
        let state = watch::Sender::new(initial.within(&scope));
        let changes = Mutex::new(Changes { scope, written: BTreeMap::new(), writer: Writer::new(partition.journal(id)) });
        guard.fence.lease.open();
        Self { fence: guard.fence.clone(), seal, initial, state, changes, _guard: guard }
    }

    pub const fn partition(&self) -> &Partition { &self.fence.partition }

    #[must_use]
    pub const fn id(&self) -> Uuid { self.fence.claim }

    #[must_use]
    pub const fn found(&self) -> &Snapshot<A, V> { &self.initial }

    #[must_use]
    pub fn state(&self) -> Snapshot<A, V> { self.state.borrow().clone() }

    // --- [CHANGES]

    pub async fn set(&self, address: A, value: Option<V>) -> Result<(), StateFailure> { self.update(|draft| draft.set(address, value)).await }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Draft<'_, A, V>) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        let mut changes = self.changes.lock().await;
        self.fence.require_open()?;
        self.settle(&mut changes).await?;
        let mut draft = Draft { state: self.state(), changes: Vec::new(), scope: &changes.scope };
        let output = change(&mut draft)?;
        let Draft { state, changes: drafted, .. } = draft;
        if !drafted.is_empty() {
            let contents = self.seal.seal(&changes.writer.path(), serde_json::to_vec(&drafted).map_err(StateFailure::from)?)?;
            changes.writer.stage(contents, (drafted, state));
            self.settle(&mut changes).await?;
        }
        drop(changes);
        self.require_current().await?;
        Ok(output)
    }

    pub async fn require_basis(&self, planned: &BTreeMap<A, Fingerprint>, accepted: impl Fn(&A, &V) -> bool) -> Result<(), StateFailure> {
        self.settle(&mut *self.changes.lock().await).await?;
        self.require_current().await?;
        let state = self.state();
        let is_expected = |address: &A, value: &V| Ok::<_, serde_json::Error>(planned.get(address) == Some(&Fingerprint::of(value)?) || accepted(address, value));
        let differing = state.iter().find_map(|(address, value)| is_expected(address, value).map(|is_expected| (!is_expected).then_some(address)).transpose()).transpose()?;
        let changed = differing.or_else(|| planned.keys().find(|address| state.get(address).is_none()));
        changed.map_or(Ok(()), |address| Err(StateFailure::Changed { partition: self.partition().name(), address: address.to_string() }))
    }

    async fn settle(&self, changes: &mut Changes<A, V>) -> Result<(), StateFailure> {
        self.fence.require_live()?;
        let position = changes.writer.position();
        match changes.writer.settle().await? {
            Settled::Idle => Ok(()),
            Settled::Written((written, state)) => {
                changes.written.insert(position, written);
                self.state.send_replace(state);
                Ok(())
            }
            Settled::Closed => Err(self.fence.lost()),
        }
    }

    // --- [OWNERSHIP]

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.fence.confirm().await }

    pub fn fence(&self) -> impl Fn() -> BoxFuture<'static, Result<(), StateFailure>> + Send + Sync + use<A, V> {
        let fence = self.fence.clone();
        move || {
            let fence = fence.clone();
            async move { fence.pass().await }.boxed()
        }
    }

    pub async fn expiring(&self, margin: Duration) -> Duration { self.fence.lease.expiring(margin).await }

    pub async fn ended(&self) -> StateFailure {
        self.fence.lease.expiring(Duration::ZERO).await;
        self.partition().ended()
    }

    pub async fn narrow(&self, scope: Scope) -> Result<(), StateFailure> {
        let (partition, id) = (self.partition(), self.id());
        let (mut changes, object) = (self.changes.lock().await, partition.head());
        scope.excess(&changes.scope).map_or(Ok(()), |address| Err(StateFailure::unclaimed(&address)))?;
        self.fence.require_open()?;
        self.settle(&mut changes).await?;
        let narrowing = object.revise(async |head: Option<&Head>| {
            let head = head.and_then(|head| head.claimed_by(id)).ok_or_else(|| self.fence.lost())?;
            let written = changes.since(head.status.record(id));
            let Some((head, superseded)) = partition.compact(head, &written).await? else { return Ok(Revision::Outdated) };
            self.fence.require_open()?;
            changes.scope.clone_from(&scope);
            self.state.send_modify(|state| *state = state.narrowed(&scope));
            let next = head.narrowed(id, &scope, changes.writer.position() - 1);
            Ok::<_, StateFailure>(Revision::Replace(next.clone().into(), (next, superseded)))
        });
        let (head, superseded) = narrowing.await?;
        partition.remove_superseded(superseded, &head, &self.fence).await;
        Ok(())
    }

    pub async fn release(&self) -> Result<(), StateFailure> {
        let (partition, id) = (self.partition(), self.id());
        self.fence.lease.close();
        let mut changes = self.changes.lock().await;
        self.settle(&mut changes).await?;
        let object = partition.head();
        let releasing = object.revise(async |head: Option<&Head>| {
            let Some(head) = head.and_then(|head| head.claimed_by(id)) else { return Ok(Revision::Keep(None)) };
            let written = changes.since(head.status.record(id));
            let Some((head, superseded)) = partition.compact(head, &written).await? else { return Ok(Revision::Outdated) };
            self.fence.require_live()?;
            let next = head.without(id);
            Ok::<_, StateFailure>(Revision::Replace(next.clone().into(), Some((next, superseded))))
        });
        let released = Box::pin(releasing).await?;
        self.fence.lease.end();
        let (head, superseded) = released.ok_or_else(|| partition.ended())?;
        partition.remove_superseded(superseded, &head, &self.fence).await;
        Ok(())
    }

    pub async fn reset(self) -> Result<(), StateFailure> {
        self.require_scope(&Scope::everything()).await?;
        let (partition, id, object) = (self.partition(), self.id(), self.partition().head());
        let resetting = object.revise(async |head: Option<&Head>| {
            let (listed, attachments) = tokio::join!(partition.list_records(), partition.list_attachments());
            let head = head.and_then(|head| head.claimed_by(id)).ok_or_else(|| self.fence.lost())?;
            let superseded = Superseded { ended: head.status.ended(), listed: listed? };
            self.fence.require_open()?;
            let empty = head.reset();
            Ok::<_, StateFailure>(Revision::Replace(empty.clone().into(), (empty, superseded, attachments?)))
        });
        let (head, superseded, attachments) = match Box::pin(resetting).await {
            Err(failure) => {
                drop(self.release().await);
                return Err(failure);
            }
            reset => reset?,
        };
        self.fence.lease.end();
        partition.remove_superseded(superseded, &head, &self.fence).await;
        partition.remove_records(attachments).await
    }

    async fn require_scope(&self, scope: &Scope) -> Result<(), StateFailure> {
        let excess = scope.excess(&self.changes.lock().await.scope);
        excess.map_or(Ok(()), |address| Err(StateFailure::unclaimed(&address)))
    }

    pub(crate) async fn require_writes(&self, address: &impl Display) -> Result<(), StateFailure> {
        self.changes.lock().await.scope.writes(address).ok_or_else(|| StateFailure::unclaimed(address))?;
        self.require_current().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partition {
    // --- [CLAIMS]

    pub async fn claim<A: Address, V: Value>(&self, scope: Scope, holder: &Holder) -> Result<Claim<A, V>, StateFailure> { self.claim_until(scope, holder, ready(())).await }

    pub async fn claim_until<A: Address, V: Value>(&self, scope: Scope, holder: &Holder, stop: impl Future) -> Result<Claim<A, V>, StateFailure> {
        let record = ClaimRecord::new(holder, scope, false);
        let guard = self.acquire_lease(record.id).await?;
        let (mut stop, mut pauses, mut notices) = (pin!(stop), CONTENTION.build(), Notices::new(&self.store, &self.root));
        let loaded = loop {
            let entering = self.enter(&record, &guard.fence, false, async |head| {
                let loaded = self.load(head, |other| other.id != record.id).await?;
                loaded.head.status.record(record.id).is_some_and(|record| !record.ended).ok_or_else(|| self.ended())?;
                Ok(loaded)
            });
            let refused = match Box::pin(entering).await {
                Err(refused @ StateFailure::Held { .. }) => refused,
                settled => break settled,
            };
            let pausing = async {
                notices.next(pauses.next().unwrap_or(self.lease)).await;
                sleep(SHORTEST_PAUSE).await;
            };
            tokio::select! {
                biased;
                _ = stop.as_mut() => break Err(refused),
                () = pausing => (),
            }
        };
        match loaded {
            Ok(Loaded { seal, state, .. }) => Ok(Claim::new(self, record, guard, seal, state)),
            Err(refused) => {
                drop(self.store.remove(&guard.fence.lease_path()).await);
                Err(refused)
            }
        }
    }

    pub async fn take_over(&self, scope: &Scope) -> Result<Vec<Holder>, StateFailure> {
        let rivals = self.read_head().await?.iter().flat_map(Head::claims).filter(|record| !record.ended && scope.conflict(&record.scope).is_some()).map(|record| record.id).collect::<BTreeSet<_>>();
        self.end(&rivals).await
    }

    pub(crate) async fn end(&self, claims: &BTreeSet<Uuid>) -> Result<Vec<Holder>, StateFailure> {
        self.close_logs(claims).await?;
        let object = self.head();
        let ending = object.revise(async |head: Option<&Head>| {
            let ended = head.into_iter().flat_map(Head::claims).filter(|record| !record.ended && claims.contains(&record.id)).map(|record| record.holder.clone()).collect::<Vec<_>>();
            Ok(match head {
                Some(head) if !ended.is_empty() => Revision::Replace(self.active(head.clone())?.ending(claims).into(), ended),
                Some(_) | None => Revision::Keep(ended),
            })
        });
        ending.await
    }

    // --- [REGISTRATION]

    pub(crate) async fn enter<T>(&self, record: &ClaimRecord, fence: &Fence, displaces: bool, load: impl AsyncFnOnce(Head<Active>) -> Result<T, StateFailure>) -> Result<T, StateFailure> {
        self.require_free_ancestors(Some(fence)).await?;
        let head = self.register(record, fence, displaces).await?;
        let (loaded, free) = tokio::join!(load(head), self.require_free_ancestors(Some(fence)));
        match free.and(loaded) {
            Err(refused) => {
                drop(self.withdraw(fence).await);
                Err(refused)
            }
            entered => entered,
        }
    }

    pub(crate) async fn withdraw(&self, fence: &Fence) -> Result<(), StateFailure> {
        let object = self.head();
        let withdrawing = object.revise(async |head: Option<&Head>| {
            let head = head.and_then(|head| head.claimed_by(fence.claim));
            Ok(head.map_or(Revision::Keep(()), |head| Revision::Replace(head.without(fence.claim).into(), ())))
        });
        withdrawing.await
    }

    async fn register(&self, record: &ClaimRecord, fence: &Fence, displaces: bool) -> Result<Head<Active>, StateFailure> {
        let (object, everything) = (self.head(), Scope::everything());
        let registering = object.revise(async |head: Option<&Head>| {
            let head = match head {
                Some(head) => self.active(head.clone())?,
                None => self.first_head().await?,
            };
            if head.status.record(record.id).is_some() {
                return Ok(Revision::Keep((head, Superseded::default())));
            }
            Seal::of(head.vault.as_ref(), self.key.as_deref())?;
            let is_unsealed = self.key.is_some() && head.vault.is_none() && !record.covers_children;
            let rivals = self.rivals_to_end(&head.status, if is_unsealed { &everything } else { &record.scope }, fence, displaces).await?;
            self.close_logs(&rivals).await?;
            let head = head.ending(&rivals);
            let sealed = if is_unsealed { self.refold(head, self.inherited_readers().await?).await? } else { Some((head, Superseded::default())) };
            let Some((head, superseded)) = sealed else { return Ok(Revision::Outdated) };
            let next = head.registered(record.clone());
            Ok::<_, StateFailure>(Revision::Replace(next.clone().into(), (next, superseded)))
        });
        let (head, superseded) = Box::pin(registering).await?;
        self.remove_superseded(superseded, &head, fence).await;
        Ok(head)
    }

    pub(crate) async fn rivals_to_end(&self, active: &Active, scope: &Scope, fence: &Fence, displaces: bool) -> Result<BTreeSet<Uuid>, StateFailure> {
        let judging = stream::iter(active.rivals(scope)).then(async |(rival, contested)| {
            (displaces || self.is_abandoned(rival.id, Some(fence)).await?).ok_or_else(|| self.held(rival, contested.name()))?;
            Ok::<_, StateFailure>(rival.id)
        });
        judging.try_collect().await
    }

    pub(crate) async fn require_free_ancestors(&self, fence: Option<&Fence>) -> Result<Vec<(Self, Head<Active>)>, StateFailure> {
        let ancestors = self.ancestors().await?;
        let claims = ancestors.iter().flat_map(|(ancestor, head)| head.status.claims.iter().filter(|record| !record.ended && record.covers_children).map(move |record| (ancestor, record)));
        let ending = stream::iter(claims).then(async |(ancestor, record)| {
            ancestor.is_abandoned(record.id, fence).await?.ok_or_else(|| ancestor.held(record, None))?;
            ancestor.end(&BTreeSet::from([record.id])).await.map(drop)
        });
        ending.try_collect::<()>().await?;
        Ok(ancestors)
    }

    pub(crate) async fn ancestors(&self) -> Result<Vec<(Self, Head<Active>)>, StateFailure> {
        let roots = iter::successors(self.root.parent(), Path::parent);
        let reading = stream::iter(roots).map(async |root| {
            let ancestor = Self { root, ..self.clone() };
            let head = ancestor.read_head().await?.map(|head| ancestor.active(head)).transpose()?;
            Ok::<_, StateFailure>(head.map(|head| (ancestor, head)))
        });
        reading.buffered(MAX_CONCURRENT_REQUESTS).try_filter_map(|ancestor| ready(Ok(ancestor))).try_collect().await
    }

    fn held(&self, record: &ClaimRecord, address: Option<&str>) -> StateFailure {
        StateFailure::Held { partition: self.name(), address: address.map(str::to_owned), holder: Box::new(record.holder.clone()) }
    }

    pub(crate) async fn close_logs(&self, claims: &BTreeSet<Uuid>) -> Result<(), StateFailure> {
        let closing = stream::iter(claims.iter().copied()).map(async |claim| self.journal(claim).close().await);
        Ok(closing.buffer_unordered(MAX_CONCURRENT_REQUESTS).try_collect::<()>().await?)
    }

    // --- [CHECKPOINTS]

    async fn compact<A: Address, V: Value>(&self, head: Head<Active>, written: &[&Change<A, V>]) -> Result<Option<(Head<Active>, Superseded)>, StateFailure> {
        let ended = head.status.ended();
        let is_settled = written.is_empty() && ended.is_empty();
        let compacting = async {
            if is_settled {
                return Ok(Some(head));
            }
            let Some(records) = self.records(&head, |record| record.ended).await? else { return Ok(None) };
            let changes = serde_json::to_vec(&self.decode::<A, V>(&records).await?.replayed(written.iter().copied()).changes())?;
            let former = head.status.checkpoint.map(|id| self.checkpoint(id));
            let is_current = records.lists.iter().any(|(path, list)| Some(path) == former.as_ref() && *list == changes);
            let checkpoint = if is_current { head.status.checkpoint } else { self.save(changes, &records.seal).await? };
            let vault = head.vault.clone();
            Ok::<_, StateFailure>(Some(head.compacted(checkpoint, vault)))
        };
        self.superseding(ended, compacting).await
    }

    pub(crate) async fn refold(&self, head: Head<Active>, readers: Option<Readers>) -> Result<Option<(Head<Active>, Superseded)>, StateFailure> {
        let ended = head.status.ended();
        let refolding = async {
            let Some(records) = self.records(&head, |record| record.ended).await? else { return Ok(None) };
            let (vault, seal) = Vault::create(readers)?;
            let checkpoint = self.save(records.joined()?, &seal).await?;
            Ok::<_, StateFailure>(Some(head.compacted(checkpoint, vault)))
        };
        self.superseding(ended, refolding).await
    }

    async fn superseding(&self, ended: BTreeSet<Uuid>, folding: impl Future<Output = Result<Option<Head<Active>>, StateFailure>>) -> Result<Option<(Head<Active>, Superseded)>, StateFailure> {
        let (listed, folded) = tokio::join!(self.list_records(), folding);
        Ok(folded?.map(|head| (head, Superseded { ended, listed: listed.unwrap_or_default() })))
    }
}
