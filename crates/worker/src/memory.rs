//! The memory store: a queue with no store behind it, for tests and for a program with no backend, under the promises of every queue but durability.
//!
//! Each call takes the clock as the value its caller passes, and nothing here reads a clock or starts a task.

use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use serde_json::value::RawValue;

use crate::decisions::{Envelope, LEASE, Message, Next, Outcome, Poll, Reason, Retry, next, renewals, shutdown};

/// A queue held in memory, every message of it lost with it.
#[derive(Debug)]
pub struct Memory {
    retry: Retry,
    timeout: Option<Duration>,
    issued: u64,
    queued: BTreeMap<String, Queued>,
    keys: BTreeMap<String, String>,
    dead: Vec<Envelope>,
    stopping: Option<(Timestamp, Duration)>,
}

/// A message waiting or running, by the id the queue issued it.
#[derive(Debug)]
struct Queued {
    key: Option<String>,
    enqueued: Timestamp,
    payload: Box<RawValue>,
    read: Option<NonZero<u32>>,
    state: State,
}

/// Whether a message waits to be visible or runs under a handler.
#[derive(Debug)]
enum State {
    /// Visible once `length` has passed from `from`.
    Waiting { from: Timestamp, length: Duration },
    /// Handed out at `since`, its lease renewed while its handler runs.
    Running { since: Timestamp },
}

impl Memory {
    /// An empty queue whose worker states `retry` and `timeout`.
    #[must_use]
    pub const fn new(retry: Retry, timeout: Option<Duration>) -> Self { Self { retry, timeout, issued: 0, queued: BTreeMap::new(), keys: BTreeMap::new(), dead: Vec::new(), stopping: None } }

    /// Enqueues `message` at `now` and returns its id, or the id of the waiting or running message that holds its key.
    pub fn send(&mut self, message: Message, now: Timestamp) -> String {
        let Message { payload, key, delay } = message;
        if let Some(id) = key.as_ref().and_then(|key| self.keys.get(key)) {
            return id.clone();
        }
        self.issued += 1;
        let id = self.issued.to_string();
        if let Some(key) = &key {
            self.keys.insert(key.clone(), id.clone());
        }
        self.queued.insert(id.clone(), Queued { key, enqueued: now, payload, read: None, state: State::Waiting { from: now, length: delay.unwrap_or_default() } });
        id
    }

    /// What a binding receives at `now`: a cancel of work whose `timeout` ended, then under shutdown what its order returns, else visible work, and nothing while none is due.
    pub fn poll(&mut self, now: Timestamp) -> Option<Poll<String>> {
        // The one comparison of a timeout, a delay, and a lease: `length` has passed from `from`
        let passed = |from: Timestamp, length: Duration| {
            let elapsed = now.duration_since(from);
            !elapsed.is_negative() && elapsed.unsigned_abs() >= length
        };
        if let Some(timeout) = self.timeout
            && let Some((id, queued)) = self.queued.iter_mut().find(|(_, queued)| matches!(queued.state, State::Running { since } if passed(since, timeout)))
            && let State::Running { since } = queued.state
        {
            queued.state = State::Waiting { from: since, length: renewals(Some(timeout)).last().unwrap_or_default().saturating_add(LEASE) };
            return Some(Poll::Cancel { id: id.clone(), reason: Reason::Timeout });
        }
        if let Some((began, grace)) = self.stopping {
            let running = self.queued.iter().filter(|(_, queued)| matches!(queued.state, State::Running { since: _ })).map(|(id, _)| id.clone());
            let result = shutdown(grace, now.duration_since(began).max(SignedDuration::ZERO).unsigned_abs(), running).next();
            if let Some(Poll::Cancel { id, reason: _ }) = &result
                && let Some(queued) = self.queued.get_mut(id)
            {
                queued.state = State::Waiting { from: now, length: Duration::ZERO };
            }
            return result;
        }
        let (id, queued) = self.queued.iter_mut().find(|(_, queued)| matches!(queued.state, State::Waiting { from, length } if passed(from, length)))?;
        let attempt = queued.read.map_or(NonZero::<u32>::MIN, |read| read.saturating_add(1));
        (queued.read, queued.state) = (Some(attempt), State::Running { since: now });
        Some(Poll::Work(Envelope { id: id.clone(), attempt, enqueued: queued.enqueued, headers: BTreeMap::new(), payload: queued.payload.clone() }))
    }

    /// Ends the work of `id` at `attempt` by `outcome` at `now` as `next` decides, where `attempt` is still its newest read, and changes nothing otherwise.
    pub fn complete(&mut self, id: &str, attempt: NonZero<u32>, outcome: Outcome, now: Timestamp) {
        let Some(queued) = self.queued.get_mut(id).filter(|queued| queued.read == Some(attempt)) else {
            return;
        };
        let dead = match next(&self.retry, attempt, outcome) {
            Next::Delayed(length) => {
                queued.state = State::Waiting { from: now, length };
                return;
            }
            Next::Removed => false,
            Next::Dead => true,
        };
        if let Some((id, Queued { key, enqueued, payload, read: _, state: _ })) = self.queued.remove_entry(id) {
            if let Some(key) = key {
                self.keys.remove(&key);
            }
            self.dead.extend(dead.then(|| Envelope { id, attempt, enqueued, headers: BTreeMap::new(), payload }));
        }
    }

    /// Starts a shutdown at `now` whose running work has `grace` to finish, after which no poll hands out work.
    pub const fn shutdown(&mut self, grace: Duration, now: Timestamp) { self.stopping = Some((now, grace)); }

    /// The work of the dead place, each envelope at the attempt it died on.
    pub fn dead(&self) -> impl Iterator<Item = &Envelope> { self.dead.iter() }
}
