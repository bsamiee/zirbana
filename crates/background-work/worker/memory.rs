use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem};
use std::collections::btree_map::{Entry, OccupiedEntry};
use std::collections::{BTreeMap, BTreeSet};

use jiff::{RoundMode, Timestamp, TimestampRound, Unit};
use serde_json::value::{RawValue, to_raw_value};
use tokio::time::Instant;

use crate::decisions::{Cause, LEASE, Next, Settlement, Status, key};
use crate::messages::{Attempts, Call, Envelope, Lease, PositiveDuration, Reply, Send, Waited};
use crate::{Operation, OperationKind, WorkerError};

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

impl State {
    const fn visible(&self) -> Option<Instant> {
        match self {
            Self::Waiting { visible, delivery: _ } => Some(*visible),
            Self::Finished { cause: _ } => None,
        }
    }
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
    fired: Option<Timestamp>,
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
            fired: None,
        }
    }

    // --- [SENDS]

    pub(crate) fn send(&mut self, send: Send, now: Instant, wall: Timestamp) -> String {
        let Send { payload, key, delay, headers } = send;
        match key.as_ref().and_then(|named| self.keys.get(named)) {
            Some(held) => held.clone(),
            None => {
                let id = self.issue();
                self.keys.extend(key.iter().map(|named| (named.clone(), id.clone())));
                let visible = now + delay.map_or(Duration::ZERO, PositiveDuration::get);
                self.visible.insert((visible, self.issued), id.clone());
                #[expect(clippy::expect_used, reason = "Truncation to a microsecond moves no instant past the range of a timestamp")]
                let enqueued = wall.round(TimestampRound::new().smallest(Unit::Microsecond).mode(RoundMode::Trunc)).expect("an instant truncated to its microsecond");
                let job = Job { issued: self.issued, key, enqueued, headers, payload, attempt: 0, state: State::Waiting { visible, delivery: None }, ops: Vec::new(), replayed: 0 };
                self.jobs.insert(id.clone(), job);
                id
            }
        }
    }

    pub(crate) fn fire(&mut self, slot: Timestamp, now: Instant, wall: Timestamp) {
        drop(self.fired.is_none_or(|fired| fired < slot).then(|| {
            self.fired = Some(slot);
            #[expect(clippy::expect_used, reason = "A timestamp serializes as JSON text for every value")]
            let payload = to_raw_value(&slot).expect("a timestamp written as JSON text");
            self.send(Send { payload, key: None, delay: None, headers: BTreeMap::new() }, now, wall)
        }));
    }

    // --- [LEASES]

    pub(crate) fn lease(&mut self, count: NonZero<u16>, now: Instant) -> (Vec<Envelope>, Option<Instant>) {
        self.sweep(now);
        let leased = iter::from_fn(|| {
            let id = self.visible.first_entry().filter(|first| first.key().0 <= now).map(OccupiedEntry::remove)?;
            let delivery = self.issue();
            let next = self.jobs.get_mut(&id).map(|job| {
                job.attempt += 1;
                job.replayed = 0;
                (NonZero::new(job.attempt).filter(|attempt| attempt.get() <= self.attempts.get()), job)
            });
            Some(match next {
                None => None,
                Some((None, _)) => {
                    self.finish(&id, Some(Cause::Attempts), now);
                    None
                }
                Some((Some(attempt), job)) => {
                    let until = now + LEASE;
                    job.state = State::Waiting { visible: until, delivery: Some((delivery.clone(), until)) };
                    self.visible.insert((until, job.issued), id.clone());
                    let lease = Lease { id, delivery, attempt };
                    Some(Envelope { lease, enqueued: job.enqueued, headers: job.headers.clone(), payload: job.payload.clone() })
                }
            })
        })
        .flatten()
        .take(NonZero::<usize>::from(count).get())
        .collect();
        let again = self.visible.first_key_value().map(|((at, _), _)| *at);
        (leased, again)
    }

    pub(crate) fn renew(&mut self, leases: Vec<Lease>, now: Instant) -> Vec<(Lease, Status)> {
        let renewed = |memory: &mut Self, lease: &Lease| {
            let job = memory.held(lease, now)?;
            let issued = job.issued;
            match &mut job.state {
                State::Waiting { visible, delivery: Some((_, until)) } => {
                    let previous = mem::replace(visible, now + LEASE);
                    *until = *visible;
                    let renewed = *visible;
                    memory.visible.remove(&(previous, issued));
                    memory.visible.insert((renewed, issued), lease.id.clone());
                    Some(())
                }
                State::Waiting { visible: _, delivery: None } | State::Finished { cause: _ } => None,
            }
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
            Call::Step { id, delivery, name, result } => self.recorded(&id, &delivery, OperationKind::Step, &name, now, |_| match result {
                Some(result) => Err(Reply::Step { result: Some(result) }),
                None => Ok(None),
            }),
            Call::Sleep { id, delivery, duration } => self.recorded(&id, &delivery, OperationKind::Sleep, "sleep", now, |pending| {
                let deadline = pending.unwrap_or_else(|| now + duration.get());
                if deadline <= now { Err(Reply::Sleep(true)) } else { Ok(Some(deadline)) }
            }),
            Call::Wait { id, delivery, name, timeout } => {
                let event = self.events.get(&name).cloned();
                self.recorded(&id, &delivery, OperationKind::Wait, &name, now, |pending| {
                    let deadline = pending.unwrap_or_else(|| now + timeout.get());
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
        decide: impl FnOnce(Option<Instant>) -> Result<Option<Instant>, Reply>,
    ) -> Result<Reply, WorkerError> {
        let lease = Lease { id: id.to_owned(), delivery: delivery.to_owned(), attempt: NonZero::<u32>::MIN };
        let job = self.held(&lease, now).ok_or_else(|| WorkerError::Unheld { id: lease.id, delivery: lease.delivery })?;
        let at = job.replayed;
        let recorded = match job.ops.get_mut(at) {
            Some(op) if op.kind != kind || op.name != name =>
                Err(WorkerError::Diverged { id: id.to_owned(), recorded: Operation { kind: op.kind, name: op.name.clone() }, met: Operation { kind, name: name.to_owned() } }),
            Some(op) => Ok(Some(mem::replace(&mut op.phase, Phase::Pending { deadline: None }))),
            None => Ok(None),
        }?;
        let decided = match recorded {
            Some(Phase::Completed(reply)) => Err(reply),
            Some(Phase::Pending { deadline }) => decide(Some(deadline.unwrap_or(now))),
            None => decide(None),
        };
        let (phase, answer, due) = match decided {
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
        due.into_iter().for_each(|until| self.wake(id, until));
        Ok(answer)
    }

    fn emit(&mut self, name: String, payload: Box<RawValue>, now: Instant) -> usize {
        match self.events.entry(name) {
            Entry::Occupied(_) => 0,
            Entry::Vacant(entry) => {
                let event = entry.key();
                let waiting = self.jobs.iter().filter(|(_, job)| {
                    let suspended = matches!(job.state, State::Waiting { visible: _, delivery: None });
                    suspended && job.ops.iter().any(|op| op.kind == OperationKind::Wait && &op.name == event && matches!(op.phase, Phase::Pending { deadline: _ }))
                });
                let woken = waiting.map(|(id, _)| id.clone()).collect::<Vec<_>>();
                entry.insert((now, payload));
                woken.iter().for_each(|id| self.wake(id, now));
                woken.len()
            }
        }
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
        self.jobs.get_mut(id).into_iter().for_each(|job| {
            job.state.visible().into_iter().for_each(|previous| drop(self.visible.remove(&(previous, job.issued))));
            job.state = State::Waiting { visible: at, delivery: None };
            self.visible.insert((at, job.issued), id.to_owned());
        });
    }

    fn finish(&mut self, id: &str, cause: Option<Cause>, now: Instant) {
        self.jobs.get_mut(id).into_iter().for_each(|job| {
            job.state.visible().into_iter().for_each(|previous| drop(self.visible.remove(&(previous, job.issued))));
            job.state = State::Finished { cause };
            job.key.take().into_iter().for_each(|key| drop(self.keys.remove(&key)));
            self.finished.insert((now, job.issued), id.to_owned());
        });
    }

    fn sweep(&mut self, now: Instant) {
        now.checked_sub(self.retention).into_iter().for_each(|horizon| {
            let kept = self.finished.split_off(&(horizon, u64::MAX));
            let awaited = self
                .jobs
                .values()
                .filter(|job| matches!(job.state, State::Waiting { visible: _, delivery: _ }))
                .flat_map(|job| &job.ops)
                .filter(|op| op.kind == OperationKind::Wait && matches!(op.phase, Phase::Pending { deadline: _ }))
                .map(|op| op.name.as_str())
                .collect::<BTreeSet<_>>();
            self.events.retain(|name, (at, _)| *at >= horizon || awaited.contains(name.as_str()));
            mem::replace(&mut self.finished, kept).into_values().for_each(|id| drop(self.jobs.remove(&id)));
        });
    }
}
