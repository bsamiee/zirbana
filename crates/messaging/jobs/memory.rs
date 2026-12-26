use core::{future::ready, mem, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::sync::{Arc, nonpoison::Mutex};

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use tokio::{sync::watch, time::Instant};
use uuid::Uuid;

use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, DeadLetterFilter, Envelope, JobStatus, Lease, NewJob, PendingEffect, Replay};
use crate::worker::state_machine::{DeliveryChange, LeaseRequest, LeaseStatus, Leased, Recorded, ScheduleState};
use crate::worker::{Worker, WorkerConfig};
use crate::workflow::{Answer, OperationKind, SignalResult, StepRequest};
use crate::{schedule::PositiveDuration, worker::driver::Store};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MemoryQueue(Arc<Mutex<State>>);

impl MemoryQueue {
    #[must_use]
    pub fn new(retention: PositiveDuration) -> Self { Self(Arc::new(Mutex::new(State { retention: retention.get(), ..State::default() }))) }

    #[must_use]
    pub fn worker(&self, config: WorkerConfig) -> Worker { Worker::spawn(self.clone(), self.locked(|state, _| state.changed.subscribe()), config) }

    #[must_use]
    pub fn send(&self, job: NewJob) -> Uuid { self.locked(|state, now| state.send(job, now)) }

    pub fn signal(&self, name: String, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        Ok(self.locked(|state, now| state.signal(name, payload, now.at)))
    }

    #[must_use]
    pub fn pause(&self, paused: bool) -> bool { self.locked(|state, _| state.changed.send_if_modified(|()| mem::replace(&mut state.paused, paused) != paused)) }

    #[must_use]
    pub fn cancel(&self, id: Uuid) -> bool {
        self.locked(|state, now| {
            let waiting = state.waiting.extract_if(.., |_, job| job.id == id).next().map(|(_, job)| job);
            let job = waiting.or_else(|| state.held.extract_if(.., |_, held| held.job.id == id).next().map(|(_, held)| held.job));
            job.map(|job| match job {
                job if job.steps.values().any(Record::is_pending) => state.fail(job, DeadLetterCause::Cancelled, now),
                job => state.close(&job, JobStatus::Cancelled { at: now.wall }, now.at),
            })
            .is_some()
        })
    }

    #[must_use]
    pub fn status(&self, id: Uuid) -> Option<JobStatus> {
        self.locked(|state, now| {
            state
                .closed
                .get(&id)
                .cloned()
                .or_else(|| {
                    state.dead.get(&id).map(|dead| match dead.cause {
                        DeadLetterCause::Cancelled => JobStatus::Cancelled { at: dead.finished.wall },
                        cause => JobStatus::Failed { at: dead.finished.wall, cause, failure: dead.job.failure.clone() },
                    })
                })
                .or_else(|| state.held.values().find(|held| held.job.id == id).map(|held| JobStatus::Pending { leased: held.until > now.at }))
                .or_else(|| state.waiting.keys().any(|(_, job)| *job == id).then_some(JobStatus::Pending { leased: false }))
        })
    }

    #[must_use]
    pub fn dead_letters(&self, filter: impl Into<DeadLetterFilter>) -> Vec<DeadLetter> {
        let DeadLetterFilter { limit, cause, after, key, group } = filter.into();
        self.locked(|state, _| {
            let position = |dead: &DeadJob| (dead.finished.wall, dead.job.id);
            let mut letters = state
                .dead
                .values()
                .filter(|dead| {
                    group.is_none()
                        && cause.is_none_or(|cause| cause == dead.cause)
                        && after.is_none_or(|cursor| cursor < position(dead))
                        && key.as_ref().is_none_or(|key| Some(key) == dead.job.sent.key.as_ref())
                })
                .collect::<Vec<_>>();
            letters.sort_unstable_by_key(|dead| position(dead));
            letters.into_iter().take(NonZero::<usize>::from(limit).get()).map(DeadJob::letter).collect()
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
            let jobs = state.waiting.values_mut().chain(state.held.values_mut().map(|held| &mut held.job));
            let changed = jobs
                .filter_map(|job| {
                    let started = job.attempt > 0 || job.run_version.is_some() || !job.steps.is_empty();
                    let target = (started && (!job.routed || job.run_version.as_deref() != Some(version))).then(|| version.to_owned())?;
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
    fn lease(&self, LeaseRequest { deliveries, .. }: &LeaseRequest, config: &WorkerConfig) -> impl Future<Output = Result<Leased, JobsError>> + Send {
        ready(Ok(self.locked(|state, now| state.lease(deliveries, config, now))))
    }

    fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> impl Future<Output = Result<Vec<LeaseStatus>, JobsError>> + Send {
        ready(Ok(self.locked(|state, now| changes.iter().map(|(lease, change)| state.update(lease, change, config, now)).collect())))
    }

    fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> impl Future<Output = Result<ScheduleState, JobsError>> + Send {
        ready(self.locked(|state, now| state.enqueue_scheduled(name, due, now)))
    }

    fn record_step(&self, step: &StepRequest) -> impl Future<Output = Recorded> + Send { ready(self.locked(|state, now| state.record_step(step, now.at))) }
}

#[derive(Debug, Default)]
struct State {
    retention: Duration,
    changed: watch::Sender<()>,
    paused: bool,
    waiting: BTreeMap<(Instant, Uuid), Job>,
    held: BTreeMap<Uuid, LeasedJob>,
    dead: BTreeMap<Uuid, DeadJob>,
    closed: BTreeMap<Uuid, JobStatus>,
    expiring: BTreeSet<(Instant, Uuid)>,
    keys: BTreeMap<String, Uuid>,
    key_expiries: BTreeMap<(Instant, Uuid), String>,
    signals: BTreeMap<String, (Instant, Box<RawValue>)>,
    versions: Vec<(String, Instant)>,
    schedules: BTreeMap<String, Timestamp>,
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
    attempt: u32,
    failure: Option<String>,
    run_version: Option<String>,
    routed: bool,
    steps: BTreeMap<(Option<Uuid>, Uuid), Record>,
}

#[derive(Debug)]
struct LeasedJob {
    job: Job,
    until: Instant,
    version: Option<String>,
}

#[derive(Debug)]
struct DeadJob {
    job: Job,
    finished: Moment,
    cause: DeadLetterCause,
    released_at: Option<Timestamp>,
}

#[derive(Debug)]
struct Record {
    delivery: Uuid,
    operation: crate::Operation,
    deadline: Option<Instant>,
    result: Option<Box<RawValue>>,
    external: bool,
    receipt: Option<String>,
}

impl Record {
    const fn is_pending(&self) -> bool { self.external && self.result.is_none() }
}

impl Job {
    fn awaits(&self, signal: &str, now: Instant) -> bool {
        self.steps.values().any(|record| record.result.is_none() && record.operation.kind == OperationKind::Wait && record.operation.name == signal && record.deadline >= Some(now))
    }

    fn pending_effects(&self) -> impl Iterator<Item = PendingEffect> {
        self.steps.iter().filter(|(_, record)| record.is_pending()).map(|(&(parent, key), record)| PendingEffect { key, name: record.operation.name.clone(), parent, receipt: record.receipt.clone() })
    }

    fn unread(&self, delivery: Uuid, parent: Option<Uuid>) -> bool {
        self.steps.range((parent, Uuid::nil())..=(parent, Uuid::max())).any(|(_, record)| record.delivery != delivery || record.result.is_none())
    }
}

impl LeasedJob {
    fn record(&mut self, step: &StepRequest, signal: Option<&(Instant, Box<RawValue>)>, now: Instant) -> Result<(Answer, Option<Instant>), JobsError> {
        let StepRequest { lease, id, operation, parent, result, delay, external, receipt } = step;
        let index = (*parent, *id);
        let previous = self.job.steps.get(&index);
        let moved = previous.is_none()
            && operation.kind == OperationKind::Step
            && self.job.steps.values().any(|record| record.is_pending() && record.delivery != lease.delivery && record.operation == *operation);
        if moved || result.is_some() && previous.is_none_or(|record| record.result.is_none()) && self.job.unread(lease.delivery, Some(*id)) {
            return Err(JobsError::ChangedStep { id: lease.id, name: operation.name.clone() });
        }
        let (record, previously_opened) = match self.job.steps.entry(index) {
            Entry::Occupied(record) => (record.into_mut(), true),
            Entry::Vacant(record) => {
                if !self.job.routed {
                    self.job.run_version.clone_from(&self.version);
                }
                let record =
                    record.insert(Record { delivery: lease.delivery, operation: operation.clone(), deadline: delay.map(|delay| now + delay), result: None, external: *external, receipt: None });
                (record, false)
            }
        };
        if record.external != *external {
            return Err(JobsError::ChangedStep { id: lease.id, name: operation.name.clone() });
        }
        if record.result.is_none() && receipt.is_some() {
            record.receipt.clone_from(receipt);
        }
        record.delivery = lease.delivery;
        let is_due = record.deadline.is_some_and(|due| due <= now);
        record.result = match (record.result.take(), operation.kind) {
            (Some(recorded), _) => Some(recorded),
            (None, OperationKind::Step) => result.clone(),
            (None, OperationKind::Sleep) => is_due.then(|| to_raw_value(&true)).transpose()?,
            (None, OperationKind::Wait) => {
                let received = signal.filter(|(sent, _)| record.deadline >= Some(*sent)).map(|(_, payload)| SignalResult::Signal(payload.clone()));
                received.or_else(|| is_due.then_some(SignalResult::Timeout)).map(|received| to_raw_value(&received)).transpose()?
            }
        };
        Ok((step.answer(record.result.clone(), previously_opened, record.receipt.clone()), record.deadline))
    }
}

impl DeadJob {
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

impl State {
    // --- [JOBS]

    fn send(&mut self, sent: NewJob, now: Moment) -> Uuid {
        let id = Uuid::now_v7();
        let holder = sent.key.clone().map_or(id, |key| *self.keys.entry(key).or_insert(id));
        if holder == id {
            let visible = now.at + sent.delay.map_or(Duration::ZERO, PositiveDuration::get);
            self.enqueue(visible, Job { id, sent, enqueued: now, attempt: 0, failure: None, run_version: None, routed: false, steps: BTreeMap::new() });
        }
        holder
    }

    fn enqueue_scheduled(&mut self, name: &str, due: Option<Timestamp>, now: Moment) -> Result<ScheduleState, JobsError> {
        let last = self.schedules.get(name).copied();
        let ahead = |slot: Timestamp| slot.duration_since(now.wall);
        let due = due.filter(|&slot| Some(slot) > last && ahead(slot) <= SignedDuration::from_mins(1));
        if let Some(slot) = due {
            let delay = u64::try_from(ahead(slot).as_micros()).ok().map(Duration::from_micros).and_then(PositiveDuration::new);
            let header = (!name.is_empty()).then(|| ("schedule".to_owned(), name.to_owned()));
            self.send(NewJob { payload: to_raw_value(&slot)?, delay, headers: header.into_iter().collect(), .. }, now);
            self.schedules.insert(name.to_owned(), slot);
        }
        Ok(ScheduleState { last: due.or(last), clock: now.wall })
    }

    fn enqueue(&mut self, visible: Instant, job: Job) {
        self.waiting.insert((visible, job.id), job);
        self.changed.send_replace(());
    }

    fn release_key(&mut self, job: &Job, now: Instant) {
        job.sent.key.iter().for_each(|key| match job.sent.key_retention {
            Some(duration) => {
                self.key_expiries.extend(now.checked_add(duration.get()).map(|at| ((at, job.id), key.clone())));
            }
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
        self.dead.insert(job.id, DeadJob { job, finished, cause, released_at: None });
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
                self.enqueue(now, Job { attempt: 0, failure: None, ..job });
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
        let (version, deadline) = (config.version.as_deref(), now.at + config.lease.get());
        self.renew_worker_version(version, deadline);
        let envelopes = deliveries.iter().map_while(|&delivery| self.lease_one(delivery, config, now)).collect();
        let next = self.next_eligible(version).map(|(at, ..)| at);
        let refresh = version.map_or_else(|| self.versions.iter().map(|(_, until)| *until).min(), |_| Some(now.at + config.lease.get() / 2));
        Leased { envelopes, deadline, next_poll: next.into_iter().chain(refresh).min() }
    }

    fn lease_one(&mut self, delivery: Uuid, config: &WorkerConfig, now: Moment) -> Option<Envelope> {
        let job = loop {
            let (at, id, holder) = self.next_eligible(config.version.as_deref()).filter(|(at, ..)| *at <= now.at)?;
            let job = match holder {
                Some(holder) => self.held.remove(&holder)?.job,
                None => self.waiting.remove(&(at, id))?,
            };
            if job.attempt < config.retry.attempts.get() {
                break job;
            }
            self.fail(job, DeadLetterCause::Attempts, now);
        };
        let lease = Lease { id: job.id, delivery, attempt: NonZero::<u32>::MIN.saturating_add(job.attempt) };
        let envelope = Envelope { lease, enqueued: job.enqueued.wall, position: None, headers: job.sent.headers.clone(), payload: job.sent.payload.clone() };
        let job = Job { attempt: lease.attempt.get(), routed: false, ..job };
        self.held.insert(delivery, LeasedJob { job, until: now.at + config.lease.get(), version: config.version.clone() });
        Some(envelope)
    }

    fn next_eligible(&self, version: Option<&str>) -> Option<(Instant, Uuid, Option<Uuid>)> {
        if self.paused {
            return None;
        }
        let is_newest = self.versions.last().map(|(newest, _)| newest.as_str()) == version;
        let is_ready = |job: &Job| {
            let run = job.run_version.as_deref();
            run.is_some() && run == version || !job.routed && is_newest && run.is_none_or(|run| self.versions.iter().all(|(present, _)| present != run))
        };
        let waiting = self.waiting.iter().find(|(_, job)| is_ready(job)).map(|(&(at, id), _)| (at, id, None));
        let held = self.held.iter().filter(|(_, held)| is_ready(&held.job)).map(|(&delivery, held)| (held.until, held.job.id, Some(delivery)));
        held.chain(waiting).min()
    }

    fn renew_worker_version(&mut self, version: Option<&str>, until: Instant) {
        let Some(version) = version else { return };
        match self.versions.iter_mut().find(|(present, _)| present == version) {
            Some((_, expires_at)) => *expires_at = until.max(*expires_at),
            None => self.versions.push((version.to_owned(), until)),
        }
    }

    fn update(&mut self, lease: &Lease, change: &DeliveryChange, config: &WorkerConfig, now: Moment) -> LeaseStatus {
        let Some(held) = self.held.remove(&lease.delivery) else { return LeaseStatus::Lost };
        match change {
            DeliveryChange::Renew => {
                let until = now.at + config.lease.get();
                self.renew_worker_version(config.version.as_deref(), until);
                self.held.insert(lease.delivery, LeasedJob { until, ..held });
            }
            DeliveryChange::Release => self.enqueue(now.at, Job { attempt: held.job.attempt - 1, ..held.job }),
            DeliveryChange::Retry { delay, reason } => self.enqueue(now.at + *delay, Job { failure: reason.clone(), ..held.job }),
            DeliveryChange::Dead { cause, reason } => self.fail(Job { failure: reason.clone(), ..held.job }, *cause, now),
            DeliveryChange::Done if held.job.unread(lease.delivery, None) => {
                self.fail(Job { failure: None, ..held.job }, DeadLetterCause::Diverged, now);
                return LeaseStatus::Diverged;
            }
            DeliveryChange::Done => self.close(&held.job, JobStatus::Completed { at: now.wall }, now.at),
        }
        LeaseStatus::Applied
    }

    // --- [WORKFLOWS]

    fn record_step(&mut self, step: &StepRequest, now: Instant) -> Recorded {
        let lease = step.lease;
        if step.operation.kind == OperationKind::Wait {
            self.delete_expired_signals(now);
        }
        let held = self.held.get_mut(&lease.delivery).ok_or_else(|| lease.lost())?;
        let signal = self.signals.get(&step.operation.name);
        let (recorded, deadline) = held.record(step, signal, now)?;
        if matches!(recorded, Answer::Settled)
            && let Some(visible) = deadline
            && let Some(LeasedJob { job, .. }) = self.held.remove(&lease.delivery)
        {
            self.enqueue(visible, Job { attempt: job.attempt - 1, ..job });
        }
        Ok(recorded)
    }

    fn signal(&mut self, name: String, payload: Box<RawValue>, now: Instant) -> usize {
        self.delete_expired_signals(now);
        let Entry::Vacant(signal) = self.signals.entry(name) else { return 0 };
        let woken = self.waiting.extract_if((now, Uuid::max()).., |_, job| job.awaits(signal.key(), now)).map(|(_, job)| job).collect::<Vec<_>>();
        signal.insert((now, payload));
        let count = woken.len();
        woken.into_iter().for_each(|job| self.enqueue(now, job));
        count
    }

    fn delete_expired_signals(&mut self, now: Instant) {
        self.signals.retain(|_, (sent, _)| {
            let retained = |at: Instant| at.saturating_duration_since(*sent) <= self.retention;
            let jobs = self.waiting.values().chain(self.held.values().map(|held| &held.job)).chain(self.dead.values().map(|dead| &dead.job));
            retained(now) || jobs.map(|job| job.enqueued.at).any(retained)
        });
    }
}
