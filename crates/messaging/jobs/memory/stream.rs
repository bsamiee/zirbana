use core::num::NonZero;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use tokio::time::Instant;
use uuid::Uuid;

use super::{MemoryQueue, QueueState};
use crate::duration::PositiveDuration;
use crate::job::{DeadLetter, InitialPosition, NewJob, StreamOrigin};
use crate::statistics::{ConsumerGroup, Snapshot};
use crate::worker::{Worker, WorkerConfig};
use crate::workflow::idempotency_key;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MemoryStream {
    name: Arc<str>,
    retention: PositiveDuration,
    log: Arc<Mutex<Log>>,
}

#[derive(Debug, Default)]
struct Log {
    records: VecDeque<Record>,
    groups: BTreeMap<String, MemoryQueue>,
    next_position: i64,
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
        let origin = StreamOrigin { group: group.to_owned(), position: self.position };
        queue.insert(idempotency_key(&self.id, group).to_string(), self.job.clone(), Some(origin), self.at, self.created);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MemoryStream {
    #[must_use]
    pub fn new(name: impl Into<Arc<str>>, retention: PositiveDuration) -> Self { Self { name: name.into(), retention, log: Arc::default() } }

    #[must_use]
    pub fn append(&self, job: NewJob) -> String {
        let id = Uuid::now_v7().to_string();
        self.change(|log| {
            let record = Record { position: log.next_position, id: id.clone(), job: NewJob { delay: None, ..job }, at: Timestamp::now(), created: Instant::now() };
            log.next_position += 1;
            log.groups.iter().for_each(|(name, group)| {
                group.change(|queue| record.feed(name, queue));
                group.changed.send_replace(());
            });
            log.records.push_back(record);
        });
        id
    }

    #[must_use]
    pub fn worker(&self, group: String, from: InitialPosition, config: WorkerConfig) -> Worker {
        self.change(|log| {
            let queue = log.groups.get(&group).cloned().unwrap_or_else(|| {
                let queue = MemoryQueue::new(self.retention);
                queue.change(|held| log.replay(&group, from, held));
                log.groups.insert(group, queue.clone());
                queue
            });
            queue.worker(config)
        })
    }

    #[must_use]
    pub fn dead_letters(&self, limit: NonZero<u16>) -> Vec<DeadLetter> {
        let mut letters = self.change(|log| log.groups.values().flat_map(|group| group.dead_letters(limit)).collect::<Vec<_>>());
        letters.sort_by_key(|letter| letter.finished);
        letters.truncate(NonZero::<usize>::from(limit).get());
        letters
    }

    #[must_use]
    pub fn seek(&self, name: &str, target: InitialPosition) -> bool {
        self.change(|log| {
            let Some(group) = log.groups.get(name).filter(|group| !group.is_leased()) else { return false };
            group.change(|queue| {
                *queue = QueueState { dropped: queue.dropped, ..QueueState::new(self.retention) };
                log.replay(name, target, queue);
            });
            group.changed.send_replace(());
            true
        })
    }

    #[must_use]
    pub fn delete_group(&self, name: &str) -> bool { self.change(|log| log.groups.get(name).is_some_and(|group| !group.is_leased()) && log.groups.remove(name).is_some()) }

    #[must_use]
    pub fn statistics(&self) -> Snapshot {
        let consumer_groups = self.change(|log| {
            let group = |(name, queue): (&String, &MemoryQueue)| {
                let (waiting, dropped) = queue.change(|held| (held.statistics(Instant::now()), held.dropped));
                let first = queue.change(|held| held.jobs.values().filter(|job| job.state.visible().is_some()).filter_map(|job| Some(job.origin.as_ref()?.position)).min());
                let lag = waiting.ready + waiting.delayed + waiting.leased + waiting.suspended;
                ConsumerGroup { stream: self.name.to_string(), name: name.clone(), position: first.unwrap_or(log.next_position), lag, dropped, leased: waiting.leased }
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
    fn replay(&self, group: &str, from: InitialPosition, queue: &mut QueueState) {
        let first = match from {
            InitialPosition::Start => 0,
            InitialPosition::End => self.next_position,
            InitialPosition::At(position) => i64::try_from(position).unwrap_or(i64::MAX),
        };
        self.records.iter().filter(|record| record.position >= first).for_each(|record| record.feed(group, queue));
    }
}

impl MemoryQueue {
    fn is_leased(&self) -> bool { self.statistics().queues.iter().any(|queue| queue.leased > 0) }
}
