use core::future::{poll_fn, ready};
use core::{any::Any, pin::pin, task::Poll, time::Duration};

use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use nix::{libc, sys::time::TimeValLike, time::ClockId};
use object_store::UpdateVersion;
use tokio::sync::{OnceCell, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

use crate::errors::StateFailure;
use crate::head::Head;
use crate::object::{Object, Written};
use crate::partition::{MAX_CONCURRENT_REQUESTS, Partition};
use crate::scope::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TERMS]

#[derive(Debug, Clone, Copy)]
struct Moment {
    awake: Instant,
    asleep: Duration,
}

impl Moment {
    fn now() -> Self {
        const CLOCKS: [ClockId; 2] = cfg_select! {
            target_os = "macos" => [ClockId::from_raw(libc::CLOCK_MONOTONIC_RAW), ClockId::from_raw(libc::CLOCK_UPTIME_RAW)],
            _ => [ClockId::from_raw(libc::CLOCK_BOOTTIME), ClockId::from_raw(libc::CLOCK_MONOTONIC)],
        };
        let asleep = CLOCKS.try_map(ClockId::now).map_or_default(|[since_boot, awake]| Duration::from_millis((since_boot - awake).num_milliseconds().max(0).unsigned_abs()));
        Self { awake: Instant::now(), asleep }
    }

    fn elapsed(self) -> Duration {
        let now = Self::now();
        now.awake.duration_since(self.awake) + now.asleep.saturating_sub(self.asleep)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Term {
    began: Moment,
    lasts: Duration,
}

impl Term {
    pub(crate) fn new(lasts: Duration) -> Self { Self { began: Moment::now(), lasts } }

    fn remaining(self) -> Option<Duration> { left(self.lasts, self.began.elapsed()) }

    pub(crate) async fn during<T>(self, work: impl Future<Output = T>) -> Option<T> {
        let mut work = pin!(work);
        let working = poll_fn(|context| match self.remaining() {
            Some(_) => work.as_mut().poll(context).map(Some),
            None => Poll::Ready(None),
        });
        timeout(self.remaining()?, working).await.ok().flatten()
    }
}

// --- [FENCES]

#[derive(Debug, Clone, Copy)]
struct Validity {
    term: Term,
    is_open: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Fence {
    pub partition: Partition,
    pub claim: Uuid,
    validity: watch::Sender<Option<Validity>>,
}

impl Fence {
    pub(crate) fn require_open(&self) -> Result<(), StateFailure> {
        self.validity.borrow().filter(|validity| validity.is_open).and_then(|validity| validity.term.remaining()).map(drop).ok_or_else(|| self.partition.ended())
    }

    pub(crate) fn held(&self, head: Option<Head>) -> Result<Head, StateFailure> { head.filter(|head| head.claim(self.claim).is_some()).ok_or_else(|| self.lost()) }

    pub(crate) fn lost(&self) -> StateFailure {
        self.end();
        self.partition.ended()
    }

    pub(crate) async fn confirm(&self) -> Result<(), StateFailure> {
        self.require_open()?;
        self.held(self.partition.read_head().await?)?;
        self.require_open()
    }

    pub(crate) async fn pass(&self) -> Result<(), StateFailure> {
        let confirming = async {
            match timeout(self.partition.lease / 6, self.confirm()).await {
                Ok(Err(StateFailure::Store(_))) | Err(_) => Ok(()),
                Ok(confirmed) => confirmed,
            }
        };
        let mut validity = self.validity.subscribe();
        tokio::select! {
            biased;
            _ = validity.wait_for(|validity| !validity.is_some_and(|validity| validity.is_open)) => (),
            confirmed = confirming => confirmed?,
        }
        self.require_open()
    }

    pub(crate) async fn expiring(&self, margin: Duration) -> Duration {
        let mut validity = self.validity.subscribe();
        loop {
            let left = validity.borrow_and_update().filter(|validity| validity.is_open).and_then(|validity| validity.term.remaining()).unwrap_or_default();
            match left.checked_sub(margin).filter(|early| !early.is_zero()) {
                Some(early) => drop(timeout(early, validity.changed()).await),
                None => break left,
            }
        }
    }

    // --- [TRANSITIONS]

    pub(crate) fn open(&self) { self.validity.send_modify(|validity| validity.iter_mut().for_each(|validity| validity.is_open = true)); }

    pub(crate) fn close(&self) { self.validity.send_modify(|validity| validity.iter_mut().for_each(|validity| validity.is_open = false)); }

    pub(crate) fn end(&self) { self.validity.send_replace(None); }

    // --- [RENEWAL]

    fn remaining(&self) -> Option<Duration> { self.validity.borrow().and_then(|validity| validity.term.remaining()) }

    async fn uphold(self, mut version: Option<UpdateVersion>) {
        let lasts = self.partition.lease;
        while self.remaining().is_some() {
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
        let (lease, lasts) = (self.partition.lease_of(self.claim), self.partition.lease);
        let (term, renewal) = (Term::new(lasts), Written::new(&lasts));
        loop {
            let patience = self.remaining()?.min(lasts / 6);
            match timeout(patience, lease.write(Some(version), &renewal)).await {
                Ok(Ok(written)) =>
                    break written
                        .filter(|_| self.validity.send_if_modified(|validity| validity.as_mut().filter(|validity| validity.term.remaining().is_some()).map(|validity| validity.term = term).is_some())),
                Ok(Err(_)) | Err(_) => sleep(lasts / 6).await,
            }
        }
    }
}

#[derive(Debug, derive_more::Deref)]
pub(crate) struct LeaseGuard {
    #[deref]
    fence: Fence,
    _lock: Option<Box<dyn Any + Send + Sync>>,
    _upkeep: JoinSet<()>,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) { self.fence.end(); }
}

impl LeaseGuard {
    pub(crate) async fn discard(&self) { drop(self.partition.store.remove(self.partition.lease_of(self.claim).path()).await); }
}

// --- [CLOCKS]

#[derive(Debug)]
pub(crate) struct Clock {
    pub partition: Partition,
    shown: OnceCell<(Timestamp, Moment)>,
}

impl Clock {
    async fn now(&self) -> Result<Timestamp, StateFailure> {
        let (shown, at) = self.shown.get_or_try_init(async || Ok::<_, StateFailure>((self.partition.time().await?, Moment::now()))).await?;
        Ok(*shown + at.elapsed())
    }

    pub(crate) async fn is_abandoned(&self, lease: &Object<Duration>) -> Result<bool, StateFailure> {
        if let Some(locks) = self.partition.store.locks() {
            return Ok(!locks.is_locked(lease.path()).await?);
        }
        let now = self.now().await?;
        Ok(lease.read().await?.is_none_or(|(stored, lasts)| left(lasts, since(stored.modified, now)).is_none()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn left(lasts: Duration, elapsed: Duration) -> Option<Duration> { lasts.checked_sub(elapsed).filter(|left| !left.is_zero()) }

pub(crate) fn since(earlier: Timestamp, now: Timestamp) -> Duration { now.duration_since(earlier).try_into().unwrap_or_default() }

impl Partition {
    pub async fn time(&self) -> Result<Timestamp, StateFailure> {
        if let Some(now) = self.store.time().await? {
            return Ok(now);
        }
        let trial = self.lease_of(Uuid::new_v4());
        trial.write(None, &Written::new(&self.lease)).await?;
        let (written, removed) = (trial.read().await, self.store.remove(trial.path()).await);
        let now = written?.map(|(stored, _)| stored.modified).ok_or_else(|| self.altered(trial.path()))?;
        Ok(removed.map(|()| now)?)
    }

    pub(crate) fn clock(&self) -> Clock { Clock { partition: self.clone(), shown: OnceCell::new() } }

    pub async fn abandoned(&self, scope: &Scope) -> Result<(), StateFailure> {
        let (scope, clock) = (scope.clone().unwritten(), self.clock());
        loop {
            let head = self.read_head().await?;
            let judging = stream::iter(head.iter().flat_map(|head| head.rivals(&scope))).map(async |(writer, _)| clock.is_abandoned(&self.lease_of(writer.id)).await);
            if judging.buffer_unordered(MAX_CONCURRENT_REQUESTS).try_all(ready).await? {
                break Ok(());
            }
            sleep(self.lease / 30).await;
        }
    }

    pub(crate) async fn acquire_lease(&self, claim: Uuid) -> Result<LeaseGuard, StateFailure> {
        let (lease, held) = (self.lease_of(claim), Term::new(self.lease));
        let (term, lock, version) = match self.store.locks() {
            Some(locks) => (Term { lasts: Duration::MAX, ..held }, Some(locks.lock(lease.path()).await?), None),
            None => (held, None, Some(lease.write(None, &Written::new(&self.lease)).await?.ok_or_else(|| self.ended())?)),
        };
        let fence = Fence { partition: self.clone(), claim, validity: watch::Sender::new(Some(Validity { term, is_open: false })) };
        let upkeep = JoinSet::from_iter([fence.clone().uphold(version)]);
        Ok(LeaseGuard { fence, _lock: lock, _upkeep: upkeep })
    }
}
