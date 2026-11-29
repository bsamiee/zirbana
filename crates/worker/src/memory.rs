use core::num::NonZero;
use core::ops::Bound;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{RoundMode, SignedDuration, Timestamp, TimestampRound, Unit};
use serde_json::value::{RawValue, to_raw_value};

use crate::decisions::{Cause, Next};
use crate::messages::{Attempts, Envelope, Message, Time};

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
pub(crate) struct Memory {
    attempts: Attempts,
    issued: u64,
    jobs: BTreeMap<String, Job>,
    visible: BTreeMap<(Timestamp, u64), String>,
    keys: BTreeMap<String, String>,
    dead: BTreeMap<(Timestamp, u64), Envelope>,
}

impl Memory {
    // --- [OPEN]

    pub(crate) const fn new(attempts: Attempts) -> Self { Self { attempts, issued: 0, jobs: BTreeMap::new(), visible: BTreeMap::new(), keys: BTreeMap::new(), dead: BTreeMap::new() } }

    // --- [WORK]

    pub(crate) fn send(&mut self, message: Message, now: Timestamp) -> String {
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
        #[expect(clippy::expect_used, reason = "Truncation to a microsecond moves no instant past the range of a timestamp")]
        let enqueued = now.round(TimestampRound::new().smallest(Unit::Microsecond).mode(RoundMode::Trunc)).expect("an instant truncated to its microsecond");
        self.jobs.insert(id.clone(), Job { issued, key, enqueued, headers, payload, read: 0 });
        id
    }

    pub(crate) fn fire(&mut self, due: Timestamp, now: Timestamp) -> String {
        #[expect(clippy::expect_used, reason = "A timestamp serializes as JSON text for every value")]
        let payload = to_raw_value(&due).expect("a timestamp written as JSON text");
        self.send(Message { payload, key: None, delay: None, headers: BTreeMap::new() }, now)
    }

    pub(crate) fn lease(&mut self, now: Timestamp) -> Option<Envelope> {
        loop {
            let id = self.visible.first_entry().filter(|first| first.key().0 <= now)?.remove();
            self.issued += 1;
            let delivery = self.issued.to_string();
            #[expect(clippy::expect_used, reason = "An id grows visible only while its job waits, and a job ends only once its lease leaves it")]
            let job = self.jobs.get_mut(&id).expect("a job for each visible id");
            let attempt = NonZero::<u32>::MIN.saturating_add(job.read);
            job.read = attempt.get();
            if attempt.get() > self.attempts.get() {
                self.ended(&id, delivery, attempt, Next::Dead(Cause::Attempts), now);
                continue;
            }
            let Job { issued: _, key: _, enqueued, headers, payload, read: _ } = job;
            break Some(Envelope { id, delivery, attempt, enqueued: *enqueued, headers: headers.clone(), payload: payload.clone() });
        }
    }

    pub(crate) fn ended(&mut self, id: &str, delivery: String, attempt: NonZero<u32>, decided: Next, now: Timestamp) {
        let cause = match decided {
            Next::Delayed(wait) => {
                #[expect(clippy::expect_used, reason = "A lease the core still holds names a job that waits")]
                let job = self.jobs.get(id).expect("a job for each held lease");
                self.visible.insert((visible(now, wait), job.issued), id.to_owned());
                return;
            }
            Next::Removed => None,
            Next::Dead(cause) => Some(cause),
        };
        #[expect(clippy::expect_used, reason = "A lease the core still holds names a job that waits")]
        let (id, Job { issued, key, enqueued, mut headers, payload, read: _ }) = self.jobs.remove_entry(id).expect("a job for each held lease");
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

    pub(crate) fn ready(&self, now: Timestamp) -> Option<Duration> { self.visible.first_key_value().map(|((at, _), _)| at.duration_since(now).max(SignedDuration::ZERO).unsigned_abs()) }

    pub(crate) fn dead(&self, now: Timestamp) -> impl Iterator<Item = &Envelope> { self.dead.range((Bound::Excluded(expired(now)), Bound::Unbounded)).map(|(_, envelope)| envelope) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "A saturating add of a length with no calendar unit fails for no input")]
fn visible(now: Timestamp, wait: Duration) -> Timestamp { now.saturating_add(wait).expect("a length with no calendar unit") }

#[expect(clippy::expect_used, reason = "A saturating subtraction of a length with no calendar unit fails for no input")]
fn expired(now: Timestamp) -> (Timestamp, u64) {
    const RETENTION: Duration = Duration::from_hours(7 * 24);
    (now.saturating_sub(RETENTION).expect("a length with no calendar unit"), u64::MAX)
}
