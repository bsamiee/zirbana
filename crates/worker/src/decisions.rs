use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, VecDeque};

use croner::parser::{CronParser, Seconds, Year};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use md5::{Digest as _, Md5};
use tokio::time::Instant;

use crate::error::WorkerError;
use crate::messages::{Answer, Call, Cancel, Complete, Envelope, Lease, Outcome, Reason, Reply, Retry, Stop, Time};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub(crate) enum Cause {
    Failed,
    Attempts,
    Diverged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "lowercase"))]
pub(crate) enum Status {
    Applied,
    #[cfg_attr(not(feature = "postgres"), expect(dead_code, reason = "A handler's own transaction holds a job's row in the PostgreSQL store alone"))]
    Busy,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reading {
    Queue,
    #[cfg_attr(not(feature = "postgres"), expect(dead_code, reason = "The PostgreSQL store alone holds a stream"))]
    Stream,
}

pub(crate) trait Replies {
    type Poll;
    type Complete;
    type Call;

    fn open(poll: &Self::Poll) -> bool;
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const LEASE: Duration = Duration::from_secs(30);
pub(crate) const REST: Duration = Duration::from_secs(1);
const HALF: Duration = Duration::from_secs(LEASE.as_secs() / 2);

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, serde_with::DeserializeFromStr)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(with = "String"))]
pub struct Cron {
    expression: String,
    schedule: Box<croner::Cron>,
}

impl FromStr for Cron {
    type Err = WorkerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let holed = s.split_whitespace().any(|field| field.split(',').any(str::is_empty));
        (!holed).ok_or_else(|| WorkerError::Element { expression: s.to_owned() })?;
        let refused = |source| WorkerError::Cron { expression: s.to_owned(), source };
        let schedule = CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed).build().parse(s).map_err(refused)?;
        schedule.find_next_occurrence(&Timestamp::UNIX_EPOCH.to_zoned_datetime(TimeZone::UTC), true).map_err(refused)?;
        Ok(Self { expression: s.to_owned(), schedule: Box::new(schedule) })
    }
}

impl Cron {
    #[must_use]
    pub fn newest(&self, at: Timestamp) -> Option<Timestamp> { self.schedule.find_previous_occurrence(&at.to_zoned_datetime(TimeZone::UTC), true).ok().map(|slot| slot.timestamp()) }

    #[must_use]
    pub fn following(&self, at: Timestamp) -> Option<Timestamp> { self.schedule.find_next_occurrence(&at.to_zoned_datetime(TimeZone::UTC), false).ok().map(|slot| slot.timestamp()) }

    pub(crate) fn expression(&self) -> &str { &self.expression }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    Done,
    Retry(Duration),
    Dead(Cause),
}

impl Next {
    pub(crate) fn of(retry: &Retry, attempt: NonZero<u32>, outcome: Outcome) -> Self {
        let cap = retry.cap.get();
        let backoff = || 2_u64.checked_pow(attempt.get() - 1).map_or(cap, |seconds| Duration::from_secs(seconds).min(cap));
        match outcome {
            Outcome::Completed => Self::Done,
            Outcome::Failed => Self::Dead(Cause::Failed),
            Outcome::Diverged => Self::Dead(Cause::Diverged),
            Outcome::Retry { delay: _ } if attempt.get() >= retry.attempts.get() => Self::Dead(Cause::Attempts),
            Outcome::Retry { delay } => Self::Retry(delay.map_or_else(backoff, Time::get)),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct End {
    pub(crate) lease: Lease,
    pub(crate) next: Next,
}

#[derive(Debug)]
pub(crate) enum Answered {
    Leased { envelopes: Vec<Envelope>, again: Option<Instant> },
    Renewed { at: Instant, statuses: Vec<(Lease, Status)> },
    Settled(Vec<(End, Status)>),
    Fired { slot: Timestamp },
}

#[derive(Debug)]
pub(crate) enum Event<R: Replies> {
    Tick { now: Instant, wall: Timestamp },
    Asked { slots: u16, reply: R::Poll },
    Unread { answer: Result<Answer, WorkerError> },
    Completed { complete: Complete, reply: R::Complete },
    Called { call: Call, reply: R::Call },
    Journaled { id: String, delivery: String, suspended: bool },
    Sent,
    Answered { result: Result<Answered, WorkerError> },
    ShutdownAsked { stop: Stop },
}

#[derive(Debug)]
pub(crate) enum Command<R: Replies> {
    Lease { count: NonZero<usize> },
    Renew { at: Instant, leases: Vec<Lease> },
    Settle { ends: Vec<End> },
    Fire { schedule: String, slot: Timestamp },
    Journal { call: Call, reply: R::Call },
    Answer { reply: R::Poll, answer: Result<Answer, WorkerError> },
    Completed { reply: R::Complete, result: Result<(), WorkerError> },
    Replied { reply: R::Call, result: Result<Reply, WorkerError> },
    Wait { until: Option<Instant> },
    End,
}

#[derive(Debug)]
enum Handler {
    Buffered(Envelope),
    Running,
    Cancelled,
    Settling,
}

#[derive(Debug)]
struct Held {
    lease: Lease,
    since: Instant,
    ends: Instant,
    busy: Option<Instant>,
    handler: Handler,
}

#[derive(Debug)]
enum Flight {
    Lease { at: Instant },
    Renew,
    Settle(Vec<End>),
    Fire,
}

#[derive(Debug, Clone, Copy)]
enum Idle {
    Ready,
    Until(Instant),
    Asleep,
}

#[derive(Debug)]
pub(crate) struct Machine<R: Replies> {
    reading: Reading,
    retry: Retry,
    timeout: Option<Duration>,
    schedule: Option<(Cron, Option<Timestamp>)>,
    now: Instant,
    wall: Timestamp,
    held: BTreeMap<String, Held>,
    buffered: VecDeque<String>,
    polls: VecDeque<(u16, R::Poll)>,
    answers: VecDeque<Result<Answer, WorkerError>>,
    owed: VecDeque<End>,
    replies: BTreeMap<String, R::Complete>,
    flight: Option<Flight>,
    rest: Option<Instant>,
    idle: Idle,
    stopping: Option<Instant>,
    ended: bool,
}

impl<R: Replies> Machine<R> {
    // --- [OPEN]

    pub(crate) fn new(reading: Reading, retry: Retry, timeout: Option<Time>, schedule: Option<Cron>, now: Instant, wall: Timestamp) -> Self {
        Self {
            reading,
            retry,
            timeout: timeout.map(Time::get),
            schedule: schedule.map(|cron| (cron, None)),
            now,
            wall,
            held: BTreeMap::new(),
            buffered: VecDeque::new(),
            polls: VecDeque::new(),
            answers: VecDeque::new(),
            owed: VecDeque::new(),
            replies: BTreeMap::new(),
            flight: None,
            rest: None,
            idle: Idle::Ready,
            stopping: None,
            ended: false,
        }
    }

    pub(crate) const fn tick(&mut self, now: Instant, wall: Timestamp) { (self.now, self.wall) = (now, wall); }

    pub(crate) fn step(&mut self, event: Event<R>) -> Vec<Command<R>> {
        let mut commands = Vec::new();
        self.apply(event, &mut commands);
        self.expire(&mut commands);
        self.stop();
        self.hand(&mut commands);
        commands.extend(self.call());
        commands.push(if self.ended { Command::End } else { Command::Wait { until: self.wake() } });
        commands
    }

    // --- [EVENTS]

    fn apply(&mut self, event: Event<R>, commands: &mut Vec<Command<R>>) {
        match event {
            Event::Tick { now, wall } => (self.now, self.wall) = (now, wall),
            Event::Asked { slots, reply } => self.polls.push_back((slots, reply)),
            Event::Unread { answer: Ok(Answer::Work(envelope)) } => self.rebuffer(envelope),
            Event::Unread { answer } => self.answers.push_front(answer),
            Event::Completed { complete, reply } => commands.extend(self.completed(complete, reply)),
            Event::Called { call, reply } => commands.push(self.called(call, reply)),
            Event::Journaled { id, delivery, suspended } => {
                self.idle = Idle::Ready;
                if suspended && self.held.get(&id).is_some_and(|held| held.lease.delivery == delivery) {
                    self.held.remove(&id);
                }
            }
            Event::Sent => self.idle = Idle::Ready,
            Event::Answered { result } => self.answered(result, commands),
            Event::ShutdownAsked { stop } => {
                let until = self.now + stop.grace.get();
                self.stopping.get_or_insert(until);
                for id in mem::take(&mut self.buffered) {
                    self.release(&id);
                }
            }
        }
    }

    fn rebuffer(&mut self, envelope: Envelope) {
        let Some(held) = self.held.get_mut(&envelope.lease.id).filter(|held| held.lease == envelope.lease && matches!(held.handler, Handler::Running)) else { return };
        held.handler = Handler::Buffered(envelope);
        let id = held.lease.id.clone();
        match self.stopping {
            Some(_) => self.release(&id),
            None => self.buffered.push_front(id),
        }
    }

    fn completed(&mut self, complete: Complete, reply: R::Complete) -> Option<Command<R>> {
        let Complete { id, delivery, outcome } = complete;
        let Some(held) = self.held.get_mut(&id).filter(|held| held.lease.delivery == delivery && matches!(held.handler, Handler::Running | Handler::Cancelled)) else {
            return Some(Command::Completed { reply, result: Err(WorkerError::Unheld { id, delivery }) });
        };
        held.handler = Handler::Settling;
        self.owed.push_back(End { lease: held.lease.clone(), next: Next::of(&self.retry, held.lease.attempt, outcome) });
        self.replies.insert(id, reply);
        None
    }

    fn called(&self, call: Call, reply: R::Call) -> Command<R> {
        let named = match &call {
            Call::Step { id, delivery, name: _, result: _ } | Call::Sleep { id, delivery, duration: _ } | Call::Wait { id, delivery, name: _, timeout: _ } => Some((id.clone(), delivery.clone())),
            Call::Emit { queue: _, name: _, payload: _ } | Call::Key { id: _, name: _ } => None,
        };
        let unheld = named.filter(|(id, delivery)| !self.held.get(id).is_some_and(|held| held.lease.delivery == *delivery && matches!(held.handler, Handler::Running | Handler::Cancelled)));
        match (call, unheld) {
            (_, Some((id, delivery))) => Command::Replied { reply, result: Err(WorkerError::Unheld { id, delivery }) },
            (Call::Key { id, name }, None) => Command::Replied { reply, result: Ok(Reply::Key(key(&id, &name))) },
            (call, None) => Command::Journal { call, reply },
        }
    }

    fn answered(&mut self, result: Result<Answered, WorkerError>, commands: &mut Vec<Command<R>>) {
        let flight = self.flight.take();
        let asked = match flight {
            Some(Flight::Lease { at }) => at,
            Some(Flight::Renew | Flight::Settle(_) | Flight::Fire) | None => self.now,
        };
        match result {
            Ok(Answered::Leased { envelopes, again }) => {
                self.idle = match (envelopes.is_empty(), again) {
                    (false, _) => Idle::Ready,
                    (true, Some(until)) => Idle::Until(until),
                    (true, None) => Idle::Asleep,
                };
                for envelope in envelopes {
                    self.leased(envelope, asked);
                }
            }
            Ok(Answered::Renewed { at, statuses }) => statuses.into_iter().for_each(|(lease, status)| self.renewed(&lease, status, at, commands)),
            Ok(Answered::Settled(statuses)) => {
                self.idle = Idle::Ready;
                for (end, status) in statuses {
                    self.settled(end, status, commands);
                }
            }
            Ok(Answered::Fired { slot }) => {
                self.idle = Idle::Ready;
                self.schedule.iter_mut().for_each(|(_, fired)| *fired = Some(slot));
            }
            Err(failure) => self.failed(flight, failure, commands),
        }
    }

    fn leased(&mut self, envelope: Envelope, at: Instant) {
        let lease = envelope.lease.clone();
        let id = lease.id.clone();
        self.held.insert(id.clone(), Held { lease, since: at, ends: at + LEASE, busy: None, handler: Handler::Buffered(envelope) });
        match self.stopping {
            Some(_) => self.release(&id),
            None => self.buffered.push_back(id),
        }
    }

    fn renewed(&mut self, lease: &Lease, status: Status, at: Instant, commands: &mut Vec<Command<R>>) {
        let now = self.now;
        let Some(held) = self.held.get_mut(&lease.id).filter(|held| held.lease == *lease) else { return };
        match status {
            Status::Applied => (held.ends, held.busy) = (held.ends.max(at + LEASE), None),
            Status::Busy => held.busy = Some(now + REST),
            Status::Lost => self.lose(&lease.id, commands),
        }
    }

    fn settled(&mut self, end: End, status: Status, commands: &mut Vec<Command<R>>) {
        let unheld = || WorkerError::Unheld { id: end.lease.id.clone(), delivery: end.lease.delivery.clone() };
        let result = match status {
            Status::Applied => Ok(()),
            Status::Lost => Err(unheld()),
            Status::Busy => return self.owed.push_front(end),
        };
        self.held.remove(&end.lease.id);
        commands.extend(self.replies.remove(&end.lease.id).map(|reply| Command::Completed { reply, result }));
    }

    fn failed(&mut self, flight: Option<Flight>, failure: WorkerError, commands: &mut Vec<Command<R>>) {
        self.rest = Some(self.now + REST);
        match (flight, failure.transient()) {
            (Some(Flight::Settle(ends)), true) => ends.into_iter().rev().for_each(|end| self.owed.push_front(end)),
            (Some(Flight::Settle(ends)), false) => ends.into_iter().for_each(|end| {
                self.held.remove(&end.lease.id);
                commands.extend(self.replies.remove(&end.lease.id).map(|reply| Command::Completed { reply, result: Err(failure.clone()) }));
            }),
            (Some(Flight::Lease { at: _ } | Flight::Renew | Flight::Fire), false) => self.answers.push_back(Err(failure)),
            (Some(Flight::Lease { at: _ } | Flight::Renew | Flight::Fire) | None, true) | (None, false) => {}
        }
    }

    // --- [DECISIONS]

    fn expire(&mut self, commands: &mut Vec<Command<R>>) {
        let (now, timeout) = (self.now, self.timeout);
        let timed = self.held.values_mut().filter(|held| matches!(held.handler, Handler::Running) && timeout.is_some_and(|limit| held.since + limit <= now));
        let cancels = timed.map(|held| {
            held.handler = Handler::Cancelled;
            Ok(Answer::Cancel(Cancel { lease: held.lease.clone(), reason: Reason::Timeout }))
        });
        self.answers.extend(cancels.collect::<Vec<_>>());
        let settling = match &self.flight {
            Some(Flight::Settle(ends)) => ends.iter().map(|end| end.lease.id.clone()).collect(),
            Some(Flight::Lease { at: _ } | Flight::Renew | Flight::Fire) | None => Vec::new(),
        };
        let lapsed = self.held.iter().filter(|(id, held)| held.ends <= now && !settling.contains(*id)).map(|(id, _)| id.clone()).collect::<Vec<_>>();
        for id in &lapsed {
            self.lose(id, commands);
        }
    }

    fn lose(&mut self, id: &str, commands: &mut Vec<Command<R>>) {
        let Some(Held { lease, since: _, ends: _, busy: _, handler }) = self.held.remove(id) else { return };
        match handler {
            Handler::Running => self.answers.push_back(Ok(Answer::Cancel(Cancel { lease, reason: Reason::Lost }))),
            Handler::Buffered(_) => self.buffered.retain(|buffered| buffered != id),
            Handler::Settling => {
                self.owed.retain(|end| end.lease.id != id);
                let unheld = WorkerError::Unheld { id: lease.id, delivery: lease.delivery };
                commands.extend(self.replies.remove(id).map(|reply| Command::Completed { reply, result: Err(unheld) }));
            }
            Handler::Cancelled => {}
        }
    }

    fn release(&mut self, id: &str) {
        let Some(held) = self.held.get_mut(id) else { return };
        held.handler = Handler::Settling;
        self.owed.push_back(End { lease: held.lease.clone(), next: Next::Retry(Duration::ZERO) });
    }

    fn stop(&mut self) {
        let Some(until) = self.stopping else { return };
        let ended = self.now >= until;
        for held in self.held.values_mut().filter(|held| ended && matches!(held.handler, Handler::Running | Handler::Cancelled)) {
            if matches!(held.handler, Handler::Running) {
                self.answers.push_back(Ok(Answer::Cancel(Cancel { lease: held.lease.clone(), reason: Reason::Shutdown })));
            }
            held.handler = Handler::Settling;
            self.owed.push_back(End { lease: held.lease.clone(), next: Next::Retry(Duration::ZERO) });
        }
        let quiet = self.flight.is_none() && self.owed.is_empty() && !self.held.values().any(|held| matches!(held.handler, Handler::Running | Handler::Settling));
        if quiet && !self.answers.iter().any(|answer| matches!(answer, Ok(Answer::Shutdown))) {
            self.answers.push_back(Ok(Answer::Shutdown));
        }
    }

    fn hand(&mut self, commands: &mut Vec<Command<R>>) {
        self.polls.retain(|(_, reply)| R::open(reply));
        while let Some(answer) = self.answers.pop_front() {
            let Some((_, reply)) = self.polls.pop_front() else {
                self.answers.push_front(answer);
                return;
            };
            self.ended = matches!(answer, Ok(Answer::Shutdown));
            commands.push(Command::Answer { reply, answer });
            if self.ended {
                return;
            }
        }
        while let Some(at) = self.polls.iter().position(|(slots, _)| *slots > 0) {
            let Some(id) = self.buffered.pop_front() else { return };
            let Some(Handler::Buffered(envelope)) = self.held.get_mut(&id).map(|held| mem::replace(&mut held.handler, Handler::Running)) else { continue };
            let Some((_, reply)) = self.polls.remove(at) else { return };
            commands.push(Command::Answer { reply, answer: Ok(Answer::Work(envelope)) });
        }
    }

    fn call(&mut self) -> Option<Command<R>> {
        let resting = self.rest.is_some_and(|until| until > self.now) || self.ended || self.flight.is_some();
        (!resting).then(|| self.renewal().or_else(|| self.settlement()).or_else(|| self.firing()).or_else(|| self.leasing())).flatten()
    }

    fn renewal(&mut self) -> Option<Command<R>> {
        let (now, timeout) = (self.now, self.timeout);
        let due = self.held.values().filter(|held| {
            let alive = match held.handler {
                Handler::Running => timeout.is_none_or(|limit| now < held.since + limit),
                Handler::Buffered(_) | Handler::Settling => true,
                Handler::Cancelled => false,
            };
            alive && held.ends <= now + HALF && held.busy.is_none_or(|until| until <= now)
        });
        let leases = due.map(|held| held.lease.clone()).collect::<Vec<_>>();
        (!leases.is_empty()).then(|| {
            self.flight = Some(Flight::Renew);
            Command::Renew { at: now, leases }
        })
    }

    fn settlement(&mut self) -> Option<Command<R>> {
        (!self.owed.is_empty()).then(|| {
            let ends = self.owed.drain(..).collect::<Vec<_>>();
            self.flight = Some(Flight::Settle(ends.clone()));
            Command::Settle { ends }
        })
    }

    fn firing(&mut self) -> Option<Command<R>> {
        let (cron, fired) = self.schedule.as_ref().filter(|_| self.stopping.is_none())?;
        let slot = cron.newest(self.wall).filter(|newest| Some(*newest) != *fired)?;
        self.flight = Some(Flight::Fire);
        Some(Command::Fire { schedule: cron.expression().to_owned(), slot })
    }

    fn leasing(&mut self) -> Option<Command<R>> {
        let ready = match self.idle {
            Idle::Ready => true,
            Idle::Until(until) => until <= self.now,
            Idle::Asleep => false,
        };
        let slots = self.polls.iter().map(|(slots, _)| usize::from(*slots)).max().unwrap_or(0);
        let free = match self.reading {
            Reading::Queue => slots.saturating_sub(self.buffered.len()),
            Reading::Stream => usize::from(slots > 0 && self.held.is_empty()),
        };
        let count = NonZero::new(free).filter(|_| ready && self.stopping.is_none())?;
        self.flight = Some(Flight::Lease { at: self.now });
        Some(Command::Lease { count })
    }

    // --- [WAKE]

    fn wake(&self) -> Option<Instant> {
        let now = self.now;
        let idle = match self.idle {
            Idle::Until(until) => Some(until),
            Idle::Ready | Idle::Asleep => None,
        };
        let held = self.held.values().flat_map(|held| {
            let timed = self.timeout.filter(|_| matches!(held.handler, Handler::Running)).map(|limit| held.since + limit);
            [Some(held.ends), held.ends.checked_sub(HALF), held.busy, timed]
        });
        let coming = self.schedule.as_ref().and_then(|(cron, _)| cron.following(self.wall)).map(|slot| now + slot.duration_since(self.wall).unsigned_abs());
        let instants = iter::chain([self.rest, idle, self.stopping, coming], held).flatten();
        instants.filter(|instant| *instant > now).min()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn key(id: &str, name: &str) -> String { uuid::Uuid::from_bytes(Md5::digest(format!("{id}/key:{name}")).into()).hyphenated().to_string() }
