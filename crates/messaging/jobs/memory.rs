use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::duration::PositiveDuration;
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, Envelope, Lease, NewJob, Replay};
use crate::worker::driver::Store;
use crate::worker::state_machine::{DeliveryChange, LeaseRequest, LeaseStatus, Leased, Occurrence, Recorded};
use crate::worker::{Worker, WorkerConfig};
use crate::workflow::{Operation, OperationKind, SignalResult, StepRequest};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MemoryQueue(Arc<Mutex<State>>);

#[derive(Debug)]
struct State {
    retention: Duration,
    changed: watch::Sender<()>,
    jobs: BTreeMap<Uuid, Job>,
    open: BTreeMap<Option<String>, BTreeSet<(Instant, Uuid)>>,
    dead: BTreeSet<(Instant, Uuid)>,
    keys: BTreeMap<String, Uuid>,
    waiting: BTreeSet<(String, Uuid)>,
    signals: BTreeMap<String, (Instant, Box<RawValue>)>,
    signal_expiry: BTreeSet<(Instant, String)>,
    versions: BTreeMap<String, Presence>,
    schedules: BTreeMap<String, Timestamp>,
}

#[derive(Debug, Clone, Copy)]
struct Moment {
    at: Instant,
    wall: Timestamp,
}

#[derive(Debug)]
struct Presence {
    opened: Instant,
    until: Instant,
}

#[derive(Debug)]
struct Job {
    sent: NewJob,
    enqueued: Moment,
    stage: Stage,
    attempt: u32,
    replayed: usize,
    failure: Option<String>,
    lease_version: Option<String>,
    run_version: Option<String>,
    steps: Vec<Step>,
}

#[derive(Debug, Clone, Copy)]
enum Stage {
    Free { visible: Instant },
    Leased { delivery: Uuid, until: Instant },
    Ended { expires: Instant, finished: Timestamp, cause: DeadLetterCause },
}

#[derive(Debug)]
struct Step {
    operation: Operation,
    deadline: Option<Instant>,
    result: Option<Box<RawValue>>,
}

impl Job {
    fn awaited(&self) -> Option<&Step> { self.steps.last().filter(|step| step.operation.kind == OperationKind::Wait && step.result.is_none()) }

    fn record(&mut self, request: StepRequest, signal: Option<&(Instant, Box<RawValue>)>, now: Instant) -> Recorded {
        let StepRequest { lease, position, operation, result, delay } = request;
        let place = position.map_or(self.replayed, |position| usize::try_from(position.get() - 1).unwrap_or(usize::MAX));
        let step = match self.steps.get_mut(place) {
            Some(step) if step.operation != operation => return Err(JobsError::NonDeterministic { id: lease.id, recorded: step.operation.clone(), met: operation }),
            Some(step) => step,
            None => {
                self.run_version.clone_from(&self.lease_version);
                self.steps.push_mut(Step { operation, deadline: delay.map(|delay| now + delay.get()), result: None })
            }
        };
        let is_due = step.deadline.is_some_and(|due| due <= now);
        step.result = match (step.result.take(), step.operation.kind) {
            (Some(recorded), _) => Some(recorded),
            (None, OperationKind::Step) => result,
            (None, OperationKind::Sleep) => is_due.then(|| to_raw_value(&true)).transpose()?,
            (None, OperationKind::Wait) => {
                let received = signal.filter(|(sent, _)| step.deadline.is_none_or(|due| *sent <= due)).map(|(_, payload)| SignalResult::Signal(payload.clone()));
                received.or_else(|| is_due.then_some(SignalResult::Timeout)).map(|received| to_raw_value(&received)).transpose()?
            }
        };
        self.replayed = self.replayed.max(place + usize::from(step.result.is_some()));
        Ok(step.result.clone())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MemoryQueue {
    #[must_use]
    pub fn new(retention: PositiveDuration) -> Self {
        Self(Arc::new(Mutex::new(State {
            retention: retention.get(),
            changed: watch::Sender::default(),
            jobs: BTreeMap::new(),
            open: BTreeMap::new(),
            dead: BTreeSet::new(),
            keys: BTreeMap::new(),
            waiting: BTreeSet::new(),
            signals: BTreeMap::new(),
            signal_expiry: BTreeSet::new(),
            versions: BTreeMap::new(),
            schedules: BTreeMap::new(),
        })))
    }

    #[must_use]
    pub fn worker(&self, config: WorkerConfig) -> Worker {
        let changed = self.lock().0.changed.subscribe();
        Worker::spawn(self.clone(), changed, config)
    }

    #[must_use]
    pub fn send(&self, job: NewJob) -> Uuid {
        let (mut state, now) = self.lock();
        state.send(job, now)
    }

    pub fn signal(&self, name: String, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        let (mut state, now) = self.lock();
        Ok(state.signal(name, payload, now.at))
    }

    #[must_use]
    pub fn dead_letters(&self) -> Vec<DeadLetter> { self.lock().0.dead_letters() }

    #[must_use]
    pub fn replay(&self, id: Uuid) -> Replay {
        let (mut state, now) = self.lock();
        state.replay(id, now.at)
    }

    fn lock(&self) -> (MutexGuard<'_, State>, Moment) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Moment { at: Instant::now(), wall: Timestamp::now() };
        state.delete_expired(now.at);
        (state, now)
    }
}

impl Store for MemoryQueue {
    fn lease(&self, request: &LeaseRequest, config: &WorkerConfig) -> impl Future<Output = Result<Leased, JobsError>> + Send {
        let (mut state, now) = self.lock();
        ready(Ok(state.lease(request, config, now)))
    }

    fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> impl Future<Output = Result<Vec<LeaseStatus>, JobsError>> + Send {
        let (mut state, now) = self.lock();
        ready(Ok(changes.iter().map(|(lease, change)| state.update(lease, change, config.lease.get(), now)).collect()))
    }

    fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> impl Future<Output = Result<Occurrence, JobsError>> + Send {
        let (mut state, now) = self.lock();
        ready(state.enqueue_scheduled(name, due, now))
    }

    fn record_step(&self, request: StepRequest) -> impl Future<Output = Recorded> + Send {
        let (mut state, now) = self.lock();
        ready(state.record_step(request, now.at))
    }
}

impl State {
    // --- [STAGES]

    fn place(&mut self, id: Uuid, job: Job) {
        match job.stage {
            Stage::Free { visible: at } | Stage::Leased { until: at, .. } => {
                self.open.entry(job.run_version.clone()).or_default().insert((at, id));
                self.keys.extend(job.sent.key.clone().map(|key| (key, id)));
                self.waiting.extend(job.awaited().map(|step| (step.operation.name.clone(), id)));
            }
            Stage::Ended { expires, .. } => {
                self.dead.insert((expires, id));
            }
        }
        if matches!(job.stage, Stage::Free { .. }) {
            self.changed.send_replace(());
        }
        self.jobs.insert(id, job);
    }

    fn withdraw(&mut self, id: Uuid) -> Option<Job> {
        let job = self.jobs.remove(&id)?;
        match job.stage {
            Stage::Free { visible: at } | Stage::Leased { until: at, .. } => {
                self.open.get_mut(&job.run_version).into_iter().for_each(|jobs| _ = jobs.remove(&(at, id)));
                job.sent.key.iter().for_each(|key| _ = self.keys.remove(key));
                job.awaited().into_iter().for_each(|step| _ = self.waiting.remove(&(step.operation.name.clone(), id)));
            }
            Stage::Ended { expires, .. } => {
                self.dead.remove(&(expires, id));
            }
        }
        Some(job)
    }

    fn leased(&mut self, lease: &Lease) -> Option<Job> {
        self.jobs.get(&lease.id).filter(|job| matches!(job.stage, Stage::Leased { delivery, .. } if delivery == lease.delivery))?;
        self.withdraw(lease.id)
    }

    fn ended(&self, cause: DeadLetterCause, now: Moment) -> Stage { Stage::Ended { expires: now.at + self.retention, finished: now.wall, cause } }

    fn delete_expired(&mut self, now: Instant) {
        self.dead.extract_if(..=(now, Uuid::max()), |_| true).for_each(|(_, id)| drop(self.jobs.remove(&id)));
        let unneeded = self.jobs.first_key_value().map_or(now, |(_, oldest)| oldest.enqueued.at.min(now));
        self.signal_expiry.extract_if(..(unneeded, String::new()), |_| true).for_each(|(_, name)| drop(self.signals.remove(&name)));
        self.versions.retain(|_, presence| presence.until > now);
        self.open.retain(|_, jobs| !jobs.is_empty());
    }

    // --- [SENDS]

    fn send(&mut self, sent: NewJob, now: Moment) -> Uuid {
        let holder = sent.key.as_ref().and_then(|key| self.keys.get(key)).copied();
        holder.unwrap_or_else(|| {
            let visible = now.at + sent.delay.map_or(Duration::ZERO, PositiveDuration::get);
            self.enqueue(sent, visible, now)
        })
    }

    fn enqueue(&mut self, sent: NewJob, visible: Instant, enqueued: Moment) -> Uuid {
        let id = Uuid::now_v7();
        let stage = Stage::Free { visible };
        self.place(id, Job { sent, enqueued, stage, attempt: 0, replayed: 0, failure: None, lease_version: None, run_version: None, steps: Vec::new() });
        id
    }

    fn enqueue_scheduled(&mut self, name: &str, due: Option<Timestamp>, now: Moment) -> Result<Occurrence, JobsError> {
        let last = self.schedules.get(name).copied();
        let ahead = |slot: Timestamp| slot.duration_since(now.wall);
        if let Some(slot) = due.filter(|&slot| Some(slot) > last && ahead(slot) <= SignedDuration::from_mins(1)) {
            let header = (!name.is_empty()).then(|| ("schedule".to_owned(), name.to_owned()));
            let sent = NewJob { payload: to_raw_value(&slot)?, headers: header.into_iter().collect(), .. };
            self.enqueue(sent, now.at + Duration::try_from(ahead(slot)).unwrap_or_default(), now);
            self.schedules.insert(name.to_owned(), slot);
        }
        Ok(Occurrence { last: self.schedules.get(name).copied(), clock: now.wall })
    }

    // --- [LEASES]

    fn lease(&mut self, LeaseRequest { deliveries, is_repeated }: &LeaseRequest, config: &WorkerConfig, now: Moment) -> Leased {
        let (version, deadline) = (config.version.as_deref(), now.at + config.lease.get());
        self.keep_present(version, now.at, deadline);
        let envelopes = deliveries.iter().filter(|_| !is_repeated).map_while(|&delivery| self.take(delivery, config, now)).collect();
        let next = self.next_visible(version).map(|(visible, _)| visible);
        Leased { envelopes, deadline, again: next.into_iter().chain(version.map(|_| now.at + config.lease.get() / 2)).min() }
    }

    fn take(&mut self, delivery: Uuid, config: &WorkerConfig, now: Moment) -> Option<Envelope> {
        let (id, job) = loop {
            let (_, id) = self.next_visible(config.version.as_deref()).filter(|(visible, _)| *visible <= now.at)?;
            match self.withdraw(id)? {
                job if job.attempt < config.retry.attempts.get() => break (id, job),
                job => self.place(id, Job { stage: self.ended(DeadLetterCause::Attempts, now), ..job }),
            }
        };
        let lease = Lease { id, delivery, attempt: NonZero::<u32>::MIN.saturating_add(job.attempt) };
        let envelope = Envelope { lease, enqueued: job.enqueued.wall, position: None, headers: job.sent.headers.clone(), payload: job.sent.payload.clone() };
        let stage = Stage::Leased { delivery, until: now.at + config.lease.get() };
        self.place(id, Job { stage, attempt: lease.attempt.get(), replayed: 0, lease_version: config.version.clone(), ..job });
        Some(envelope)
    }

    fn next_visible(&self, version: Option<&str>) -> Option<(Instant, Uuid)> {
        let opened = version.and_then(|version| self.versions.get(version)).map(|presence| presence.opened);
        let is_reserved = |run: &str| self.versions.iter().any(|(other, presence)| other == run || Some(presence.opened) > opened);
        let is_ready = |run: Option<&str>| version.is_none() || run == version || !run.is_some_and(is_reserved);
        self.open.iter().filter(|(run, _)| is_ready(run.as_deref())).filter_map(|(_, jobs)| jobs.first().copied()).min()
    }

    fn keep_present(&mut self, version: Option<&str>, opened: Instant, until: Instant) {
        if let Some(version) = version {
            let presence = self.versions.entry(version.to_owned()).or_insert(Presence { opened, until });
            presence.until = presence.until.max(until);
        }
    }

    fn update(&mut self, lease: &Lease, change: &DeliveryChange, length: Duration, now: Moment) -> LeaseStatus {
        let Some(job) = self.leased(lease) else { return LeaseStatus::Lost };
        let (job, status) = match change {
            DeliveryChange::Done if job.replayed >= job.steps.len() => return LeaseStatus::Applied,
            DeliveryChange::Done => (Job { stage: self.ended(DeadLetterCause::Diverged, now), failure: None, ..job }, LeaseStatus::Diverged),
            DeliveryChange::Renew => {
                let until = now.at + length;
                self.keep_present(job.lease_version.as_deref(), now.at, until);
                (Job { stage: Stage::Leased { delivery: lease.delivery, until }, ..job }, LeaseStatus::Applied)
            }
            DeliveryChange::Release => (Job { stage: Stage::Free { visible: now.at }, attempt: job.attempt - 1, ..job }, LeaseStatus::Applied),
            DeliveryChange::Retry { delay, reason } => {
                (Job { stage: Stage::Free { visible: now.at + *delay }, failure: reason.clone().or(job.failure), ..job }, LeaseStatus::Applied)
            }
            DeliveryChange::Dead { cause, reason } => (Job { stage: self.ended(*cause, now), failure: reason.clone(), ..job }, LeaseStatus::Applied),
        };
        self.place(lease.id, job);
        status
    }

    // --- [WORKFLOWS]

    fn record_step(&mut self, request: StepRequest, now: Instant) -> Recorded {
        let lease = request.lease;
        let mut job = self.leased(&lease).ok_or_else(|| lease.lost())?;
        let signal = self.signals.get(&request.operation.name);
        let recorded = job.record(request, signal, now);
        let suspended = job.steps.last().and_then(|step| step.deadline).filter(|_| matches!(recorded, Ok(None)));
        let job = match suspended {
            Some(visible) => Job { stage: Stage::Free { visible }, attempt: job.attempt - 1, ..job },
            None => job,
        };
        self.place(lease.id, job);
        recorded
    }

    fn signal(&mut self, name: String, payload: Box<RawValue>, now: Instant) -> usize {
        let Entry::Vacant(signal) = self.signals.entry(name.clone()) else { return 0 };
        signal.insert((now, payload));
        self.signal_expiry.insert((now + self.retention, name.clone()));
        let is_suspended = |id: &Uuid| {
            self.jobs.get(id).is_some_and(|job| matches!(job.stage, Stage::Free { visible } if visible > now) && job.awaited().and_then(|step| step.deadline) >= Some(now))
        };
        let woken = self.waiting.range((name.clone(), Uuid::nil())..=(name, Uuid::max())).map(|(_, id)| *id).filter(is_suspended).collect::<Vec<_>>();
        for &id in &woken {
            if let Some(job) = self.withdraw(id) {
                self.place(id, Job { stage: Stage::Free { visible: now }, ..job });
            }
        }
        woken.len()
    }

    // --- [DEAD_LETTERS]

    fn dead_letters(&self) -> Vec<DeadLetter> {
        let letter = |&(_, id): &(Instant, Uuid)| match self.jobs.get(&id)? {
            Job { stage: Stage::Ended { finished, cause, .. }, sent, enqueued, attempt, failure, .. } => Some(DeadLetter {
                id,
                attempt: NonZero::new(*attempt)?,
                cause: *cause,
                failure: failure.clone(),
                enqueued: enqueued.wall,
                finished: *finished,
                headers: sent.headers.clone(),
                payload: sent.payload.clone(),
                stream: None,
            }),
            Job { stage: Stage::Free { .. } | Stage::Leased { .. }, .. } => None,
        };
        self.dead.iter().filter_map(letter).collect()
    }

    fn replay(&mut self, id: Uuid, now: Instant) -> Replay {
        let dead = self.jobs.get(&id).filter(|job| matches!(job.stage, Stage::Ended { .. }));
        match dead.map(|job| job.sent.key.as_ref().is_some_and(|key| self.keys.contains_key(key))) {
            None => Replay::Unavailable,
            Some(true) => Replay::KeyInUse,
            Some(false) => {
                if let Some(job) = self.withdraw(id) {
                    self.place(id, Job { stage: Stage::Free { visible: now }, attempt: 0, replayed: 0, ..job });
                }
                Replay::Queued
            }
        }
    }
}
