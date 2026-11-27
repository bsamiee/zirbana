use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use jiff::Timestamp;
use serde_json::value::RawValue;

use crate::decisions::{Envelope, Leases, Message, Next, Open, Outcome, Poll, Reason, Retry, Shutdown, Step, left, next};

#[derive(Debug)]
pub struct Memory {
    retry: Retry,
    issued: u64,
    queued: BTreeMap<String, Queued>,
    keys: BTreeMap<String, String>,
    leases: Leases,
    dead: Vec<Envelope>,
}

#[derive(Debug)]
struct Queued {
    key: Option<String>,
    enqueued: Timestamp,
    headers: BTreeMap<String, String>,
    payload: Box<RawValue>,
    read: u32,
    visible: (Timestamp, Duration),
}

impl Memory {
    #[must_use]
    pub const fn new(open: &Open) -> Self {
        let Open { source: _, timeout, retry } = *open;
        Self { retry, issued: 0, queued: BTreeMap::new(), keys: BTreeMap::new(), leases: Leases::new(timeout), dead: Vec::new() }
    }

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

    pub fn poll(&mut self, now: Timestamp, lease: bool) -> Option<Poll> {
        if let Some(cancel) = self.leases.timed_out(now) {
            return Some(cancel);
        }
        let released = match self.leases.stop(now) {
            Step::Answer(answer) => return answer,
            Step::Release(id, _) => Some(id),
            Step::Lease => None,
        };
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
            self.complete(&work.id, &work.delivery, Outcome::Retry { delay: None }, now);
        }
    }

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

    pub fn shutdown(&mut self, asked: Shutdown, now: Timestamp) { self.leases.shutdown(asked, now); }

    pub(crate) fn due(&self, now: Timestamp) -> Option<Duration> {
        let waiting = self.queued.iter().filter(|(id, _)| !self.leases.holds(id));
        let visible = waiting.filter_map(|(_, queued)| left(now, queued.visible.0, queued.visible.1));
        iter::chain(self.leases.due(now), visible).min()
    }

    #[must_use]
    pub const fn dead(&self) -> &[Envelope] { self.dead.as_slice() }
}
