use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, Envelope, Lease, NewJob, Replay};
use crate::schedule::PositiveDuration;
use crate::worker::driver::Store;
use crate::worker::state_machine::{DeliveryChange, LeaseRequest, LeaseStatus, Leased, Occurrence, Recorded};
use crate::worker::{Worker, WorkerConfig};
use crate::workflow::{Operation, OperationKind, SignalResult, StepRequest};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MemoryQueue(Arc<Mutex<State>>);

#[derive(Debug, Default)]
struct State {
    retention: Duration,
    changed: watch::Sender<()>,
    waiting: BTreeMap<(Instant, Uuid), Job>,
    held: BTreeMap<Uuid, Held>,
    dead: BTreeMap<(Instant, Uuid), Dead>,
    keys: BTreeMap<String, Uuid>,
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
    steps: BTreeMap<(Operation, NonZero<u32>), Record>,
}

#[derive(Debug)]
struct Held {
    job: Job,
    until: Instant,
    version: Option<String>,
}

#[derive(Debug)]
struct Dead {
    job: Job,
    finished: Timestamp,
    cause: DeadLetterCause,
}

#[derive(Debug)]
struct Record {
    delivery: Uuid,
    within: Option<String>,
    deadline: Option<Instant>,
    result: Option<Box<RawValue>>,
}

impl Job {
    fn awaits(&self, signal: &str, now: Instant) -> bool {
        self.steps.iter().any(|((operation, _), record)| record.result.is_none() && operation.kind == OperationKind::Wait && operation.name == signal && record.deadline >= Some(now))
    }
}

impl Held {
    fn record(
        &mut self,
        StepRequest { lease, operation, number, within, result, delay }: &StepRequest,
        signal: Option<&(Instant, Box<RawValue>)>,
        now: Instant,
    ) -> Result<(Option<Box<RawValue>>, Option<Instant>), JobsError> {
        let (kind, step) = (operation.kind, (operation.clone(), *number));
        let record = match self.job.steps.get_mut(&step) {
            Some(record) => record,
            None if kind == OperationKind::Step && result.is_none() => return Ok((None, None)),
            None => {
                self.job.run_version.clone_from(&self.version);
                self.job.steps.entry(step).or_insert(Record { delivery: lease.delivery, within: within.clone(), deadline: delay.map(|delay| now + delay), result: None })
            }
        };
        record.delivery = lease.delivery;
        let is_due = record.deadline.is_some_and(|due| due <= now);
        record.result = match (record.result.take(), kind) {
            (Some(recorded), _) => Some(recorded),
            (None, OperationKind::Step) => result.clone(),
            (None, OperationKind::Sleep) => is_due.then(|| to_raw_value(&true)).transpose()?,
            (None, OperationKind::Wait) => {
                let received = signal.filter(|(sent, _)| record.deadline >= Some(*sent)).map(|(_, payload)| SignalResult::Signal(payload.clone()));
                received.or_else(|| is_due.then_some(SignalResult::Timeout)).map(|received| to_raw_value(&received)).transpose()?
            }
        };
        Ok((record.result.clone(), record.deadline))
    }
}

impl Dead {
    fn letter(&self) -> Option<DeadLetter> {
        let Self { job: Job { id, sent, enqueued, attempt, failure, .. }, finished, cause } = self;
        Some(DeadLetter {
            id: *id,
            attempt: NonZero::new(*attempt)?,
            cause: *cause,
            failure: failure.clone(),
            enqueued: enqueued.wall,
            finished: *finished,
            headers: sent.headers.clone(),
            payload: sent.payload.clone(),
            stream: None,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
    pub fn dead_letters(&self) -> Vec<DeadLetter> { self.locked(|state, _| state.dead.values().filter_map(Dead::letter).collect()) }

    #[must_use]
    pub fn replay(&self, id: Uuid) -> Replay { self.locked(|state, now| state.replay(id, now.at)) }

    fn locked<T>(&self, operation: impl FnOnce(&mut State, Moment) -> T) -> T {
        let mut state = self.0.lock();
        let now = Moment { at: Instant::now(), wall: Timestamp::now() };
        state.dead.extract_if(..=(now.at, Uuid::max()), |_, _| true).for_each(drop);
        state.versions.retain(|(_, until)| *until > now.at);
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

    fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> impl Future<Output = Result<Occurrence, JobsError>> + Send {
        ready(self.locked(|state, now| state.enqueue_scheduled(name, due, now)))
    }

    fn record_step(&self, step: &StepRequest) -> impl Future<Output = Recorded> + Send { ready(self.locked(|state, now| state.record_step(step, now.at))) }
}

impl State {
    // --- [JOBS]

    fn send(&mut self, sent: NewJob, now: Moment) -> Uuid {
        let id = Uuid::now_v7();
        let holder = sent.key.clone().map_or(id, |key| *self.keys.entry(key).or_insert(id));
        if holder == id {
            let visible = now.at + sent.delay.map_or(Duration::ZERO, PositiveDuration::get);
            self.enqueue(visible, Job { id, sent, enqueued: now, attempt: 0, failure: None, run_version: None, steps: BTreeMap::new() });
        }
        holder
    }

    fn enqueue_scheduled(&mut self, name: &str, due: Option<Timestamp>, now: Moment) -> Result<Occurrence, JobsError> {
        let last = self.schedules.get(name).copied();
        let ahead = |slot: Timestamp| slot.duration_since(now.wall);
        let due = due.filter(|&slot| Some(slot) > last && ahead(slot) <= SignedDuration::from_mins(1));
        if let Some(slot) = due {
            let delay = u64::try_from(ahead(slot).as_micros()).ok().map(Duration::from_micros).and_then(PositiveDuration::new);
            let header = (!name.is_empty()).then(|| ("schedule".to_owned(), name.to_owned()));
            self.send(NewJob { payload: to_raw_value(&slot)?, delay, headers: header.into_iter().collect(), .. }, now);
            self.schedules.insert(name.to_owned(), slot);
        }
        Ok(Occurrence { last: due.or(last), clock: now.wall })
    }

    fn enqueue(&mut self, visible: Instant, job: Job) {
        self.waiting.insert((visible, job.id), job);
        self.changed.send_replace(());
    }

    fn finish(&mut self, job: Job, cause: Option<DeadLetterCause>, now: Moment) {
        job.sent.key.iter().for_each(|key| _ = self.keys.remove(key));
        self.dead.extend(cause.map(|cause| ((now.at + self.retention, job.id), Dead { job, finished: now.wall, cause })));
    }

    fn replay(&mut self, id: Uuid, now: Instant) -> Replay {
        let found = self.dead.iter().find(|((_, dead), _)| *dead == id).map(|(place, dead)| (*place, dead.job.sent.key.clone()));
        match found {
            None => Replay::Unavailable,
            Some((_, Some(key))) if self.keys.contains_key(&key) => Replay::KeyInUse,
            Some((place, key)) => {
                self.keys.extend(key.map(|key| (key, id)));
                if let Some(Dead { job, .. }) = self.dead.remove(&place) {
                    self.enqueue(now, Job { attempt: 0, failure: None, ..job });
                }
                Replay::Queued
            }
        }
    }

    // --- [LEASES]

    fn lease(&mut self, deliveries: &[Uuid], config: &WorkerConfig, now: Moment) -> Leased {
        let (version, deadline) = (config.version.as_deref(), now.at + config.lease.get());
        self.keep_present(version, deadline);
        let envelopes = deliveries.iter().map_while(|&delivery| self.take(delivery, config, now)).collect();
        let next = self.next_ready(version).map(|(at, ..)| at);
        Leased { envelopes, deadline, again: next.into_iter().chain(version.map(|_| now.at + config.lease.get() / 2)).min() }
    }

    fn take(&mut self, delivery: Uuid, config: &WorkerConfig, now: Moment) -> Option<Envelope> {
        let job = loop {
            let (at, id, holder) = self.next_ready(config.version.as_deref()).filter(|(at, ..)| *at <= now.at)?;
            let job = match holder {
                Some(holder) => self.held.remove(&holder)?.job,
                None => self.waiting.remove(&(at, id))?,
            };
            if job.attempt < config.retry.attempts.get() {
                break job;
            }
            self.finish(job, Some(DeadLetterCause::Attempts), now);
        };
        let lease = Lease { id: job.id, delivery, attempt: NonZero::<u32>::MIN.saturating_add(job.attempt) };
        let envelope = Envelope { lease, enqueued: job.enqueued.wall, position: None, headers: job.sent.headers.clone(), payload: job.sent.payload.clone() };
        let job = Job { attempt: lease.attempt.get(), ..job };
        self.held.insert(delivery, Held { job, until: now.at + config.lease.get(), version: config.version.clone() });
        Some(envelope)
    }

    fn next_ready(&self, version: Option<&str>) -> Option<(Instant, Uuid, Option<Uuid>)> {
        let is_newest = self.versions.last().map(|(newest, _)| newest.as_str()) == version;
        let is_ready = |job: &Job| {
            let run = job.run_version.as_deref();
            version.is_none() || run.is_some() && run == version || is_newest && run.is_none_or(|run| self.versions.iter().all(|(present, _)| present != run))
        };
        let waiting = self.waiting.iter().find(|(_, job)| is_ready(job)).map(|(&(at, id), _)| (at, id, None));
        let held = self.held.iter().filter(|(_, held)| is_ready(&held.job)).map(|(&delivery, held)| (held.until, held.job.id, Some(delivery)));
        held.chain(waiting).min()
    }

    fn keep_present(&mut self, version: Option<&str>, until: Instant) {
        if let Some(version) = version {
            match self.versions.iter_mut().find(|(present, _)| present == version) {
                Some((_, held)) => *held = until.max(*held),
                None => self.versions.push((version.to_owned(), until)),
            }
        }
    }

    fn update(&mut self, lease: &Lease, change: &DeliveryChange, config: &WorkerConfig, now: Moment) -> LeaseStatus {
        let Some(held) = self.held.remove(&lease.delivery) else { return LeaseStatus::Lost };
        let is_unread = held.job.steps.values().any(|record| record.within.is_none() && record.delivery != lease.delivery);
        match change {
            DeliveryChange::Renew => {
                let until = now.at + config.lease.get();
                self.keep_present(config.version.as_deref(), until);
                self.held.insert(lease.delivery, Held { until, ..held });
            }
            DeliveryChange::Release => self.enqueue(now.at, Job { attempt: held.job.attempt - 1, ..held.job }),
            DeliveryChange::Retry { delay, reason } => self.enqueue(now.at + *delay, Job { failure: reason.clone(), ..held.job }),
            DeliveryChange::Dead { cause, reason } => self.finish(Job { failure: reason.clone(), ..held.job }, Some(*cause), now),
            DeliveryChange::Done if is_unread => {
                self.finish(Job { failure: None, ..held.job }, Some(DeadLetterCause::Diverged), now);
                return LeaseStatus::Diverged;
            }
            DeliveryChange::Done => self.finish(held.job, None, now),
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
        if recorded.is_none()
            && let Some(visible) = deadline
            && let Some(Held { job, .. }) = self.held.remove(&lease.delivery)
        {
            self.enqueue(visible, Job { attempt: job.attempt - 1, ..job });
        }
        Ok(recorded)
    }

    fn signal(&mut self, name: String, payload: Box<RawValue>, now: Instant) -> usize {
        self.delete_expired_signals(now);
        if self.signals.contains_key(&name) {
            return 0;
        }
        let woken = self.waiting.extract_if((now, Uuid::max()).., |_, job| job.awaits(&name, now)).map(|(_, job)| job).collect::<Vec<_>>();
        self.signals.insert(name, (now, payload));
        let count = woken.len();
        woken.into_iter().for_each(|job| self.enqueue(now, job));
        count
    }

    fn delete_expired_signals(&mut self, now: Instant) {
        self.signals.retain(|_, (sent, _)| {
            let ends = *sent + self.retention;
            let jobs = self.waiting.values().chain(self.held.values().map(|held| &held.job)).chain(self.dead.values().map(|dead| &dead.job));
            now <= ends || jobs.map(|job| job.enqueued.at).any(|enqueued| enqueued <= ends)
        });
    }
}
