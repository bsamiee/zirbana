use core::future::ready;
use core::mem;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::duration::PositiveDuration;
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, Envelope, Lease, NewJob, Replay};
use crate::worker::driver::Store;
use crate::worker::state_machine::{DeliveryChange, LeaseStatus, Leased, Recorded};
use crate::worker::{Worker, WorkerConfig};
use crate::workflow::{Operation, OperationKind, SignalResult, StepRequest};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MemoryQueue {
    state: Arc<Mutex<State>>,
    changed: watch::Sender<()>,
}

#[derive(Debug)]
struct State {
    retention: Duration,
    jobs: BTreeMap<String, Job>,
    signals: BTreeMap<String, (Instant, Box<RawValue>)>,
    schedules: BTreeMap<String, Timestamp>,
}

#[derive(Debug)]
struct Job {
    sent: NewJob,
    enqueued: Timestamp,
    visible: Instant,
    delivery: Option<String>,
    attempt: u32,
    replayed: usize,
    steps: Vec<Step>,
    ended: Option<(Instant, Timestamp, DeadLetterCause)>,
}

impl Job {
    fn end(&mut self, cause: DeadLetterCause, (at, wall): (Instant, Timestamp)) { (self.ended, self.delivery) = (Some((at, wall, cause)), None); }
}

#[derive(Debug)]
struct Step {
    operation: Operation,
    deadline: Option<Instant>,
    result: Option<Box<RawValue>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MemoryQueue {
    #[must_use]
    pub fn new(retention: PositiveDuration) -> Self {
        let state = State { retention: retention.get(), jobs: BTreeMap::new(), signals: BTreeMap::new(), schedules: BTreeMap::new() };
        Self { state: Arc::new(Mutex::new(state)), changed: watch::Sender::new(()) }
    }

    #[must_use]
    pub fn worker(&self, config: WorkerConfig) -> Worker { Worker::spawn(self.clone(), self.changed.subscribe(), config) }

    #[must_use]
    pub fn send(&self, job: NewJob) -> String { self.change(|state| state.send(job, Instant::now(), Timestamp::now())) }

    pub fn signal(&self, name: String, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        Ok(self.change(|state| state.signal(name, payload, Instant::now())))
    }

    #[must_use]
    pub fn dead_letters(&self) -> Vec<DeadLetter> { self.lock().dead_letters() }

    #[must_use]
    pub fn replay(&self, id: &str) -> Replay { self.change(|state| state.replay(id, Instant::now())) }

    fn lock(&self) -> MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.delete_expired(Instant::now());
        state
    }

    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let changed = change(&mut self.lock());
        self.changed.send_replace(());
        changed
    }
}

impl Store for MemoryQueue {
    fn lease(&self, count: NonZero<u16>, config: &WorkerConfig) -> impl Future<Output = Result<Leased, JobsError>> + Send {
        let (mut state, now) = (self.lock(), Instant::now());
        let envelopes = state.lease(count, (now, Timestamp::now()), config);
        ready(Ok(Leased { envelopes, deadline: now + config.lease.get(), again: state.jobs.values().filter(|job| job.ended.is_none()).map(|job| job.visible).min() }))
    }

    fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> impl Future<Output = Result<Vec<LeaseStatus>, JobsError>> + Send {
        let now = (Instant::now(), Timestamp::now());
        let updated = |state: &mut State| changes.iter().map(|(lease, change)| state.update(lease, *change, now, config.lease.get())).collect();
        let is_renewal = changes.iter().all(|(_, change)| *change == DeliveryChange::Renew);
        ready(Ok(if is_renewal { updated(&mut self.lock()) } else { self.change(updated) }))
    }

    fn enqueue_scheduled(&self, name: String, slot: Timestamp, first: bool) -> impl Future<Output = Result<Option<Timestamp>, JobsError>> + Send {
        ready(self.change(|state| state.enqueue_scheduled(name, slot, first)).map(Some))
    }

    fn record_step(&self, request: StepRequest) -> impl Future<Output = Recorded> + Send { ready(self.change(|state| state.record_step(request, Instant::now()))) }
}

impl State {
    // --- [SENDS]

    fn send(&mut self, sent: NewJob, now: Instant, enqueued: Timestamp) -> String {
        match sent.key.as_deref().and_then(|key| self.holder(key)) {
            Some(held) => held,
            None => {
                let id = Uuid::now_v7().to_string();
                let visible = now + sent.delay.map_or(Duration::ZERO, PositiveDuration::get);
                self.jobs.insert(id.clone(), Job { sent, enqueued, visible, delivery: None, attempt: 0, replayed: 0, steps: Vec::new(), ended: None });
                id
            }
        }
    }

    fn holder(&self, key: &str) -> Option<String> { self.jobs.iter().find(|(_, job)| job.ended.is_none() && job.sent.key.as_deref() == Some(key)).map(|(id, _)| id.clone()) }

    fn enqueue_scheduled(&mut self, name: String, slot: Timestamp, first: bool) -> Result<Timestamp, JobsError> {
        match self.schedules.entry(name) {
            Entry::Occupied(last) if first || slot <= *last.get() => Ok(*last.get()),
            entry => {
                let job = NewJob { payload: to_raw_value(&slot)?, key: None, delay: None, headers: BTreeMap::new() };
                entry.insert_entry(slot);
                self.send(job, Instant::now(), Timestamp::now());
                Ok(slot)
            }
        }
    }

    // --- [LEASES]

    fn lease(&mut self, count: NonZero<u16>, (now, wall): (Instant, Timestamp), config: &WorkerConfig) -> Vec<Envelope> {
        let mut due = self.jobs.iter_mut().filter(|(_, job)| job.ended.is_none() && job.visible <= now).collect::<Vec<_>>();
        due.sort_by(|(left, first), (right, second)| (first.visible, left).cmp(&(second.visible, right)));
        due.extract_if(.., |(_, job)| job.attempt >= config.retry.attempts.get()).for_each(|(_, job)| job.end(DeadLetterCause::Attempts, (now, wall)));
        let leased = due.into_iter().take(NonZero::<usize>::from(count).get()).filter_map(|(id, job)| {
            let lease = Lease { id: id.clone(), delivery: Uuid::now_v7().to_string(), attempt: NonZero::new(job.attempt + 1)? };
            (job.attempt, job.visible, job.delivery, job.replayed) = (lease.attempt.get(), now + config.lease.get(), Some(lease.delivery.clone()), 0);
            Some(Envelope { lease, enqueued: job.enqueued, position: None, headers: job.sent.headers.clone(), payload: job.sent.payload.clone() })
        });
        leased.collect()
    }

    fn leased(&mut self, Lease { id, delivery, .. }: &Lease) -> Option<&mut Job> { self.jobs.get_mut(id).filter(|job| job.delivery.as_ref() == Some(delivery)) }

    fn update(&mut self, lease: &Lease, change: DeliveryChange, now @ (at, _): (Instant, Timestamp), length: Duration) -> LeaseStatus {
        let Some(job) = self.leased(lease) else { return LeaseStatus::Lost };
        match change {
            DeliveryChange::Renew => job.visible = at + length,
            DeliveryChange::Done if job.steps.len() > job.replayed => job.end(DeadLetterCause::Diverged, now),
            DeliveryChange::Done => drop(self.jobs.remove(&lease.id)),
            DeliveryChange::Retry(delay) => (job.visible, job.delivery) = (at + delay, None),
            DeliveryChange::Release => (job.visible, job.delivery, job.attempt) = (at, None, job.attempt - 1),
            DeliveryChange::Dead(cause) => job.end(cause, now),
        }
        LeaseStatus::Applied
    }

    // --- [WORKFLOWS]

    fn record_step(&mut self, StepRequest { lease, position, operation, result, delay }: StepRequest, now: Instant) -> Recorded {
        let signalled = self.signals.get(&operation.name).filter(|_| operation.kind == OperationKind::Wait).cloned();
        let Some(job) = self.leased(&lease) else { return Err(JobsError::LeaseLost { id: lease.id, delivery: lease.delivery }) };
        let place = position.map_or(job.replayed, |place| usize::try_from(place.get() - 1).unwrap_or(usize::MAX));
        let met = job.steps.get(place);
        if let Some(recorded) = met.map(|step| &step.operation).filter(|recorded| **recorded != operation) {
            return Err(JobsError::NonDeterministic { id: lease.id, recorded: recorded.clone(), met: operation });
        }
        let deadline = met.and_then(|step| step.deadline).or_else(|| delay.map(|delay| now + delay.get()));
        let is_due = deadline.is_some_and(|due| due <= now);
        let outcome = match (met.and_then(|step| step.result.clone()), operation.kind) {
            (Some(recorded), _) => Some(recorded),
            (None, OperationKind::Step) => result,
            (None, OperationKind::Sleep) => is_due.then(|| to_raw_value(&true)).transpose()?,
            (None, OperationKind::Wait) => {
                let received = signalled.filter(|(at, _)| deadline.is_none_or(|due| *at <= due)).map(|(_, payload)| SignalResult::Signal(payload));
                received.or_else(|| is_due.then_some(SignalResult::Timeout)).map(|received| to_raw_value(&received)).transpose()?
            }
        };
        let suspended = deadline.filter(|_| outcome.is_none());
        let step = Step { operation, deadline, result: outcome.clone() };
        match job.steps.get_mut(place) {
            Some(held) => *held = step,
            None => job.steps.push(step),
        }
        job.replayed = job.replayed.max(place + usize::from(outcome.is_some()));
        suspended.into_iter().for_each(|due| (job.visible, job.delivery, job.attempt) = (due, None, job.attempt - 1));
        Ok(outcome)
    }

    fn signal(&mut self, name: String, payload: Box<RawValue>, now: Instant) -> usize {
        let Entry::Vacant(entry) = self.signals.entry(name) else { return 0 };
        let waiting = |job: &&mut Job| {
            job.ended.is_none()
                && job.delivery.is_none()
                && job.visible > now
                && job.steps.iter().any(|step| step.result.is_none() && step.operation.kind == OperationKind::Wait && step.operation.name == *entry.key() && step.deadline >= Some(now))
        };
        let woken = self.jobs.values_mut().filter(waiting).map(|job| mem::replace(&mut job.visible, now)).count();
        entry.insert((now, payload));
        woken
    }

    // --- [DEAD_LETTERS]

    fn dead_letters(&self) -> Vec<DeadLetter> {
        let mut letters = self
            .jobs
            .iter()
            .filter_map(|(id, job)| {
                let (_, finished, cause) = job.ended?;
                let NewJob { payload, headers, .. } = job.sent.clone();
                Some(DeadLetter { id: id.clone(), attempt: NonZero::new(job.attempt)?, cause, enqueued: job.enqueued, finished, headers, payload, stream: None })
            })
            .collect::<Vec<_>>();
        letters.sort_by_key(|letter| letter.finished);
        letters
    }

    fn replay(&mut self, id: &str, now: Instant) -> Replay {
        let taken = self.jobs.get(id).and_then(|job| self.holder(job.sent.key.as_deref()?)).is_some();
        match self.jobs.get_mut(id).filter(|job| job.ended.is_some()) {
            None => Replay::Unavailable,
            Some(_) if taken => Replay::KeyInUse,
            Some(job) => {
                (job.ended, job.attempt, job.visible) = (None, 0, now);
                Replay::Queued
            }
        }
    }

    fn delete_expired(&mut self, now: Instant) {
        let is_kept = |at: Instant| at + self.retention > now;
        self.jobs.retain(|_, job| job.ended.is_none_or(|(at, ..)| is_kept(at)));
        let is_awaited = self.jobs.values().any(|job| job.ended.is_none());
        self.signals.retain(|_, (at, _)| is_awaited || is_kept(*at));
    }
}
