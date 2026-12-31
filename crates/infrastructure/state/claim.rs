use core::fmt::Display;
use core::future::{Ready, ready};
use core::sync::atomic::{AtomicBool, Ordering};
use core::{marker::PhantomData, pin::pin, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::nonpoison;

use backon::{BackoffBuilder, ExponentialBuilder};
use bytes::Bytes;
use futures::future::{BoxFuture, FutureExt};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use object_store::path::Path;
use tokio::sync::{Mutex, OnceCell};
use tokio::time::sleep;
use uuid::Uuid;

use crate::changes::Notices;
use crate::encryption::Seal;
use crate::errors::{StateFailure, Unreleased};
use crate::head::{ClaimRecord, Head};
use crate::lease::{Clock, Fence, LeaseGuard};
use crate::object::Revision;
use crate::partition::{Loaded, OBJECTS, Partition};
use crate::records::{Address, Change, Fingerprint, Snapshot, Value};
use crate::scope::{Holder, Scope, Subtree};

// --- [VALUES] --------------------------------------------------------------------------

const SHORTEST_PAUSE: Duration = Duration::from_millis(100);

const CONTENTION: ExponentialBuilder = ExponentialBuilder::new().with_min_delay(SHORTEST_PAUSE).with_max_delay(Duration::from_secs(2)).without_max_times().with_jitter();

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug)]
#[must_use = "it claims nothing until it is awaited"]
pub struct ClaimRequest<'env, A, V, Stop = Ready<()>> {
    partition: &'env Partition,
    scope: Scope,
    holder: &'env Holder,
    stop: Stop,
    claim: PhantomData<fn() -> Claim<A, V>>,
}

impl<'env, A: Address, V: Value, Stop: Future> ClaimRequest<'env, A, V, Stop> {
    pub fn until<Next: Future>(self, stop: Next) -> ClaimRequest<'env, A, V, Next> {
        let Self { partition, scope, holder, claim, .. } = self;
        ClaimRequest { partition, scope, holder, stop, claim }
    }

    pub async fn during<T, E: From<StateFailure> + From<Unreleased<E>>>(self, work: impl AsyncFnOnce(&Claim<A, V>) -> Result<T, E>) -> Result<T, E> { self.acquire().await?.during(work).await }

    async fn acquire(self) -> Result<Claim<A, V>, StateFailure> {
        let Self { partition, scope, holder, stop, .. } = self;
        let load = async |head: Head, claim: Uuid, _: &Attempt| {
            let loaded = partition.load(Some(head), |other| other.id != claim).await?;
            loaded.filter(|loaded| loaded.head.claim(claim).is_some()).ok_or_else(|| partition.ended())
        };
        let record = |id: Uuid| ClaimRecord { id, holder: holder.clone(), scope: scope.clone(), .. };
        let (guard, Loaded { seal, state, .. }) = partition.enter(record, &[], stop, load).await?;
        let within = state.within(&scope);
        let view = nonpoison::Mutex::new(View { scope, state: within });
        Ok(Claim { guard, seal, found: state, view, log: Mutex::new(Log { written: Vec::new(), pending: None }) })
    }
}

impl<A: Address, V: Value, Stop: Future> IntoFuture for ClaimRequest<'_, A, V, Stop> {
    type Output = Result<Claim<A, V>, StateFailure>;

    type IntoFuture = impl Future<Output = Self::Output>;

    fn into_future(self) -> Self::IntoFuture { self.acquire() }
}

// --- [CLAIMS]

#[derive(Debug)]
struct View<A, V> {
    scope: Scope,
    state: Snapshot<A, V>,
}

#[derive(Debug)]
struct Pending<A, V> {
    path: Path,
    sealed: Bytes,
    changes: Vec<u8>,
    state: Snapshot<A, V>,
}

#[derive(Debug)]
struct Log<A, V> {
    written: Vec<(Path, Vec<u8>)>,
    pending: Option<Pending<A, V>>,
}

#[derive(Debug)]
#[must_use]
pub struct Claim<A, V> {
    guard: LeaseGuard,
    pub(crate) seal: Seal,
    found: Snapshot<A, V>,
    view: nonpoison::Mutex<View<A, V>>,
    log: Mutex<Log<A, V>>,
}

impl<A: Address, V: Value> Claim<A, V> {
    pub fn partition(&self) -> &Partition { &self.guard.partition }

    pub fn id(&self) -> Uuid { self.guard.claim }

    pub const fn found(&self) -> &Snapshot<A, V> { &self.found }

    pub fn state(&self) -> Snapshot<A, V> { self.view.lock().state.clone() }

    // --- [CHANGES]

    pub async fn set(&self, address: A, value: Option<V>) -> Result<(), StateFailure> { self.update(|state| state.set(address, value)).await }

    pub async fn update<T>(&self, change: impl FnOnce(&mut Snapshot<A, V>) -> T) -> Result<T, StateFailure> { self.try_update(|state| Ok(change(state))).await }

    pub async fn try_update<T, E: From<StateFailure>>(&self, change: impl FnOnce(&mut Snapshot<A, V>) -> Result<T, E>) -> Result<T, E> {
        let mut log = self.log.lock().await;
        self.guard.require_open()?;
        self.settle(&mut log).await?;
        let former = self.state();
        let mut state = former.clone();
        let output = change(&mut state)?;
        let changes = state.changes_since(&former).map_err(StateFailure::from)?;
        changes.iter().try_for_each(|Change(address, _)| self.require_scope(address))?;
        if !changes.is_empty() {
            let changes = serde_json::to_vec(&changes).map_err(StateFailure::from)?;
            let path = self.partition().entry(self.id(), log.written.len() + 1);
            let sealed = self.seal.seal(&path, changes.clone())?.into();
            log.pending = Some(Pending { path, sealed, changes, state: state.following(&former) });
            self.settle(&mut log).await?;
        }
        drop(log);
        self.require_current().await?;
        Ok(output)
    }

    pub async fn require_basis(&self, planned: &BTreeMap<A, Fingerprint>, accepted: impl Fn(&A, &V) -> bool) -> Result<(), StateFailure> {
        self.try_update(|state| {
            let current = state.basis()?;
            let has_changed = |&address: &&A| current.get(address) != planned.get(address) && state.get(address).is_none_or(|value| !accepted(address, value));
            let changed = current.keys().merge(planned.keys()).dedup().find(has_changed);
            changed.map_or(Ok(()), |address| Err(StateFailure::Changed { partition: self.partition().name(), address: address.to_string() }))
        })
        .await
    }

    async fn settle(&self, log: &mut Log<A, V>) -> Result<(), StateFailure> {
        let Some(Pending { path, sealed, .. }) = &log.pending else { return Ok(()) };
        self.partition().store.write_confirmed(path, None, sealed).await?.ok_or_else(|| self.guard.lost())?;
        log.pending.take().into_iter().for_each(|Pending { path, changes, state, .. }| {
            log.written.push((path, changes));
            self.view.lock().state = state;
        });
        Ok(())
    }

    fn require_scope(&self, address: &impl Display) -> Result<(), StateFailure> { self.view.lock().scope.writes(address).ok_or_else(|| StateFailure::unclaimed(address)) }

    // --- [OWNERSHIP]

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.guard.confirm().await }

    pub(crate) async fn require_writes(&self, address: &impl Display) -> Result<(), StateFailure> {
        self.require_scope(address)?;
        self.require_current().await
    }

    pub async fn admit(&self) -> Result<(), StateFailure> { self.guard.pass().await }

    pub fn fence<E: From<StateFailure> + Send + 'static>(&self) -> impl Fn() -> BoxFuture<'static, Result<(), E>> + Clone + Send + Sync + use<A, V, E> {
        let fence = Fence::clone(&self.guard);
        move || {
            let fence = fence.clone();
            async move { fence.pass().await.map_err(E::from) }.boxed()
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
        let mut log = self.log.lock().await;
        scope.excess(&self.view.lock().scope).map_or(Ok(()), |address| Err(StateFailure::unclaimed(&address)))?;
        self.guard.require_open()?;
        self.settle(&mut log).await?;
        let narrowing = self.advance(&log, |head| {
            let mut view = self.view.lock();
            *view = View { scope: scope.clone(), state: view.state.within(&scope) };
            let narrowed = |record: ClaimRecord| if record.id == self.id() { ClaimRecord { scope: scope.clone(), compacted: log.written.len(), ..record } } else { record };
            Head { claims: head.claims.into_iter().map(narrowed).collect(), ..head }
        });
        narrowing.await
    }

    pub async fn release(&self) -> Result<(), StateFailure> {
        self.guard.close();
        let mut log = self.log.lock().await;
        self.settle(&mut log).await?;
        self.advance(&log, |head| head.without(self.id())).await?;
        self.guard.end();
        self.guard.discard().await;
        Ok(())
    }

    async fn advance(&self, log: &Log<A, V>, next: impl Fn(Head) -> Head) -> Result<(), StateFailure> {
        let (partition, clock) = (self.partition(), self.partition().clock());
        let advancing = partition.change(async |head| {
            let head = self.guard.held(head)?;
            let written = log.written.iter().skip(head.claim(self.id()).map_or(0, |record| record.compacted)).cloned().collect();
            partition.succeed(&head, next(head.clone()), written, &self.seal, &clock).await
        });
        let unused = Box::pin(advancing).await?;
        drop(partition.remove_all(unused).await);
        Ok(())
    }

    pub async fn reset(self) -> Result<(), StateFailure> {
        let (partition, clock) = (self.partition(), self.partition().clock());
        Scope::everything().excess(&self.view.lock().scope).map_or(Ok(()), |address| Err(StateFailure::unclaimed(&address)))?;
        let resetting = partition.change(async |head| {
            let head = self.guard.held(head)?;
            let unused = partition.unused(&head, None, partition.list(&OBJECTS).await?, &clock).await;
            Ok::<_, StateFailure>(Revision::Replace(Head { lineage: head.relocated(Uuid::new_v4()), departures: head.departures, .. }, unused))
        });
        match Box::pin(resetting).await {
            Ok(unused) => partition.remove_all(unused).await,
            Err(failure) => {
                drop(self.release().await);
                Err(failure)
            }
        }
    }
}

// --- [ATTEMPTS]

#[derive(Debug, derive_more::Deref)]
pub(crate) struct Attempt {
    #[deref]
    clock: Clock,
    displaced: Vec<Partition>,
    is_proven: AtomicBool,
}

impl Attempt {
    pub(crate) fn new(partition: &Partition, displaced: &[Partition]) -> Self { Self { clock: partition.clock(), displaced: displaced.to_vec(), is_proven: AtomicBool::new(false) } }

    async fn enter<T>(&self, record: &ClaimRecord, load: &impl AsyncFn(Head, Uuid, &Self) -> Result<T, StateFailure>) -> Result<(LeaseGuard, T), StateFailure> {
        let lease = OnceCell::new();
        let entering = async {
            let head = self.register(record, &lease).await?;
            let (loaded, above) = tokio::join!(load(head, record.id, self), self.free_ancestors());
            above.and(loaded)
        };
        let entered = entering.await;
        let guard = lease.into_inner();
        if entered.is_err()
            && let Some(guard) = &guard
        {
            drop(self.partition.withdraw(record.id).await);
            guard.discard().await;
        }
        let (loaded, guard) = (entered?, guard.ok_or_else(|| self.partition.ended())?);
        guard.open();
        Ok((guard, loaded))
    }

    async fn register(&self, record: &ClaimRecord, lease: &OnceCell<LeaseGuard>) -> Result<Head, StateFailure> {
        let (partition, everything) = (&self.partition, Scope::everything());
        let registering = partition.change(async |head: Option<Head>| {
            let Some(head) = partition.active(head)? else {
                self.free_ancestors().await?;
                return Ok(Revision::Continue(Head::new()));
            };
            let head = head.without(record.id);
            let Some(seal) = self.admitted(&head, !record.covers_children).await? else { return Ok(Revision::Outdated) };
            let contested = if seal.vault() == head.vault.as_ref() { &record.scope } else { &everything };
            let ended = self.unattended(partition, head.rivals(contested)).await?;
            partition.close_logs(&ended).await?;
            lease.get_or_try_init(|| partition.acquire_lease(record.id)).await?;
            let former = head.ending(&ended);
            let next = Head { claims: [former.claims.as_slice(), slice::from_ref(record)].concat(), ..former.clone() };
            let Revision::Replace(next, unused) = partition.succeed(&former, next, Vec::new(), &seal, self).await? else { return Ok(Revision::Outdated) };
            Ok::<_, StateFailure>(Revision::Replace(next.clone(), (next, unused)))
        });
        let (head, unused) = Box::pin(registering).await?;
        drop(partition.remove_all(unused).await);
        Ok(head)
    }

    // --- [ADMISSION]

    pub(crate) async fn admitted(&self, head: &Head, seals: bool) -> Result<Option<Seal>, StateFailure> {
        let (partition, above) = (&self.partition, self.free_ancestors().await?);
        if above.is_empty() && head.is_blank() && !self.is_proven.swap(true, Ordering::Relaxed) {
            partition.head().require_conditional_writes().await?;
            return Ok(None);
        }
        let seal = match &head.vault {
            None if seals => Seal::create(partition.inherited(above).await?),
            vault => Seal::of(vault.as_ref(), partition.key.as_deref()),
        };
        seal.map(Some)
    }

    pub(crate) async fn free_ancestors(&self) -> Result<Vec<Head>, StateFailure> {
        let everything = Scope::everything();
        let freeing = stream::iter(self.partition.ancestors().await?).map(Ok).try_filter_map(async |(ancestor, head)| {
            let mut found = Some(head);
            while let Some(head) = &found {
                let ended = self.unattended(&ancestor, head.rivals(&everything).filter(|(record, _)| record.covers_children)).await?;
                if ended.is_empty() {
                    break;
                }
                ancestor.end(&ended).await?;
                found = ancestor.current().await?;
            }
            Ok::<_, StateFailure>(found)
        });
        freeing.try_collect().await
    }

    pub(crate) async fn unattended<'head>(&self, partition: &Partition, rivals: impl Iterator<Item = (&'head ClaimRecord, &'head Subtree)>) -> Result<BTreeSet<Uuid>, StateFailure> {
        let is_displaced = self.displaced.iter().any(|displaced| displaced.root == partition.root);
        let judging = stream::iter(rivals).then(async |(rival, contested)| {
            let held = || StateFailure::Held { partition: partition.name(), address: contested.name().map(str::to_owned), holder: Box::new(rival.holder.clone()) };
            (is_displaced || self.is_abandoned(&partition.lease_of(rival.id)).await?).ok_or_else(held)?;
            Ok::<_, StateFailure>(rival.id)
        });
        judging.try_collect().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partition {
    // --- [CLAIMS]

    pub fn claim<'env, A: Address, V: Value>(&'env self, scope: Scope, holder: &'env Holder) -> ClaimRequest<'env, A, V> {
        ClaimRequest { partition: self, scope, holder, stop: ready(()), claim: PhantomData }
    }

    pub async fn take_over(&self, scope: &Scope) -> Result<Vec<Holder>, StateFailure> {
        let head = self.read_head().await?;
        self.end(&head.iter().flat_map(|head| head.rivals(scope)).map(|(record, _)| record.id).collect()).await
    }

    pub(crate) async fn end(&self, claims: &BTreeSet<Uuid>) -> Result<Vec<Holder>, StateFailure> {
        if claims.is_empty() {
            return Ok(Vec::new());
        }
        self.close_logs(claims).await?;
        let ending = self.change(async |head: Option<Head>| {
            let ended = head.iter().flat_map(|head| &head.claims).filter(|record| claims.contains(&record.id)).map(|record| record.holder.clone()).collect::<Vec<_>>();
            Ok(match head {
                Some(head) if !ended.is_empty() => Revision::Replace(head.ending(claims), ended),
                Some(_) | None => Revision::Keep(ended),
            })
        });
        ending.await
    }

    pub(crate) async fn withdraw(&self, claim: Uuid) -> Result<(), StateFailure> {
        let withdrawing = self.change(async |head: Option<Head>| {
            let head = head.filter(|head| head.claim(claim).is_some());
            Ok(head.map_or(Revision::Keep(()), |head| Revision::Replace(head.without(claim), ())))
        });
        withdrawing.await
    }

    // --- [REGISTRATION]

    pub(crate) async fn enter<T>(
        &self,
        record: impl Fn(Uuid) -> ClaimRecord,
        displaced: &[Self],
        stop: impl Future,
        load: impl AsyncFn(Head, Uuid, &Attempt) -> Result<T, StateFailure>,
    ) -> Result<(LeaseGuard, T), StateFailure> {
        let (attempt, mut stop) = (Attempt::new(self, displaced), pin!(stop));
        let (mut pauses, mut notices) = (CONTENTION.build(), Notices::new(&self.store, &self.root));
        loop {
            let refused = match Box::pin(attempt.enter(&record(Uuid::new_v4()), &load)).await {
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
        }
    }
}
