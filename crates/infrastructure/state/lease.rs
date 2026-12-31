use core::{any::Any, future::ready, time::Duration};
use std::collections::BTreeMap;

use futures::{StreamExt, TryStreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use object_store::UpdateVersion;
use tokio::time::{Instant, sleep, timeout};
use tokio::{sync::watch, task::JoinSet};
use uuid::Uuid;

use crate::errors::StateFailure;
use crate::head::{Active, Head};
use crate::object::Object;
use crate::partition::{MAX_CONCURRENT_REQUESTS, Partition};
use crate::scope::Scope;
use crate::store::write_confirmed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Term {
    renewed: Instant,
    lasts: Duration,
    is_open: bool,
}

impl Term {
    fn remaining(self) -> Option<Duration> { self.lasts.checked_sub(self.renewed.elapsed()).filter(|left| !left.is_zero()) }
}

#[derive(Debug, Clone)]
struct Renewed {
    version: Option<UpdateVersion>,
    since: Instant,
}

// --- [FENCES]

#[derive(Debug, Clone)]
pub(crate) struct Fence {
    pub partition: Partition,
    pub claim: Uuid,
    term: watch::Sender<Option<Term>>,
}

impl Fence {
    fn term(&self) -> Option<Term> { self.term.borrow().filter(|term| term.remaining().is_some()) }

    pub(crate) fn require_open(&self) -> Result<(), StateFailure> { self.term().is_some_and(|term| term.is_open).ok_or_else(|| self.partition.ended()) }

    pub(crate) fn require_live(&self) -> Result<(), StateFailure> { self.term().map(drop).ok_or_else(|| self.partition.ended()) }

    pub(crate) fn lost(&self) -> StateFailure {
        self.end();
        self.partition.ended()
    }

    pub(crate) fn held(&self, head: Option<&Head>) -> Result<Head<Active>, StateFailure> { head.and_then(|head| head.claimed_by(self.claim)).ok_or_else(|| self.lost()) }

    pub(crate) async fn confirm(&self) -> Result<(), StateFailure> {
        self.require_open()?;
        self.held(self.partition.read_head().await?.as_ref())?;
        self.require_open()
    }

    pub(crate) async fn pass(&self) -> Result<(), StateFailure> {
        let patience = self.term().map_or_default(|term| term.lasts / 6);
        let confirming = async {
            match timeout(patience, self.confirm()).await {
                Ok(Err(StateFailure::Store(_))) | Err(_) => Ok(()),
                Ok(confirmed) => confirmed,
            }
        };
        let mut term = self.term.subscribe();
        tokio::select! {
            biased;
            _ = term.wait_for(|term| !term.is_some_and(|term| term.is_open)) => (),
            confirmed = confirming => confirmed?,
        }
        self.require_open()
    }

    pub(crate) async fn expiring(&self, margin: Duration) -> Duration {
        let mut term = self.term.subscribe();
        loop {
            let left = term.borrow_and_update().filter(|term| term.is_open).and_then(Term::remaining).unwrap_or_default();
            match left.checked_sub(margin).filter(|early| !early.is_zero()) {
                Some(early) => drop(timeout(early, term.changed()).await),
                None => break left,
            }
        }
    }

    // --- [TRANSITIONS]

    pub(crate) fn open(&self) { self.term.send_modify(|term| term.iter_mut().for_each(|term| term.is_open = true)); }

    pub(crate) fn close(&self) { self.term.send_modify(|term| term.iter_mut().for_each(|term| term.is_open = false)); }

    pub(crate) fn end(&self) { self.term.send_replace(None); }

    // --- [RENEWAL]

    async fn uphold(self, mut version: Option<UpdateVersion>) {
        let lasts = self.partition.lease;
        while self.term().is_some() {
            sleep(lasts / 3).await;
            if let Some(current) = version {
                version = self.renew(&current).await;
                if version.is_none() {
                    break;
                }
            }
            drop(timeout(lasts / 6, self.confirm()).await);
        }
        self.end();
    }

    async fn renew(&self, version: &UpdateVersion) -> Option<UpdateVersion> {
        let (lease, asked) = (self.partition.lease_of(self.claim), Instant::now());
        let renewal = Object::encode(self.partition.lease).ok()?;
        loop {
            let patience = self.term()?.remaining()?.min(self.partition.lease / 6);
            match timeout(patience, write_confirmed(&*self.partition.store, lease.path(), Some(version), &renewal)).await {
                Ok(Ok(written)) => break written.filter(|_| self.extend(asked)),
                Ok(Err(_)) | Err(_) => sleep(self.partition.lease / 6).await,
            }
        }
    }

    fn extend(&self, renewed: Instant) -> bool {
        self.term.send_if_modified(|term| {
            let live = term.as_mut().filter(|term| term.remaining().is_some());
            live.map(|term| term.renewed = renewed).is_some()
        })
    }
}

#[derive(Debug, derive_more::Deref)]
pub(crate) struct LeaseGuard {
    #[deref]
    pub fence: Fence,
    _lock: Option<Box<dyn Any + Send + Sync>>,
    _upkeep: JoinSet<()>,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) { self.fence.end(); }
}

impl LeaseGuard {
    pub(crate) async fn discard(&self) { drop(self.partition.store.remove(self.partition.lease_of(self.claim).path()).await); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partition {
    pub async fn time(&self) -> Result<Timestamp, StateFailure> { Ok(self.store.time(&self.checkpoint(Uuid::new_v4())).await?) }

    pub async fn abandoned(&self, scope: &Scope) -> Result<(), StateFailure> {
        let (scope, mut renewals) = (scope.clone().unwritten(), BTreeMap::new());
        loop {
            let head = self.read_head().await?;
            let writers = head.iter().flat_map(Head::claims).filter(|record| !record.ended && scope.conflict(&record.scope).is_some());
            let observing = stream::iter(writers).map(async |record| Ok::<_, StateFailure>(self.renewed(record.id, renewals.get(&record.id)).await?.map(|renewed| (record.id, renewed))));
            let observed = observing.buffer_unordered(MAX_CONCURRENT_REQUESTS).try_filter_map(|renewed| ready(Ok(renewed))).try_collect::<BTreeMap<_, _>>().await?;
            if observed.is_empty() {
                break Ok(());
            }
            renewals = observed;
            sleep(self.lease / 30).await;
        }
    }

    async fn renewed(&self, claim: Uuid, known: Option<&Renewed>) -> Result<Option<Renewed>, StateFailure> {
        let (lease, now) = (self.lease_of(claim), Instant::now());
        if let Some(locks) = self.store.locks() {
            return Ok(locks.is_locked(lease.path()).await?.then_some(Renewed { version: None, since: now }));
        }
        Ok(lease.read().await?.and_then(|(stored, lasts)| {
            let since = known.filter(|known| known.version.as_ref() == Some(&stored.version)).map_or(now, |known| known.since);
            (since.elapsed() < lasts).then_some(Renewed { version: Some(stored.version), since })
        }))
    }

    pub(crate) async fn acquire_lease(&self, claim: Uuid) -> Result<LeaseGuard, StateFailure> {
        let (lease, renewed) = (self.lease_of(claim), Instant::now());
        let (lasts, lock, version) = match self.store.locks() {
            Some(locks) => (Duration::MAX, Some(locks.lock(lease.path()).await?), None),
            None => {
                let written = write_confirmed(&*self.store, lease.path(), None, &Object::encode(self.lease)?).await?;
                (self.lease, None, Some(written.ok_or_else(|| self.ended())?))
            }
        };
        let fence = Fence { partition: self.clone(), claim, term: watch::Sender::new(Some(Term { renewed, lasts, is_open: false })) };
        let upkeep = JoinSet::from_iter([fence.clone().uphold(version)]);
        Ok(LeaseGuard { fence, _lock: lock, _upkeep: upkeep })
    }

    pub(crate) async fn is_abandoned(&self, rival: Uuid, fence: Option<&Fence>) -> Result<bool, StateFailure> {
        let theirs = self.lease_of(rival);
        if let Some(locks) = self.store.locks() {
            return Ok(!locks.is_locked(theirs.path()).await?);
        }
        let now = match fence {
            Some(fence) => fence.partition.lease_of(fence.claim).read().await?.ok_or_else(|| self.ended())?.0.modified,
            None => self.time().await?,
        };
        Ok(theirs.read().await?.is_none_or(|(stored, lasts)| has_passed(stored.modified, lasts, now)))
    }
}

pub(crate) fn has_passed(since: Timestamp, lasts: Duration, now: Timestamp) -> bool { now.duration_since(since) > SignedDuration::try_from(lasts).unwrap_or(SignedDuration::MAX) }
