//! The memory store: a queue with no store behind it, for tests and for a program with no backend, under the promises of every queue but durability.
//!
//! Each call takes the clock as the value its caller passes, and nothing here reads a clock or starts a task.

use core::num::NonZero;
use core::ops::Bound;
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
    issued: u64 = 0,
    queued: BTreeMap<String, Queued> = BTreeMap::new(),
    keys: BTreeMap<String, String> = BTreeMap::new(),
    dead: Vec<Envelope> = Vec::new(),
    stopping: Option<Stopping> = None,
}

/// A message waiting or running, by the id the queue issued it.
#[derive(Debug)]
struct Queued {
    /// The count of sends that issued its id, which orders due work as it was sent.
    sent: u64,
    key: Option<String>,
    enqueued: Timestamp,
    headers: BTreeMap<String, String>,
    payload: Box<RawValue>,
    read: Option<NonZero<u32>>,
    state: State,
}

/// Whether a message waits to be visible or runs under a handler.
#[derive(Debug, Clone, Copy)]
enum State {
    /// Visible once `length` has passed from `from`.
    Waiting { from: Timestamp, length: Duration },
    /// Handed out at `since`, its lease renewed while its handler runs.
    Running { since: Timestamp },
}

/// Where a shutdown stands once it starts.
#[derive(Debug, Clone, Copy)]
enum Stopping {
    /// Running work has `grace` from `began` to finish.
    Grace { began: Timestamp, grace: Duration },
    /// A poll returned the shutdown, and no poll returns anything again.
    Ended,
}

impl Memory {
    /// An empty queue whose worker states `retry` and `timeout`.
    #[must_use]
    pub const fn new(retry: Retry, timeout: Option<Duration>) -> Self { Self { retry, timeout, .. } }

    /// Enqueues `message` at `now` and returns its id, or the id of the waiting or running message that holds its key.
    pub fn send(&mut self, message: Message, now: Timestamp) -> String {
        let Message { payload, key, delay, headers } = message;
        if let Some(id) = key.as_ref().and_then(|key| self.keys.get(key)) {
            return id.clone();
        }
        self.issued += 1;
        let id = self.issued.to_string();
        if let Some(key) = &key {
            self.keys.insert(key.clone(), id.clone());
        }
        let state = State::Waiting { from: now, length: delay.unwrap_or_default() };
        self.queued.insert(id.clone(), Queued { sent: self.issued, key, enqueued: now, headers, payload, read: None, state });
        id
    }

    /// What a binding receives at `now`, nothing while none is due.
    ///
    /// A cancel of work whose `timeout` ended comes first, then under shutdown what its order returns, else visible work in the order of send,
    /// where work a read carries past its attempts goes to the dead place and the next due work is handed out in its stead.
    pub fn poll(&mut self, now: Timestamp) -> Option<Poll> {
        // The one comparison of a timeout, a delay, and a lease: `length` has passed from `from`
        let passed = |from: Timestamp, length: Duration| {
            let elapsed = now.duration_since(from);
            !elapsed.is_negative() && elapsed.unsigned_abs() >= length
        };
        let lapsed = self.timeout.and_then(|timeout| {
            self.queued.iter_mut().find_map(|(id, queued)| match queued.state {
                State::Running { since } if passed(since, timeout) => Some((id, queued, since, timeout)),
                State::Running { since: _ } | State::Waiting { from: _, length: _ } => None,
            })
        });
        if let Some((id, queued, since, timeout)) = lapsed {
            queued.state = State::Waiting { from: since, length: renewals(Some(timeout)).next_back().unwrap_or_default().saturating_add(LEASE) };
            return Some(Poll::Cancel { id: id.clone(), reason: Reason::Timeout });
        }
        match self.stopping {
            None => {}
            Some(Stopping::Ended) => return None,
            Some(Stopping::Grace { began, grace }) => {
                let first = self.queued.iter_mut().find(|(_, queued)| matches!(queued.state, State::Running { since: _ }));
                let elapsed = now.duration_since(began).max(SignedDuration::ZERO).unsigned_abs();
                let result = shutdown(grace, elapsed, first.as_ref().map(|&(id, _)| id.clone())).next();
                let released = State::Waiting { from: now, length: Duration::ZERO };
                match (&result, first) {
                    (Some(Poll::Cancel { id: _, reason: _ }), Some((_, queued))) => queued.state = released,
                    (Some(Poll::Shutdown), _) => self.stopping = Some(Stopping::Ended),
                    (Some(Poll::Work(_) | Poll::Cancel { id: _, reason: _ }) | None, _) => {}
                }
                return result;
            }
        }
        loop {
            let ready = self.queued.iter_mut().filter(|(_, queued)| matches!(queued.state, State::Waiting { from, length } if passed(from, length)));
            let (id, due) = ready.min_by_key(|(_, queued)| queued.sent)?;
            let spent = due.read.is_some_and(|read| read >= self.retry.attempts);
            let attempt = due.read.map_or(NonZero::<u32>::MIN, |read| read.saturating_add(1));
            (due.read, due.state) = (Some(attempt), State::Running { since: now });
            if spent {
                // Decision 390: the read counts, and work it carries past its attempts reaches no handler, ended as a retry with none left
                let id = id.clone();
                self.complete(&id, attempt, Outcome::Retry { delay: None }, now);
                continue;
            }
            let Queued { sent: _, key: _, enqueued, headers, payload, read: _, state: _ } = due;
            return Some(Poll::Work(Envelope { id: id.clone(), attempt, enqueued: *enqueued, headers: headers.clone(), payload: payload.clone() }));
        }
    }

    /// Ends the work of `id` at `attempt` by `outcome` at `now` as `next` decides.
    ///
    /// Changes nothing unless `attempt` is still the newest read of `id`.
    pub fn complete(&mut self, id: &str, attempt: NonZero<u32>, outcome: Outcome, now: Timestamp) {
        let mut cursor = self.queued.lower_bound_mut(Bound::Included(id));
        let Some((_, queued)) = cursor.peek_next().filter(|(held, queued)| held.as_str() == id && queued.read == Some(attempt)) else {
            return;
        };
        let ended = match next(&self.retry, attempt, outcome) {
            Next::Delayed(length) => {
                queued.state = State::Waiting { from: now, length };
                return;
            }
            ended @ (Next::Removed | Next::Dead) => ended,
        };
        if let Some((held, Queued { sent: _, key, enqueued, headers, payload, read: _, state: _ })) = cursor.remove_next() {
            if let Some(key) = key {
                self.keys.remove(&key);
            }
            if ended == Next::Dead {
                self.dead.push(Envelope { id: held, attempt, enqueued, headers, payload });
            }
        }
    }

    /// Starts a shutdown at `now` whose running work has `grace` to finish, after which no poll hands out work, unless one started before.
    pub fn shutdown(&mut self, grace: Duration, now: Timestamp) { self.stopping.get_or_insert(Stopping::Grace { began: now, grace }); }

    /// The work of the dead place, each envelope at the attempt it died on.
    pub fn dead(&self) -> impl Iterator<Item = &Envelope> { self.dead.iter() }
}
