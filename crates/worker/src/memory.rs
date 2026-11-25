//! The memory store: a queue with no store behind it, for tests and for a program with no backend, under the promises of every queue but durability.
//!
//! Each call takes the clock as the value its caller passes, and nothing here reads a clock or starts a task; its leases are the ledger
//! both stores share, and it is the server of their deadlines.

use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use jiff::Timestamp;
use serde_json::value::RawValue;

use crate::decisions::{Envelope, Leases, Message, Next, Open, Outcome, Poll, Reason, Retry, Shutdown, Step, left, next};

/// A queue held in memory, every message of it lost with it.
#[derive(Debug)]
pub struct Memory {
    retry: Retry,
    /// Ids and delivery tokens issued, each the text of this count at its issue.
    issued: u64,
    /// Each message waiting or running by its id, so text names a message only as the queue issued it.
    queued: BTreeMap<String, Queued>,
    keys: BTreeMap<String, String>,
    leases: Leases,
    dead: Vec<Envelope>,
}

/// A message waiting or running.
#[derive(Debug)]
struct Queued {
    key: Option<String>,
    enqueued: Timestamp,
    headers: BTreeMap<String, String>,
    payload: Box<RawValue>,
    read: u32,
    /// Visible once the wait has passed from its instant while no lease holds it, never where that passes the last instant.
    visible: (Timestamp, Duration),
}

impl Memory {
    /// An empty queue of the worker `open` opens on the memory store, under the `timeout` and `retry` it states.
    ///
    /// Its source is the caller's to have matched, since a store reads none of a memory queue's link.
    #[must_use]
    pub const fn new(open: &Open) -> Self {
        let Open { source: _, timeout, retry } = *open;
        Self { retry, issued: 0, queued: BTreeMap::new(), keys: BTreeMap::new(), leases: Leases::new(timeout), dead: Vec::new() }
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
        self.queued.insert(id.clone(), Queued { key, enqueued: now, headers, payload, read: 0, visible: (now, delay.unwrap_or_default()) });
        id
    }

    /// What a binding receives at `now`, nothing while none is due, work only where it may `lease`, as it may while a handler of it is free.
    ///
    /// A cancel of work whose `timeout` ended comes first, then under shutdown what its order returns, else visible work in no order promised,
    /// where work a read carries past its attempts goes to the dead place and the next due work is handed out in its stead (decisions 305
    /// and 390).
    pub fn poll(&mut self, now: Timestamp, lease: bool) -> Option<Poll> {
        if let Some(cancel) = self.leases.timed_out(now) {
            return Some(cancel);
        }
        let released = match self.leases.stop(now) {
            Step::Answer(answer) => return answer,
            Step::Release(id, _) => Some(id),
            Step::Lease => None,
        };
        // A lease that lapsed or that a shutdown released leaves its message visible at once
        for id in self.leases.lapsed(now).chain(released.clone()) {
            if let Some(visible) = self.queued.get_mut(&id) {
                visible.visible = (now, Duration::ZERO);
            }
        }
        if let Some(id) = released {
            return Some(Poll::Cancel { id, reason: Reason::Shutdown });
        }
        if !lease {
            return None;
        }
        loop {
            let (id, due) = self.queued.iter_mut().find(|(id, due)| !self.leases.holds(id) && due.visible.0.checked_add(due.visible.1).is_ok_and(|at| at <= now))?;
            let attempt = NonZero::<u32>::MIN.saturating_add(due.read);
            due.read = attempt.get();
            self.issued += 1;
            let delivery = self.issued.to_string();
            let Queued { key: _, enqueued, headers, payload, read: _, visible: _ } = due;
            let work = Envelope { id: id.clone(), delivery: delivery.clone(), attempt, enqueued: *enqueued, headers: headers.clone(), payload: payload.clone() };
            self.leases.hand(work.id.clone(), delivery, attempt, now);
            if attempt <= self.retry.attempts {
                break Some(Poll::Work(work));
            }
            // Decision 390: the read counts, and work it carries past its attempts reaches no handler, ended as a retry with none left
            self.complete(&work.id, &work.delivery, Outcome::Retry { delay: None }, now);
        }
    }

    /// Ends the work of `id` under `delivery` by `outcome` at `now` as `next` decides.
    ///
    /// Changes nothing unless `delivery` is the token of the lease that holds the message of the text `id` this queue issued, and that lease
    /// has not lapsed by `now`, where the work is visible again from its lapse (decision 563).
    pub fn complete(&mut self, id: &str, delivery: &str, outcome: Outcome, now: Timestamp) {
        let Some(lease) = self.leases.take(id, delivery) else { return };
        let Entry::Occupied(mut entry) = self.queued.entry(id.to_owned()) else { return };
        let ended = match (self.leases.lapsed_by(&lease, now), next(&self.retry, lease.attempt, outcome)) {
            (true, Next::Removed | Next::Delayed(_) | Next::Dead(_)) => {
                entry.get_mut().visible = (now, Duration::ZERO);
                return;
            }
            (false, Next::Delayed(wait)) => {
                entry.get_mut().visible = (now, wait);
                return;
            }
            (false, ended @ (Next::Removed | Next::Dead(_))) => ended,
        };
        let (held, Queued { key, enqueued, mut headers, payload, read: _, visible: _ }) = entry.remove_entry();
        if let Some(key) = key {
            self.keys.remove(&key);
        }
        if let Next::Dead(cause) = ended {
            headers.insert("dead".to_owned(), cause.to_string());
            self.dead.push(Envelope { id: held, delivery: lease.delivery, attempt: lease.attempt, enqueued, headers, payload });
        }
    }

    /// Starts at `now` the shutdown `asked` states, whose running work has its grace to finish, after which no poll hands out work, unless
    /// one started before.
    pub fn shutdown(&mut self, asked: Shutdown, now: Timestamp) { self.leases.shutdown(asked, now); }

    /// How long from `now` until a poll answers otherwise than it does at `now`: a lease's deadline, or a message no lease holds growing
    /// visible.
    pub(crate) fn due(&self, now: Timestamp) -> Option<Duration> {
        let waiting = self.queued.iter().filter(|(id, _)| !self.leases.holds(id));
        let visible = waiting.filter_map(|(_, queued)| left(now, queued.visible.0, queued.visible.1));
        iter::chain(self.leases.due(now), visible).min()
    }

    /// The work of the dead place, each envelope at the attempt it died on.
    #[must_use]
    pub const fn dead(&self) -> &[Envelope] { self.dead.as_slice() }
}
