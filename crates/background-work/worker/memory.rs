pub(crate) mod stream;

use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde_json::value::{RawValue, to_raw_value};
use tokio::time::Instant;

use crate::error::{Fault, Operation, OperationKind};
use crate::leases::{Next, Settlement, Status, key};
use crate::protocol::{Attempts, Call, DeadCause, DeadFilter, DeadLetter, Envelope, JobStatus, Lease, PositiveDuration, Replay, Reply, Send, Waited};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
enum Phase {
    Pending { deadline: Option<Instant> },
    Completed(Reply),
}

#[derive(Debug)]
struct Op {
    operation: Operation,
    phase: Phase,
}

#[derive(Debug)]
enum State {
    Waiting { visible: Instant, delivery: Option<String> },
    Finished { at: Instant, status: JobStatus },
}

impl State {
    const fn visible(&self) -> Option<Instant> {
        match self {
            Self::Waiting { visible, delivery: _ } => Some(*visible),
            Self::Finished { .. } => None,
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
    leased_version: Option<String>,
    journal_version: Option<String>,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Memory {
    retention: Duration,
    issued: u64,
    jobs: BTreeMap<String, Job>,
    visible: BTreeMap<(Instant, u64), String>,
    finished: BTreeMap<(Instant, u64), String>,
    keys: BTreeMap<String, String>,
    events: BTreeMap<String, (Instant, Box<RawValue>)>,
    versions: BTreeMap<String, u64>,
    fired: Option<Timestamp>,
    paused: bool,
}

impl Memory {
    // --- [OPEN]

    pub(crate) const fn new(retention: PositiveDuration) -> Self {
        Self {
            retention: retention.get(),
            issued: 0,
            jobs: BTreeMap::new(),
            visible: BTreeMap::new(),
            finished: BTreeMap::new(),
            keys: BTreeMap::new(),
            events: BTreeMap::new(),
            versions: BTreeMap::new(),
            fired: None,
            paused: false,
        }
    }

    // --- [SENDS]

    pub(crate) fn send(&mut self, send: Send, now: Instant, wall: Timestamp) -> String {
        self.sweep(now);
        let Send { payload, key, delay, headers } = send;
        match key.as_ref().and_then(|named| self.keys.get(named)) {
            Some(held) => held.clone(),
            None => {
                let id = self.issue();
                self.keys.extend(key.iter().map(|named| (named.clone(), id.clone())));
                let visible = now + delay.map_or(Duration::ZERO, PositiveDuration::get);
                self.visible.insert((visible, self.issued), id.clone());
                let enqueued = Timestamp::new(wall.as_second(), wall.subsec_microsecond() * 1_000).unwrap_or(wall);
                let job = Job {
                    issued: self.issued,
                    key,
                    enqueued,
                    headers,
                    payload,
                    attempt: 0,
                    state: State::Waiting { visible, delivery: None },
                    ops: Vec::new(),
                    replayed: 0,
                    leased_version: None,
                    journal_version: None,
                };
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

    pub(crate) fn lease(&mut self, count: NonZero<u16>, now: Instant, wall: Timestamp, duration: Duration, attempts: Attempts, version: Option<&str>) -> (Vec<Envelope>, Option<Instant>) {
        self.sweep(now);
        if self.paused {
            return (Vec::new(), None);
        }
        let latest = version.is_some_and(|named| self.versions.get(named).is_none_or(|first| self.versions.values().all(|active| active <= first)));
        let compatible = |job: &Job| latest || job.journal_version.as_deref().is_none_or(|journal| Some(journal) == version);
        let leased = iter::from_fn(|| {
            let (at, id) = self.visible.range(..=(now, u64::MAX)).find(|(_, id)| self.jobs.get(id.as_str()).is_some_and(compatible)).map(|(&at, id)| (at, id.clone()))?;
            self.visible.remove(&at);
            let delivery = self.issue();
            let next = self.jobs.get_mut(&id).map(|job| {
                let available = job.attempt < attempts.get();
                job.attempt += u32::from(available);
                job.replayed = 0;
                job.leased_version = version.map(str::to_owned);
                job.journal_version = job.journal_version.take().and(job.leased_version.clone());
                (NonZero::new(job.attempt).filter(|_| available), job)
            });
            Some(match next {
                None => None,
                Some((None, _)) => {
                    self.finish(&id, JobStatus::Failed { at: wall, cause: DeadCause::Attempts }, now);
                    None
                }
                Some((Some(attempt), job)) => {
                    let until = now + duration;
                    job.state = State::Waiting { visible: until, delivery: Some(delivery.clone()) };
                    self.visible.insert((until, job.issued), id.clone());
                    let lease = Lease { id, delivery, attempt };
                    Some(Envelope { lease, enqueued: job.enqueued, position: None, headers: job.headers.clone(), payload: job.payload.clone() })
                }
            })
        })
        .flatten()
        .take(NonZero::<usize>::from(count).get())
        .collect::<Vec<_>>();
        version.filter(|_| !leased.is_empty()).into_iter().for_each(|named| {
            self.versions.entry(named.to_owned()).or_insert(self.issued);
        });
        let again = self.visible.iter().find(|(_, id)| self.jobs.get(id.as_str()).is_some_and(compatible)).map(|((at, _), _)| *at);
        (leased, again)
    }

    pub(crate) fn renew(&mut self, leases: Vec<Lease>, now: Instant, duration: Duration) -> Vec<(Lease, Status)> {
        let renewed = |memory: &mut Self, lease: &Lease| {
            let job = memory.held(&lease.id, &lease.delivery, now)?;
            let State::Waiting { visible, .. } = &mut job.state else { return None };
            let (issued, renewed) = (job.issued, now + duration);
            let prior = mem::replace(visible, renewed);
            memory.visible.remove(&(prior, issued));
            memory.visible.insert((renewed, issued), lease.id.clone());
            Some(())
        };
        leases
            .into_iter()
            .map(|lease| {
                let status = renewed(self, &lease).map_or(Status::Lost, |()| Status::Applied);
                (lease, status)
            })
            .collect()
    }

    pub(crate) fn settle(&mut self, settlements: Vec<Settlement>, now: Instant, wall: Timestamp) -> Vec<(Settlement, Status)> {
        let settled = |memory: &mut Self, end: &Settlement| {
            let job = memory.held(&end.lease.id, &end.lease.delivery, now)?;
            let unread = job.ops.len() > job.replayed;
            let next = match end.next {
                Next::Done if unread => Next::Dead(DeadCause::Diverged),
                other @ (Next::Done | Next::Retry(_) | Next::Release | Next::Dead(_)) => other,
            };
            match next {
                Next::Retry(wait) => memory.wake(&end.lease.id, now + wait),
                Next::Release => {
                    job.attempt = job.attempt.saturating_sub(1);
                    memory.wake(&end.lease.id, now);
                }
                Next::Done => memory.finish(&end.lease.id, JobStatus::Completed { at: wall }, now),
                Next::Dead(cause) => memory.finish(&end.lease.id, JobStatus::Failed { at: wall, cause }, now),
            }
            Some(())
        };
        settlements
            .into_iter()
            .map(|end| {
                let status = settled(self, &end).map_or(Status::Lost, |()| Status::Applied);
                (end, status)
            })
            .collect()
    }

    // --- [JOURNAL]

    pub(crate) fn journal(&mut self, call: Call, now: Instant) -> Result<Reply, Fault> {
        match call {
            Call::Emit { queue: _, name, payload } => Ok(Reply::Emit(self.emit(name, payload, now))),
            Call::Key { id, name } => Ok(Reply::Key(key(&id, &name).to_string())),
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

    fn recorded(&mut self, id: &str, delivery: &str, kind: OperationKind, name: &str, now: Instant, decide: impl FnOnce(Option<Instant>) -> Result<Option<Instant>, Reply>) -> Result<Reply, Fault> {
        let job = self.held(id, delivery, now).ok_or_else(|| Fault::Unheld { id: id.to_owned(), delivery: delivery.to_owned() })?;
        let at = job.replayed;
        let operation = Operation { kind, name: name.to_owned() };
        let decided = match job.ops.get(at) {
            Some(Op { operation: prior, .. }) if *prior != operation => return Err(Fault::Diverged { id: id.to_owned(), recorded: prior.clone(), met: operation }),
            Some(Op { phase: Phase::Completed(reply), .. }) => Err(reply.clone()),
            Some(Op { phase: Phase::Pending { deadline }, .. }) => decide(*deadline),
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
        job.journal_version = job.journal_version.take().or_else(|| job.leased_version.clone());
        job.attempt -= u32::from(due.is_some());
        let op = Op { operation, phase };
        match job.ops.get_mut(at) {
            Some(held) => *held = op,
            None => job.ops.push(op),
        }
        due.into_iter().for_each(|until| self.wake(id, until));
        Ok(answer)
    }

    pub(crate) fn emit(&mut self, name: String, payload: Box<RawValue>, now: Instant) -> usize {
        self.sweep(now);
        match self.events.entry(name) {
            Entry::Occupied(_) => 0,
            Entry::Vacant(entry) => {
                let event = entry.key();
                let waiting = self.jobs.iter().filter(|(_, job)| {
                    let suspended = matches!(job.state, State::Waiting { visible: _, delivery: None });
                    suspended && job.ops.iter().any(|op| op.operation.kind == OperationKind::Wait && &op.operation.name == event && matches!(op.phase, Phase::Pending { .. }))
                });
                let woken = waiting.filter_map(|(id, job)| Some((id.clone(), job.state.visible()?.min(now)))).collect::<Vec<_>>();
                let count = woken.len();
                entry.insert((now, payload));
                woken.into_iter().for_each(|(id, at)| self.wake(&id, at));
                count
            }
        }
    }

    // --- [READ]

    pub(crate) fn observe(&mut self, now: Instant) -> crate::observation::Queue {
        self.sweep(now);
        let mut sample = crate::observation::Queue { name: String::new(), ready: 0, delayed: 0, leased: 0, suspended: 0, paused: self.paused, dead: 0, oldest_ready: None };
        self.jobs.values().for_each(|job| match &job.state {
            State::Waiting { visible, .. } if *visible <= now => {
                sample.ready += 1;
                let age = jiff::SignedDuration::try_from(now.duration_since(*visible)).ok();
                sample.oldest_ready = sample.oldest_ready.max(age);
            }
            State::Waiting { delivery: Some(_), .. } => sample.leased += 1,
            State::Waiting { .. } if job.ops.iter().any(|op| matches!(op.phase, Phase::Pending { deadline: Some(_) })) => sample.suspended += 1,
            State::Waiting { .. } => sample.delayed += 1,
            State::Finished { status: JobStatus::Failed { .. }, .. } => sample.dead += 1,
            State::Finished { .. } => {}
        });
        sample
    }

    pub(crate) fn dead(&mut self, now: Instant, filter: &DeadFilter) -> Vec<DeadLetter> {
        self.sweep(now);
        let mut matching = self
            .finished
            .values()
            .filter_map(|id| {
                let job = self.jobs.get(id)?;
                match job.state {
                    State::Finished { status: JobStatus::Failed { at, cause }, .. }
                        if filter.cause.is_none_or(|wanted| wanted == cause) && filter.after.as_ref().is_none_or(|(after, first)| (at, id) > (*after, first)) =>
                        Some((at, id, cause, job)),
                    State::Finished { .. } | State::Waiting { .. } => None,
                }
            })
            .collect::<Vec<_>>();
        let order = |left: &(Timestamp, &String, DeadCause, &Job), right: &(Timestamp, &String, DeadCause, &Job)| (left.0, left.1).cmp(&(right.0, right.1));
        let limit = NonZero::<usize>::from(filter.limit).get();
        if matching.len() > limit {
            matching.select_nth_unstable_by(limit, order);
            matching.truncate(limit);
        }
        matching.sort_unstable_by(order);
        matching
            .into_iter()
            .filter_map(|(finished, id, cause, job)| {
                Some(DeadLetter {
                    id: id.clone(),
                    attempt: NonZero::new(job.attempt)?,
                    cause,
                    enqueued: job.enqueued,
                    finished,
                    headers: job.headers.clone(),
                    payload: job.payload.clone(),
                    stream: None,
                })
            })
            .collect()
    }

    pub(crate) fn status(&mut self, id: &str, now: Instant) -> Option<JobStatus> {
        self.sweep(now);
        self.jobs.get(id).map(|job| match &job.state {
            State::Waiting { visible, delivery } => JobStatus::Pending { leased: delivery.is_some() && *visible > now },
            State::Finished { status, .. } => *status,
        })
    }

    pub(crate) fn cancel(&mut self, id: &str, now: Instant, wall: Timestamp) -> bool {
        let pending = self.jobs.get(id).is_some_and(|job| matches!(job.state, State::Waiting { .. }));
        pending.then(|| self.finish(id, JobStatus::Cancelled { at: wall }, now));
        pending
    }

    pub(crate) fn discard_dead(&mut self, id: &str) -> bool {
        let finished = self.jobs.get(id).and_then(|job| match job.state {
            State::Finished { at, status: JobStatus::Failed { .. } } => Some((at, job.issued)),
            State::Finished { .. } | State::Waiting { .. } => None,
        });
        finished.is_some_and(|finished| {
            self.finished.remove(&finished);
            self.jobs.remove(id).is_some()
        })
    }

    pub(crate) const fn pause(&mut self, paused: bool) { self.paused = paused; }

    pub(crate) fn rebind_version(&mut self, version: String) {
        self.issued += 1;
        self.versions.insert(version, self.issued);
    }

    pub(crate) fn replay(&mut self, id: &str, now: Instant) -> Replay {
        self.sweep(now);
        match self.jobs.get_mut(id) {
            Some(Job { issued, key, attempt, state: State::Finished { at, status: JobStatus::Failed { .. } }, replayed, .. }) => match key.as_ref().and_then(|key| self.keys.get(key)) {
                Some(_) => Replay::KeyInUse,
                None => {
                    self.keys.extend(key.iter().map(|key| (key.clone(), id.to_owned())));
                    self.finished.remove(&(*at, *issued));
                    *attempt = 0;
                    *replayed = 0;
                    self.wake(id, now);
                    Replay::Queued
                }
            },
            Some(_) | None => Replay::Unavailable,
        }
    }

    // --- [TRANSITIONS]

    fn issue(&mut self) -> String {
        self.issued += 1;
        uuid::Uuid::now_v7().to_string()
    }

    fn held(&mut self, id: &str, delivery: &str, now: Instant) -> Option<&mut Job> {
        self.jobs.get_mut(id).filter(|job| matches!(&job.state, State::Waiting { visible, delivery: Some(held) } if held == delivery && *visible > now))
    }

    fn wake(&mut self, id: &str, at: Instant) {
        self.jobs.get_mut(id).into_iter().for_each(|job| {
            job.state.visible().into_iter().for_each(|previous| drop(self.visible.remove(&(previous, job.issued))));
            job.state = State::Waiting { visible: at, delivery: None };
            self.visible.insert((at, job.issued), id.to_owned());
        });
    }

    fn finish(&mut self, id: &str, status: JobStatus, now: Instant) {
        self.jobs.get_mut(id).into_iter().for_each(|job| {
            job.state.visible().into_iter().for_each(|previous| drop(self.visible.remove(&(previous, job.issued))));
            job.state = State::Finished { at: now, status };
            job.key.as_ref().into_iter().for_each(|key| drop(self.keys.remove(key)));
            self.finished.insert((now, job.issued), id.to_owned());
        });
    }

    fn sweep(&mut self, now: Instant) {
        now.checked_sub(self.retention).into_iter().for_each(|horizon| {
            while self.finished.first_key_value().is_some_and(|(&(at, _), _)| at <= horizon) {
                self.finished.pop_first().into_iter().for_each(|(_, id)| drop(self.jobs.remove(&id)));
            }
            self.events.values().any(|(at, _)| *at < horizon).then(|| {
                let awaited = self
                    .jobs
                    .values()
                    .filter(|job| matches!(job.state, State::Waiting { .. }))
                    .flat_map(|job| &job.ops)
                    .filter(|op| op.operation.kind == OperationKind::Wait && matches!(op.phase, Phase::Pending { .. }))
                    .map(|op| op.operation.name.as_str())
                    .collect::<BTreeSet<_>>();
                self.events.retain(|name, (at, _)| *at >= horizon || awaited.contains(name.as_str()));
            });
        });
    }
}
