use core::fmt::Display;
use core::future::ready;
use core::sync::atomic::{AtomicBool, Ordering};
use core::{pin::pin, slice, time::Duration};
use std::collections::BTreeSet;
use std::error::Report;
use std::sync::nonpoison;

use backon::{BackoffBuilder, ExponentialBuilder};
use bytes::Bytes;
use futures::future::{BoxFuture, FutureExt, OptionFuture};
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use object_store::path::Path;
use tokio::sync::{Mutex, OnceCell};
use tokio::time::sleep;
use uuid::Uuid;

use crate::changes::Notices;
use crate::encryption::Seal;
use crate::errors::{StateFailure, Unreleased};
use crate::head::{ClaimRecord, Head};
use crate::lease::{Fence, LeaseGuard, Moment, left, since};
use crate::object::{Object, Revision};
use crate::partition::{MAX_CONCURRENT_REQUESTS, OBJECTS, Partition};
use crate::records::{Address, Change, Snapshot, Value};
use crate::scope::{Holder, Scope, Subtree};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct View<A, V> {
    scope: Scope,
    state: Snapshot<A, V>,
}

#[derive(Debug)]
struct Pending<A, V> {
    path: Path,
    sealed: Bytes,
    written: Vec<u8>,
    changes: Vec<Change<A, V>>,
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
    pub fn scope(&self) -> Scope { self.view.lock().scope.clone() }

    pub async fn refresh(&self, scope: &Scope) -> Result<(), StateFailure> {
        let (current, own) = (self.partition().read(scope).await?, self.scope());
        self.view.lock().state.replace(&current, |address| scope.covers(address) && !own.covers(address));
        Ok(())
    }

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
            let written = serde_json::to_vec(&changes).map_err(StateFailure::from)?;
            let path = self.partition().entry(self.id(), log.written.len() + 1);
            let sealed = self.seal.seal(&path, written.clone())?.into();
            log.pending = Some(Pending { path, sealed, written, changes });
            self.settle(&mut log).await?;
        }
        drop(log);
        self.require_current().await?;
        Ok(output)
    }

    async fn settle(&self, log: &mut Log<A, V>) -> Result<(), StateFailure> {
        let Some(Pending { path, sealed, .. }) = &log.pending else { return Ok(()) };
        self.partition().store.write_confirmed(path, None, sealed).await?.ok_or_else(|| self.guard.lost())?;
        log.pending.take().into_iter().for_each(|Pending { path, written, changes, .. }| {
            log.written.push((path, written));
            let mut view = self.view.lock();
            changes.into_iter().for_each(|change| view.state.apply(change));
        });
        Ok(())
    }

    fn require_scope(&self, address: &impl Display) -> Result<(), StateFailure> { self.view.lock().scope.writes(address).ok_or_else(|| StateFailure::unclaimed(address)) }

    // --- [OWNERSHIP]

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.guard.confirm().await }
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

    pub async fn while_held<T, E: From<StateFailure>>(&self, work: impl Future<Output = Result<T, E>>) -> Result<T, E> {
        tokio::select! {
            biased;
            ended = self.ended() => Err(ended.into()),
            worked = work => worked,
        }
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

    pub(crate) async fn require_writes(&self, address: &impl Display) -> Result<(), StateFailure> {
        self.require_scope(address)?;
        self.require_current().await
    }

    // --- [ENDS]

    pub async fn narrow(&self, scope: Scope) -> Result<(), StateFailure> {
        let mut log = self.log.lock().await;
        scope.excess(&self.view.lock().scope).map_or(Ok(()), |address| Err(StateFailure::unclaimed(&address)))?;
        self.guard.require_open()?;
        self.settle(&mut log).await?;
        let narrowing = self.advance(&log, |head| {
            self.view.lock().scope = scope.clone();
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

    pub async fn reset(self) -> Result<(), StateFailure> {
        let (partition, attempt) = (self.partition(), Attempt::new(self.partition(), &[]));
        Scope::everything().excess(&self.view.lock().scope).map_or(Ok(()), |address| Err(StateFailure::unclaimed(&address)))?;
        let resetting = partition.change(async |head| {
            let head = self.guard.held(head)?;
            let unused = attempt.unused(&head, None, partition.list(&OBJECTS).await?).await;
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

    async fn advance(&self, log: &Log<A, V>, next: impl Fn(Head) -> Head) -> Result<(), StateFailure> {
        let (partition, attempt) = (self.partition(), Attempt::new(self.partition(), &[]));
        let advancing = partition.change(async |head| {
            let head = self.guard.held(head)?;
            let written = log.written.iter().skip(head.claim(self.id()).map_or(0, |record| record.compacted)).cloned().collect();
            attempt.succeed(&head, next(head.clone()), written, &self.seal).await
        });
        let unused = Box::pin(advancing).await?;
        drop(partition.remove_all(unused).await);
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct Attempt {
    pub partition: Partition,
    displaced: Vec<Partition>,
    shown: OnceCell<(Timestamp, Moment)>,
    is_proven: AtomicBool,
}

impl Attempt {
    pub(crate) fn new(partition: &Partition, displaced: &[Partition]) -> Self {
        Self { partition: partition.clone(), displaced: displaced.to_vec(), shown: OnceCell::new(), is_proven: AtomicBool::new(false) }
    }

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
            let ended = self.unattended(&ancestor, head.rivals(&everything).filter(|(record, _)| record.covers_children)).await?;
            ancestor.end(&ended).await?;
            if ended.is_empty() { Ok(Some(head)) } else { ancestor.current().await }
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

    pub(crate) async fn is_abandoned(&self, lease: &Object<Duration>) -> Result<bool, StateFailure> {
        if let Some(is_locked) = self.partition.store.is_locked(lease.path()).await? {
            return Ok(!is_locked);
        }
        let (shown, at) = self.shown.get_or_try_init(async || Ok::<_, StateFailure>((self.partition.time().await?, Moment::now()))).await?;
        let now = *shown + at.elapsed();
        Ok(lease.read().await?.is_none_or(|(stored, lasts)| left(lasts, since(stored.modified, now)).is_none()))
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
            let Revision::Replace(next, unused) = self.succeed(&former, next, Vec::new(), &seal).await? else { return Ok(Revision::Outdated) };
            Ok::<_, StateFailure>(Revision::Replace(next.clone(), (next, unused)))
        });
        let (head, unused) = Box::pin(registering).await?;
        drop(partition.remove_all(unused).await);
        Ok(head)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl LeaseGuard {
    pub(crate) async fn withdraw(&self) -> Result<(), StateFailure> {
        self.close();
        let withdrawing = self.partition.change(async |head: Option<Head>| {
            let head = head.filter(|head| head.claim(self.claim).is_some());
            Ok(head.map_or(Revision::Keep(()), |head| Revision::Replace(head.without(self.claim), ())))
        });
        let withdrawn = withdrawing.await;
        self.discard().await;
        withdrawn
    }
}

impl Partition {
    pub async fn claim<A: Address, V: Value>(&self, scope: Scope, holder: &Holder) -> Result<Claim<A, V>, StateFailure> { self.claim_until(scope, holder, ready(())).await }

    pub async fn claim_until<A: Address, V: Value>(&self, scope: Scope, holder: &Holder, stop: impl Future) -> Result<Claim<A, V>, StateFailure> {
        let load = async |head: Head, claim: Uuid, _: &Attempt| {
            let loaded = self.load(Some(head), |other| other.id != claim).await?;
            loaded.filter(|(head, ..)| head.claim(claim).is_some()).ok_or_else(|| self.ended())
        };
        let record = |id: Uuid| ClaimRecord { id, holder: holder.clone(), scope: scope.clone(), .. };
        let (guard, (_, seal, found)) = self.enter(record, &[], stop, load).await?;
        let view = nonpoison::Mutex::new(View { scope, state: found.clone() });
        Ok(Claim { guard, seal, found, view, log: Mutex::new(Log { written: Vec::new(), pending: None }) })
    }

    pub async fn take_over(&self, scope: &Scope) -> Result<Vec<Holder>, StateFailure> {
        let head = self.read_head().await?;
        self.end(&head.iter().flat_map(|head| head.rivals(scope)).map(|(record, _)| record.id).collect()).await
    }

    pub async fn abandoned(&self, scope: &Scope) -> Result<(), StateFailure> {
        let (scope, attempt) = (scope.clone().unwritten(), Attempt::new(self, &[]));
        loop {
            let head = self.read_head().await?;
            let judging = stream::iter(head.iter().flat_map(|head| head.rivals(&scope))).map(async |(writer, _)| attempt.is_abandoned(&self.lease_of(writer.id)).await);
            if judging.buffer_unordered(MAX_CONCURRENT_REQUESTS).try_all(ready).await? {
                break Ok(());
            }
            sleep(self.lease / 30).await;
        }
    }

    pub(crate) async fn end(&self, claims: &BTreeSet<Uuid>) -> Result<Vec<Holder>, StateFailure> {
        if claims.is_empty() {
            return Ok(Vec::new());
        }
        self.close_logs(claims).await?;
        let ending = self.change(async |head: Option<Head>| {
            let ended = head.iter().flat_map(Head::live).filter(|record| claims.contains(&record.id)).map(|record| record.holder.clone()).collect::<Vec<_>>();
            Ok(match head {
                Some(head) if !ended.is_empty() => Revision::Replace(head.ending(claims), ended),
                Some(_) | None => Revision::Keep(ended),
            })
        });
        ending.await
    }

    pub(crate) async fn enter<T>(
        &self,
        record: impl Fn(Uuid) -> ClaimRecord,
        displaced: &[Self],
        stop: impl Future,
        load: impl AsyncFn(Head, Uuid, &Attempt) -> Result<T, StateFailure>,
    ) -> Result<(LeaseGuard, T), StateFailure> {
        const SHORTEST_PAUSE: Duration = Duration::from_millis(100);
        const CONTENTION: ExponentialBuilder = ExponentialBuilder::new().with_min_delay(SHORTEST_PAUSE).with_max_delay(Duration::from_secs(2)).without_max_times().with_jitter();
        let (attempt, mut stop) = (Attempt::new(self, displaced), pin!(stop));
        let (mut pauses, mut notices) = (CONTENTION.build(), Notices::new(&self.store, &self.root));
        loop {
            let (record, lease) = (record(Uuid::new_v4()), OnceCell::new());
            let entering = async {
                let head = attempt.register(&record, &lease).await?;
                let (loaded, above) = tokio::join!(load(head, record.id, &attempt), attempt.free_ancestors());
                above.and(loaded)
            };
            let entered = Box::pin(entering).await;
            let guard = lease.into_inner().ok_or_else(|| self.ended());
            let refused = match entered {
                Ok(loaded) => break guard.inspect(|guard| guard.open()).map(|guard| (guard, loaded)),
                Err(refused) => {
                    drop(OptionFuture::from(guard.ok().as_ref().map(LeaseGuard::withdraw)).await);
                    refused
                }
            };
            let StateFailure::Held { .. } = refused else { break Err(refused) };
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
