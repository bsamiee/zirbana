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
use crate::job::{CancellationReason, DeadLetter, DeadLetterCause, DeadLetterFilter, Envelope, JobKey, JobStatus, Lease, NewJob, Occurrence, PendingEffect, Replay};
use crate::operation::{Answer, Operation, SignalResult, truncate_interval};
use crate::schedule::PositiveDuration;
use crate::store::{DeliveryChange, LeaseGrant, LeaseRequest, LeaseStatus, Leased, ScheduleState, StepRequest, Store, WorkerRecord};
use crate::worker::Worker;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MemoryQueue(Arc<Mutex<State>>);

impl MemoryQueue {
    pub fn new(retention: PositiveDuration) -> Self { Self(Arc::new(Mutex::new(State { retention: retention.get(), ..State::default() }))) }

    pub fn worker(&self, config: WorkerConfig) -> Worker { Worker::spawn(self.clone(), self.locked(|state, _| state.changed.subscribe()), config) }

    pub fn send<M>(&self, job: NewJob<M>) -> Uuid { self.locked(|state, now| state.send(job.untyped(), now)) }

    pub fn signal(&self, name: String, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        Ok(self.locked(|state, now| state.signal(name, payload, now.at)))
    }

    pub fn pause(&self, paused: bool) -> bool { self.locked(|state, _| state.changed.send_if_modified(|()| mem::replace(&mut state.paused, paused) != paused)) }

    pub fn cancel(&self, id: Uuid) -> bool {
        self.locked(|state, now| {
            let open = state.jobs.get(&id).is_some_and(Job::is_open).then(|| state.remove(id)).flatten();
            open.map(|job| state.end(job, Some(DeadLetterCause::Cancelled), now)).is_some()
        })
    }

    pub fn status(&self, id: Uuid) -> Option<JobStatus> { self.locked(|state, now| state.jobs.get(&id).map(|job| job.status(now.at))) }

    pub fn dead_letters(&self, DeadLetterFilter { limit, cause, after, key, group }: DeadLetterFilter) -> Vec<DeadLetter> {
        self.locked(|state, _| {
            let letters = state.jobs.values().filter(|_| group.is_none()).filter_map(Job::letter);
            let selected = letters.filter(|letter| {
                cause.is_none_or(|cause| cause == letter.cause) && after.is_none_or(|cursor| cursor < letter.occurrence()) && key.as_ref().is_none_or(|key| letter.key.as_ref() == Some(key))
            });
            selected.k_smallest_by_key(NonZero::<usize>::from(limit).get(), DeadLetter::occurrence).collect()
        })
    }

    pub fn release_dead(&self, occurrence: Occurrence) -> bool {
        self.locked(|state, now| {
            let letter = state.take_letter(occurrence, |letter| letter.released_at.is_none());
            letter.map(|job| state.insert(Job { released_at: Some(now.wall), ..job })).is_some()
        })
    }

    pub fn discard_dead(&self, occurrence: Occurrence) -> bool { self.locked(|state, _| state.take_letter(occurrence, |_| true).is_some()) }

    pub fn replay(&self, occurrence: Occurrence) -> Replay { self.locked(|state, now| state.replay(occurrence, now)) }

    pub fn route_to_version(&self, version: &str) -> usize {
        self.locked(|state, _| {
            let started = state.jobs.values_mut().filter(|job| job.is_open()).filter(|job| job.attempt > 0 || !job.steps.is_empty() || !matches!(job.run_version, RunVersion::Preferred(None)));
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

    fn record_step(&self, step: &StepRequest) -> impl Future<Output = Result<Answer, JobsError>> + Send { ready(self.locked(|state, now| state.record_step(step, now.at))) }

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
    stage: Stage,
    attempt: u32 = 0,
    failure: Option<String> = None,
    released_at: Option<Timestamp> = None,
    run_version: RunVersion = RunVersion::Preferred(None),
    steps: BTreeMap<(Option<Uuid>, Uuid), Record> = BTreeMap::new(),
}

#[derive(Debug)]
enum Stage {
    Waiting(Instant),
    Leased { until: Instant, delivery: Uuid, version: Option<String> },
    Ended { at: Moment, cause: Option<DeadLetterCause> },
}

impl Stage {
    fn leased(delivery: Uuid, config: &WorkerConfig, now: Moment) -> Self { Self::Leased { until: now.at + config.lease.get(), delivery, version: config.version.clone() } }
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
    const fn is_open(&self) -> bool { !matches!(self.stage, Stage::Ended { .. }) }

    const fn visible(&self) -> Option<Instant> {
        match self.stage {
            Stage::Waiting(at) | Stage::Leased { until: at, .. } => Some(at),
            Stage::Ended { .. } => None,
        }
    }

    fn expiry(&self, retention: Duration) -> Option<Instant> {
        match self.stage {
            Stage::Waiting(visible) | Stage::Leased { until: visible, .. } => self.deadline.map(|deadline| deadline.at.max(visible)),
            Stage::Ended { at, cause } => {
                let is_released = self.released_at.is_some() || matches!(cause, None | Some(DeadLetterCause::Cancelled));
                (is_released && !self.steps.values().any(Record::is_pending)).then(|| at.at + retention)
            }
        }
    }

    fn status(&self, now: Instant) -> JobStatus {
        match &self.stage {
            Stage::Waiting(_) => JobStatus::Pending { leased: false },
            Stage::Leased { until, .. } => JobStatus::Pending { leased: *until > now },
            Stage::Ended { at, cause: None } => JobStatus::Completed { at: at.wall },
            Stage::Ended { at, cause: Some(DeadLetterCause::Cancelled) } => JobStatus::Cancelled { at: at.wall },
            Stage::Ended { at, cause: Some(cause) } => JobStatus::Failed { at: at.wall, cause: *cause, failure: self.failure.clone() },
        }
    }

    fn letter(&self) -> Option<DeadLetter> {
        let Stage::Ended { at, cause: Some(cause) } = self.stage else { return None };
        let pending = self.steps.iter().filter(|(_, record)| record.is_pending());
        let pending_effects = pending.map(|(&(parent, key), record)| PendingEffect { key, name: record.operation.name().to_owned(), parent, receipt: record.receipt.clone() }).collect::<Vec<_>>();
        (cause != DeadLetterCause::Cancelled || !pending_effects.is_empty()).then(|| DeadLetter {
            id: self.id,
            attempt: self.attempt,
            cause,
            failure: self.failure.clone(),
            enqueued: self.enqueued.wall,
            finished: at.wall,
            released_at: self.released_at,
            key: self.sent.key.as_ref().map(|key| key.name.clone()),
            headers: self.sent.headers.clone(),
            payload: self.sent.payload.clone(),
            stream: None,
            pending_effects,
        })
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
        self.admits(step).ok_or_else(|| JobsError::Diverged { id: lease.id, step: Some(operation.name().to_owned()) })?;
        let place = (*parent, *id);
        let is_known = self.steps.contains_key(&place);
        if let (false, RunVersion::Preferred(preferred), Stage::Leased { version, .. }) = (is_known, &mut self.run_version, &self.stage) {
            preferred.clone_from(version);
        }
        let record = self.steps.entry(place).or_insert_with(|| Record { delivery: lease.delivery, operation: operation.clone(), deadline: operation.delay().map(|delay| now + delay), .. });
        record.delivery = lease.delivery;
        if record.result.is_none() {
            record.result = record.resolve(result.as_deref(), signals, now)?;
            record.receipt = receipt.clone().or_else(|| record.receipt.take());
        }
        step.answer(record.result.clone(), is_known, record.receipt.clone().filter(|_| record.is_pending()))
    }
}

// --- [STATE]

#[derive(Debug, Default)]
struct State {
    retention: Duration,
    changed: watch::Sender<()>,
    paused: bool,
    jobs: BTreeMap<Uuid, Job>,
    visible: BTreeSet<(Instant, Uuid)>,
    expiries: BTreeSet<(Instant, Uuid)>,
    keys: BTreeMap<String, KeyClaim>,
    signals: BTreeMap<String, (Instant, Box<RawValue>)>,
    present: BTreeMap<Uuid, String>,
    schedules: BTreeMap<String, Timestamp>,
}

#[derive(Debug)]
struct KeyClaim {
    job: Uuid,
    until: Option<Instant>,
}

impl State {
    // --- [JOBS]

    fn send(&mut self, sent: NewJob, now: Moment) -> Uuid {
        let id = Uuid::now_v7();
        let holder = sent.key.as_ref().map_or(id, |key| self.claim(&key.name, id, now.at));
        if holder == id {
            let visible = now.at + sent.delay.map_or(Duration::ZERO, PositiveDuration::get);
            let deadline = sent.deadline.map(|length| now.after(length));
            self.enqueue(Job { id, sent, enqueued: now, deadline, stage: Stage::Waiting(visible), .. }, visible);
        }
        holder
    }

    fn claim(&mut self, key: &str, job: Uuid, now: Instant) -> Uuid {
        let claim = self.keys.entry(key.to_owned()).or_insert(KeyClaim { job, until: None });
        if claim.job == job || claim.until.is_some_and(|until| until <= now) {
            *claim = KeyClaim { job, until: None };
        }
        claim.job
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
        self.visible.extend(job.visible().map(|at| (at, job.id)));
        self.expiries.extend(job.expiry(self.retention).map(|at| (at, job.id)));
        self.jobs.insert(job.id, job);
    }

    fn remove(&mut self, id: Uuid) -> Option<Job> {
        let job = self.jobs.remove(&id)?;
        job.visible().into_iter().for_each(|at| _ = self.visible.remove(&(at, id)));
        job.expiry(self.retention).into_iter().for_each(|at| _ = self.expiries.remove(&(at, id)));
        Some(job)
    }

    fn enqueue(&mut self, job: Job, at: Instant) {
        let visible = job.deadline.map_or(at, |deadline| deadline.at.min(at));
        self.insert(Job { stage: Stage::Waiting(visible), ..job });
        self.changed.send_replace(());
    }

    fn end(&mut self, job: Job, cause: Option<DeadLetterCause>, at: Moment) {
        match &job.sent.key {
            Some(JobKey { name, retention: Some(length) }) => _ = self.keys.insert(name.clone(), KeyClaim { job: job.id, until: Some(at.at + length.get()) }),
            Some(JobKey { name, retention: None }) => _ = self.keys.remove(name),
            None => {}
        }
        self.insert(Job { stage: Stage::Ended { at, cause }, ..job });
    }

    fn take_letter(&mut self, occurrence: Occurrence, is_taken: impl FnOnce(&DeadLetter) -> bool) -> Option<Job> {
        let letter = self.jobs.get(&occurrence.id)?.letter().filter(|letter| letter.occurrence() == occurrence)?;
        is_taken(&letter).then(|| self.remove(occurrence.id)).flatten()
    }

    fn replay(&mut self, occurrence: Occurrence, now: Moment) -> Replay {
        let id = occurrence.id;
        let Some(job) = self.take_letter(occurrence, |letter| letter.cause != DeadLetterCause::Cancelled) else { return Replay::Unavailable };
        if job.sent.key.as_ref().is_some_and(|key| self.claim(&key.name, id, now.at) != id) {
            self.insert(job);
            return Replay::KeyInUse;
        }
        let deadline = job.sent.deadline.map(|length| now.after(length));
        self.enqueue(Job { deadline, attempt: 0, failure: None, released_at: None, ..job }, now.at);
        Replay::Queued
    }

    fn expire(&mut self, now: Moment) {
        let due = self.expiries.range(..=(now.at, Uuid::max())).map(|&(_, id)| id).collect::<Vec<_>>();
        for id in due {
            match self.remove(id) {
                Some(job) if job.is_open() => self.end(job, Some(DeadLetterCause::Expired), now),
                Some(_) | None => self.keys.retain(|_, claim| claim.until.is_none_or(|until| until > now.at)),
            }
        }
    }

    // --- [LEASES]

    fn lease(&mut self, deliveries: &[Uuid], config: &WorkerConfig, now: Moment) -> Leased {
        let grants = deliveries.iter().map_while(|&delivery| self.lease_one(delivery, config, now)).collect::<Vec<_>>();
        let next_visible = self.first_visible(config.version.as_deref()).filter(|_| grants.is_empty()).map(|(at, _)| at);
        Leased { grants, next_visible }
    }

    fn lease_one(&mut self, delivery: Uuid, config: &WorkerConfig, now: Moment) -> Option<LeaseGrant> {
        let job = loop {
            let (_, id) = self.first_visible(config.version.as_deref()).filter(|&(at, _)| at <= now.at)?;
            let job = self.remove(id)?;
            if job.attempt < config.retry.attempts.get() {
                break job;
            }
            self.end(job, Some(DeadLetterCause::Attempts), now);
        };
        let lease = Lease { id: job.id, delivery, attempt: NonZero::<u32>::MIN.saturating_add(job.attempt) };
        let envelope =
            Envelope { lease, enqueued: job.enqueued.wall, deadline: job.deadline.map(|deadline| deadline.wall), position: None, headers: job.sent.headers.clone(), payload: job.sent.payload.clone() };
        let grant = LeaseGrant { envelope, remaining: job.deadline.map(|deadline| deadline.at.saturating_duration_since(now.at)) };
        let run_version = match job.run_version {
            RunVersion::Required(version) => RunVersion::Preferred(Some(version)),
            preferred @ RunVersion::Preferred(_) => preferred,
        };
        self.insert(Job { stage: Stage::leased(delivery, config, now), attempt: lease.attempt.get(), run_version, ..job });
        Some(grant)
    }

    fn first_visible(&self, version: Option<&str>) -> Option<(Instant, Uuid)> {
        let can_take = |(_, id): &&(Instant, Uuid)| self.jobs.get(id).is_some_and(|job| self.can_take(job, version));
        self.visible.iter().filter(|_| !self.paused).find(can_take).copied()
    }

    fn can_take(&self, job: &Job, version: Option<&str>) -> bool {
        match &job.run_version {
            RunVersion::Required(required) => Some(required.as_str()) == version,
            RunVersion::Preferred(Some(preferred)) => Some(preferred.as_str()) == version || !self.present.values().any(|living| living == preferred),
            RunVersion::Preferred(None) => true,
        }
    }

    fn held(&mut self, lease: &Lease) -> Option<Job> {
        let is_held = |job: &Job| matches!(job.stage, Stage::Leased { delivery, .. } if delivery == lease.delivery);
        self.jobs.get(&lease.id).is_some_and(is_held).then(|| self.remove(lease.id)).flatten()
    }

    fn update(&mut self, lease: &Lease, change: &DeliveryChange, config: &WorkerConfig, now: Moment) -> LeaseStatus {
        let Some(job) = self.held(lease) else { return LeaseStatus::Lost };
        match change {
            DeliveryChange::Renew => self.insert(Job { stage: Stage::leased(lease.delivery, config, now), ..job }),
            DeliveryChange::Release => self.enqueue(Job { attempt: job.attempt - 1, ..job }, now.at),
            DeliveryChange::Expire => self.end(Job { attempt: job.attempt - 1, ..job }, Some(DeadLetterCause::Expired), now),
            DeliveryChange::Retry { delay, reason } => self.enqueue(Job { failure: reason.clone(), ..job }, now.at + *delay),
            DeliveryChange::Dead { cause, reason } => {
                let is_overdue = *cause == DeadLetterCause::Attempts && job.deadline.is_some_and(|deadline| deadline.at <= now.at);
                self.end(Job { failure: reason.clone(), ..job }, Some(if is_overdue { DeadLetterCause::Expired } else { *cause }), now);
            }
            DeliveryChange::Done if job.has_unread(lease.delivery, None) => {
                self.end(Job { failure: None, ..job }, Some(DeadLetterCause::Diverged), now);
                return LeaseStatus::Diverged;
            }
            DeliveryChange::Done => self.end(job, None, now),
        }
        LeaseStatus::Applied
    }

    // --- [WORKFLOWS]

    fn record_step(&mut self, step: &StepRequest, now: Instant) -> Result<Answer, JobsError> {
        if step.operation == Operation::Completion {
            return step.answer(None, false, None);
        }
        self.delete_expired_signals(now);
        let mut job = self.held(&step.lease).ok_or_else(|| step.lease.revoked(CancellationReason::Lost))?;
        let recorded = job.record(step, &self.signals, now);
        match &recorded {
            Err(JobsError::Revoked { reason: CancellationReason::Suspended, .. }) => {
                let due = job.steps.get(&(step.parent, step.id)).and_then(|record| record.deadline);
                self.enqueue(Job { attempt: job.attempt - 1, ..job }, due.unwrap_or(now));
            }
            Ok(_) | Err(_) => self.insert(job),
        }
        recorded
    }

    fn signal(&mut self, name: String, payload: Box<RawValue>, now: Instant) -> usize {
        self.delete_expired_signals(now);
        let Entry::Vacant(signal) = self.signals.entry(name) else { return 0 };
        let is_woken = |job: &&Job| matches!(job.stage, Stage::Waiting(_)) && job.steps.values().any(|record| record.is_answered_by(signal.key(), now));
        let later = self.visible.range((now, Uuid::max())..).filter_map(|(_, id)| self.jobs.get(id));
        let woken = later.filter(is_woken).map(|job| job.id).collect::<Vec<_>>();
        signal.insert((now, payload));
        woken.iter().for_each(|&id| self.remove(id).into_iter().for_each(|job| self.enqueue(job, now)));
        woken.len()
    }

    fn delete_expired_signals(&mut self, now: Instant) {
        let needs_signals = |job: &&Job| !matches!(job.stage, Stage::Ended { cause: None | Some(DeadLetterCause::Cancelled), .. });
        let oldest = LazyCell::new(|| self.jobs.values().filter(needs_signals).map(|job| job.enqueued.at).min().unwrap_or(now));
        self.signals.retain(|_, (sent, _)| now.saturating_duration_since(*sent) <= self.retention || oldest.saturating_duration_since(*sent) <= self.retention);
    }
}
