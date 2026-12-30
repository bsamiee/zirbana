use core::{any::Any, future::ready, time::Duration};
use std::collections::BTreeMap;

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use object_store::{UpdateVersion, path::Path};
use tokio::time::{Instant, sleep, timeout};
use tokio::{sync::watch, task::JoinSet};
use uuid::Uuid;

use crate::errors::StateFailure;
use crate::head::Head;
use crate::partition::{MAX_CONCURRENT_REQUESTS, Partition};
use crate::scope::Scope;
use crate::store::{decode, write_confirmed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Term {
    Unlimited,
    Renewed { at: Instant, lasts: Duration },
}

impl Term {
    fn remaining(self) -> Option<Duration> {
        match self {
            Self::Unlimited => Some(Duration::MAX),
            Self::Renewed { at, lasts } => lasts.checked_sub(at.elapsed()).filter(|left| !left.is_zero()),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Status {
    Acquired(Term),
    Open(Term),
    Closing(Term),
    Ended,
}

impl Status {
    const fn term(self) -> Option<Term> {
        match self {
            Self::Acquired(term) | Self::Open(term) | Self::Closing(term) => Some(term),
            Self::Ended => None,
        }
    }
}

// --- [LEASES]

#[derive(Debug, Clone)]
pub(crate) struct Lease(watch::Sender<Status>);

impl Lease {
    fn new(term: Term) -> Self { Self(watch::Sender::new(Status::Acquired(term))) }

    fn status(&self) -> Status { *self.0.borrow() }

    fn remaining(&self) -> Option<Duration> { self.status().term()?.remaining() }

    fn is_open(&self) -> bool { matches!(self.status(), Status::Open(term) if term.remaining().is_some()) }

    pub(crate) async fn expiring(&self, margin: Duration) -> Duration {
        let mut status = self.0.subscribe();
        loop {
            let current = *status.borrow_and_update();
            let left = match current {
                Status::Open(term) => term.remaining().unwrap_or_default(),
                Status::Acquired(_) | Status::Closing(_) | Status::Ended => Duration::ZERO,
            };
            match left.checked_sub(margin).filter(|early| !early.is_zero()) {
                Some(early) => drop(timeout(early, status.changed()).await),
                None => break left,
            }
        }
    }

    async fn closed(&self) { drop(self.0.subscribe().wait_for(|status| !matches!(status, Status::Open(_))).await); }

    fn renew(&self, at: Instant) -> bool {
        self.0.send_if_modified(|status| match status {
            Status::Acquired(Term::Renewed { at: last, lasts }) | Status::Open(Term::Renewed { at: last, lasts }) | Status::Closing(Term::Renewed { at: last, lasts }) if last.elapsed() < *lasts => {
                *last = at;
                true
            }
            Status::Acquired(_) | Status::Open(_) | Status::Closing(_) | Status::Ended => false,
        })
    }

    pub(crate) fn open(&self) { self.advance(Status::Open); }

    pub(crate) fn close(&self) { self.advance(Status::Closing); }

    fn advance(&self, next: fn(Term) -> Status) { self.0.send_modify(|status| *status = status.term().map_or(Status::Ended, next)); }

    pub(crate) fn end(&self) { self.0.send_replace(Status::Ended); }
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
    pub lease: Lease,
}

impl Fence {
    pub(crate) fn require_open(&self) -> Result<(), StateFailure> { self.lease.is_open().ok_or_else(|| self.partition.ended()) }

    pub(crate) fn require_live(&self) -> Result<(), StateFailure> { self.lease.remaining().map(drop).ok_or_else(|| self.partition.ended()) }

    pub(crate) fn lost(&self) -> StateFailure {
        self.lease.end();
        self.partition.ended()
    }

    pub(crate) async fn confirm(&self) -> Result<(), StateFailure> {
        self.require_open()?;
        self.partition.read_head().await?.and_then(|head| head.claimed_by(self.claim)).ok_or_else(|| self.lost())?;
        self.require_open()
    }

    pub(crate) async fn pass(&self) -> Result<(), StateFailure> {
        let confirming = async {
            let Some(Term::Renewed { lasts, .. }) = self.lease.status().term() else { return self.confirm().await };
            match timeout(lasts / 6, self.confirm()).await {
                Ok(Err(StateFailure::Store(_))) | Err(_) => Ok(()),
                Ok(confirmed) => confirmed,
            }
        };
        tokio::select! {
            biased;
            () = self.lease.closed() => (),
            confirmed = confirming => confirmed?,
        }
        self.require_open()
    }

    pub(crate) fn lease_path(&self) -> Path { self.partition.lease_path(self.claim) }

    async fn uphold(self, mut version: Option<UpdateVersion>) {
        let lasts = self.partition.lease;
        for sequence in 1_u64.. {
            sleep(lasts / 3).await;
            if let Some(current) = version {
                version = self.renew(&current, sequence).await;
                if version.is_none() {
                    break;
                }
            }
            drop(timeout(lasts / 6, self.confirm()).await);
            if self.lease.remaining().is_none() {
                break;
            }
        }
        self.lease.end();
    }

    async fn renew(&self, version: &UpdateVersion, sequence: u64) -> Option<UpdateVersion> {
        let Partition { store, lease: lasts, .. } = &self.partition;
        let (path, asked, contents) = (self.lease_path(), Instant::now(), contents(*lasts, sequence).ok()?);
        loop {
            match timeout(self.lease.remaining()?.min(*lasts / 6), write_confirmed(&**store, &path, Some(version), &contents)).await {
                Ok(Ok(written)) => break written.filter(|_| self.lease.renew(asked)),
                Ok(Err(_)) | Err(_) => sleep(*lasts / 6).await,
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct LeaseGuard {
    pub fence: Fence,
    _lock: Option<Box<dyn Any + Send + Sync>>,
    _upkeep: JoinSet<()>,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) { self.fence.lease.end(); }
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
        let (path, now) = (self.lease_path(claim), Instant::now());
        let Some(locks) = self.store.locks() else {
            let Some(record) = self.store.read(&path).await? else { return Ok(None) };
            let (lasts, _) = decode::<(Duration, u64)>(&*self.store, &path, &record.bytes)?;
            let since = known.filter(|known| known.version.as_ref() == Some(&record.version)).map_or(now, |known| known.since);
            return Ok((since.elapsed() < lasts).then_some(Renewed { version: Some(record.version), since }));
        };
        Ok(locks.is_locked(&path).await?.then_some(Renewed { version: None, since: now }))
    }

    pub(crate) async fn acquire_lease(&self, claim: Uuid) -> Result<LeaseGuard, StateFailure> {
        let path = self.lease_path(claim);
        let (term, lock, version) = match self.store.locks() {
            Some(locks) => (Term::Unlimited, Some(locks.lock(&path).await?), None),
            None => {
                let term = Term::Renewed { at: Instant::now(), lasts: self.lease };
                let version = write_confirmed(&*self.store, &path, None, &contents(self.lease, 0)?).await?;
                (term, None, Some(version.ok_or_else(|| self.ended())?))
            }
        };
        let fence = Fence { partition: self.clone(), claim, lease: Lease::new(term) };
        let upkeep = JoinSet::from_iter([fence.clone().uphold(version)]);
        Ok(LeaseGuard { fence, _lock: lock, _upkeep: upkeep })
    }

    pub(crate) async fn is_abandoned(&self, rival: Uuid, fence: Option<&Fence>) -> Result<bool, StateFailure> {
        let theirs = self.lease_path(rival);
        if let Some(locks) = self.store.locks() {
            return Ok(!locks.is_locked(&theirs).await?);
        }
        let now = match fence {
            Some(fence) => self.store.read(&fence.lease_path()).await?.ok_or_else(|| self.ended())?.modified,
            None => self.time().await?,
        };
        self.store.read(&theirs).await?.map_or(Ok(true), |record| {
            let (lasts, _) = decode::<(Duration, u64)>(&*self.store, &theirs, &record.bytes)?;
            Ok(now.duration_since(record.modified) > SignedDuration::try_from(lasts).unwrap_or(SignedDuration::MAX))
        })
    }
}

fn contents(duration: Duration, sequence: u64) -> serde_json::Result<Bytes> { serde_json::to_vec(&(duration, sequence)).map(Bytes::from) }
