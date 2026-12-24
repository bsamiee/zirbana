use core::num::NonZero;
use core::time::Duration;
use core::{future, iter, mem};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use jiff::Timestamp;
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::duration::PositiveDuration;
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, DeadLetterFilter, Envelope, InitialPosition, JobStatus, Lease, NewJob, Replay, StreamOrigin};
use crate::statistics::{ConsumerGroup, Queue, Snapshot};
use crate::worker::driver::Store;
use crate::worker::state_machine::{Disposition, LeaseStatus, Request, Response, Settlement};
use crate::worker::{Worker, WorkerConfig};
use crate::workflow::{HandlerRequest, HandlerResponse, Operation, OperationKind, SignalResult, idempotency_key};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MemoryQueue {
    state: Arc<Mutex<QueueState>>,
    changed: watch::Sender<()>,
}

#[derive(Debug)]
enum StepStatus {
    Pending { deadline: Option<Instant> },
    Completed(HandlerResponse),
}

#[derive(Debug)]
struct WorkflowStep {
    operation: Operation,
    status: StepStatus,
}

#[derive(Debug)]
enum JobState {
    Waiting { visible: Instant, delivery: Option<String> },
    Finished { at: Instant, status: JobStatus },
}

impl JobState {
    const fn visible(&self) -> Option<Instant> {
        match self {
            Self::Waiting { visible, delivery: _ } => Some(*visible),
            Self::Finished { .. } => None,
        }
    }
}

#[derive(Debug)]
struct StoredJob {
    issued: u64,
    key: Option<String>,
    origin: Option<StreamOrigin>,
    enqueued: Timestamp,
    headers: BTreeMap<String, String>,
    payload: Box<RawValue>,
    attempt: u32,
    state: JobState,
    steps: Vec<WorkflowStep>,
    replayed: usize,
    lease_version: Option<String>,
    run_version: Option<String>,
}

impl StoredJob {
    const fn is_unread(&self) -> bool { self.origin.is_some() && self.attempt == 0 && self.steps.is_empty() && matches!(self.state, JobState::Waiting { delivery: None, .. }) }
}

#[derive(Debug)]
struct QueueState {
    retention: Duration,
    issued: u64,
    jobs: BTreeMap<String, StoredJob>,
    visible: BTreeMap<(Instant, u64), String>,
    finished: BTreeMap<(Instant, u64), String>,
    keys: BTreeMap<String, String>,
    ordered: BTreeMap<String, BTreeSet<i64>>,
    dropped: u64,
    signals: BTreeMap<String, (Instant, Box<RawValue>)>,
    versions: BTreeMap<String, u64>,
    last_scheduled_at: BTreeMap<Option<String>, Timestamp>,
    paused: bool,
}

#[derive(Debug, Clone)]
pub struct MemoryStream {
    name: Arc<str>,
    retention: PositiveDuration,
    log: Arc<Mutex<Log>>,
}

#[derive(Debug, Default)]
struct Log {
    records: VecDeque<Record>,
    groups: BTreeMap<String, Group>,
    next_position: i64,
}

#[derive(Debug)]
struct Group {
    queue: MemoryQueue,
    start: i64,
}

#[derive(Debug)]
struct Record {
    position: i64,
    id: String,
    job: NewJob,
    at: Timestamp,
    created: Instant,
}

impl Record {
    fn feed(&self, group: &str, queue: &mut QueueState) {
        let id = idempotency_key(&self.id, group).to_string();
        queue.jobs.contains_key(&id).then(|| queue.replay(&id, Instant::now()));
        let origin = StreamOrigin { group: group.to_owned(), position: self.position };
        (!queue.jobs.contains_key(&id)).then(|| queue.insert(id, self.job.clone(), Some(origin), self.at, self.created));
    }
}

#[derive(Debug)]
struct MemoryConsumer {
    queue: MemoryQueue,
    version: Option<String>,
}

impl Store for MemoryConsumer {
    fn execute(self: Arc<Self>, request: Request, now: Instant, wall: Timestamp) -> BoxFuture<'static, Result<Response, JobsError>> {
        let answer = self.queue.change(|memory| match request {
            Request::Lease { count, duration, attempts } => {
                let (envelopes, again) = memory.lease(count, now, wall, duration, attempts, self.version.as_deref());
                Response::Leased { envelopes, deadline: now + duration, again }
            }
            Request::Renew { at, leases, duration } => Response::Renewed { at, statuses: memory.renew(leases, now, duration) },
            Request::Settle { settlements } => Response::Settled(memory.settle(settlements, now, wall)),
            Request::EnqueueScheduled { name, slot, first } => Response::Scheduled { last: memory.enqueue_scheduled(name, slot, first, now, wall) },
        });
        matches!(answer, Response::Settled(_) | Response::Scheduled { .. }).then(|| self.queue.changed.send_replace(()));
        Box::pin(future::ready(Ok(answer)))
    }

    fn handle(self: Arc<Self>, request: HandlerRequest, now: Instant) -> BoxFuture<'static, Result<HandlerResponse, JobsError>> {
        let answer = self.queue.change(|memory| memory.handle(request, now));
        self.queue.changed.send_replace(());
        Box::pin(future::ready(answer))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [QUEUE]

impl MemoryQueue {
    #[must_use]
    pub fn new(retention: PositiveDuration) -> Self { Self { state: Arc::new(Mutex::new(QueueState::new(retention))), changed: watch::Sender::new(()) } }

    #[must_use]
    pub fn worker(&self, config: WorkerConfig) -> Worker { Worker::spawn(Arc::new(MemoryConsumer { queue: self.clone(), version: config.version.clone() }), self.changed.subscribe(), config) }

    #[must_use]
    pub fn send(&self, message: NewJob) -> String {
        let message = message.with_sender_context();
        let id = self.change(|state| state.send(message, Instant::now(), Timestamp::now()));
        self.changed.send_replace(());
        id
    }

    pub fn signal(&self, name: String, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        let woken = self.change(|state| state.signal(name, payload, Instant::now()));
        self.changed.send_replace(());
        Ok(woken)
    }

    pub fn dead_letters(&self, filter: impl Into<DeadLetterFilter>) -> Vec<DeadLetter> { self.change(|state| state.dead_letters(Instant::now(), &filter.into())) }

    #[must_use]
    pub fn status(&self, id: &str) -> Option<JobStatus> { self.change(|state| state.status(id, Instant::now())) }

    #[must_use]
    pub fn cancel(&self, id: &str) -> bool {
        let cancelled = self.change(|state| state.cancel(id, Instant::now(), Timestamp::now()));
        cancelled.then(|| self.changed.send_replace(()));
        cancelled
    }

    #[must_use]
    pub fn discard_dead(&self, id: &str) -> bool { self.change(|state| state.discard_dead(id)) }

    pub fn pause(&self, paused: bool) {
        self.change(|state| state.pause(paused));
        self.changed.send_replace(());
    }

    #[must_use]
    pub fn replay(&self, id: &str) -> Replay {
        let replayed = self.change(|state| state.replay(id, Instant::now()));
        (replayed == Replay::Queued).then(|| self.changed.send_replace(()));
        replayed
    }

    pub fn route_to_version(&self, version: String) {
        self.change(|state| state.route_to_version(version));
        self.changed.send_replace(());
    }

    #[must_use]
    pub fn statistics(&self) -> Snapshot {
        let (now, at) = (Instant::now(), Timestamp::now());
        let queue = self.change(|state| state.statistics(now));
        Snapshot { at, queues: vec![queue], consumer_groups: Vec::new(), outboxes: Vec::new() }
    }

    fn change<T>(&self, change: impl FnOnce(&mut QueueState) -> T) -> T { change(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner)) }
}

// --- [STREAM]

impl MemoryStream {
    #[must_use]
    pub fn new(name: impl Into<Arc<str>>, retention: PositiveDuration) -> Self { Self { name: name.into(), retention, log: Arc::default() } }

    #[must_use]
    pub fn append(&self, job: NewJob) -> String {
        let job = job.with_sender_context();
        let id = Uuid::now_v7().to_string();
        self.change(|log| {
            let record = Record { position: log.next_position, id: id.clone(), job: NewJob { delay: None, ..job }, at: Timestamp::now(), created: Instant::now() };
            log.next_position += 1;
            log.groups.iter().filter(|(_, group)| record.position >= group.start).for_each(|(name, group)| {
                group.queue.change(|queue| record.feed(name, queue));
                group.queue.changed.send_replace(());
            });
            log.records.push_back(record);
        });
        id
    }

    #[must_use]
    pub fn worker(&self, group: String, from: InitialPosition, config: WorkerConfig) -> Worker {
        self.change(|log| {
            let start = log.position(from);
            let consumer = log.groups.entry(group).or_insert_with_key(|name| {
                let queue = MemoryQueue::new(self.retention);
                queue.change(|held| Log::replay(&log.records, log.next_position, name, start, held));
                Group { queue, start }
            });
            consumer.queue.worker(config)
        })
    }

    #[must_use]
    pub fn dead_letters(&self, limit: NonZero<u16>) -> Vec<DeadLetter> {
        let mut letters = self.change(|log| log.groups.values().flat_map(|group| group.queue.dead_letters(limit)).collect::<Vec<_>>());
        letters.sort_by_key(|letter| letter.finished);
        letters.truncate(NonZero::<usize>::from(limit).get());
        letters
    }

    #[must_use]
    pub fn seek(&self, name: &str, target: InitialPosition) -> bool {
        self.change(|log| {
            let start = log.position(target);
            let Some(group) = log.groups.get_mut(name) else { return false };
            let moved = group.queue.change(|queue| {
                (!queue.is_leased(Instant::now())).then(|| {
                    mem::take(&mut queue.visible).into_values().for_each(|id| drop(queue.jobs.remove(&id)));
                    queue.keys.clear();
                    queue.ordered.clear();
                    Log::replay(&log.records, log.next_position, name, start, queue);
                })
            });
            moved.is_some_and(|()| {
                group.start = start;
                group.queue.changed.send_replace(());
                true
            })
        })
    }

    #[must_use]
    pub fn delete_group(&self, name: &str) -> bool {
        self.change(|log| {
            let removed = log
                .groups
                .get(name)
                .is_some_and(|group| group.queue.change(|queue| (!queue.is_leased(Instant::now())).then(|| *queue = QueueState { paused: true, ..QueueState::new(self.retention) })).is_some());
            removed
                && log.groups.remove(name).is_some_and(|group| {
                    group.queue.changed.send_replace(());
                    true
                })
        })
    }

    #[must_use]
    pub fn statistics(&self) -> Snapshot {
        let consumer_groups = self.change(|log| {
            let group = |(name, group): (&String, &Group)| {
                group.queue.change(|held| {
                    let waiting = held.statistics(Instant::now());
                    let first = held.jobs.values().filter(|job| job.state.visible().is_some()).filter_map(|job| Some(job.origin.as_ref()?.position)).min();
                    let lag = waiting.ready + waiting.delayed + waiting.leased + waiting.suspended;
                    ConsumerGroup {
                        stream: self.name.to_string(),
                        name: name.clone(),
                        position: first.unwrap_or(log.next_position.max(group.start)),
                        lag,
                        dropped: held.dropped,
                        leased: waiting.leased,
                    }
                })
            };
            log.groups.iter().map(group).collect()
        });
        Snapshot { at: Timestamp::now(), queues: Vec::new(), consumer_groups, outboxes: Vec::new() }
    }

    fn change<T>(&self, operation: impl FnOnce(&mut Log) -> T) -> T {
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        let horizon = Instant::now().checked_sub(self.retention.get());
        while log.records.pop_front_if(|record| horizon.is_some_and(|horizon| record.created <= horizon)).is_some() {}
        operation(&mut log)
    }
}

impl Log {
    fn position(&self, from: InitialPosition) -> i64 {
        match from {
            InitialPosition::Start => self.records.front().map_or(self.next_position, |record| record.position),
            InitialPosition::End => self.next_position,
            InitialPosition::At(position) => i64::try_from(position).unwrap_or(i64::MAX),
        }
    }

    fn replay(records: &VecDeque<Record>, next: i64, group: &str, start: i64, queue: &mut QueueState) {
        let oldest = records.front().map_or(next, |record| record.position);
        queue.dropped += u64::try_from(oldest - start).unwrap_or_default();
        records.iter().filter(|record| record.position >= start).for_each(|record| record.feed(group, queue));
    }
}

// --- [STATE]

impl QueueState {
    // --- [OPEN]

    const fn new(retention: PositiveDuration) -> Self {
        Self {
            retention: retention.get(),
            issued: 0,
            jobs: BTreeMap::new(),
            visible: BTreeMap::new(),
            finished: BTreeMap::new(),
            keys: BTreeMap::new(),
            ordered: BTreeMap::new(),
            dropped: 0,
            signals: BTreeMap::new(),
            versions: BTreeMap::new(),
            last_scheduled_at: BTreeMap::new(),
            paused: false,
        }
    }

    // --- [SENDS]

    fn send(&mut self, job: NewJob, now: Instant, wall: Timestamp) -> String {
        self.delete_expired(now);
        match job.key.as_ref().and_then(|key| self.keys.get(key)) {
            Some(held) => held.clone(),
            None => {
                let id = Uuid::now_v7().to_string();
                self.keys.extend(job.key.iter().map(|key| (key.clone(), id.clone())));
                let enqueued = Timestamp::new(wall.as_second(), wall.subsec_microsecond() * 1_000).unwrap_or(wall);
                self.insert(id.clone(), job, None, enqueued, now);
                id
            }
        }
    }

    fn insert(&mut self, id: String, NewJob { payload, key, delay, headers }: NewJob, origin: Option<StreamOrigin>, enqueued: Timestamp, now: Instant) {
        self.issued += 1;
        let visible = now + delay.map_or(Duration::ZERO, PositiveDuration::get);
        self.visible.insert((visible, self.issued), id.clone());
        origin.iter().zip(&key).for_each(|(origin, key)| self.ordered.entry(key.clone()).or_default().extend([origin.position]));
        let state = JobState::Waiting { visible, delivery: None };
        let stored = StoredJob { issued: self.issued, key, origin, enqueued, headers, payload, attempt: 0, state, steps: Vec::new(), replayed: 0, lease_version: None, run_version: None };
        self.jobs.insert(id, stored);
    }

    fn enqueue_scheduled(&mut self, name: Option<String>, slot: Timestamp, first: bool, now: Instant, wall: Timestamp) -> Timestamp {
        match self.last_scheduled_at.entry(name) {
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

    fn lease(&mut self, count: NonZero<u16>, now: Instant, wall: Timestamp, duration: Duration, attempts: NonZero<u32>, version: Option<&str>) -> (Vec<Envelope>, Option<Instant>) {
        self.delete_expired(now);
        if self.paused {
            return (Vec::new(), None);
        }
        let latest = version.is_some_and(|named| self.versions.get(named).is_none_or(|first| self.versions.values().all(|active| active <= first)));
        let is_first = |ordered: &BTreeMap<String, BTreeSet<i64>>, job: &StoredJob| {
            let positions = job.origin.as_ref().zip(job.key.as_ref()).and_then(|(origin, key)| Some((origin.position, *ordered.get(key)?.first()?)));
            positions.is_none_or(|(position, first)| position <= first)
        };
        let compatible = |ordered: &BTreeMap<String, BTreeSet<i64>>, job: &StoredJob| (latest || job.run_version.as_deref().is_none_or(|journal| Some(journal) == version)) && is_first(ordered, job);
        let leased = iter::from_fn(|| {
            let (at, id) = self.visible.range(..=(now, u64::MAX)).find(|(_, id)| self.jobs.get(id.as_str()).is_some_and(|job| compatible(&self.ordered, job))).map(|(&at, id)| (at, id.clone()))?;
            self.visible.remove(&at);
            match self.jobs.get(&id).map(|job| job.attempt < attempts.get()) {
                None => Some(None),
                Some(false) => {
                    self.finish(&id, JobStatus::Failed { at: wall, cause: DeadLetterCause::Attempts }, now);
                    Some(None)
                }
                Some(true) => {
                    let delivery = Uuid::now_v7().to_string();
                    let job = self.jobs.get_mut(&id)?;
                    job.attempt += 1;
                    let attempt = NonZero::new(job.attempt)?;
                    job.replayed = 0;
                    job.lease_version = version.map(str::to_owned);
                    job.run_version = job.run_version.as_ref().and(version).map(str::to_owned);
                    let until = now + duration;
                    job.state = JobState::Waiting { visible: until, delivery: Some(delivery.clone()) };
                    self.visible.insert((until, job.issued), id.clone());
                    let lease = Lease { id, delivery, attempt };
                    Some(Some(Envelope { lease, enqueued: job.enqueued, position: job.origin.as_ref().map(|origin| origin.position), headers: job.headers.clone(), payload: job.payload.clone() }))
                }
            }
        })
        .flatten()
        .take(NonZero::<usize>::from(count).get())
        .collect::<Vec<_>>();
        version.filter(|named| !leased.is_empty() && !self.versions.contains_key(*named)).into_iter().for_each(|named| self.route_to_version(named.to_owned()));
        let again = self.visible.iter().find(|(_, id)| self.jobs.get(id.as_str()).is_some_and(|job| compatible(&self.ordered, job))).map(|((at, _), _)| *at);
        (leased, again)
    }

    fn renew(&mut self, leases: Vec<Lease>, now: Instant, duration: Duration) -> Vec<(Lease, LeaseStatus)> {
        let renewed = |state: &mut Self, lease: &Lease| {
            let job = state.leased_job(&lease.id, &lease.delivery, now)?;
            let JobState::Waiting { visible, .. } = &mut job.state else { return None };
            let (issued, renewed) = (job.issued, now + duration);
            let prior = mem::replace(visible, renewed);
            state.visible.remove(&(prior, issued));
            state.visible.insert((renewed, issued), lease.id.clone());
            Some(())
        };
        leases
            .into_iter()
            .map(|lease| {
                let status = renewed(self, &lease).map_or(LeaseStatus::Lost, |()| LeaseStatus::Applied);
                (lease, status)
            })
            .collect()
    }

    fn settle(&mut self, settlements: Vec<Settlement>, now: Instant, wall: Timestamp) -> Vec<(Settlement, LeaseStatus)> {
        let settled = |state: &mut Self, end: &Settlement| {
            let job = state.leased_job(&end.lease.id, &end.lease.delivery, now)?;
            let unread = job.steps.len() > job.replayed;
            let next = match end.disposition {
                Disposition::Done if unread => Disposition::Dead(DeadLetterCause::Diverged),
                other @ (Disposition::Done | Disposition::Retry(_) | Disposition::Release | Disposition::Dead(_)) => other,
            };
            match next {
                Disposition::Retry(wait) => state.make_visible(&end.lease.id, now + wait),
                Disposition::Release => {
                    job.attempt = job.attempt.saturating_sub(1);
                    state.make_visible(&end.lease.id, now);
                }
                Disposition::Done => state.finish(&end.lease.id, JobStatus::Completed { at: wall }, now),
                Disposition::Dead(cause) => state.finish(&end.lease.id, JobStatus::Failed { at: wall, cause }, now),
            }
            Some(())
        };
        settlements
            .into_iter()
            .map(|end| {
                let status = settled(self, &end).map_or(LeaseStatus::Lost, |()| LeaseStatus::Applied);
                (end, status)
            })
            .collect()
    }

    // --- [WORKFLOWS]

    fn handle(&mut self, request: HandlerRequest, now: Instant) -> Result<HandlerResponse, JobsError> {
        match request {
            HandlerRequest::Signal { queue: _, name, payload } => Ok(HandlerResponse::Signal(self.signal(name, payload, now))),
            HandlerRequest::Key { id, name } => Ok(HandlerResponse::Key(idempotency_key(&id, &name).to_string())),
            HandlerRequest::Step { id, delivery, name, result } => self.record_step(&id, &delivery, OperationKind::Step, &name, now, |_| match result {
                Some(result) => Err(HandlerResponse::Step { result: Some(result) }),
                None => Ok(None),
            }),
            HandlerRequest::Sleep { id, delivery, duration } => self.record_step(&id, &delivery, OperationKind::Sleep, "sleep", now, |pending| {
                let deadline = pending.unwrap_or_else(|| now + duration.get());
                if deadline <= now { Err(HandlerResponse::Sleep(true)) } else { Ok(Some(deadline)) }
            }),
            HandlerRequest::Wait { id, delivery, name, timeout } => {
                self.delete_expired(now);
                let event = self.signals.get(&name).cloned();
                self.record_step(&id, &delivery, OperationKind::Wait, &name, now, |pending| {
                    let deadline = pending.unwrap_or_else(|| now + timeout.get());
                    match event {
                        Some((at, payload)) if at <= deadline => Err(HandlerResponse::Wait(Some(SignalResult::Signal(payload)))),
                        Some(_) | None if deadline <= now => Err(HandlerResponse::Wait(Some(SignalResult::Timeout))),
                        Some(_) | None => Ok(Some(deadline)),
                    }
                })
            }
        }
    }

    fn record_step(
        &mut self,
        id: &str,
        delivery: &str,
        kind: OperationKind,
        name: &str,
        now: Instant,
        decide: impl FnOnce(Option<Instant>) -> Result<Option<Instant>, HandlerResponse>,
    ) -> Result<HandlerResponse, JobsError> {
        let job = self.leased_job(id, delivery, now).ok_or_else(|| JobsError::LeaseLost { id: id.to_owned(), delivery: delivery.to_owned() })?;
        let at = job.replayed;
        let operation = Operation { kind, name: name.to_owned() };
        let decided = match job.steps.get(at) {
            Some(WorkflowStep { operation: prior, .. }) if *prior != operation => return Err(JobsError::NonDeterministic { id: id.to_owned(), recorded: prior.clone(), met: operation }),
            Some(WorkflowStep { status: StepStatus::Completed(reply), .. }) => Err(reply.clone()),
            Some(WorkflowStep { status: StepStatus::Pending { deadline }, .. }) => decide(*deadline),
            None => decide(None),
        };
        let (status, answer, due) = match decided {
            Err(reply) => (StepStatus::Completed(reply.clone()), reply, None),
            Ok(deadline) => {
                let pending = match kind {
                    OperationKind::Step => HandlerResponse::Step { result: None },
                    OperationKind::Sleep => HandlerResponse::Sleep(false),
                    OperationKind::Wait => HandlerResponse::Wait(None),
                };
                (StepStatus::Pending { deadline }, pending, deadline)
            }
        };
        job.replayed += usize::from(matches!(status, StepStatus::Completed(_)));
        job.run_version = job.run_version.take().or_else(|| job.lease_version.clone());
        job.attempt -= u32::from(due.is_some());
        let step = WorkflowStep { operation, status };
        match job.steps.get_mut(at) {
            Some(held) => *held = step,
            None => job.steps.push(step),
        }
        due.into_iter().for_each(|until| self.make_visible(id, until));
        Ok(answer)
    }

    fn signal(&mut self, name: String, payload: Box<RawValue>, now: Instant) -> usize {
        self.delete_expired(now);
        match self.signals.entry(name) {
            Entry::Occupied(_) => 0,
            Entry::Vacant(entry) => {
                let event = entry.key();
                let waiting = self.jobs.iter().filter(|(_, job)| {
                    matches!(job.state, JobState::Waiting { visible, delivery: None } if visible > now)
                        && job
                            .steps
                            .iter()
                            .any(|step| step.operation.kind == OperationKind::Wait && &step.operation.name == event && matches!(step.status, StepStatus::Pending { deadline: Some(due) } if due >= now))
                });
                let woken = waiting.map(|(id, _)| id.clone()).collect::<Vec<_>>();
                let count = woken.len();
                entry.insert((now, payload));
                woken.into_iter().for_each(|id| self.make_visible(&id, now));
                count
            }
        }
    }

    // --- [READ]

    fn statistics(&mut self, now: Instant) -> Queue {
        self.delete_expired(now);
        let mut sample = Queue { name: String::new(), ready: 0, delayed: 0, leased: 0, suspended: 0, paused: self.paused, dead: 0, oldest_ready: None };
        self.jobs.values().for_each(|job| match &job.state {
            JobState::Waiting { visible, .. } if *visible <= now => {
                sample.ready += 1;
                let age = jiff::SignedDuration::try_from(now.duration_since(*visible)).ok();
                sample.oldest_ready = sample.oldest_ready.max(age);
            }
            JobState::Waiting { delivery: Some(_), .. } => sample.leased += 1,
            JobState::Waiting { .. } if job.steps.iter().any(|step| matches!(step.status, StepStatus::Pending { deadline: Some(_) })) => sample.suspended += 1,
            JobState::Waiting { .. } => sample.delayed += 1,
            JobState::Finished { status: JobStatus::Failed { .. }, .. } => sample.dead += 1,
            JobState::Finished { .. } => {}
        });
        sample
    }

    fn dead_letters(&mut self, now: Instant, filter: &DeadLetterFilter) -> Vec<DeadLetter> {
        self.delete_expired(now);
        let mut matching = self
            .finished
            .values()
            .filter_map(|id| {
                let job = self.jobs.get(id)?;
                match job.state {
                    JobState::Finished { status: JobStatus::Failed { at, cause }, .. }
                        if filter.cause.is_none_or(|wanted| wanted == cause) && filter.after.as_ref().is_none_or(|(after, first)| (at, id) > (*after, first)) =>
                        Some((at, id, cause, job)),
                    JobState::Finished { .. } | JobState::Waiting { .. } => None,
                }
            })
            .collect::<Vec<_>>();
        let order = |left: &(Timestamp, &String, DeadLetterCause, &StoredJob), right: &(Timestamp, &String, DeadLetterCause, &StoredJob)| (left.0, left.1).cmp(&(right.0, right.1));
        let limit = NonZero::<usize>::from(filter.limit).get();
        if matching.len() > limit {
            matching.select_nth_unstable_by(limit, order);
            matching.truncate(limit);
        }
        matching.sort_unstable_by(order);
        matching
            .into_iter()
            .filter_map(|(finished, id, cause, job)| {
                Some(DeadLetter {
                    id: id.clone(),
                    attempt: NonZero::new(job.attempt)?,
                    cause,
                    enqueued: job.enqueued,
                    finished,
                    headers: job.headers.clone(),
                    payload: job.payload.clone(),
                    stream: job.origin.clone(),
                })
            })
            .collect()
    }

    fn status(&mut self, id: &str, now: Instant) -> Option<JobStatus> {
        self.delete_expired(now);
        self.jobs.get(id).map(|job| match &job.state {
            JobState::Waiting { visible, delivery } => JobStatus::Pending { leased: delivery.is_some() && *visible > now },
            JobState::Finished { status, .. } => *status,
        })
    }

    fn cancel(&mut self, id: &str, now: Instant, wall: Timestamp) -> bool {
        let pending = self.jobs.get(id).is_some_and(|job| matches!(job.state, JobState::Waiting { .. }));
        pending.then(|| self.finish(id, JobStatus::Cancelled { at: wall }, now));
        pending
    }

    fn discard_dead(&mut self, id: &str) -> bool {
        let finished = self.jobs.get(id).and_then(|job| match job.state {
            JobState::Finished { at, status: JobStatus::Failed { .. } } => Some((at, job.issued)),
            JobState::Finished { .. } | JobState::Waiting { .. } => None,
        });
        finished.is_some_and(|finished| {
            self.finished.remove(&finished);
            self.jobs.remove(id).is_some()
        })
    }

    const fn pause(&mut self, paused: bool) { self.paused = paused; }

    fn route_to_version(&mut self, version: String) {
        self.issued += 1;
        self.versions.insert(version, self.issued);
    }

    fn replay(&mut self, id: &str, now: Instant) -> Replay {
        self.delete_expired(now);
        match self.jobs.get_mut(id) {
            Some(StoredJob { issued, key, origin, attempt, state: JobState::Finished { at, status: JobStatus::Failed { .. } }, replayed, .. }) =>
                match key.as_ref().filter(|key| origin.is_none() && self.keys.contains_key(*key)) {
                    Some(_) => Replay::KeyInUse,
                    None => {
                        key.iter().for_each(|key| match origin {
                            None => drop(self.keys.insert(key.clone(), id.to_owned())),
                            Some(origin) => self.ordered.entry(key.clone()).or_default().extend([origin.position]),
                        });
                        self.finished.remove(&(*at, *issued));
                        *attempt = 0;
                        *replayed = 0;
                        self.make_visible(id, now);
                        Replay::Queued
                    }
                },
            Some(_) | None => Replay::Unavailable,
        }
    }

    // --- [TRANSITIONS]

    fn is_leased(&self, now: Instant) -> bool { self.jobs.values().any(|job| matches!(job.state, JobState::Waiting { visible, delivery: Some(_) } if visible > now)) }

    fn leased_job(&mut self, id: &str, delivery: &str, now: Instant) -> Option<&mut StoredJob> {
        self.jobs.get_mut(id).filter(|job| matches!(&job.state, JobState::Waiting { visible, delivery: Some(held) } if held == delivery && *visible > now))
    }

    fn make_visible(&mut self, id: &str, at: Instant) {
        self.jobs.get_mut(id).into_iter().for_each(|job| {
            job.state.visible().into_iter().for_each(|previous| drop(self.visible.remove(&(previous, job.issued))));
            job.state = JobState::Waiting { visible: at, delivery: None };
            self.visible.insert((at, job.issued), id.to_owned());
        });
    }

    fn finish(&mut self, id: &str, status: JobStatus, now: Instant) {
        let retired = self.jobs.get_mut(id).is_some_and(|job| {
            job.state.visible().into_iter().for_each(|previous| drop(self.visible.remove(&(previous, job.issued))));
            job.state = JobState::Finished { at: now, status };
            job.key.iter().for_each(|key| match &job.origin {
                None => drop(self.keys.remove(key)),
                Some(origin) => {
                    let empty = self.ordered.get_mut(key).is_some_and(|positions| {
                        positions.remove(&origin.position);
                        positions.is_empty()
                    });
                    drop(empty.then(|| self.ordered.remove(key)));
                }
            });
            let retained = job.origin.is_none() || matches!(status, JobStatus::Failed { .. });
            retained.then(|| self.finished.insert((now, job.issued), id.to_owned()));
            !retained
        });
        drop(retired.then(|| self.jobs.remove(id)));
    }

    fn delete_expired(&mut self, now: Instant) {
        now.checked_sub(self.retention).into_iter().for_each(|horizon| {
            let expired = self.visible.range(..=(horizon, u64::MAX)).map(|(_, id)| id).filter(|id| self.jobs.get(*id).is_some_and(StoredJob::is_unread)).cloned().collect::<Vec<_>>();
            for id in expired {
                self.finish(&id, JobStatus::Cancelled { at: Timestamp::MIN }, horizon);
                self.dropped += 1;
            }
            while self.finished.first_key_value().is_some_and(|(&(at, _), _)| at <= horizon) {
                self.finished.pop_first().into_iter().for_each(|(_, id)| drop(self.jobs.remove(&id)));
            }
            self.signals.values().any(|(at, _)| *at < horizon).then(|| {
                let awaited = self
                    .jobs
                    .values()
                    .filter(|job| matches!(job.state, JobState::Waiting { .. }))
                    .flat_map(|job| &job.steps)
                    .filter(|step| step.operation.kind == OperationKind::Wait && matches!(step.status, StepStatus::Pending { .. }))
                    .map(|step| step.operation.name.as_str())
                    .collect::<BTreeSet<_>>();
                self.signals.retain(|name, (at, _)| *at >= horizon || awaited.contains(name.as_str()));
            });
        });
    }
}
