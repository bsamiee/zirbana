use core::num::NonZero;
use core::time::Duration;
use core::{future, mem};
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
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
use crate::worker::state_machine::{Disposition, LeaseStatus, Request, Response, Settlement};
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
    failed: Option<(Instant, Timestamp, DeadLetterCause)>,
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
    pub fn worker(&self, config: WorkerConfig) -> Worker { Worker::spawn(Arc::new(self.clone()), self.changed.subscribe(), config) }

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
    fn execute(self: Arc<Self>, request: Request, now: Instant, wall: Timestamp) -> BoxFuture<'static, Result<Response, JobsError>> {
        let answer = match request {
            Request::Lease { count, duration, attempts } => {
                let mut state = self.lock();
                let envelopes = state.lease(count, (now, wall), duration, attempts);
                Response::Leased { envelopes, deadline: now + duration, again: state.jobs.values().filter(|job| job.failed.is_none()).map(|job| job.visible).min() }
            }
            Request::Renew { at, leases, duration } => {
                let mut state = self.lock();
                let renewed = |lease: Lease| {
                    let held = state.leased(&lease.id, &lease.delivery, now).map(|job| job.visible = now + duration);
                    (lease, held.map_or(LeaseStatus::Lost, |()| LeaseStatus::Applied))
                };
                Response::Renewed { at, statuses: leases.into_iter().map(renewed).collect() }
            }
            Request::Settle { settlements } => Response::Settled(self.change(|state| {
                let settled = |end: Settlement| {
                    let status = state.settle(&end.lease, end.disposition, (now, wall));
                    (end, status)
                };
                settlements.into_iter().map(settled).collect()
            })),
            Request::EnqueueScheduled { name, slot, first } => Response::Scheduled { last: self.change(|state| state.enqueue_scheduled(name, slot, first, (now, wall))) },
        };
        Box::pin(future::ready(Ok(answer)))
    }

    fn record_step(self: Arc<Self>, request: StepRequest, now: Instant) -> BoxFuture<'static, Result<Option<Box<RawValue>>, JobsError>> {
        Box::pin(future::ready(self.change(|state| state.record_step(request, now))))
    }
}

impl State {
    // --- [SENDS]

    fn send(&mut self, sent: NewJob, now: Instant, enqueued: Timestamp) -> String {
        match sent.key.as_deref().and_then(|key| self.holder(key)) {
            Some(held) => held,
            None => {
                let id = Uuid::now_v7().to_string();
                let visible = now + sent.delay.map_or(Duration::ZERO, PositiveDuration::get);
                self.jobs.insert(id.clone(), Job { sent, enqueued, visible, delivery: None, attempt: 0, replayed: 0, steps: Vec::new(), failed: None });
                id
            }
        }
    }

    fn holder(&self, key: &str) -> Option<String> { self.jobs.iter().find(|(_, job)| job.failed.is_none() && job.sent.key.as_deref() == Some(key)).map(|(id, _)| id.clone()) }

    fn enqueue_scheduled(&mut self, name: String, slot: Timestamp, first: bool, (now, wall): (Instant, Timestamp)) -> Timestamp {
        match self.schedules.entry(name) {
            Entry::Occupied(last) if first || slot <= *last.get() => *last.get(),
            entry => {
                entry.insert_entry(slot);
                #[expect(clippy::expect_used, reason = "A timestamp serializes as JSON text for every value")]
                let payload = to_raw_value(&slot).expect("a timestamp written as JSON text");
                self.send(NewJob { payload, key: None, delay: None, headers: BTreeMap::new() }, now, wall);
                slot
            }
        }
    }

    // --- [LEASES]

    fn lease(&mut self, count: NonZero<u16>, (now, wall): (Instant, Timestamp), duration: Duration, attempts: NonZero<u32>) -> Vec<Envelope> {
        let mut due = self.jobs.iter_mut().filter(|(_, job)| job.failed.is_none() && job.visible <= now).collect::<Vec<_>>();
        due.sort_by(|(left, first), (right, second)| (first.visible, left).cmp(&(second.visible, right)));
        due.into_iter()
            .filter_map(|(id, job)| {
                (job.delivery, job.replayed) = (None, 0);
                match NonZero::new(job.attempt + 1).filter(|attempt| *attempt <= attempts) {
                    None => {
                        job.failed = Some((now, wall, DeadLetterCause::Attempts));
                        None
                    }
                    attempt => Some((id, job, attempt?)),
                }
            })
            .take(NonZero::<usize>::from(count).get())
            .map(|(id, job, attempt)| {
                let lease = Lease { id: id.clone(), delivery: Uuid::now_v7().to_string(), attempt };
                (job.attempt, job.visible, job.delivery) = (attempt.get(), now + duration, Some(lease.delivery.clone()));
                Envelope { lease, enqueued: job.enqueued, position: None, headers: job.sent.headers.clone(), payload: job.sent.payload.clone() }
            })
            .collect()
    }

    fn leased(&mut self, id: &str, delivery: &str, now: Instant) -> Option<&mut Job> { self.jobs.get_mut(id).filter(|job| job.delivery.as_deref() == Some(delivery) && job.visible > now) }

    fn settle(&mut self, lease: &Lease, disposition: Disposition, (now, wall): (Instant, Timestamp)) -> LeaseStatus {
        let Some(job) = self.leased(&lease.id, &lease.delivery, now) else { return LeaseStatus::Lost };
        job.delivery = None;
        match disposition {
            Disposition::Done if job.steps.len() > job.replayed => job.failed = Some((now, wall, DeadLetterCause::Diverged)),
            Disposition::Done => drop(self.jobs.remove(&lease.id)),
            Disposition::Retry(delay) => job.visible = now + delay,
            Disposition::Release => (job.visible, job.attempt) = (now, job.attempt - 1),
            Disposition::Dead(cause) => job.failed = Some((now, wall, cause)),
        }
        LeaseStatus::Applied
    }

    // --- [WORKFLOWS]

    fn record_step(&mut self, StepRequest { lease: Lease { id, delivery, .. }, operation, result, delay }: StepRequest, now: Instant) -> Result<Option<Box<RawValue>>, JobsError> {
        let signalled = self.signals.get(&operation.name).filter(|_| operation.kind == OperationKind::Wait).cloned();
        let Some(job) = self.leased(&id, &delivery, now) else { return Err(JobsError::LeaseLost { id, delivery }) };
        let met = job.steps.get(job.replayed);
        if let Some(recorded) = met.map(|step| &step.operation).filter(|recorded| **recorded != operation) {
            return Err(JobsError::NonDeterministic { id, recorded: recorded.clone(), met: operation });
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
        match job.steps.get_mut(job.replayed) {
            Some(held) => *held = step,
            None => job.steps.push(step),
        }
        job.replayed += usize::from(outcome.is_some());
        suspended.into_iter().for_each(|due| (job.visible, job.delivery, job.attempt) = (due, None, job.attempt - 1));
        Ok(outcome)
    }

    fn signal(&mut self, name: String, payload: Box<RawValue>, now: Instant) -> usize {
        let Entry::Vacant(entry) = self.signals.entry(name) else { return 0 };
        let waiting = |job: &&mut Job| {
            job.failed.is_none()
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
                let (_, finished, cause) = job.failed?;
                let NewJob { payload, headers, .. } = job.sent.clone();
                Some(DeadLetter { id: id.clone(), attempt: NonZero::new(job.attempt)?, cause, enqueued: job.enqueued, finished, headers, payload, stream: None })
            })
            .collect::<Vec<_>>();
        letters.sort_by_key(|letter| letter.finished);
        letters
    }

    fn replay(&mut self, id: &str, now: Instant) -> Replay {
        let taken = self.jobs.get(id).and_then(|job| self.holder(job.sent.key.as_deref()?)).is_some();
        match self.jobs.get_mut(id).filter(|job| job.failed.is_some()) {
            None => Replay::Unavailable,
            Some(_) if taken => Replay::KeyInUse,
            Some(job) => {
                (job.failed, job.attempt, job.visible) = (None, 0, now);
                Replay::Queued
            }
        }
    }

    fn delete_expired(&mut self, now: Instant) {
        let is_kept = |at: Instant| at + self.retention > now;
        self.jobs.retain(|_, job| job.failed.is_none_or(|(at, ..)| is_kept(at)));
        self.signals.retain(|_, (at, _)| is_kept(*at));
    }
}
