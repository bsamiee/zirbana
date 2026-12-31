use core::fmt::Display;
use core::{future::ready, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use backon::{BackoffBuilder, ExponentialBuilder};
use bytes::Bytes;
use futures::future::{BoxFuture, FutureExt};
use futures::{StreamExt, TryStreamExt, stream};
use object_store::path::Path;
use tokio::sync::{Mutex, watch};
use tokio::time::sleep;
use uuid::Uuid;

use crate::changes::Notices;
use crate::encryption::Seal;
use crate::errors::{StateFailure, Unreleased};
use crate::head::{Active, ClaimRecord, Head, Superseded};
use crate::lease::{Fence, LeaseGuard};
use crate::object::Revision;
use crate::partition::{Loaded, MAX_CONCURRENT_REQUESTS, Partition};
use crate::records::{Address, Draft, Fingerprint, Snapshot, Value};
use crate::scope::{Holder, Scope};
use crate::store::write_confirmed;

// --- [VALUES] --------------------------------------------------------------------------

const SHORTEST_PAUSE: Duration = Duration::from_millis(100);

const CONTENTION: ExponentialBuilder = ExponentialBuilder::new().with_min_delay(SHORTEST_PAUSE).with_max_delay(Duration::from_secs(2)).without_max_times().with_jitter();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Pending<A, V> {
    path: Path,
    sealed: Bytes,
    changes: Vec<u8>,
    state: Snapshot<A, V>,
}

#[derive(Debug)]
struct Log<A, V> {
    scope: Scope,
    written: Vec<(Path, Vec<u8>)>,
    pending: Option<Pending<A, V>>,
}

impl<A, V> Log<A, V> {
    const fn position(&self) -> u64 { self.written.len() as u64 + 1 }

    fn since(&self, head: &Head<Active>, claim: Uuid) -> Vec<(Path, Vec<u8>)> {
        let compacted = head.stage.record(claim).map_or(0, |record| record.compacted);
        (1..).zip(&self.written).filter(|(position, _)| *position > compacted).map(|(_, entry)| entry.clone()).collect()
    }
}

#[derive(Debug)]
#[must_use]
pub struct Claim<A, V> {
    guard: LeaseGuard,
    pub(crate) seal: Seal,
    initial: Snapshot<A, V>,
    state: watch::Sender<Snapshot<A, V>>,
    log: Mutex<Log<A, V>>,
}

impl<A: Address, V: Value> Claim<A, V> {
    fn new(guard: LeaseGuard, scope: Scope, seal: Seal, initial: Snapshot<A, V>) -> Self {
        let state = watch::Sender::new(initial.within(&scope));
        guard.open();
        Self { guard, seal, initial, state, log: Mutex::new(Log { scope, written: Vec::new(), pending: None }) }
    }

    pub fn partition(&self) -> &Partition { &self.guard.partition }

    pub fn id(&self) -> Uuid { self.guard.claim }

    pub const fn found(&self) -> &Snapshot<A, V> { &self.initial }

    pub fn state(&self) -> Snapshot<A, V> { self.state.borrow().clone() }

    // --- [CHANGES]

    pub async fn set(&self, address: A, value: Option<V>) -> Result<(), StateFailure> { self.update(|draft| draft.set(address, value)).await }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Draft<'_, A, V>) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        let mut log = self.log.lock().await;
        self.guard.require_open()?;
        self.settle(&mut log).await?;
        let mut draft = Draft { state: self.state(), changes: Vec::new(), scope: &log.scope };
        let output = change(&mut draft)?;
        let Draft { state, changes, .. } = draft;
        if !changes.is_empty() {
            let changes = serde_json::to_vec(&changes).map_err(StateFailure::from)?;
            let path = self.partition().entry(self.id(), log.position());
            let sealed = self.seal.seal(&path, changes.clone())?.into();
            log.pending = Some(Pending { path, sealed, changes, state });
            self.settle(&mut log).await?;
        }
        drop(log);
        self.require_current().await?;
        Ok(output)
    }

    pub async fn retain(&self, is_kept: impl Fn(&A, &V) -> bool) -> Result<(), StateFailure> {
        self.update(|draft| self.state().iter().filter(|(address, value)| !is_kept(address, value)).try_for_each(|(address, _)| draft.set(address.clone(), None))).await
    }

    pub async fn require_basis(&self, planned: &BTreeMap<A, Fingerprint>, accepted: impl Fn(&A, &V) -> bool) -> Result<(), StateFailure> {
        self.settle(&mut *self.log.lock().await).await?;
        self.require_current().await?;
        let state = self.state();
        let is_expected = |address: &A, value: &V| Ok::<_, serde_json::Error>(planned.get(address) == Some(&Fingerprint::of(value)?) || accepted(address, value));
        let differing = state.iter().find_map(|(address, value)| is_expected(address, value).map(|is_expected| (!is_expected).then_some(address)).transpose()).transpose()?;
        let changed = differing.or_else(|| planned.keys().find(|address| state.get(address).is_none()));
        changed.map_or(Ok(()), |address| Err(StateFailure::Changed { partition: self.partition().name(), address: address.to_string() }))
    }

    async fn settle(&self, log: &mut Log<A, V>) -> Result<(), StateFailure> {
        self.guard.require_live()?;
        let Some(Pending { path, sealed, .. }) = &log.pending else { return Ok(()) };
        write_confirmed(&*self.partition().store, path, None, sealed).await?.ok_or_else(|| self.guard.lost())?;
        log.pending.take().into_iter().for_each(|Pending { path, changes, state, .. }| {
            log.written.push((path, changes));
            self.state.send_replace(state);
        });
        Ok(())
    }

    // --- [OWNERSHIP]

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.guard.confirm().await }

    pub(crate) async fn require_writes(&self, address: &impl Display) -> Result<(), StateFailure> {
        self.log.lock().await.scope.writes(address).ok_or_else(|| StateFailure::unclaimed(address))?;
        self.require_current().await
    }

    pub fn fence(&self) -> impl Fn() -> BoxFuture<'static, Result<(), StateFailure>> + Send + Sync + use<A, V> {
        let fence = self.guard.fence.clone();
        move || {
            let fence = fence.clone();
            async move { fence.pass().await }.boxed()
        }
    }

    pub async fn expiring(&self, margin: Duration) -> Duration { self.guard.expiring(margin).await }

    pub async fn ended(&self) -> StateFailure {
        self.guard.expiring(Duration::ZERO).await;
        self.partition().ended()
    }

    pub async fn during<T, E: From<Unreleased<E>>>(self, work: impl AsyncFnOnce(&Self) -> Result<T, E>) -> Result<T, E> {
        let worked = Box::pin(work(&self)).await;
        match (worked, self.release().await) {
            (Ok(output), released) => {
                released.unwrap_or_else(
                    |failure| tracing::warn!(partition = %self.partition(), error = %Report::new(failure), "could not release a claim whose work is done. Its addresses are free once its lease ends"),
                );
                Ok(output)
            }
            (Err(failure), Ok(())) => Err(failure),
            (Err(failure), Err(release)) => Err(Unreleased { failure, release }.into()),
        }
    }

    // --- [ENDS]

    pub async fn narrow(&self, scope: Scope) -> Result<(), StateFailure> {
        let (partition, id, mut log) = (self.partition(), self.id(), self.log.lock().await);
        scope.excess(&log.scope).map_or(Ok(()), |address| Err(StateFailure::unclaimed(&address)))?;
        self.guard.require_open()?;
        self.settle(&mut log).await?;
        let narrowing = partition.change(async |head: Option<&Head>| {
            let head = self.guard.held(head)?;
            let written = log.since(&head, id);
            let Some(head) = partition.compacted(head, written, &self.seal).await? else { return Ok(Revision::Outdated) };
            self.guard.require_open()?;
            log.scope.clone_from(&scope);
            self.state.send_modify(|state| *state = state.narrowed(&scope));
            let next = head.narrowed(id, &scope, log.position() - 1);
            Ok::<_, StateFailure>(Revision::Replace(next.clone().into(), next.stage))
        });
        let stage = narrowing.await?;
        partition.sweep(stage, Some(&self.guard)).await;
        Ok(())
    }

    pub async fn release(&self) -> Result<(), StateFailure> {
        let (partition, id) = (self.partition(), self.id());
        self.guard.close();
        let mut log = self.log.lock().await;
        self.settle(&mut log).await?;
        let releasing = partition.change(async |head: Option<&Head>| {
            let Some(head) = head.and_then(|head| head.claimed_by(id)) else { return Ok(Revision::Keep(None)) };
            let written = log.since(&head, id);
            let Some(head) = partition.compacted(head, written, &self.seal).await? else { return Ok(Revision::Outdated) };
            self.guard.require_live()?;
            let next = head.without(id);
            Ok::<_, StateFailure>(Revision::Replace(next.clone().into(), Some(next.stage)))
        });
        let released = Box::pin(releasing).await?;
        self.guard.end();
        partition.sweep(released.ok_or_else(|| partition.ended())?, Some(&self.guard)).await;
        Ok(())
    }

    pub async fn reset(self) -> Result<(), StateFailure> {
        let partition = self.partition();
        let excess = Scope::everything().excess(&self.log.lock().await.scope);
        excess.map_or(Ok(()), |address| Err(StateFailure::unclaimed(&address)))?;
        let resetting = partition.change(async |head: Option<&Head>| {
            let (records, attached) = tokio::join!(partition.list_records(), partition.list_attached());
            let head = self.guard.held(head)?;
            self.guard.require_open()?;
            let superseded = Superseded { ended: head.stage.ended(), listed: records? };
            Ok::<_, StateFailure>(Revision::Replace(head.reset().into(), (superseded, attached?)))
        });
        match Box::pin(resetting).await {
            Err(failure) => {
                drop(self.release().await);
                Err(failure)
            }
            Ok((superseded, attached)) => {
                self.guard.end();
                partition.sweep(Active { superseded, ..Active::default() }, Some(&self.guard)).await;
                partition.remove_all(attached).await
            }
        }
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
            let entering = self.enter(&record, &guard, false, async |head| {
                let loaded = self.load(Some(head), |other| other.id != record.id).await?;
                loaded.filter(|loaded| loaded.head.stage.record(record.id).is_some_and(|record| !record.ended)).ok_or_else(|| self.ended())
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
            Ok(Loaded { seal, state, .. }) => Ok(Claim::new(guard, record.scope, seal, state)),
            Err(refused) => {
                guard.discard().await;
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
        let ending = self.change(async |head: Option<&Head>| {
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
        let head = self.register(record, fence, displaces).await?;
        let (loaded, above) = tokio::join!(load(head), self.free_ancestors(Some(fence)));
        match above.and(loaded) {
            Err(refused) => {
                drop(self.withdraw(fence).await);
                Err(refused)
            }
            entered => entered,
        }
    }

    pub(crate) async fn withdraw(&self, fence: &Fence) -> Result<(), StateFailure> {
        let withdrawing = self.change(async |head: Option<&Head>| {
            let head = head.and_then(|head| head.claimed_by(fence.claim));
            Ok(head.map_or(Revision::Keep(()), |head| Revision::Replace(head.without(fence.claim).into(), ())))
        });
        withdrawing.await
    }

    async fn register(&self, record: &ClaimRecord, fence: &Fence, displaces: bool) -> Result<Head<Active>, StateFailure> {
        let (everything, mut is_proven) = (Scope::everything(), false);
        let registering = self.change(async |head: Option<&Head>| {
            let Some(head) = head else { return Ok(Revision::Continue(Head::new().into())) };
            let head = self.active(head.clone())?;
            if head.stage.record(record.id).is_some() {
                return Ok(Revision::Keep(head));
            }
            let Some(above) = self.surveyed(&head, Some(fence), &mut is_proven).await? else { return Ok(Revision::Outdated) };
            let is_unsealed = self.key.is_some() && head.vault.is_none() && !record.covers_children;
            let seal = if is_unsealed { Seal::create(self.inherited(above).await?)? } else { Seal::of(head.vault.as_ref(), self.key.as_deref())? };
            let rivals = self.rivals_to_end(&head.stage, if is_unsealed { &everything } else { &record.scope }, fence, displaces).await?;
            self.close_logs(&rivals).await?;
            let head = head.ending(&rivals);
            let entered = if is_unsealed { self.compacted(head, Vec::new(), &seal).await? } else { Some(head) };
            let Some(next) = entered.map(|head| head.registered(record.clone())) else { return Ok(Revision::Outdated) };
            Ok::<_, StateFailure>(Revision::Replace(next.clone().into(), next))
        });
        let head = Box::pin(registering).await?;
        self.sweep(head.stage.clone(), Some(fence)).await;
        Ok(head)
    }

    pub(crate) async fn rivals_to_end(&self, active: &Active, scope: &Scope, fence: &Fence, displaces: bool) -> Result<BTreeSet<Uuid>, StateFailure> {
        let judging = stream::iter(active.rivals(scope)).then(async |(rival, contested)| {
            (displaces || self.is_abandoned(rival.id, Some(fence)).await?).ok_or_else(|| self.held(rival, contested.name()))?;
            Ok::<_, StateFailure>(rival.id)
        });
        judging.try_collect().await
    }

    pub(crate) async fn free_ancestors(&self, fence: Option<&Fence>) -> Result<Vec<Head<Active>>, StateFailure> {
        let ancestors = self.ancestors().await?;
        let claims = ancestors.iter().flat_map(|(ancestor, head)| head.stage.claims.iter().filter(|record| !record.ended && record.covers_children).map(move |record| (ancestor, record)));
        let ending = stream::iter(claims).then(async |(ancestor, record)| {
            ancestor.is_abandoned(record.id, fence).await?.ok_or_else(|| ancestor.held(record, None))?;
            ancestor.end(&BTreeSet::from([record.id])).await.map(drop)
        });
        ending.try_collect::<()>().await?;
        Ok(ancestors.into_iter().map(|(_, head)| head).collect())
    }

    fn held(&self, record: &ClaimRecord, address: Option<&str>) -> StateFailure {
        StateFailure::Held { partition: self.name(), address: address.map(str::to_owned), holder: Box::new(record.holder.clone()) }
    }

    pub(crate) async fn close_logs(&self, claims: &BTreeSet<Uuid>) -> Result<(), StateFailure> {
        let closing = stream::iter(claims.iter().copied()).map(async |claim| self.close_log(claim).await);
        closing.buffer_unordered(MAX_CONCURRENT_REQUESTS).try_collect::<()>().await
    }
}
