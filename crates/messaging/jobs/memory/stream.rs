use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::dead_letters::{DeadLetter, DeadLetterCause};
use crate::duration::PositiveDuration;
use crate::errors::JobsError;
use crate::job::{Envelope, Lease};
use crate::queue::QueueKind;
use crate::statistics::{self, Snapshot};
use crate::stream::{InitialPosition, StreamOrigin, StreamRecord};
use crate::worker::driver::Store;
use crate::worker::state_machine::{Disposition, LeaseStatus, Request, Response};
use crate::worker::{Worker, WorkerConfig};
use crate::workflow::idempotency_key;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MemoryStream {
    name: Arc<str>,
    retention: Duration,
    state: Arc<Mutex<StreamState>>,
    changed: watch::Sender<()>,
}

#[derive(Debug)]
pub(crate) struct GroupConsumer {
    stream: MemoryStream,
    group: String,
    owner: Uuid,
    from: InitialPosition,
}

#[derive(Debug, Default)]
struct StreamState {
    entries: BTreeMap<i64, Arc<Entry>>,
    groups: BTreeMap<String, GroupState>,
    dead: VecDeque<(Instant, DeadLetter)>,
    next_position: i64,
}

#[derive(Debug)]
struct Entry {
    id: String,
    record: StreamRecord,
    at: Timestamp,
    created: Instant,
}

#[derive(Debug)]
struct GroupLease {
    owner: Uuid,
    lease: Lease,
    until: Instant,
    entry: Arc<Entry>,
}

#[derive(Debug, Default)]
struct GroupState {
    position: i64,
    attempt: u32,
    dropped: u64,
    lease: Option<GroupLease>,
    retry_at: Option<Instant>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MemoryStream {
    #[must_use]
    pub fn new(name: impl Into<Arc<str>>, retention: PositiveDuration) -> Self { Self { name: name.into(), retention: retention.get(), state: Arc::default(), changed: watch::Sender::new(()) } }

    #[must_use]
    pub fn append(&self, record: StreamRecord) -> String {
        let id = Uuid::now_v7();
        self.change(|state, now| {
            let at = Timestamp::now();
            let position = state.next_position;
            state.next_position += 1;
            state.entries.insert(position, Arc::new(Entry { id: id.to_string(), record, at, created: now }));
        });
        self.changed.send_replace(());
        id.to_string()
    }

    #[must_use]
    pub fn worker(&self, group: String, from: InitialPosition, config: WorkerConfig) -> Worker {
        let consumer = GroupConsumer { stream: self.clone(), group, owner: Uuid::now_v7(), from };
        Worker::spawn(Store::Stream { consumer, changed: self.changed.subscribe() }, QueueKind::Stream, config)
    }

    #[must_use]
    pub fn dead_letters(&self, limit: NonZero<u16>) -> Vec<DeadLetter> {
        self.change(|state, _| state.dead.iter().take(NonZero::<usize>::from(limit).get()).map(|(_, letter)| letter.clone()).collect())
    }

    pub fn seek(&self, name: &str, target: InitialPosition) -> Result<bool, JobsError> {
        let moved = self.change(|state, now| -> Result<bool, JobsError> {
            let position = state.position(target)?;
            match state.groups.get_mut(name) {
                Some(group) if group.available(now) => {
                    *group = GroupState { position, dropped: group.dropped, ..GroupState::default() };
                    Ok(true)
                }
                Some(_) | None => Ok(false),
            }
        })?;
        moved.then(|| self.changed.send_replace(()));
        Ok(moved)
    }

    #[must_use]
    pub fn delete_group(&self, name: &str) -> bool {
        self.change(|state, now| match state.groups.get(name) {
            Some(group) if group.available(now) => state.groups.remove(name).is_some(),
            Some(_) | None => false,
        })
    }

    #[must_use]
    pub fn statistics(&self) -> Snapshot {
        let at = Timestamp::now();
        let consumer_groups = self.change(|state, now| {
            state
                .groups
                .iter()
                .map(|(name, group)| statistics::ConsumerGroup {
                    stream: self.name.to_string(),
                    name: name.clone(),
                    position: group.position,
                    lag: state.next_position.saturating_sub(group.position).max(0).cast_unsigned(),
                    dropped: group.dropped,
                    leased: !group.available(now),
                })
                .collect()
        });
        Snapshot { at, queues: Vec::new(), consumer_groups, outboxes: Vec::new() }
    }

    fn change<T>(&self, operation: impl FnOnce(&mut StreamState, Instant) -> T) -> T {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        while state.entries.first_key_value().is_some_and(|(_, entry)| now.duration_since(entry.created) >= self.retention) {
            drop(state.entries.pop_first());
        }
        while state.dead.front().is_some_and(|(created, _)| now.duration_since(*created) >= self.retention) {
            drop(state.dead.pop_front());
        }
        operation(&mut state, now)
    }
}

impl GroupConsumer {
    pub(crate) fn execute(&self, request: Request, wall: Timestamp) -> Result<Response, JobsError> {
        let answer = self.stream.change(|state, now| match request {
            Request::Lease { count: _, duration, attempts } => self.lease(state, now, wall, duration, attempts.get()),
            Request::Renew { at, leases, duration } => Ok(Response::Renewed {
                at,
                statuses: leases
                    .into_iter()
                    .map(|lease| {
                        let status = match state.groups.get_mut(&self.group).filter(|group| group.holds(self.owner, &lease, now)).and_then(|group| group.lease.as_mut()) {
                            Some(held) => {
                                held.until = now + duration;
                                LeaseStatus::Applied
                            }
                            None => LeaseStatus::Lost,
                        };
                        (lease, status)
                    })
                    .collect(),
            }),
            Request::Settle { settlements } => Ok(Response::Settled(
                settlements
                    .into_iter()
                    .map(|settlement| {
                        let status = match state.groups.get_mut(&self.group).filter(|group| group.holds(self.owner, &settlement.lease, now)) {
                            Some(group) => {
                                let terminal = match settlement.disposition {
                                    Disposition::Retry(delay) => {
                                        group.retry_at = Some(now + delay);
                                        false
                                    }
                                    Disposition::Release => {
                                        group.attempt = group.attempt.saturating_sub(1);
                                        false
                                    }
                                    Disposition::Dead(cause) => {
                                        if let Some(held) = group.lease.take() {
                                            state.dead.push_back((now, held.entry.failed(settlement.lease.clone(), wall, cause, &self.group, group.position)));
                                        }
                                        true
                                    }
                                    Disposition::Done => true,
                                };
                                group.advance(u32::from(terminal));
                                LeaseStatus::Applied
                            }
                            None => LeaseStatus::Lost,
                        };
                        (settlement, status)
                    })
                    .collect(),
            )),
            Request::Release => {
                state.groups.get_mut(&self.group).filter(|group| group.lease.as_ref().is_some_and(|held| held.owner == self.owner)).into_iter().for_each(|group| group.lease = None);
                Ok(Response::Released)
            }
            Request::EnqueueScheduled { .. } => Err(JobsError::UnsupportedOperation { operation: "schedule queue jobs" }),
        })?;
        matches!(answer, Response::Released | Response::Settled(_)).then(|| self.stream.changed.send_replace(()));
        Ok(answer)
    }

    fn lease(&self, state: &mut StreamState, now: Instant, wall: Timestamp, duration: Duration, attempts: u32) -> Result<Response, JobsError> {
        let from = match state.groups.get(&self.group) {
            Some(group) => group.position,
            None => state.position(self.from)?,
        };
        let group = state.groups.entry(self.group.clone()).or_insert_with(|| GroupState { position: from, ..GroupState::default() });
        let empty = |again| Response::Leased { envelopes: Vec::new(), again, deadline: None };
        if let Some(until) = group.lease.as_ref().map(|held| held.until).filter(|&at| at > now) {
            return Ok(empty(Some(until)));
        }
        group.lease = None;
        let next = state.entries.range(group.position..).next().map_or(group.position.max(state.next_position), |(&position, _)| position);
        group.skip_to(next);
        if let Some(again) = group.retry_at.filter(|&at| at > now) {
            return Ok(empty(Some(again)));
        }
        group.retry_at = None;
        let entries = state.entries.range(group.position..);
        for (&position, entry) in entries {
            group.skip_to(position);
            let attempt = NonZero::<u32>::new(group.attempt.max(1)).unwrap_or(NonZero::<u32>::MIN);
            let lease = Lease { id: idempotency_key(&entry.id, &self.group).to_string(), delivery: Uuid::now_v7().to_string(), attempt };
            if group.attempt >= attempts {
                state.dead.push_back((now, entry.failed(lease, wall, DeadLetterCause::Attempts, &self.group, position)));
                group.advance(1);
            } else {
                group.attempt += 1;
                let lease = Lease { attempt: NonZero::<u32>::new(group.attempt).unwrap_or(NonZero::<u32>::MIN), ..lease };
                let until = now + duration;
                let envelope = Envelope { lease: lease.clone(), enqueued: entry.at, position: Some(position), headers: entry.record.headers.clone(), payload: entry.record.payload.clone() };
                group.lease = Some(GroupLease { owner: self.owner, lease, until, entry: Arc::clone(entry) });
                return Ok(Response::Leased { envelopes: vec![envelope], again: None, deadline: Some(until) });
            }
        }
        group.skip_to(group.position.max(state.next_position));
        Ok(empty(None))
    }
}

impl StreamState {
    fn position(&self, target: InitialPosition) -> Result<i64, JobsError> {
        match target {
            InitialPosition::Start => Ok(self.entries.first_key_value().map_or(self.next_position, |(&position, _)| position)),
            InitialPosition::End => Ok(self.next_position),
            InitialPosition::At(position) => i64::try_from(position).map_err(|_| JobsError::Position { position }),
        }
    }
}

impl Entry {
    fn failed(&self, lease: Lease, finished: Timestamp, cause: DeadLetterCause, group: &str, position: i64) -> DeadLetter {
        DeadLetter {
            id: lease.id,
            attempt: lease.attempt,
            cause,
            enqueued: self.at,
            finished,
            headers: self.record.headers.clone(),
            payload: self.record.payload.clone(),
            stream: Some(StreamOrigin { group: group.to_owned(), position }),
        }
    }
}

impl GroupState {
    fn available(&self, now: Instant) -> bool { self.lease.as_ref().is_none_or(|held| held.until <= now) }

    fn holds(&self, owner: Uuid, lease: &Lease, now: Instant) -> bool { self.lease.as_ref().is_some_and(|held| held.owner == owner && held.lease == *lease && held.until > now) }

    fn skip_to(&mut self, position: i64) {
        let skipped = position.saturating_sub(self.position).max(0).cast_unsigned();
        self.dropped = self.dropped.saturating_add(skipped);
        self.position = position;
        self.attempt *= u32::from(skipped == 0);
        self.retry_at = self.retry_at.filter(|_| skipped == 0);
    }

    fn advance(&mut self, count: u32) {
        self.position += i64::from(count);
        self.attempt *= u32::from(count == 0);
        self.lease = None;
        self.retry_at = self.retry_at.filter(|_| count == 0);
    }
}
