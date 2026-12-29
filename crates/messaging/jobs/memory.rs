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

use crate::delivery::SignalResult;
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, DeadLetterFilter, Envelope, JobStatus, Lease, NewJob, PendingEffect, Replay};
use crate::schedule::{PositiveDuration, truncate_interval};
use crate::store::{DeliveryChange, LeaseRequest, LeaseStatus, Leased, ScheduleState, StepRequest, Store};
use crate::worker::workflow::{Answer, Operation};
use crate::worker::{Worker, WorkerConfig};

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
    pub fn dead_letters(&self, filter: impl Into<DeadLetterFilter>) -> Vec<DeadLetter> {
        let DeadLetterFilter { limit, cause, after, key, group } = filter.into();
        self.locked(|state, _| {
            let position = |dead: &DeadJob| (dead.finished.wall, dead.job.id);
            let limit = NonZero::<usize>::from(limit).get();
            state
                .dead
                .values()
                .filter(|dead| {
                    group.is_none()
                        && cause.is_none_or(|cause| cause == dead.cause)
                        && after.is_none_or(|cursor| cursor < position(dead))
                        && key.as_ref().is_none_or(|key| Some(key) == dead.job.sent.key.as_ref())
                })
                .k_smallest_by_key(limit, |dead| position(dead))
                .map(DeadJob::letter)
                .collect()
        })
    }

    #[must_use]
    pub fn release_dead(&self, id: Uuid, finished: Timestamp) -> bool {
        self.locked(|state, now| {
            state.dead.get_mut(&id).filter(|dead| dead.finished.wall == finished && dead.released_at.is_none()).is_some_and(|dead| {
                dead.released_at = Some(now.wall);
                dead.job.steps.values().any(Record::is_pending) || state.expiring.insert((dead.finished.at, id))
            })
        })
    }

    #[must_use]
    pub fn discard_dead(&self, id: Uuid, finished: Timestamp) -> bool {
        self.locked(|state, _| {
            let removed = state.dead.extract_if(id..=id, |_, dead| dead.finished.wall == finished).next();
            removed.inspect(|(_, dead)| _ = state.expiring.remove(&(dead.finished.at, id))).is_some()
        })
    }

    #[must_use]
    pub fn replay(&self, id: Uuid, finished: Timestamp) -> Replay { self.locked(|state, now| state.replay(id, finished, now.at)) }

    #[must_use]
    pub fn route_to_version(&self, version: &str) -> usize {
        self.locked(|state, _| {
            let changed = state
                .open
                .values_mut()
                .filter(|job| job.attempt > 0 || job.run_version.is_some() || !job.steps.is_empty())
                .filter_map(|job| {
                    let target = (!job.routed || job.run_version.as_deref() != Some(version)).then(|| version.to_owned())?;
                    (job.run_version, job.routed) = (Some(target), true);
                    Some(job.id)
                })
                .count();
            state.changed.send_if_modified(|()| changed > 0);
            changed
        })
    }

    fn locked<T>(&self, operation: impl FnOnce(&mut State, Moment) -> T) -> T {
        let mut state = self.0.lock();
        let now = Moment { at: Instant::now(), wall: Timestamp::now() };
        state.expire(now.at);
        operation(&mut state, now)
    }
}

impl Store for MemoryQueue {
    fn lease(&self, request: &LeaseRequest, config: &WorkerConfig) -> impl Future<Output = Result<Leased, JobsError>> + Send {
        let deliveries = request.submit();
        ready(Ok(self.locked(|state, now| state.lease(deliveries, config, now))))
    }

    fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> impl Future<Output = Result<Vec<LeaseStatus>, JobsError>> + Send {
        ready(Ok(self.locked(|state, now| changes.iter().map(|(lease, change)| state.update(lease, change, config, now)).collect())))
    }

    fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> impl Future<Output = Result<ScheduleState, JobsError>> + Send {
        ready(self.locked(|state, now| state.enqueue_scheduled(name, due, now)))
    }

    fn record_step(&self, step: &StepRequest) -> impl Future<Output = Result<Answer, JobsError>> + Send { ready(self.locked(|state, now| state.record_step(step, now.at))) }
}

#[derive(Debug, Clone, Copy)]
struct Moment {
    at: Instant,
    wall: Timestamp,
}

#[derive(Debug)]
struct Job {
    id: Uuid,
    sent: NewJob,
    enqueued: Moment,
    visible: Instant,
    holder: Option<Holder> = None,
    attempt: u32 = 0,
    failure: Option<String> = None,
    run_version: Option<String> = None,
    routed: bool = false,
    steps: BTreeMap<(Option<Uuid>, Uuid), Record> = BTreeMap::new(),
}

#[derive(Debug)]
struct Holder {
    delivery: Uuid,
    version: Option<String>,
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

    fn record(&mut self, step: &StepRequest, signals: &BTreeMap<String, (Instant, Box<RawValue>)>, now: Instant) -> Result<Answer, JobsError> {
        let StepRequest { lease, id, operation, parent, result, receipt } = step;
        self.admits(step).ok_or_else(|| JobsError::ChangedStep { id: lease.id, name: operation.name().to_owned() })?;
        let place = (*parent, *id);
        let is_known = self.steps.contains_key(&place);
        if !is_known && !self.routed {
            self.run_version = self.holder.as_ref().and_then(|holder| holder.version.clone());
        }
        let record = self.steps.entry(place).or_insert_with(|| Record { delivery: lease.delivery, operation: operation.clone(), deadline: operation.delay().map(|delay| now + delay), .. });
        record.delivery = lease.delivery;
        if record.result.is_none() {
            record.result = record.resolve(result.as_deref(), signals, now)?;
            record.receipt = receipt.clone().or_else(|| record.receipt.take());
        }
        let answer = step.answer(record.result.clone(), is_known, record.receipt.clone().filter(|_| record.is_pending()));
        if let (Answer::Suspended, Some(deadline)) = (&answer, record.deadline) {
            (self.visible, self.holder, self.attempt) = (deadline, None, self.attempt - 1);
        }
        Ok(answer)
    }
}

impl DeadJob {
    fn status(&self) -> JobStatus {
        match self.cause {
            DeadLetterCause::Cancelled => JobStatus::Cancelled { at: self.finished.wall },
            cause @ (DeadLetterCause::Failed | DeadLetterCause::Attempts | DeadLetterCause::Diverged | DeadLetterCause::Invalid) =>
                JobStatus::Failed { at: self.finished.wall, cause, failure: self.job.failure.clone() },
        }
    }

    fn letter(&self) -> DeadLetter {
        let Self { job: job @ Job { id, sent, enqueued, attempt, failure, .. }, finished, cause, released_at } = self;
        DeadLetter {
            id: *id,
            attempt: NonZero::new(*attempt).unwrap_or(NonZero::<u32>::MIN),
            cause: *cause,
            failure: failure.clone(),
            enqueued: enqueued.wall,
            finished: finished.wall,
            released_at: *released_at,
            key: sent.key.clone(),
            headers: sent.headers.clone(),
            payload: sent.payload.clone(),
            stream: None,
            pending_effects: job.pending_effects().collect(),
        }
    }
}

#[derive(Debug, Default)]
struct State {
    retention: Duration,
    changed: watch::Sender<()>,
    paused: bool,
    open: BTreeMap<Uuid, Job>,
    visible: BTreeSet<(Instant, Uuid)>,
    dead: BTreeMap<Uuid, DeadJob>,
    closed: BTreeMap<Uuid, JobStatus>,
    expiring: BTreeSet<(Instant, Uuid)>,
    keys: BTreeMap<String, Uuid>,
    key_expiries: BTreeMap<(Instant, Uuid), String>,
    signals: BTreeMap<String, (Instant, Box<RawValue>)>,
    versions: Vec<(String, Instant)>,
    schedules: BTreeMap<String, Timestamp>,
}

impl State {
    // --- [JOBS]

    fn send(&mut self, sent: NewJob, now: Moment) -> Uuid {
        let id = match sent.key.clone().map(|key| self.keys.entry(key)) {
            Some(Entry::Occupied(key)) => return *key.get(),
            Some(Entry::Vacant(key)) => *key.insert(Uuid::now_v7()),
            None => Uuid::now_v7(),
        };
        let visible = now.at + sent.delay.map_or(Duration::ZERO, PositiveDuration::get);
        self.enqueue(Job { id, sent, enqueued: now, visible, .. });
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
        self.open.insert(job.id, job);
    }

    fn enqueue(&mut self, job: Job) {
        self.insert(Job { holder: None, ..job });
        self.changed.send_replace(());
    }

    fn withdraw(&mut self, id: Uuid) -> Option<Job> {
        let job = self.open.remove(&id)?;
        self.visible.remove(&(job.visible, id));
        Some(job)
    }

    fn release_key(&mut self, job: &Job, now: Instant) {
        job.sent.key.iter().for_each(|key| match job.sent.key_retention {
            Some(duration) => self.key_expiries.extend(now.checked_add(duration.get()).map(|at| ((at, job.id), key.clone()))),
            None => _ = self.keys.remove(key),
        });
    }

    fn close(&mut self, job: &Job, status: JobStatus, at: Instant) {
        self.release_key(job, at);
        self.expiring.insert((at, job.id));
        self.closed.insert(job.id, status);
    }

    fn fail(&mut self, job: Job, cause: DeadLetterCause, finished: Moment) {
        self.release_key(&job, finished.at);
        self.dead.insert(job.id, DeadJob { job, finished, cause, .. });
    }

    fn replay(&mut self, id: Uuid, occurrence: Timestamp, now: Instant) -> Replay {
        match self.dead.entry(id) {
            Entry::Vacant(_) => Replay::Unavailable,
            Entry::Occupied(dead) if dead.get().finished.wall != occurrence || dead.get().cause == DeadLetterCause::Cancelled => Replay::Unavailable,
            Entry::Occupied(dead) if dead.get().job.sent.key.as_ref().and_then(|key| self.keys.get(key)).is_some_and(|&owner| owner != id) => Replay::KeyInUse,
            Entry::Occupied(dead) => {
                let DeadJob { job, finished, .. } = dead.remove();
                self.expiring.remove(&(finished.at, id));
                self.keys.extend(job.sent.key.clone().map(|key| (key, id)));
                if let Some(at) = job.sent.key_retention.and_then(|duration| finished.at.checked_add(duration.get())) {
                    self.key_expiries.remove(&(at, id));
                }
                self.enqueue(Job { visible: now, attempt: 0, failure: None, ..job });
                Replay::Queued
            }
        }
    }

    fn expire(&mut self, now: Instant) {
        self.versions.retain(|(_, until)| *until > now);
        now.checked_sub(self.retention).into_iter().for_each(|through| {
            self.expiring.extract_if(..=(through, Uuid::max()), |_| true).for_each(|(_, id)| drop((self.dead.remove(&id), self.closed.remove(&id))));
        });
        self.key_expiries.extract_if(..=(now, Uuid::max()), |_, _| true).for_each(|(_, key)| _ = self.keys.remove(&key));
    }

    // --- [LEASES]

    fn lease(&mut self, deliveries: &[Uuid], config: &WorkerConfig, now: Moment) -> Leased {
        let version = config.version.as_deref();
        self.renew_worker_version(version, now.at + config.lease.get());
        let envelopes = deliveries.iter().map_while(|&delivery| self.lease_one(delivery, config, now)).collect();
        let next = self.next_eligible(version).map(|(at, _)| at);
        let versions = self.versions.iter().map(|(_, until)| *until).filter(|_| version.is_none());
        Leased { envelopes, next_visible: next.into_iter().chain(versions).min() }
    }

    fn lease_one(&mut self, delivery: Uuid, config: &WorkerConfig, now: Moment) -> Option<Envelope> {
        let job = loop {
            let (_, id) = self.next_eligible(config.version.as_deref()).filter(|(at, _)| *at <= now.at)?;
            let job = self.withdraw(id)?;
            if job.attempt < config.retry.attempts.get() {
                break job;
            }
            self.fail(job, DeadLetterCause::Attempts, now);
        };
        let lease = Lease { id: job.id, delivery, attempt: NonZero::<u32>::MIN.saturating_add(job.attempt) };
        let envelope = Envelope { lease, enqueued: job.enqueued.wall, position: None, headers: job.sent.headers.clone(), payload: job.sent.payload.clone() };
        let holder = Some(Holder { delivery, version: config.version.clone() });
        self.insert(Job { visible: now.at + config.lease.get(), holder, attempt: lease.attempt.get(), routed: false, ..job });
        Some(envelope)
    }

    fn next_eligible(&self, version: Option<&str>) -> Option<(Instant, Uuid)> {
        if self.paused {
            return None;
        }
        let is_newest = self.versions.last().map(|(newest, _)| newest.as_str()) == version;
        let is_ready = |job: &Job| {
            let run = job.run_version.as_deref();
            run.is_some() && run == version || !job.routed && is_newest && run.is_none_or(|run| self.versions.iter().all(|(present, _)| present != run))
        };
        self.visible.iter().find(|(_, id)| self.open.get(id).is_some_and(is_ready)).copied()
    }

    fn renew_worker_version(&mut self, version: Option<&str>, until: Instant) {
        let Some(version) = version else { return };
        match self.versions.iter_mut().find(|(present, _)| present == version) {
            Some((_, expires_at)) => *expires_at = until.max(*expires_at),
            None => self.versions.push((version.to_owned(), until)),
        }
    }

    fn held(&mut self, lease: &Lease) -> Option<Job> {
        self.open.get(&lease.id)?.holder.as_ref().filter(|holder| holder.delivery == lease.delivery)?;
        self.withdraw(lease.id)
    }

    fn update(&mut self, lease: &Lease, change: &DeliveryChange, config: &WorkerConfig, now: Moment) -> LeaseStatus {
        let Some(job) = self.held(lease) else { return LeaseStatus::Lost };
        match change {
            DeliveryChange::Renew => {
                let until = now.at + config.lease.get();
                self.insert(Job { visible: until, ..job });
                self.renew_worker_version(config.version.as_deref(), until);
            }
            DeliveryChange::Release => self.enqueue(Job { visible: now.at, attempt: job.attempt - 1, ..job }),
            DeliveryChange::Retry { delay, reason } => self.enqueue(Job { visible: now.at + *delay, failure: reason.clone(), ..job }),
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

    fn record_step(&mut self, step: &StepRequest, now: Instant) -> Result<Answer, JobsError> {
        self.delete_expired_signals(now);
        let mut job = self.held(&step.lease).ok_or_else(|| step.lease.lost())?;
        let recorded = job.record(step, &self.signals, now);
        self.insert(job);
        self.changed.send_if_modified(|()| matches!(recorded, Ok(Answer::Suspended)));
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
