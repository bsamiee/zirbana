use core::iter;
use core::num::NonZero;
use core::ops::Bound;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use serde_json::value::RawValue;

use crate::decisions::{Cause, Leases, Lessor, Next, Step, next};
use crate::error::WorkerError;
use crate::messages::{Envelope, Message, Open, Outcome, Poll, Queue, Reason, Retry, Shutdown, Source, Time};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
struct Job {
    issued: u64,
    key: Option<String>,
    enqueued: Timestamp,
    headers: BTreeMap<String, String>,
    payload: Box<RawValue>,
    read: u32,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct Memory {
    retry: Retry,
    issued: u64,
    jobs: BTreeMap<String, Job>,
    visible: BTreeMap<(Timestamp, u64), String>,
    keys: BTreeMap<String, String>,
    leases: Leases,
    dead: BTreeMap<(Timestamp, u64), Envelope>,
}

impl Memory {
    // --- [OPEN]

    pub fn new(open: &Open) -> Result<Self, WorkerError> {
        let Open { source: Source::Queue(Queue::Memory), timeout, retry } = *open else { return Err(WorkerError::Opened { store: open.source.store() }) };
        let (jobs, visible, keys, dead) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
        Ok(Self { retry, issued: 0, jobs, visible, keys, leases: Leases::new(timeout.map(Time::get), Lessor::Core), dead })
    }

    // --- [WORK]

    pub fn send(&mut self, message: Message, now: Timestamp) -> String {
        let Message { payload, key, delay, headers } = message;
        if let Some(held) = key.as_ref().and_then(|key| self.keys.get(key)) {
            return held.clone();
        }
        self.issued += 1;
        let (issued, id) = (self.issued, self.issued.to_string());
        if let Some(key) = &key {
            self.keys.insert(key.clone(), id.clone());
        }
        self.visible.insert((visible(now, delay.map_or(Duration::ZERO, Time::get)), issued), id.clone());
        let enqueued = Timestamp::UNIX_EPOCH + SignedDuration::from_micros(now.as_microsecond());
        self.jobs.insert(id.clone(), Job { issued, key, enqueued, headers, payload, read: 0 });
        id
    }

    pub fn poll(&mut self, now: Timestamp, lease: bool) -> Option<Poll> {
        if let Some(cancel) = self.leases.timed_out(now) {
            return Some(cancel);
        }
        let released = match self.leases.stop(now) {
            Step::Answer(answer) => return answer,
            Step::Release { id, delivery } => {
                self.leases.take(&id, &delivery);
                Some(id)
            }
            Step::Lease => None,
        };
        let jobs = &self.jobs;
        self.visible.extend(self.leases.lapsed(now).chain(released.clone()).filter_map(|id| Some(((now, jobs.get(&id)?.issued), id))));
        if let Some(id) = released {
            return Some(Poll::Cancel { id, reason: Reason::Shutdown });
        }
        if !lease {
            return None;
        }
        loop {
            let id = self.visible.first_entry().filter(|first| first.key().0 <= now)?.remove();
            let Some(job) = self.jobs.get_mut(&id) else { continue };
            let attempt = NonZero::<u32>::MIN.saturating_add(job.read);
            job.read = attempt.get();
            self.issued += 1;
            let delivery = self.issued.to_string();
            if attempt.get() > self.retry.attempts.get() {
                self.ended(&id, delivery, attempt, Next::Dead(Cause::Attempts), now);
                continue;
            }
            let Job { issued: _, key: _, enqueued, headers, payload, read: _ } = job;
            let work = Envelope { id, delivery, attempt, enqueued: *enqueued, headers: headers.clone(), payload: payload.clone() };
            self.leases.hand(work.id.clone(), work.delivery.clone(), attempt, now);
            break Some(Poll::Work(work));
        }
    }

    pub fn complete(&mut self, id: &str, delivery: &str, outcome: Outcome, now: Timestamp) {
        let Some(lease) = self.leases.take(id, delivery) else { return };
        let decided = if self.leases.lapsed_by(&lease, now) { Next::Delayed(Duration::ZERO) } else { next(&self.retry, lease.attempt, outcome) };
        self.ended(id, lease.delivery, lease.attempt, decided, now);
    }

    pub fn shutdown(&mut self, asked: Shutdown, now: Timestamp) { self.leases.shutdown(asked, now); }

    fn ended(&mut self, id: &str, delivery: String, attempt: NonZero<u32>, decided: Next, now: Timestamp) {
        let cause = match decided {
            Next::Delayed(wait) => {
                self.visible.extend(self.jobs.get(id).map(|job| ((visible(now, wait), job.issued), id.to_owned())));
                return;
            }
            Next::Removed => None,
            Next::Dead(cause) => Some(cause),
        };
        let Some((id, Job { issued, key, enqueued, mut headers, payload, read: _ })) = self.jobs.remove_entry(id) else { return };
        if let Some(key) = key {
            self.keys.remove(&key);
        }
        self.dead = self.dead.split_off(&expired(now));
        if let Some(cause) = cause {
            headers.insert("dead".to_owned(), cause.to_string());
            self.dead.insert((now, issued), Envelope { id, delivery, attempt, enqueued, headers, payload });
        }
    }

    // --- [READ]

    pub(crate) fn due(&self, now: Timestamp) -> Option<Duration> {
        let first = self.visible.first_key_value().map(|((at, _), _)| at.duration_since(now)).filter(SignedDuration::is_positive).map(SignedDuration::unsigned_abs);
        iter::chain(self.leases.due(now), first).min()
    }

    pub fn dead(&self, now: Timestamp) -> impl Iterator<Item = &Envelope> { self.dead.range((Bound::Excluded(expired(now)), Bound::Unbounded)).map(|(_, envelope)| envelope) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "A saturating add of a length with no calendar unit fails for no input")]
fn visible(now: Timestamp, wait: Duration) -> Timestamp { now.saturating_add(wait).expect("a length with no calendar unit") }

#[expect(clippy::expect_used, reason = "A saturating subtraction of a length with no calendar unit fails for no input")]
fn expired(now: Timestamp) -> (Timestamp, u64) {
    const RETENTION: Duration = Duration::from_hours(7 * 24);
    (now.saturating_sub(RETENTION).expect("a length with no calendar unit"), u64::MAX)
}
