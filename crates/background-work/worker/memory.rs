use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem};
use std::collections::btree_map::OccupiedEntry;
use std::collections::{BTreeMap, BTreeSet};

use jiff::{RoundMode, Timestamp, TimestampRound, Unit};
use serde_json::value::{RawValue, to_raw_value};
use tokio::time::Instant;

use crate::decisions::{Cause, LEASE, Next, Settlement, Status, key};
use crate::messages::{Attempts, Call, Envelope, Lease, PositiveDuration, Reply, Send, Waited};
use crate::{Operation, OperationKind, WorkerError};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
enum Phase {
    Pending { deadline: Option<Instant> },
    Completed(Reply),
}

#[derive(Debug)]
struct Op {
    kind: OperationKind,
    name: String,
    phase: Phase,
}

#[derive(Debug)]
enum State {
    Waiting { visible: Instant, delivery: Option<(String, Instant)> },
    Finished { cause: Option<Cause> },
}

#[derive(Debug)]
struct Job {
    issued: u64,
    key: Option<String>,
    enqueued: Timestamp,
    headers: BTreeMap<String, String>,
    payload: Box<RawValue>,
    attempt: u32,
    state: State,
    ops: Vec<Op>,
    replayed: usize,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Memory {
    attempts: Attempts,
    retention: Duration,
    issued: u64,
    jobs: BTreeMap<String, Job>,
    visible: BTreeMap<(Instant, u64), String>,
    finished: BTreeMap<(Instant, u64), String>,
    keys: BTreeMap<String, String>,
    events: BTreeMap<String, (Instant, Box<RawValue>)>,
    fired: BTreeSet<(String, Timestamp)>,
}

impl Memory {
    // --- [OPEN]

    pub(crate) const fn new(attempts: Attempts, retention: PositiveDuration) -> Self {
        Self {
            attempts,
            retention: retention.get(),
            issued: 0,
            jobs: BTreeMap::new(),
            visible: BTreeMap::new(),
            finished: BTreeMap::new(),
            keys: BTreeMap::new(),
            events: BTreeMap::new(),
            fired: BTreeSet::new(),
        }
    }

    // --- [SENDS]

    pub(crate) fn send(&mut self, send: Send, now: Instant, wall: Timestamp) -> String {
        let Send { payload, key, delay, headers } = send;
        if let Some(held) = key.as_ref().and_then(|key| self.keys.get(key)) {
            return held.clone();
        }
        let id = self.issue();
        if let Some(named) = &key {
            self.keys.insert(named.clone(), id.clone());
        }
        let visible = now + delay.map_or(Duration::ZERO, PositiveDuration::get);
        self.visible.insert((visible, self.issued), id.clone());
        #[expect(clippy::expect_used, reason = "Truncation to a microsecond moves no instant past the range of a timestamp")]
        let enqueued = wall.round(TimestampRound::new().smallest(Unit::Microsecond).mode(RoundMode::Trunc)).expect("an instant truncated to its microsecond");
        let job = Job { issued: self.issued, key, enqueued, headers, payload, attempt: 0, state: State::Waiting { visible, delivery: None }, ops: Vec::new(), replayed: 0 };
        self.jobs.insert(id.clone(), job);
        id
    }

    pub(crate) fn fire(&mut self, expression: &str, slot: Timestamp, now: Instant, wall: Timestamp) {
        self.fired.retain(|(_, at)| at.duration_since(slot).as_hours() > -24);
        if self.fired.insert((expression.to_owned(), slot)) {
            #[expect(clippy::expect_used, reason = "A timestamp serializes as JSON text for every value")]
            let payload = to_raw_value(&slot).expect("a timestamp written as JSON text");
            self.send(Send { payload, key: None, delay: None, headers: BTreeMap::new() }, now, wall);
        }
    }

    // --- [LEASES]

    pub(crate) fn lease(&mut self, count: NonZero<u16>, now: Instant) -> (Vec<Envelope>, Option<Instant>) {
        self.sweep(now);
        let mut leased = Vec::new();
        while leased.len() < usize::from(count.get()) {
            let Some(id) = self.visible.first_entry().filter(|first| first.key().0 <= now).map(OccupiedEntry::remove) else { break };
            let delivery = self.issue();
            let Some(job) = self.jobs.get_mut(&id) else { continue };
            job.attempt += 1;
            job.replayed = 0;
            let Some(attempt) = NonZero::new(job.attempt).filter(|attempt| attempt.get() <= self.attempts.get()) else {
                self.finish(&id, Some(Cause::Attempts), now);
                continue;
            };
            job.state = State::Waiting { visible: now + LEASE, delivery: Some((delivery.clone(), now + LEASE)) };
            self.visible.insert((now + LEASE, job.issued), id.clone());
            let lease = Lease { id, delivery, attempt };
            leased.push(Envelope { lease, enqueued: job.enqueued, headers: job.headers.clone(), payload: job.payload.clone() });
        }
        let again = self.visible.first_key_value().map(|((at, _), _)| *at);
        (leased, again)
    }

    pub(crate) fn renew(&mut self, leases: Vec<Lease>, now: Instant) -> Vec<(Lease, Status)> {
        let renewed = |memory: &mut Self, lease: &Lease| {
            let job = memory.held(lease, now)?;
            let issued = job.issued;
            let State::Waiting { visible, delivery: Some((_, until)) } = &mut job.state else { return None };
            let moved = (*visible, now + LEASE);
            (*visible, *until) = (moved.1, moved.1);
            memory.visible.remove(&(moved.0, issued));
            memory.visible.insert((moved.1, issued), lease.id.clone());
            Some(())
        };
        leases.into_iter().map(|lease| (renewed(self, &lease).map_or(Status::Lost, |()| Status::Applied), lease)).map(|(status, lease)| (lease, status)).collect()
    }

    pub(crate) fn settle(&mut self, settlements: Vec<Settlement>, now: Instant) -> Vec<(Settlement, Status)> {
        let settled = |memory: &mut Self, end: &Settlement| {
            let job = memory.held(&end.lease, now)?;
            let unread = job.ops.len() > job.replayed;
            let next = match end.next {
                Next::Done if unread => Next::Dead(Cause::Diverged),
                other @ (Next::Done | Next::Retry(_) | Next::Dead(_)) => other,
            };
            match next {
                Next::Retry(wait) => memory.wake(&end.lease.id, now + wait),
                Next::Done => memory.finish(&end.lease.id, None, now),
                Next::Dead(cause) => memory.finish(&end.lease.id, Some(cause), now),
            }
            Some(())
        };
        settlements.into_iter().map(|end| (settled(self, &end).map_or(Status::Lost, |()| Status::Applied), end)).map(|(status, end)| (end, status)).collect()
    }

    // --- [JOURNAL]

    pub(crate) fn journal(&mut self, call: Call, now: Instant) -> Result<Reply, WorkerError> {
        match call {
            Call::Emit { queue: _, name, payload } => Ok(Reply::Emit(self.emit(name, payload, now))),
            Call::Key { id, name } => Ok(Reply::Key(key(&id, &name))),
            Call::Step { id, delivery, name, result } => self.recorded(&id, &delivery, OperationKind::Step, &name, now, |op| match (op, result) {
                (Some(Phase::Completed(reply)), _) => Err(reply),
                (Some(Phase::Pending { deadline: _ }) | None, Some(result)) => Err(Reply::Step { result: Some(result) }),
                (Some(Phase::Pending { deadline: _ }) | None, None) => Ok(None),
            }),
            Call::Sleep { id, delivery, duration } => self.recorded(&id, &delivery, OperationKind::Sleep, "sleep", now, |op| {
                let deadline = match op {
                    Some(Phase::Completed(reply)) => return Err(reply),
                    Some(Phase::Pending { deadline }) => deadline.unwrap_or(now),
                    None => now + duration.get(),
                };
                if deadline <= now { Err(Reply::Sleep(true)) } else { Ok(Some(deadline)) }
            }),
            Call::Wait { id, delivery, name, timeout } => {
                let event = self.events.get(&name).map(|(at, payload)| (*at, payload.clone()));
                self.recorded(&id, &delivery, OperationKind::Wait, &name, now, |op| {
                    let deadline = match op {
                        Some(Phase::Completed(reply)) => return Err(reply),
                        Some(Phase::Pending { deadline }) => deadline.unwrap_or(now),
                        None => now + timeout.get(),
                    };
                    match event {
                        Some((at, payload)) if at <= deadline => Err(Reply::Wait(Some(Waited::Event(payload)))),
                        Some(_) | None if deadline <= now => Err(Reply::Wait(Some(Waited::Timeout))),
                        Some(_) | None => Ok(Some(deadline)),
                    }
                })
            }
        }
    }

    fn recorded(
        &mut self,
        id: &str,
        delivery: &str,
        kind: OperationKind,
        name: &str,
        now: Instant,
        decide: impl FnOnce(Option<Phase>) -> Result<Option<Instant>, Reply>,
    ) -> Result<Reply, WorkerError> {
        let lease = Lease { id: id.to_owned(), delivery: delivery.to_owned(), attempt: NonZero::<u32>::MIN };
        let Some(job) = self.held(&lease, now) else { return Err(WorkerError::Unheld { id: lease.id, delivery: lease.delivery }) };
        let at = job.replayed;
        if let Some(op) = job.ops.get(at).filter(|op| op.kind != kind || op.name != name) {
            return Err(WorkerError::Diverged { id: lease.id, recorded: Operation { kind: op.kind, name: op.name.clone() }, met: Operation { kind, name: name.to_owned() } });
        }
        let phase = job.ops.get_mut(at).map(|op| mem::replace(&mut op.phase, Phase::Pending { deadline: None }));
        let (phase, answer, due) = match decide(phase) {
            Err(reply) => (Phase::Completed(reply.clone()), reply, None),
            Ok(deadline) => {
                let pending = match kind {
                    OperationKind::Step => Reply::Step { result: None },
                    OperationKind::Sleep => Reply::Sleep(false),
                    OperationKind::Wait => Reply::Wait(None),
                };
                (Phase::Pending { deadline }, pending, deadline)
            }
        };
        job.replayed += usize::from(matches!(phase, Phase::Completed(_)));
        job.attempt -= u32::from(due.is_some());
        let op = Op { kind, name: name.to_owned(), phase };
        match job.ops.get_mut(at) {
            Some(held) => *held = op,
            None => job.ops.push(op),
        }
        if let Some(until) = due {
            self.wake(id, until);
        }
        Ok(answer)
    }

    fn emit(&mut self, name: String, payload: Box<RawValue>, now: Instant) -> usize {
        let waiting = self.jobs.iter().filter(|(_, job)| {
            let suspended = matches!(job.state, State::Waiting { visible: _, delivery: None });
            suspended && job.ops.iter().any(|op| op.kind == OperationKind::Wait && op.name == name && matches!(op.phase, Phase::Pending { deadline: _ }))
        });
        let woken = waiting.map(|(id, _)| id.clone()).collect::<Vec<_>>();
        for id in &woken {
            self.wake(id, now);
        }
        self.events.entry(name).or_insert((now, payload));
        woken.len()
    }

    // --- [READ]

    pub(crate) fn dead(&mut self, now: Instant) -> Vec<Envelope> {
        self.sweep(now);
        let dead = self.finished.values().filter_map(|id| self.jobs.get(id).map(|job| (id, job)));
        let enveloped = dead.filter_map(|(id, job)| match job.state {
            State::Finished { cause: Some(cause) } => {
                let headers = iter::chain(job.headers.clone(), [("dead".to_owned(), cause.to_string())]).collect();
                let attempt = NonZero::new(job.attempt)?;
                Some(Envelope { lease: Lease { id: id.clone(), delivery: String::new(), attempt }, enqueued: job.enqueued, headers, payload: job.payload.clone() })
            }
            State::Finished { cause: None } | State::Waiting { visible: _, delivery: _ } => None,
        });
        enveloped.collect()
    }

    // --- [TRANSITIONS]

    fn issue(&mut self) -> String {
        self.issued += 1;
        self.issued.to_string()
    }

    fn held(&mut self, lease: &Lease, now: Instant) -> Option<&mut Job> {
        self.jobs.get_mut(&lease.id).filter(|job| matches!(&job.state, State::Waiting { visible: _, delivery: Some((held, until)) } if *held == lease.delivery && *until > now))
    }

    fn wake(&mut self, id: &str, at: Instant) {
        let Some(job) = self.jobs.get_mut(id) else { return };
        if let State::Waiting { visible, delivery: _ } = job.state {
            self.visible.remove(&(visible, job.issued));
        }
        job.state = State::Waiting { visible: at, delivery: None };
        self.visible.insert((at, job.issued), id.to_owned());
    }

    fn finish(&mut self, id: &str, cause: Option<Cause>, now: Instant) {
        let Some(job) = self.jobs.get_mut(id) else { return };
        if let State::Waiting { visible, delivery: _ } = job.state {
            self.visible.remove(&(visible, job.issued));
        }
        job.state = State::Finished { cause };
        if let Some(key) = job.key.take() {
            self.keys.remove(&key);
        }
        self.finished.insert((now, job.issued), id.to_owned());
    }

    fn sweep(&mut self, now: Instant) {
        let Some(horizon) = now.checked_sub(self.retention) else { return };
        let kept = self.finished.split_off(&(horizon, u64::MAX));
        self.events.retain(|_, (at, _)| *at >= horizon);
        let gone = mem::replace(&mut self.finished, kept);
        for id in gone.into_values() {
            self.jobs.remove(&id);
        }
    }
}
