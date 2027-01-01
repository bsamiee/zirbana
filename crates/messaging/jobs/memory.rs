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
use crate::operation::{Answer, Operation, Reservation, SignalResult, truncate_interval};
use crate::schedule::PositiveDuration;
use crate::store::{DeliveryChange, LeaseGrant, LeaseRequest, LeaseStatus, Leased, ScheduleState, StepRequest, Store, WorkerRecord};
use crate::worker::Worker;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MemoryQueue(Arc<Mutex<State>>);

impl MemoryQueue {
    pub fn new(retention: PositiveDuration) -> Self { Self(Arc::new(Mutex::new(State { retention: retention.get(), ..State::default() }))) }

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

    pub fn worker(&self, config: WorkerConfig) -> Worker { Worker::spawn(self.clone(), self.locked(|state, _| state.changed.subscribe()), config) }
    pub fn send<M>(&self, job: NewJob<M>) -> Uuid { self.locked(|state, now| state.send(job.untyped(), now)) }

    pub fn signal(&self, name: String, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        Ok(self.locked(|state, now| state.signal(name, payload, now.at)))
    }

    pub fn pause(&self, paused: bool) -> bool { self.locked(|state, _| state.changed.send_if_modified(|()| mem::replace(&mut state.paused, paused) != paused)) }

    pub fn cancel(&self, id: Uuid) -> bool {
        self.locked(|state, now| {
            let open = state.take(id, Job::is_open);
            open.map(|job| state.end(job, Some(DeadLetterCause::Cancelled), now)).is_some()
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
            let required = Some(RunVersion { name: version.to_owned(), is_required: true });
            let started = state.jobs.values_mut().filter(|job| job.is_open() && (job.attempt > 0 || !job.steps.is_empty() || job.run_version.is_some()));
            let routed = started.filter_map(|job| (job.run_version != required).then(|| job.run_version.clone_from(&required))).count();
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
    run_version: Option<RunVersion> = None,
    steps: BTreeMap<Uuid, Record> = BTreeMap::new(),
}

impl Job {
    const fn is_open(&self) -> bool { !matches!(self.stage, Stage::Ended { .. }) }

    fn visibility_and_expiry(&self, retention: Duration) -> (Option<Instant>, Option<Instant>) {
        match self.stage {
            Stage::Waiting(visible) | Stage::Leased { until: visible, .. } => (Some(visible), self.deadline.map(|deadline| deadline.at.max(visible))),
            Stage::Ended { at, cause } => {
                let is_released = self.released_at.is_some() || matches!(cause, None | Some(DeadLetterCause::Cancelled));
                (None, (is_released && !self.steps.values().any(Record::is_pending)).then(|| at.at + retention))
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
        let pending = self.steps.values().filter(|record| record.is_pending()).map(|record| &record.step);
        let pending_effects = pending.map(|step| PendingEffect { key: step.id, name: step.operation.name().to_owned(), parent: step.parent, receipt: step.receipt.clone() }).collect::<Vec<_>>();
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
        self.steps.values().any(|Record { step, .. }| step.parent == parent && (step.lease.delivery != delivery || step.result.is_none()))
    }

    fn admits(&self, StepRequest { lease, id, operation, result, .. }: &StepRequest) -> bool {
        match self.steps.get(id) {
            Some(Record { step, .. }) => discriminant(&step.operation) == discriminant(operation) && (step.result.is_some() || result.is_none() || !self.has_unread(lease.delivery, Some(*id))),
            None => operation.suspends() || !self.steps.values().any(|record| record.is_pending() && record.step.lease.delivery != lease.delivery && record.step.operation.name() == operation.name()),
        }
    }

    fn record(&mut self, step: &StepRequest, signals: &BTreeMap<String, (Instant, Box<RawValue>)>, now: Instant) -> Result<Answer, JobsError> {
        self.admits(step).ok_or_else(|| JobsError::Diverged { id: self.id, step: Some(step.operation.name().to_owned()) })?;
        let (is_known, is_required) = (self.steps.contains_key(&step.id), self.run_version.as_ref().is_some_and(|run| run.is_required));
        if let (false, false, Stage::Leased { version, .. }) = (is_known, is_required, &self.stage) {
            self.run_version = version.clone().map(|name| RunVersion { name, is_required });
        }
        let record = self.steps.entry(step.id).or_insert_with(|| Record { step: step.clone(), deadline: step.operation.delay().map(|delay| now + delay) });
        record.step.lease = step.lease;
        if record.step.result.is_none() {
            record.step.result = record.resolve(step.result.as_deref(), signals, now)?;
            record.step.receipt = step.receipt.clone().or_else(|| record.step.receipt.take());
        }
        match &record.step.result {
            Some(result) => Ok(Answer::Recorded(result.clone())),
            None if step.operation.suspends() => Err(step.lease.revoked(CancellationReason::Suspended)),
            None => Ok(Answer::Opened(Reservation { key: step.id, unknown: is_known, receipt: record.step.receipt.clone() })),
        }
    }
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunVersion {
    name: String,
    is_required: bool,
}

#[derive(Debug)]
struct Record {
    step: StepRequest,
    deadline: Option<Instant>,
}

impl Record {
    const fn is_pending(&self) -> bool { matches!(self.step.operation, Operation::Effect { .. }) && self.step.result.is_none() }

    fn is_answered_by(&self, signal: &str, now: Instant) -> bool {
        self.step.result.is_none() && matches!(&self.step.operation, Operation::Wait { name, .. } if name == signal) && self.deadline >= Some(now)
    }

    fn resolve(&self, result: Option<&RawValue>, signals: &BTreeMap<String, (Instant, Box<RawValue>)>, now: Instant) -> Result<Option<Box<RawValue>>, JobsError> {
        let is_due = self.deadline.is_some_and(|due| due <= now);
        Ok(match &self.step.operation {
            Operation::Step { .. } | Operation::Effect { .. } | Operation::Completion => result.map(ToOwned::to_owned),
            Operation::Sleep { .. } => is_due.then(|| RawValue::TRUE.to_owned()),
            Operation::Wait { name, .. } => {
                let received = signals.get(name).filter(|(sent, _)| self.deadline >= Some(*sent)).map(|(_, payload)| SignalResult::Signal(payload.clone()));
                received.or_else(|| is_due.then_some(SignalResult::Timeout)).map(|received| to_raw_value(&received)).transpose()?
            }
        })
    }
}

// --- [STORAGE]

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

impl State {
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
        let (visible, expiry) = job.visibility_and_expiry(self.retention);
        self.visible.extend(visible.map(|at| (at, job.id)));
        self.expiries.extend(expiry.map(|at| (at, job.id)));
        self.jobs.insert(job.id, job);
    }

    fn take(&mut self, id: Uuid, is_taken: impl Fn(&Job) -> bool) -> Option<Job> {
        let (_, job) = self.jobs.extract_if(id..=id, |_, job| is_taken(job)).next()?;
        let (visible, expiry) = job.visibility_and_expiry(self.retention);
        visible.into_iter().for_each(|at| _ = self.visible.remove(&(at, id)));
        expiry.into_iter().for_each(|at| _ = self.expiries.remove(&(at, id)));
        Some(job)
    }

    fn enqueue(&mut self, job: Job, at: Instant) {
        let visible = job.deadline.map_or(at, |deadline| deadline.at.min(at));
        self.insert(Job { stage: Stage::Waiting(visible), ..job });
        self.changed.send_replace(());
    }

    fn end(&mut self, job: Job, cause: Option<DeadLetterCause>, at: Moment) {
        let claim = job.sent.key.iter().map(|JobKey { name, retention }| (name.clone(), KeyClaim { job: job.id, until: Some(at.at + retention.map_or(Duration::ZERO, PositiveDuration::get)) }));
        self.keys.extend(claim);
        self.insert(Job { stage: Stage::Ended { at, cause }, ..job });
    }

    fn take_letter(&mut self, occurrence: Occurrence, is_taken: impl Fn(&DeadLetter) -> bool) -> Option<Job> {
        self.take(occurrence.id, |job| job.letter().is_some_and(|letter| letter.occurrence() == occurrence && is_taken(&letter)))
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
            match self.take(id, |_| true) {
                Some(job) if job.is_open() => self.end(job, Some(DeadLetterCause::Expired), now),
                Some(_) | None => self.keys.retain(|_, claim| claim.until.is_none_or(|until| until > now.at)),
            }
        }
    }

    fn lease(&mut self, deliveries: &[Uuid], config: &WorkerConfig, now: Moment) -> Leased {
        let grants = deliveries.iter().map_while(|&delivery| self.lease_one(delivery, config, now)).collect::<Vec<_>>();
        let next_visible = self.first_visible(config.version.as_deref()).filter(|_| grants.is_empty()).map(|(at, _)| at);
        Leased { grants, next_visible }
    }

    fn lease_one(&mut self, delivery: Uuid, config: &WorkerConfig, now: Moment) -> Option<LeaseGrant> {
        let job = loop {
            let (_, id) = self.first_visible(config.version.as_deref()).filter(|&(at, _)| at <= now.at)?;
            let job = self.take(id, |_| true)?;
            if job.attempt < config.retry.attempts.get() {
                break job;
            }
            self.end(job, Some(DeadLetterCause::Attempts), now);
        };
        let lease = Lease { id: job.id, delivery, attempt: NonZero::<u32>::MIN.saturating_add(job.attempt) };
        let envelope =
            Envelope { lease, enqueued: job.enqueued.wall, deadline: job.deadline.map(|deadline| deadline.wall), position: None, headers: job.sent.headers.clone(), payload: job.sent.payload.clone() };
        let grant = LeaseGrant { envelope, remaining: job.deadline.map(|deadline| deadline.at.saturating_duration_since(now.at)) };
        let run_version = job.run_version.map(|run| RunVersion { is_required: false, ..run });
        self.insert(Job { stage: Stage::leased(delivery, config, now), attempt: lease.attempt.get(), run_version, ..job });
        Some(grant)
    }

    fn first_visible(&self, version: Option<&str>) -> Option<(Instant, Uuid)> {
        let admits = |run: &RunVersion| Some(run.name.as_str()) == version || !run.is_required && !self.present.values().any(|living| *living == run.name);
        let is_free = |(_, id): &&(Instant, Uuid)| self.jobs.get(id).is_some_and(|job| job.run_version.as_ref().is_none_or(admits));
        self.visible.iter().filter(|_| !self.paused).find(is_free).copied()
    }

    fn take_leased(&mut self, lease: &Lease) -> Option<Job> { self.take(lease.id, |job| matches!(job.stage, Stage::Leased { delivery, .. } if delivery == lease.delivery)) }

    fn update(&mut self, lease: &Lease, change: &DeliveryChange, config: &WorkerConfig, now: Moment) -> LeaseStatus {
        let Some(job) = self.take_leased(lease) else { return LeaseStatus::Lost };
        match change {
            DeliveryChange::Renew => self.insert(Job { stage: Stage::leased(lease.delivery, config, now), ..job }),
            DeliveryChange::Release => self.enqueue(Job { attempt: job.attempt - 1, ..job }, now.at),
            DeliveryChange::Expire => self.end(Job { attempt: job.attempt - 1, ..job }, Some(DeadLetterCause::Expired), now),
            DeliveryChange::Retry { reason, .. } | DeliveryChange::Dead { cause: DeadLetterCause::Attempts, reason } if job.deadline.is_some_and(|deadline| deadline.at <= now.at) =>
                self.end(Job { failure: reason.clone(), ..job }, Some(DeadLetterCause::Expired), now),
            DeliveryChange::Retry { delay, reason } => self.enqueue(Job { failure: reason.clone(), ..job }, now.at + *delay),
            DeliveryChange::Dead { cause, reason } => self.end(Job { failure: reason.clone(), ..job }, Some(*cause), now),
            DeliveryChange::Done if job.has_unread(lease.delivery, None) => {
                self.end(Job { failure: None, ..job }, Some(DeadLetterCause::Diverged), now);
                return LeaseStatus::Diverged;
            }
            DeliveryChange::Done => self.end(job, None, now),
        }
        LeaseStatus::Applied
    }

    fn record_step(&mut self, step: &StepRequest, now: Instant) -> Result<Answer, JobsError> {
        if step.operation == Operation::Completion {
            return Ok(Answer::Opened(Reservation { key: step.id, .. }));
        }
        self.delete_expired_signals(now);
        let mut job = self.take_leased(&step.lease).ok_or_else(|| step.lease.revoked(CancellationReason::Lost))?;
        let recorded = job.record(step, &self.signals, now);
        match &recorded {
            Err(JobsError::Revoked { reason: CancellationReason::Suspended, .. }) => {
                let due = job.steps.get(&step.id).and_then(|record| record.deadline);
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
        woken.iter().for_each(|&id| self.take(id, |_| true).into_iter().for_each(|job| self.enqueue(job, now)));
        woken.len()
    }

    fn delete_expired_signals(&mut self, now: Instant) {
        let needs_signals = |job: &&Job| !matches!(job.stage, Stage::Ended { cause: None | Some(DeadLetterCause::Cancelled), .. });
        let oldest = LazyCell::new(|| self.jobs.values().filter(needs_signals).map(|job| job.enqueued.at).min().unwrap_or(now));
        self.signals.retain(|_, (sent, _)| now.saturating_duration_since(*sent) <= self.retention || oldest.saturating_duration_since(*sent) <= self.retention);
    }
}

#[derive(Debug)]
struct KeyClaim {
    job: Uuid,
    until: Option<Instant>,
}
