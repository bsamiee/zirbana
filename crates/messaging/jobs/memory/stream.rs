use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::errors::Fault;
use crate::leases::{Answered, Next, Request, Status, key};
use crate::observation::{self, Snapshot};
use crate::protocol::{Channel, DeadCause, DeadLetter, Envelope, InitialPosition, Lease, PositiveDuration, Record, StreamOrigin};
use crate::worker::{Config, Store, Worker};

#[derive(Debug, Clone)]
pub struct MemoryStream {
    name: Arc<str>,
    retention: Duration,
    state: Arc<Mutex<Log>>,
    changed: watch::Sender<()>,
}

impl MemoryStream {
    #[must_use]
    pub fn new(name: impl Into<Arc<str>>, retention: PositiveDuration) -> Self { Self { name: name.into(), retention: retention.get(), state: Arc::default(), changed: watch::Sender::new(()) } }

    #[must_use]
    pub fn append(&self, record: Record) -> String {
        let id = Uuid::now_v7();
        self.change(|log, now| {
            let at = Timestamp::now();
            let position = log.head;
            log.head += 1;
            log.entries.insert(position, Arc::new(Entry { id: id.to_string(), record, at, created: now }));
        });
        self.changed.send_replace(());
        id.to_string()
    }

    #[must_use]
    pub fn worker(&self, group: String, from: InitialPosition, config: Config) -> Worker {
        let reader = Consumer { stream: self.clone(), group, owner: Uuid::now_v7(), from };
        Worker::spawn(Store::Stream { reader, changed: self.changed.subscribe() }, Channel::Stream, config)
    }

    #[must_use]
    pub fn dead(&self, limit: NonZero<u16>) -> Vec<DeadLetter> { self.change(|log, _| log.dead.iter().take(NonZero::<usize>::from(limit).get()).map(|(_, letter)| letter.clone()).collect()) }

    pub fn seek(&self, group: &str, target: InitialPosition) -> Result<bool, Fault> {
        let moved = self.change(|log, now| -> Result<bool, Fault> {
            let position = log.position(target)?;
            match log.readers.get_mut(group) {
                Some(reader) if reader.available(now) => {
                    *reader = Reader { position, dropped: reader.dropped, ..Reader::default() };
                    Ok(true)
                }
                Some(_) | None => Ok(false),
            }
        })?;
        moved.then(|| self.changed.send_replace(()));
        Ok(moved)
    }

    #[must_use]
    pub fn delete_group(&self, group: &str) -> bool {
        self.change(|log, now| match log.readers.get(group) {
            Some(reader) if reader.available(now) => log.readers.remove(group).is_some(),
            Some(_) | None => false,
        })
    }

    #[must_use]
    pub fn observe(&self) -> Snapshot {
        let at = Timestamp::now();
        let readers = self.change(|log, now| {
            log.readers
                .iter()
                .map(|(group, reader)| observation::Reader {
                    stream: self.name.to_string(),
                    group: group.clone(),
                    position: reader.position,
                    lag: log.head.saturating_sub(reader.position).max(0).cast_unsigned(),
                    dropped: reader.dropped,
                    held: !reader.available(now),
                })
                .collect()
        });
        Snapshot { at, queues: Vec::new(), readers, outboxes: Vec::new() }
    }

    fn change<T>(&self, operation: impl FnOnce(&mut Log, Instant) -> T) -> T {
        let mut log = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        while log.entries.first_key_value().is_some_and(|(_, entry)| now.duration_since(entry.created) >= self.retention) {
            drop(log.entries.pop_first());
        }
        while log.dead.front().is_some_and(|(created, _)| now.duration_since(*created) >= self.retention) {
            drop(log.dead.pop_front());
        }
        operation(&mut log, now)
    }
}

#[derive(Debug)]
pub(crate) struct Consumer {
    stream: MemoryStream,
    group: String,
    owner: Uuid,
    from: InitialPosition,
}

impl Consumer {
    pub(crate) fn run(&self, request: Request, wall: Timestamp) -> Result<Answered, Fault> {
        let answer = self.stream.change(|log, now| match request {
            Request::Lease { count: _, duration, attempts } => self.lease(log, now, wall, duration, attempts.get()),
            Request::Renew { at, leases, duration } => Ok(Answered::Renewed {
                at,
                statuses: leases
                    .into_iter()
                    .map(|lease| {
                        let status = match log.readers.get_mut(&self.group).filter(|reader| reader.holds(self.owner, &lease, now)).and_then(|reader| reader.held.as_mut()) {
                            Some(held) => {
                                held.until = now + duration;
                                Status::Applied
                            }
                            None => Status::Lost,
                        };
                        (lease, status)
                    })
                    .collect(),
            }),
            Request::Settle { settlements } => Ok(Answered::Settled(
                settlements
                    .into_iter()
                    .map(|settlement| {
                        let status = match log.readers.get_mut(&self.group).filter(|reader| reader.holds(self.owner, &settlement.lease, now)) {
                            Some(reader) => {
                                let terminal = match settlement.next {
                                    Next::Retry(delay) => {
                                        reader.retry_at = Some(now + delay);
                                        false
                                    }
                                    Next::Release => {
                                        reader.attempt = reader.attempt.saturating_sub(1);
                                        false
                                    }
                                    Next::Dead(cause) => {
                                        if let Some(held) = reader.held.take() {
                                            log.dead.push_back((now, held.entry.failed(settlement.lease.clone(), wall, cause, &self.group, reader.position)));
                                        }
                                        true
                                    }
                                    Next::Done => true,
                                };
                                reader.advance(u32::from(terminal));
                                Status::Applied
                            }
                            None => Status::Lost,
                        };
                        (settlement, status)
                    })
                    .collect(),
            )),
            Request::Release => {
                log.readers.get_mut(&self.group).filter(|reader| reader.held.as_ref().is_some_and(|held| held.owner == self.owner)).into_iter().for_each(|reader| reader.held = None);
                Ok(Answered::Released)
            }
            Request::Fire { .. } => Err(Fault::StreamOperation { operation: "schedule queue jobs" }),
        })?;
        matches!(answer, Answered::Released | Answered::Settled(_)).then(|| self.stream.changed.send_replace(()));
        Ok(answer)
    }

    fn lease(&self, log: &mut Log, now: Instant, wall: Timestamp, duration: Duration, attempts: u32) -> Result<Answered, Fault> {
        let from = match log.readers.get(&self.group) {
            Some(reader) => reader.position,
            None => log.position(self.from)?,
        };
        let reader = log.readers.entry(self.group.clone()).or_insert_with(|| Reader { position: from, ..Reader::default() });
        let empty = |again| Answered::Leased { envelopes: Vec::new(), again, deadline: None };
        if let Some(until) = reader.held.as_ref().map(|held| held.until).filter(|&at| at > now) {
            return Ok(empty(Some(until)));
        }
        reader.held = None;
        let next = log.entries.range(reader.position..).next().map_or(reader.position.max(log.head), |(&position, _)| position);
        reader.skip_to(next);
        if let Some(again) = reader.retry_at.filter(|&at| at > now) {
            return Ok(empty(Some(again)));
        }
        reader.retry_at = None;
        let entries = log.entries.range(reader.position..);
        for (&position, entry) in entries {
            reader.skip_to(position);
            let attempt = NonZero::<u32>::new(reader.attempt.max(1)).unwrap_or(NonZero::<u32>::MIN);
            let lease = Lease { id: key(&entry.id, &self.group).to_string(), delivery: Uuid::now_v7().to_string(), attempt };
            if reader.attempt >= attempts {
                log.dead.push_back((now, entry.failed(lease, wall, DeadCause::Attempts, &self.group, position)));
                reader.advance(1);
            } else {
                reader.attempt += 1;
                let lease = Lease { attempt: NonZero::<u32>::new(reader.attempt).unwrap_or(NonZero::<u32>::MIN), ..lease };
                let until = now + duration;
                let envelope = Envelope { lease: lease.clone(), enqueued: entry.at, position: Some(position), headers: entry.record.headers.clone(), payload: entry.record.payload.clone() };
                reader.held = Some(Claim { owner: self.owner, lease, until, entry: Arc::clone(entry) });
                return Ok(Answered::Leased { envelopes: vec![envelope], again: None, deadline: Some(until) });
            }
        }
        reader.skip_to(reader.position.max(log.head));
        Ok(empty(None))
    }
}

#[derive(Debug, Default)]
struct Log {
    entries: BTreeMap<i64, Arc<Entry>>,
    readers: BTreeMap<String, Reader>,
    dead: VecDeque<(Instant, DeadLetter)>,
    head: i64,
}

impl Log {
    fn position(&self, target: InitialPosition) -> Result<i64, Fault> {
        match target {
            InitialPosition::Start => Ok(self.entries.first_key_value().map_or(self.head, |(&position, _)| position)),
            InitialPosition::End => Ok(self.head),
            InitialPosition::At(position) => i64::try_from(position).map_err(|_| Fault::Position { position }),
        }
    }
}

#[derive(Debug)]
struct Entry {
    id: String,
    record: Record,
    at: Timestamp,
    created: Instant,
}

impl Entry {
    fn failed(&self, lease: Lease, finished: Timestamp, cause: DeadCause, group: &str, position: i64) -> DeadLetter {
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

#[derive(Debug)]
struct Claim {
    owner: Uuid,
    lease: Lease,
    until: Instant,
    entry: Arc<Entry>,
}

#[derive(Debug, Default)]
struct Reader {
    position: i64,
    attempt: u32,
    dropped: u64,
    held: Option<Claim>,
    retry_at: Option<Instant>,
}

impl Reader {
    fn available(&self, now: Instant) -> bool { self.held.as_ref().is_none_or(|held| held.until <= now) }

    fn holds(&self, owner: Uuid, lease: &Lease, now: Instant) -> bool { self.held.as_ref().is_some_and(|held| held.owner == owner && held.lease == *lease && held.until > now) }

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
        self.held = None;
        self.retry_at = self.retry_at.filter(|_| count == 0);
    }
}
