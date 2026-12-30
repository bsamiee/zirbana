use core::mem::{self, discriminant};
use core::{cell::LazyCell, future::ready, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::sync::{Arc, nonpoison::Mutex};

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use tokio::{sync::watch, time::Instant};
use uuid::Uuid;

use crate::configuration::WorkerConfig;
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, DeadLetterFilter, Envelope, JobKey, JobStatus, Lease, NewJob, Occurrence, PendingEffect, Replay};
use crate::operation::{Operation, SignalResult};
use crate::schedule::{PositiveDuration, truncate_interval};
use crate::store::{DeliveryChange, LeaseGrant, LeaseRequest, LeaseStatus, Leased, ScheduleState, StepRecord, StepRequest, Store, WorkerRecord};
use crate::worker::Worker;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MemoryQueue(Arc<Mutex<State>>);

impl MemoryQueue {
    #[must_use]
    pub fn new(retention: PositiveDuration) -> Self { Self(Arc::new(Mutex::new(State { retention: retention.get(), ..State::default() }))) }

    #[must_use]
    pub fn worker(&self, config: WorkerConfig) -> Worker { Worker::spawn(self.clone(), self.locked(|state, _| state.changed.subscribe()), config) }

    #[must_use]
    pub fn send<M>(&self, job: NewJob<M>) -> Uuid { self.locked(|state, now| state.send(job.untyped(), now)) }

    pub fn signal(&self, name: String, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        Ok(self.locked(|state, now| state.signal(name, payload, now.at)))
    }

    #[must_use]
    pub fn pause(&self, paused: bool) -> bool { self.locked(|state, _| state.changed.send_if_modified(|()| mem::replace(&mut state.paused, paused) != paused)) }

    #[must_use]
    pub fn cancel(&self, id: Uuid) -> bool {
        self.locked(|state, now| {
            match state.withdraw(id) {
                None => return false,
                Some(job) if job.steps.values().any(Record::is_pending) => state.fail(job, DeadLetterCause::Cancelled, now),
                Some(job) => state.close(&job, JobStatus::Cancelled { at: now.wall }, now.at),
            }
            true
        })
    }

    #[must_use]
    pub fn status(&self, id: Uuid) -> Option<JobStatus> {
        self.locked(|state, now| {
            let open = || state.open.get(&id).map(|job| JobStatus::Pending { leased: job.holder.is_some() && job.visible > now.at });
            state.closed.get(&id).cloned().or_else(|| state.dead.get(&id).map(DeadJob::status)).or_else(open)
        })
    }

    #[must_use]
    pub fn dead_letters(&self, filter: DeadLetterFilter) -> Vec<DeadLetter> {
        let DeadLetterFilter { limit, cause, after, key, group } = filter;
        self.locked(|state, _| {
            let limit = NonZero::<usize>::from(limit).get();
            state
                .dead
                .values()
                .filter(|dead| {
                    group.is_none()
                        && cause.is_none_or(|cause| cause == dead.cause)
                        && after.is_none_or(|cursor| cursor < dead.occurrence())
                        && key.as_ref().is_none_or(|name| dead.job.sent.key.as_ref().is_some_and(|key| key.name == *name))
                })
                .k_smallest_by_key(limit, |dead| dead.occurrence())
                .map(DeadJob::letter)
                .collect()
        })
    }

    #[must_use]
    pub fn release_dead(&self, occurrence: Occurrence) -> bool {
        self.locked(|state, now| {
            state.dead.get_mut(&occurrence.id).filter(|dead| dead.occurrence() == occurrence && dead.released_at.is_none()).is_some_and(|dead| {
                dead.released_at = Some(now.wall);
                dead.job.steps.values().any(Record::is_pending) || state.expiries.insert((dead.finished.at + state.retention, occurrence.id))
            })
        })
    }

    #[must_use]
    pub fn discard_dead(&self, occurrence: Occurrence) -> bool {
        self.locked(|state, _| {
            let removed = state.dead.extract_if(occurrence.id..=occurrence.id, |_, dead| dead.occurrence() == occurrence).next();
            removed.inspect(|(id, dead)| _ = state.expiries.remove(&(dead.finished.at + state.retention, *id))).is_some()
        })
    }

    #[must_use]
    pub fn replay(&self, occurrence: Occurrence) -> Replay { self.locked(|state, now| state.replay(occurrence, now)) }

    #[must_use]
    pub fn route_to_version(&self, version: &str) -> usize {
        self.locked(|state, _| {
            let started = state.open.values_mut().filter(|job| job.attempt > 0 || !job.steps.is_empty() || !matches!(job.run_version, RunVersion::Preferred(None)));
            let routed = started.filter(|job| !matches!(&job.run_version, RunVersion::Required(required) if required == version)).fold(0, |count, job| {
                job.run_version = RunVersion::Required(version.to_owned());
                count + 1
            });
            state.changed.send_if_modified(|()| routed > 0);
            routed
        })
    }

    fn locked<T>(&self, operation: impl FnOnce(&mut State, Moment) -> T) -> T {
        let mut state = self.0.lock();
        let now = Moment::now();
        state.expire(now);
        operation(&mut state, now)
    }
}

impl Store for MemoryQueue {
    fn lease(&self, request: &LeaseRequest, worker: &WorkerRecord) -> impl Future<Output = Result<Leased, JobsError>> + Send {
        let deliveries = request.submit();
        ready(Ok(self.locked(|state, now| state.lease(deliveries, &worker.config, now))))
    }

    fn update(&self, changes: &[(Lease, DeliveryChange)], worker: &WorkerRecord) -> impl Future<Output = Result<Vec<LeaseStatus>, JobsError>> + Send {
        ready(Ok(self.locked(|state, now| changes.iter().map(|(lease, change)| state.update(lease, change, &worker.config, now)).collect())))
    }

    fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> impl Future<Output = Result<ScheduleState, JobsError>> + Send {
        ready(self.locked(|state, now| state.enqueue_scheduled(name, due, now)))
    }

    fn record_step(&self, step: &StepRequest) -> impl Future<Output = Result<StepRecord, JobsError>> + Send { ready(self.locked(|state, now| state.record_step(step, now.at))) }

    async fn observe(&self, WorkerRecord { id, config, activity }: &WorkerRecord) {
        self.locked(|state, _| state.present.extend(config.version.clone().map(|version| (*id, version))));
        drop(activity.clone().wait_for(|_| false).await);
        self.locked(|state, _| {
            state.present.remove(id);
            state.changed.send_replace(());
        });
    }
}

// --- [JOBS]

#[derive(Debug, Clone, Copy)]
struct Moment {
    at: Instant,
    wall: Timestamp,
}

impl Moment {
    fn now() -> Self {
        let wall = Timestamp::now();
        Self { at: Instant::now(), wall: Timestamp::from_microsecond(wall.as_microsecond()).unwrap_or(wall) }
    }

    fn after(self, length: PositiveDuration) -> Self { Self { at: self.at + length.get(), wall: self.wall + length.get() } }
}

#[derive(Debug)]
struct Job {
    id: Uuid,
    sent: NewJob,
    enqueued: Moment,
    deadline: Option<Moment>,
    visible: Instant,
    holder: Option<Holder> = None,
    attempt: u32 = 0,
    failure: Option<String> = None,
    run_version: RunVersion = RunVersion::Preferred(None),
    steps: BTreeMap<(Option<Uuid>, Uuid), Record> = BTreeMap::new(),
}

#[derive(Debug)]
struct Holder {
    delivery: Uuid,
    version: Option<String>,
}

#[derive(Debug)]
enum RunVersion {
    Preferred(Option<String>),
    Required(String),
}

#[derive(Debug)]
struct Record {
    delivery: Uuid,
    operation: Operation,
    deadline: Option<Instant>,
    result: Option<Box<RawValue>> = None,
    receipt: Option<String> = None,
}

#[derive(Debug)]
struct DeadJob {
    job: Job,
    finished: Moment,
    cause: DeadLetterCause,
    released_at: Option<Timestamp> = None,
}

impl Record {
    const fn is_pending(&self) -> bool { matches!(self.operation, Operation::Effect { .. }) && self.result.is_none() }

    fn is_answered_by(&self, signal: &str, now: Instant) -> bool { self.result.is_none() && matches!(&self.operation, Operation::Wait { name, .. } if name == signal) && self.deadline >= Some(now) }

    fn resolve(&self, result: Option<&RawValue>, signals: &BTreeMap<String, (Instant, Box<RawValue>)>, now: Instant) -> Result<Option<Box<RawValue>>, JobsError> {
        let is_due = self.deadline.is_some_and(|due| due <= now);
        Ok(match &self.operation {
            Operation::Step { .. } | Operation::Effect { .. } | Operation::Completion => result.map(ToOwned::to_owned),
            Operation::Sleep { .. } => is_due.then(|| RawValue::TRUE.to_owned()),
            Operation::Wait { name, .. } => {
                let received = signals.get(name).filter(|(sent, _)| self.deadline >= Some(*sent)).map(|(_, payload)| SignalResult::Signal(payload.clone()));
                received.or_else(|| is_due.then_some(SignalResult::Timeout)).map(|received| to_raw_value(&received)).transpose()?
            }
        })
    }
}

impl Job {
    fn expiry(&self) -> Option<Instant> { self.deadline.map(|deadline| deadline.at.max(self.visible)) }

    fn pending_effects(&self) -> impl Iterator<Item = PendingEffect> {
        let pending = self.steps.iter().filter(|(_, record)| record.is_pending());
        pending.map(|(&(parent, key), record)| PendingEffect { key, name: record.operation.name().to_owned(), parent, receipt: record.receipt.clone() })
    }

    fn has_unread(&self, delivery: Uuid, parent: Option<Uuid>) -> bool {
        self.steps.range((parent, Uuid::nil())..=(parent, Uuid::max())).any(|(_, record)| record.delivery != delivery || record.result.is_none())
    }

    fn admits(&self, StepRequest { lease, id, operation, parent, result, .. }: &StepRequest) -> bool {
        match self.steps.get(&(*parent, *id)) {
            Some(record) => discriminant(&record.operation) == discriminant(operation) && (record.result.is_some() || result.is_none() || !self.has_unread(lease.delivery, Some(*id))),
            None => operation.suspends() || !self.steps.values().any(|record| record.is_pending() && record.delivery != lease.delivery && record.operation.name() == operation.name()),
        }
    }

    fn record(&mut self, step: &StepRequest, signals: &BTreeMap<String, (Instant, Box<RawValue>)>, now: Instant) -> Result<StepRecord, JobsError> {
        let StepRequest { lease, id, operation, parent, result, receipt } = step;
        self.admits(step).ok_or_else(|| JobsError::ChangedStep { id: lease.id, name: operation.name().to_owned() })?;
        let place = (*parent, *id);
        let is_known = self.steps.contains_key(&place);
        if let (false, RunVersion::Preferred(preferred), Some(holder)) = (is_known, &mut self.run_version, &self.holder) {
            preferred.clone_from(&holder.version);
        }
        let record = self.steps.entry(place).or_insert_with(|| Record { delivery: lease.delivery, operation: operation.clone(), deadline: operation.delay().map(|delay| now + delay), .. });
        record.delivery = lease.delivery;
        if record.result.is_none() {
            record.result = record.resolve(result.as_deref(), signals, now)?;
            record.receipt = receipt.clone().or_else(|| record.receipt.take());
        }
        Ok(step.record(record.result.clone(), is_known, record.receipt.clone().filter(|_| record.is_pending())))
    }
}

impl DeadJob {
    const fn occurrence(&self) -> Occurrence { Occurrence { finished: self.finished.wall, id: self.job.id } }

    fn status(&self) -> JobStatus {
        match self.cause {
            DeadLetterCause::Cancelled => JobStatus::Cancelled { at: self.finished.wall },
            cause @ (DeadLetterCause::Failed | DeadLetterCause::Attempts | DeadLetterCause::Expired | DeadLetterCause::Diverged | DeadLetterCause::Invalid) =>
                JobStatus::Failed { at: self.finished.wall, cause, failure: self.job.failure.clone() },
        }
    }

    fn letter(&self) -> DeadLetter {
        let Self { job: job @ Job { id, sent, enqueued, attempt, failure, .. }, finished, cause, released_at } = self;
        DeadLetter {
            id: *id,
            attempt: *attempt,
            cause: *cause,
            failure: failure.clone(),
            enqueued: enqueued.wall,
            finished: finished.wall,
            released_at: *released_at,
            key: sent.key.as_ref().map(|key| key.name.clone()),
            headers: sent.headers.clone(),
            payload: sent.payload.clone(),
            stream: None,
            pending_effects: job.pending_effects().collect(),
        }
    }
}

// --- [STATE]

#[derive(Debug, Default)]
struct State {
    retention: Duration,
    changed: watch::Sender<()>,
    paused: bool,
    open: BTreeMap<Uuid, Job>,
    visible: BTreeSet<(Instant, Uuid)>,
    dead: BTreeMap<Uuid, DeadJob>,
    closed: BTreeMap<Uuid, JobStatus>,
    expiries: BTreeSet<(Instant, Uuid)>,
    keys: BTreeMap<String, Uuid>,
    key_expiries: BTreeMap<(Instant, Uuid), String>,
    signals: BTreeMap<String, (Instant, Box<RawValue>)>,
    present: BTreeMap<Uuid, String>,
    schedules: BTreeMap<String, Timestamp>,
}

impl State {
    // --- [JOBS]

    fn send(&mut self, sent: NewJob, now: Moment) -> Uuid {
        let id = match sent.key.as_ref().map(|key| self.keys.entry(key.name.clone())) {
            Some(Entry::Occupied(claim)) => return *claim.get(),
            Some(Entry::Vacant(claim)) => *claim.insert(Uuid::now_v7()),
            None => Uuid::now_v7(),
        };
        let visible = now.at + sent.delay.map_or(Duration::ZERO, PositiveDuration::get);
        let deadline = sent.deadline.map(|length| now.after(length));
        self.enqueue(Job { id, sent, enqueued: now, deadline, visible, .. });
        id
    }

    fn enqueue_scheduled(&mut self, name: &str, due: Option<Timestamp>, now: Moment) -> Result<ScheduleState, JobsError> {
        let last = self.schedules.get(name).copied();
        let ahead = |slot: Timestamp| slot.duration_since(now.wall);
        let due = due.filter(|&slot| Some(slot) > last && ahead(slot) <= SignedDuration::from_mins(1));
        if let Some(slot) = due {
            let delay = PositiveDuration::new(truncate_interval(ahead(slot).max(SignedDuration::ZERO).unsigned_abs()));
            let header = (!name.is_empty()).then(|| ("schedule".to_owned(), name.to_owned()));
            self.send(NewJob { payload: to_raw_value(&slot)?, delay, headers: header.into_iter().collect(), .. }, now);
            self.schedules.insert(name.to_owned(), slot);
        }
        Ok(ScheduleState { last: due.or(last), clock: now.wall })
    }

    fn insert(&mut self, job: Job) {
        self.visible.insert((job.visible, job.id));
        self.expiries.extend(job.expiry().map(|at| (at, job.id)));
        self.open.insert(job.id, job);
    }

    fn enqueue(&mut self, job: Job) {
        let visible = job.deadline.map_or(job.visible, |deadline| deadline.at.min(job.visible));
        self.insert(Job { visible, holder: None, ..job });
        self.changed.send_replace(());
    }

    fn withdraw(&mut self, id: Uuid) -> Option<Job> {
        let job = self.open.remove(&id)?;
        self.visible.remove(&(job.visible, id));
        job.expiry().into_iter().for_each(|at| _ = self.expiries.remove(&(at, id)));
        Some(job)
    }

    fn release_key(&mut self, job: &Job, finished: Instant) {
        match &job.sent.key {
            Some(JobKey { name, retention: Some(length) }) => self.key_expiries.extend([((finished + length.get(), job.id), name.clone())]),
            Some(JobKey { name, retention: None }) => _ = self.keys.remove(name),
            None => {}
        }
    }

    fn close(&mut self, job: &Job, status: JobStatus, finished: Instant) {
        self.release_key(job, finished);
        self.expiries.insert((finished + self.retention, job.id));
        self.closed.insert(job.id, status);
    }

    fn fail(&mut self, job: Job, cause: DeadLetterCause, finished: Moment) {
        self.release_key(&job, finished.at);
        self.dead.insert(job.id, DeadJob { job, finished, cause, .. });
    }

    fn replay(&mut self, occurrence: Occurrence, now: Moment) -> Replay {
        let id = occurrence.id;
        match self.dead.entry(id) {
            Entry::Vacant(_) => Replay::Unavailable,
            Entry::Occupied(dead) if dead.get().occurrence() != occurrence || dead.get().cause == DeadLetterCause::Cancelled => Replay::Unavailable,
            Entry::Occupied(dead) if dead.get().job.sent.key.as_ref().and_then(|key| self.keys.get(&key.name)).is_some_and(|&owner| owner != id) => Replay::KeyInUse,
            Entry::Occupied(dead) => {
                let DeadJob { job, finished, .. } = dead.remove();
                self.expiries.remove(&(finished.at + self.retention, id));
                if let Some(JobKey { name, retention }) = &job.sent.key {
                    self.keys.insert(name.clone(), id);
                    if let Some(length) = retention {
                        self.key_expiries.remove(&(finished.at + length.get(), id));
                    }
                }
                let deadline = job.sent.deadline.map(|length| now.after(length));
                self.enqueue(Job { deadline, visible: now.at, attempt: 0, failure: None, ..job });
                Replay::Queued
            }
        }
    }

    fn expire(&mut self, now: Moment) {
        self.key_expiries.extract_if(..=(now.at, Uuid::max()), |_, _| true).for_each(|(_, key)| _ = self.keys.remove(&key));
        let due = self.expiries.extract_if(..=(now.at, Uuid::max()), |_| true).collect::<Vec<_>>();
        for (_, id) in due {
            match self.withdraw(id) {
                Some(job) => self.fail(job, DeadLetterCause::Expired, now),
                None => drop((self.dead.remove(&id), self.closed.remove(&id))),
            }
        }
    }

    // --- [LEASES]

    fn lease(&mut self, deliveries: &[Uuid], config: &WorkerConfig, now: Moment) -> Leased {
        let grants = deliveries.iter().map_while(|&delivery| self.lease_one(delivery, config, now)).collect::<Vec<_>>();
        let waiting = self.open.values().filter(|job| grants.is_empty() && !self.paused && self.can_take(job, config.version.as_deref()));
        let next_visible = waiting.map(|job| job.visible).min();
        Leased { grants, next_visible }
    }

    fn lease_one(&mut self, delivery: Uuid, config: &WorkerConfig, now: Moment) -> Option<LeaseGrant> {
        let job = loop {
            let due = self.visible.range(..=(now.at, Uuid::max())).filter(|_| !self.paused).filter_map(|(_, id)| self.open.get(id));
            let id = due.filter(|job| self.can_take(job, config.version.as_deref())).map(|job| job.id).next()?;
            let job = self.withdraw(id)?;
            if job.attempt < config.retry.attempts.get() {
                break job;
            }
            self.fail(job, DeadLetterCause::Attempts, now);
        };
        let lease = Lease { id: job.id, delivery, attempt: NonZero::<u32>::MIN.saturating_add(job.attempt) };
        let envelope =
            Envelope { lease, enqueued: job.enqueued.wall, deadline: job.deadline.map(|deadline| deadline.wall), position: None, headers: job.sent.headers.clone(), payload: job.sent.payload.clone() };
        let grant = LeaseGrant { envelope, remaining: job.deadline.map(|deadline| deadline.at.saturating_duration_since(now.at)) };
        let run_version = match job.run_version {
            RunVersion::Required(version) => RunVersion::Preferred(Some(version)),
            preferred @ RunVersion::Preferred(_) => preferred,
        };
        let holder = Some(Holder { delivery, version: config.version.clone() });
        self.insert(Job { visible: now.at + config.lease.get(), holder, attempt: lease.attempt.get(), run_version, ..job });
        Some(grant)
    }

    fn can_take(&self, job: &Job, version: Option<&str>) -> bool {
        match &job.run_version {
            RunVersion::Required(required) => Some(required.as_str()) == version,
            RunVersion::Preferred(Some(preferred)) => Some(preferred.as_str()) == version || !self.present.values().any(|living| living == preferred),
            RunVersion::Preferred(None) => true,
        }
    }

    fn held(&mut self, lease: &Lease) -> Option<Job> {
        self.open.get(&lease.id)?.holder.as_ref().filter(|holder| holder.delivery == lease.delivery)?;
        self.withdraw(lease.id)
    }

    fn update(&mut self, lease: &Lease, change: &DeliveryChange, config: &WorkerConfig, now: Moment) -> LeaseStatus {
        let Some(job) = self.held(lease) else { return LeaseStatus::Lost };
        match change {
            DeliveryChange::Renew => self.insert(Job { visible: now.at + config.lease.get(), ..job }),
            DeliveryChange::Release => self.enqueue(Job { visible: now.at, attempt: job.attempt - 1, ..job }),
            DeliveryChange::Expire => self.fail(Job { attempt: job.attempt - 1, ..job }, DeadLetterCause::Expired, now),
            DeliveryChange::Retry { delay, reason } => self.enqueue(Job { visible: now.at + *delay, failure: reason.clone(), ..job }),
            DeliveryChange::Dead { cause: DeadLetterCause::Attempts, reason } if job.deadline.is_some_and(|deadline| deadline.at <= now.at) =>
                self.fail(Job { failure: reason.clone(), ..job }, DeadLetterCause::Expired, now),
            DeliveryChange::Dead { cause, reason } => self.fail(Job { failure: reason.clone(), ..job }, *cause, now),
            DeliveryChange::Done if job.has_unread(lease.delivery, None) => {
                self.fail(Job { failure: None, ..job }, DeadLetterCause::Diverged, now);
                return LeaseStatus::Diverged;
            }
            DeliveryChange::Done => self.close(&job, JobStatus::Completed { at: now.wall }, now.at),
        }
        LeaseStatus::Applied
    }

    // --- [WORKFLOWS]

    fn record_step(&mut self, step: &StepRequest, now: Instant) -> Result<StepRecord, JobsError> {
        if step.operation == Operation::Completion {
            return Ok(step.record(None, false, None));
        }
        self.delete_expired_signals(now);
        let mut job = self.held(&step.lease).ok_or_else(|| step.lease.lost())?;
        let recorded = job.record(step, &self.signals, now);
        match &recorded {
            Ok(StepRecord::Suspended) => {
                let due = job.steps.get(&(step.parent, step.id)).and_then(|record| record.deadline);
                self.enqueue(Job { visible: due.unwrap_or(now), attempt: job.attempt - 1, ..job });
            }
            Ok(StepRecord::Answered(_)) | Err(_) => self.insert(job),
        }
        recorded
    }

    fn signal(&mut self, name: String, payload: Box<RawValue>, now: Instant) -> usize {
        self.delete_expired_signals(now);
        let Entry::Vacant(signal) = self.signals.entry(name) else { return 0 };
        let is_woken = |job: &&Job| job.holder.is_none() && job.steps.values().any(|record| record.is_answered_by(signal.key(), now));
        let later = self.visible.range((now, Uuid::max())..).filter_map(|(_, id)| self.open.get(id));
        let woken = later.filter(is_woken).map(|job| job.id).collect::<Vec<_>>();
        signal.insert((now, payload));
        woken.iter().for_each(|&id| self.withdraw(id).into_iter().for_each(|job| self.enqueue(Job { visible: now, ..job })));
        woken.len()
    }

    fn delete_expired_signals(&mut self, now: Instant) {
        let replayable = self.dead.values().filter(|dead| dead.cause != DeadLetterCause::Cancelled).map(|dead| &dead.job);
        let oldest = LazyCell::new(|| self.open.values().chain(replayable).map(|job| job.enqueued.at).min().unwrap_or(now));
        self.signals.retain(|_, (sent, _)| now.saturating_duration_since(*sent) <= self.retention || oldest.saturating_duration_since(*sent) <= self.retention);
    }
}
