//! The memory store: a queue with no store behind it, for tests and for a program with no backend, under the promises of every queue but durability.
//!
//! Each call takes the clock as the value its caller passes, and nothing here reads a clock or starts a task.

use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use jiff::{SignedDuration, Timestamp};
use serde_json::value::RawValue;

use crate::decisions::{Envelope, LEASE, Message, Next, Open, Outcome, Poll, Reason, Retry, Shutdown, next, renewals, shutdown};

/// A queue held in memory, every message of it lost with it.
#[derive(Debug)]
pub struct Memory {
    retry: Retry,
    timeout: Option<Duration>,
    /// Sends that issued an id, each id the text of this count at its send.
    issued: u64,
    /// Each message waiting or running by its id, so text names a message only as the queue issued it.
    queued: BTreeMap<String, Queued>,
    keys: BTreeMap<String, String>,
    dead: Vec<Envelope>,
    stopping: Option<Stopping>,
}

/// A message waiting or running.
#[derive(Debug)]
struct Queued {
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
    /// Visible once `wait` has passed from `from`.
    Waiting { from: Timestamp, wait: Duration },
    /// Handed out at `since`, its lease renewed while its handler runs.
    Running { since: Timestamp },
}

/// Where a shutdown stands once it starts.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Stopping {
    /// Running work has `grace` from `began` to finish.
    Grace { began: Timestamp, grace: Duration },
    /// A poll returned the shutdown, and no poll returns anything again.
    Ended,
}

impl Memory {
    /// An empty queue of the worker `open` opens on the memory store, under the `timeout` and `retry` it states.
    ///
    /// Its source is the caller's to have matched, since a store reads none of a memory queue's link.
    #[must_use]
    pub const fn new(open: &Open) -> Self {
        let Open { source: _, timeout, retry } = *open;
        Self { retry, timeout, issued: 0, queued: BTreeMap::new(), keys: BTreeMap::new(), dead: Vec::new(), stopping: None }
    }

    /// Enqueues `message` at `now` and returns its id, or the id of the waiting or running message that holds its key.
    pub fn send(&mut self, message: Message, now: Timestamp) -> String {
        let Message { payload, key, delay, headers } = message;
        if let Some(held) = key.as_ref().and_then(|key| self.keys.get(key)) {
            return held.clone();
        }
        self.issued += 1;
        let id = self.issued.to_string();
        if let Some(key) = &key {
            self.keys.insert(key.clone(), id.clone());
        }
        let state = State::Waiting { from: now, wait: delay.unwrap_or_default() };
        self.queued.insert(id.clone(), Queued { key, enqueued: now, headers, payload, read: None, state });
        id
    }

    /// What a binding receives at `now`, nothing while none is due.
    ///
    /// A cancel of work whose `timeout` ended comes first, then under shutdown what its order returns, else visible work in no order promised,
    /// where work a read carries past its attempts goes to the dead place and the next due work is handed out in its stead.
    pub fn poll(&mut self, now: Timestamp) -> Option<Poll> {
        // The one comparison of a timeout, a delay, and a lease: `wait` has passed from `from`, and a wait past the last instant never does
        let passed = |from: Timestamp, wait: Duration| from.checked_add(wait).is_ok_and(|due| due <= now);
        if let Some(timeout) = self.timeout
            && let Some((id, queued, since)) = self.queued.iter_mut().find_map(|(id, queued)| match queued.state {
                State::Running { since } if passed(since, timeout) => Some((id, queued, since)),
                State::Running { since: _ } | State::Waiting { from: _, wait: _ } => None,
            })
        {
            queued.state = State::Waiting { from: since, wait: renewals(Some(timeout)).next_back().unwrap_or_default().saturating_add(LEASE) };
            return Some(Poll::Cancel { id: id.clone(), reason: Reason::Timeout });
        }
        match self.stopping {
            None => {}
            Some(Stopping::Ended) => return None,
            Some(Stopping::Grace { began, grace }) => {
                let running = self.queued.iter_mut().find(|(_, held)| matches!(held.state, State::Running { since: _ }));
                let elapsed = now.duration_since(began).max(SignedDuration::ZERO).unsigned_abs();
                let result = shutdown(grace, elapsed, running.as_ref().map(|(id, _)| (*id).clone())).next();
                let released = State::Waiting { from: now, wait: Duration::ZERO };
                match (&result, running) {
                    (Some(Poll::Cancel { id: _, reason: _ }), Some((_, held))) => held.state = released,
                    (Some(Poll::Shutdown), _) => self.stopping = Some(Stopping::Ended),
                    (Some(Poll::Work(_) | Poll::Cancel { id: _, reason: _ }) | None, _) => {}
                }
                return result;
            }
        }
        loop {
            let (id, due) = self.queued.iter_mut().find(|(_, due)| matches!(due.state, State::Waiting { from, wait } if passed(from, wait)))?;
            let attempt = due.read.map_or(NonZero::<u32>::MIN, |read| read.saturating_add(1));
            (due.read, due.state) = (Some(attempt), State::Running { since: now });
            if attempt > self.retry.attempts {
                // Decision 390: the read counts, and work it carries past its attempts reaches no handler, ended as a retry with none left
                let spent = id.clone();
                self.complete(&spent, attempt, Outcome::Retry { delay: None }, now);
                continue;
            }
            let Queued { key: _, enqueued, headers, payload, read: _, state: _ } = due;
            break Some(Poll::Work(Envelope { id: id.clone(), delivery: attempt.to_string(), attempt, enqueued: *enqueued, headers: headers.clone(), payload: payload.clone() }));
        }
    }

    /// Ends the work of `id` at `attempt` by `outcome` at `now` as `next` decides.
    ///
    /// Changes nothing unless `id` is the text this queue issued for a message whose newest read is `attempt`.
    pub fn complete(&mut self, id: &str, attempt: NonZero<u32>, outcome: Outcome, now: Timestamp) {
        let Entry::Occupied(mut entry) = self.queued.entry(id.to_owned()) else { return };
        if entry.get().read != Some(attempt) {
            return;
        }
        let ended = match next(&self.retry, attempt, outcome) {
            Next::Delayed(wait) => {
                entry.get_mut().state = State::Waiting { from: now, wait };
                return;
            }
            ended @ (Next::Removed | Next::Dead(_)) => ended,
        };
        let (held, Queued { key, enqueued, mut headers, payload, read: _, state: _ }) = entry.remove_entry();
        if let Some(key) = key {
            self.keys.remove(&key);
        }
        if let Next::Dead(cause) = ended {
            headers.insert("dead".to_owned(), cause.to_string());
            self.dead.push(Envelope { id: held, delivery: attempt.to_string(), attempt, enqueued, headers, payload });
        }
    }

    /// Starts at `now` the shutdown `asked` states, whose running work has its grace to finish, after which no poll hands out work, unless
    /// one started before.
    pub fn shutdown(&mut self, asked: Shutdown, now: Timestamp) { self.stopping.get_or_insert(Stopping::Grace { began: now, grace: asked.grace }); }

    /// The work of the dead place, each envelope at the attempt it died on.
    #[must_use]
    pub const fn dead(&self) -> &[Envelope] { self.dead.as_slice() }
}
