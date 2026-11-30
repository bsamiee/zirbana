use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, VecDeque};

use croner::CronError;
use croner::parser::{CronParser, Seconds, Year};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use md5::{Digest as _, Md5};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::WorkerError;
use crate::messages::{Answer, Call, Cancel, Complete, Envelope, Lease, Outcome, PositiveDuration, Reason, Reply, Retry, Stop};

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
pub enum Channel {
    Queue,
    Stream,
}

pub(crate) type Responder<T> = oneshot::Sender<Result<T, WorkerError>>;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const LEASE: Duration = Duration::from_secs(30);
pub(crate) const REST: Duration = Duration::from_secs(1);
const HALF: Duration = Duration::from_secs(LEASE.as_secs() / 2);

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, serde_with::DeserializeFromStr)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(with = "String"))]
pub struct Cron(Box<croner::Cron>);

impl FromStr for Cron {
    type Err = WorkerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let holed = s.split_whitespace().any(|field| field.split(',').any(str::is_empty));
        (!holed).ok_or_else(|| WorkerError::EmptyElement { expression: s.to_owned() })?;
        let refused = |source| WorkerError::Cron { expression: s.to_owned(), source };
        let schedule = CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed).build().parse(s).map_err(refused)?;
        schedule.find_next_occurrence(&Timestamp::UNIX_EPOCH.to_zoned_datetime(TimeZone::UTC), true).map_err(refused)?;
        Ok(Self(Box::new(schedule)))
    }
}

impl Cron {
    #[must_use]
    pub fn newest(&self, at: Timestamp) -> Option<Timestamp> { self.slot(croner::Cron::find_previous_occurrence, at, true) }

    #[must_use]
    pub fn following(&self, at: Timestamp) -> Option<Timestamp> { self.slot(croner::Cron::find_next_occurrence, at, false) }

    fn slot(&self, search: fn(&croner::Cron, &ZonedDateTime, bool) -> Result<ZonedDateTime, CronError>, at: Timestamp, inclusive: bool) -> Option<Timestamp> {
        match search(&self.0, &at.to_zoned_datetime(TimeZone::UTC), inclusive) {
            Ok(slot) => Some(slot.timestamp()),
            Err(
                CronError::TimeSearchLimitExceeded
                | CronError::InvalidDate
                | CronError::InvalidTime
                | CronError::EmptyPattern
                | CronError::InvalidPattern(_)
                | CronError::IllegalCharacters(_)
                | CronError::ComponentError(_),
            ) => None,
        }
    }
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
            Outcome::Retry { delay } => Self::Retry(delay.map_or_else(backoff, PositiveDuration::get)),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Settlement {
    pub(crate) lease: Lease,
    pub(crate) next: Next,
}

#[derive(Debug)]
pub(crate) enum Request {
    Lease {
        count: NonZero<u16>,
    },
    Renew {
        at: Instant,
        #[cfg_attr(not(feature = "postgres"), expect(dead_code, reason = "A memory store answers a renewal at once, so no deadline bounds its call"))]
        until: Instant,
        leases: Vec<Lease>,
    },
    Settle {
        settlements: Vec<Settlement>,
    },
    Fire {
        slot: Timestamp,
    },
    Release,
}

#[derive(Debug)]
pub(crate) enum Answered {
    Leased { envelopes: Vec<Envelope>, again: Option<Instant> },
    Renewed { at: Instant, statuses: Vec<(Lease, Status)> },
    Settled(Vec<(Settlement, Status)>),
    Fired { slot: Timestamp },
    Released,
}

#[derive(Debug)]
pub(crate) enum Event {
    Tick { now: Instant, wall: Timestamp },
    Asked { slots: u16, reply: Responder<Answer> },
    Unread { answer: Result<Answer, WorkerError> },
    Completed { complete: Complete, reply: Responder<()> },
    Called { call: Call, reply: Responder<Reply> },
    Journaled { delivery: Option<String>, result: Result<Reply, WorkerError>, reply: Responder<Reply> },
    Sent,
    Answered { result: Result<Answered, WorkerError> },
    ShutdownAsked { stop: Stop },
}

#[derive(Debug)]
pub(crate) enum Command {
    Call(Request),
    Journal { delivery: Option<String>, call: Call, reply: Responder<Reply> },
    Answer { reply: Responder<Answer>, answer: Result<Answer, WorkerError> },
    Completed { reply: Responder<()>, result: Result<(), WorkerError> },
    Replied { reply: Responder<Reply>, result: Result<Reply, WorkerError> },
    Wait { until: Option<Instant> },
    Exit,
}

#[derive(Debug)]
enum Handler {
    Buffered(Envelope),
    Running,
    Cancelled,
    Settling,
}

impl Handler {
    const fn leased(&self) -> bool {
        match self {
            Self::Running | Self::Cancelled => true,
            Self::Buffered(_) | Self::Settling => false,
        }
    }

    const fn handed(&self) -> bool {
        match self {
            Self::Running | Self::Cancelled | Self::Settling => true,
            Self::Buffered(_) => false,
        }
    }
}

#[derive(Debug)]
struct Held {
    lease: Lease,
    since: Instant,
    deadline: Instant,
    busy: Option<Instant>,
    handler: Handler,
}

#[derive(Debug)]
enum Flight {
    Lease { at: Instant },
    Renew,
    Settle(Vec<Settlement>),
    Fire,
    Release,
}

#[derive(Debug, Clone, Copy)]
enum Idle {
    Ready,
    Until(Instant),
    Asleep,
}

#[derive(Debug)]
pub(crate) struct Machine {
    channel: Channel,
    retry: Retry,
    timeout: Option<Duration>,
    schedule: Option<(Cron, Option<Timestamp>)>,
    now: Instant,
    wall: Timestamp,
    held: BTreeMap<String, Held>,
    buffered: VecDeque<String>,
    polls: VecDeque<(u16, Responder<Answer>)>,
    answers: VecDeque<Result<Answer, WorkerError>>,
    owed: VecDeque<Settlement>,
    replies: BTreeMap<String, Responder<()>>,
    flight: Option<Flight>,
    rest: Option<Instant>,
    idle: Idle,
    stopping: Option<Instant>,
    journaling: usize,
    released: bool,
    exited: bool,
}

impl Machine {
    // --- [OPEN]

    pub(crate) fn new(channel: Channel, retry: Retry, timeout: Option<PositiveDuration>, schedule: Option<Cron>, now: Instant, wall: Timestamp) -> Self {
        Self {
            channel,
            retry,
            timeout: timeout.map(PositiveDuration::get),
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
            journaling: 0,
            released: false,
            exited: false,
        }
    }

    pub(crate) const fn tick(&mut self, now: Instant, wall: Timestamp) { (self.now, self.wall) = (now, wall); }

    pub(crate) fn step(&mut self, event: Event) -> Vec<Command> {
        let mut commands = Vec::new();
        self.apply(event, &mut commands);
        self.expire(&mut commands);
        self.stop();
        self.hand(&mut commands);
        commands.extend(self.call());
        commands.push(if self.exited { Command::Exit } else { Command::Wait { until: self.wake() } });
        commands
    }

    // --- [EVENTS]

    fn apply(&mut self, event: Event, commands: &mut Vec<Command>) {
        match event {
            Event::Tick { now, wall } => (self.now, self.wall) = (now, wall),
            Event::Asked { slots, reply } => self.polls.push_back((slots, reply)),
            Event::Unread { answer: Ok(Answer::Work(envelope)) } => self.rebuffer(envelope),
            Event::Unread { answer: answer @ (Ok(Answer::Cancel(_) | Answer::Shutdown) | Err(_)) } => self.answers.push_front(answer),
            Event::Completed { complete, reply } => commands.extend(self.completed(complete, reply)),
            Event::Called { call, reply } => commands.push(self.called(call, reply)),
            Event::Journaled { delivery, result, reply } => commands.push(self.journaled(delivery, result, reply)),
            Event::Sent => self.idle = Idle::Ready,
            Event::Answered { result } => self.answered(result, commands),
            Event::ShutdownAsked { stop } => {
                let until = self.now + stop.grace.get();
                self.stopping.get_or_insert(until);
                for delivery in mem::take(&mut self.buffered) {
                    self.release(&delivery);
                }
            }
        }
    }

    fn rebuffer(&mut self, envelope: Envelope) {
        let delivery = envelope.lease.delivery.clone();
        let Some(held) = self.held.get_mut(&delivery).filter(|held| held.lease == envelope.lease && matches!(held.handler, Handler::Running)) else { return };
        held.handler = Handler::Buffered(envelope);
        match self.stopping {
            Some(_) => self.release(&delivery),
            None => self.buffered.push_front(delivery),
        }
    }

    fn completed(&mut self, complete: Complete, reply: Responder<()>) -> Option<Command> {
        let Complete { id, delivery, outcome } = complete;
        let Some(held) = self.held.get_mut(&delivery).filter(|held| held.lease.id == id && held.handler.leased()) else {
            return Some(Command::Completed { reply, result: Err(WorkerError::Unheld { id, delivery }) });
        };
        held.handler = Handler::Settling;
        self.owed.push_back(Settlement { lease: held.lease.clone(), next: Next::of(&self.retry, held.lease.attempt, outcome) });
        self.replies.insert(delivery, reply);
        None
    }

    fn called(&mut self, call: Call, reply: Responder<Reply>) -> Command {
        let named = match &call {
            Call::Step { id, delivery, name: _, result: _ } | Call::Sleep { id, delivery, duration: _ } | Call::Wait { id, delivery, name: _, timeout: _ } => Some((id.clone(), delivery.clone())),
            Call::Emit { queue: _, name: _, payload: _ } | Call::Key { id: _, name: _ } => None,
        };
        let unheld = named.as_ref().filter(|(id, delivery)| !self.held.get(delivery).is_some_and(|held| held.lease.id == *id && held.handler.leased()));
        if let Some((id, delivery)) = unheld.cloned() {
            return Command::Replied { reply, result: Err(WorkerError::Unheld { id, delivery }) };
        }
        match call {
            Call::Key { id, name } => Command::Replied { reply, result: Ok(Reply::Key(key(&id, &name))) },
            call @ (Call::Step { id: _, delivery: _, name: _, result: _ }
            | Call::Sleep { id: _, delivery: _, duration: _ }
            | Call::Wait { id: _, delivery: _, name: _, timeout: _ }
            | Call::Emit { queue: _, name: _, payload: _ }) => {
                self.journaling += 1;
                Command::Journal { delivery: named.map(|(_, delivery)| delivery), call, reply }
            }
        }
    }

    fn journaled(&mut self, delivery: Option<String>, result: Result<Reply, WorkerError>, reply: Responder<Reply>) -> Command {
        self.journaling -= 1;
        self.idle = Idle::Ready;
        let suspended = match &result {
            Ok(Reply::Sleep(false) | Reply::Wait(None)) => delivery,
            Ok(Reply::Step { result: _ } | Reply::Sleep(true) | Reply::Wait(Some(_)) | Reply::Emit(_) | Reply::Key(_)) | Err(_) => None,
        };
        suspended.inspect(|released| drop(self.held.remove(released)));
        Command::Replied { reply, result }
    }

    fn answered(&mut self, result: Result<Answered, WorkerError>, commands: &mut Vec<Command>) {
        let flight = self.flight.take();
        let asked = match flight {
            Some(Flight::Lease { at }) => at,
            Some(Flight::Renew | Flight::Settle(_) | Flight::Fire | Flight::Release) | None => self.now,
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
                for (settlement, status) in statuses {
                    self.settled(settlement, status, commands);
                }
            }
            Ok(Answered::Fired { slot }) => {
                self.idle = Idle::Ready;
                self.schedule.iter_mut().for_each(|(_, fired)| *fired = Some(slot));
            }
            Ok(Answered::Released) => self.released = true,
            Err(failure) => self.failed(flight, failure, commands),
        }
    }

    fn leased(&mut self, envelope: Envelope, at: Instant) {
        let lease = envelope.lease.clone();
        let delivery = lease.delivery.clone();
        self.held.insert(delivery.clone(), Held { lease, since: at, deadline: at + LEASE, busy: None, handler: Handler::Buffered(envelope) });
        match self.stopping {
            Some(_) => self.release(&delivery),
            None => self.buffered.push_back(delivery),
        }
    }

    fn renewed(&mut self, lease: &Lease, status: Status, at: Instant, commands: &mut Vec<Command>) {
        let now = self.now;
        let Some(held) = self.held.get_mut(&lease.delivery).filter(|held| held.lease == *lease) else { return };
        match status {
            Status::Applied => (held.deadline, held.busy) = (held.deadline.max(at + LEASE), None),
            Status::Busy => held.busy = Some(now + REST),
            Status::Lost => self.lose(&lease.delivery, commands),
        }
    }

    fn settled(&mut self, settlement: Settlement, status: Status, commands: &mut Vec<Command>) {
        let Lease { id, delivery, attempt: _ } = &settlement.lease;
        let result = match status {
            Status::Applied => Ok(()),
            Status::Lost => Err(WorkerError::Unheld { id: id.clone(), delivery: delivery.clone() }),
            Status::Busy => {
                let until = self.now + REST;
                self.held.get_mut(delivery).iter_mut().for_each(|held| held.busy = Some(until));
                return self.owed.push_back(settlement);
            }
        };
        self.held.remove(delivery);
        commands.extend(self.replies.remove(delivery).map(|reply| Command::Completed { reply, result }));
        let reread = match (self.channel, settlement.next) {
            (Channel::Stream, Next::Retry(_)) => mem::take(&mut self.buffered),
            (Channel::Queue, Next::Done | Next::Retry(_) | Next::Dead(_)) | (Channel::Stream, Next::Done | Next::Dead(_)) => VecDeque::new(),
        };
        for ahead in reread {
            self.held.remove(&ahead);
        }
    }

    fn failed(&mut self, flight: Option<Flight>, failure: WorkerError, commands: &mut Vec<Command>) {
        self.rest = Some(self.now + REST);
        match (flight, failure.transient()) {
            (Some(Flight::Settle(settlements)), true) => settlements.into_iter().rev().for_each(|settlement| self.owed.push_front(settlement)),
            (Some(Flight::Settle(settlements)), false) => settlements.into_iter().for_each(|settlement| {
                self.held.remove(&settlement.lease.delivery);
                commands.extend(self.replies.remove(&settlement.lease.delivery).map(|reply| Command::Completed { reply, result: Err(failure.clone()) }));
            }),
            (Some(Flight::Release), false) => {
                self.released = true;
                self.answers.push_back(Err(failure));
            }
            (Some(Flight::Lease { at: _ } | Flight::Renew | Flight::Fire), false) => self.answers.push_back(Err(failure)),
            (Some(Flight::Lease { at: _ } | Flight::Renew | Flight::Fire | Flight::Release) | None, true) | (None, false) => {}
        }
    }

    // --- [DECISIONS]

    fn expire(&mut self, commands: &mut Vec<Command>) {
        let (now, timeout) = (self.now, self.timeout);
        let timed = self.held.values_mut().filter(|held| matches!(held.handler, Handler::Running) && timeout.is_some_and(|limit| held.since + limit <= now));
        let cancels = timed.map(|held| {
            held.handler = Handler::Cancelled;
            Ok(Answer::Cancel(Cancel { lease: held.lease.clone(), reason: Reason::Timeout }))
        });
        self.answers.extend(cancels.collect::<Vec<_>>());
        let settling = match &self.flight {
            Some(Flight::Settle(settlements)) => settlements.iter().map(|settlement| settlement.lease.delivery.clone()).collect(),
            Some(Flight::Lease { at: _ } | Flight::Renew | Flight::Fire | Flight::Release) | None => Vec::new(),
        };
        let lapsed = self.held.iter().filter(|(delivery, held)| held.deadline <= now && !settling.contains(*delivery)).map(|(delivery, _)| delivery.clone()).collect::<Vec<_>>();
        for delivery in &lapsed {
            self.lose(delivery, commands);
        }
    }

    fn lose(&mut self, delivery: &str, commands: &mut Vec<Command>) {
        let Some(Held { lease, since: _, deadline: _, busy: _, handler }) = self.held.remove(delivery) else { return };
        match handler {
            Handler::Running => self.answers.push_back(Ok(Answer::Cancel(Cancel { lease, reason: Reason::Lost }))),
            Handler::Buffered(_) => self.buffered.retain(|buffered| buffered != delivery),
            Handler::Settling => {
                self.owed.retain(|settlement| settlement.lease.delivery != delivery);
                let unheld = WorkerError::Unheld { id: lease.id, delivery: lease.delivery };
                commands.extend(self.replies.remove(delivery).map(|reply| Command::Completed { reply, result: Err(unheld) }));
            }
            Handler::Cancelled => {}
        }
    }

    fn release(&mut self, delivery: &str) {
        let Some(held) = self.held.get_mut(delivery) else { return };
        held.handler = Handler::Settling;
        self.owed.push_back(Settlement { lease: held.lease.clone(), next: Next::Retry(Duration::ZERO) });
    }

    fn quiet(&self) -> bool {
        let holding = self.held.values().any(|held| held.handler.handed());
        self.flight.is_none() && self.owed.is_empty() && self.journaling == 0 && !holding
    }

    fn stop(&mut self) {
        let Some(until) = self.stopping else { return };
        let ended = self.now >= until;
        for held in self.held.values_mut().filter(|held| ended && held.handler.leased()) {
            if matches!(held.handler, Handler::Running) {
                self.answers.push_back(Ok(Answer::Cancel(Cancel { lease: held.lease.clone(), reason: Reason::Shutdown })));
            }
            held.handler = Handler::Settling;
            self.owed.push_back(Settlement { lease: held.lease.clone(), next: Next::Retry(Duration::ZERO) });
        }
        if self.released && self.quiet() && !self.answers.iter().any(|answer| matches!(answer, Ok(Answer::Shutdown))) {
            self.answers.push_back(Ok(Answer::Shutdown));
        }
    }

    fn hand(&mut self, commands: &mut Vec<Command>) {
        self.polls.retain(|(_, reply)| !reply.is_closed());
        while let Some(answer) = self.answers.pop_front() {
            let Some((_, reply)) = self.polls.pop_front() else {
                self.answers.push_front(answer);
                return;
            };
            self.exited = matches!(answer, Ok(Answer::Shutdown));
            commands.push(Command::Answer { reply, answer });
            if self.exited {
                return;
            }
        }
        let serial = match self.channel {
            Channel::Queue => false,
            Channel::Stream => self.held.values().any(|held| held.handler.handed()),
        };
        while let Some(at) = self.polls.iter().position(|(slots, _)| *slots > 0 && !serial) {
            let Some(delivery) = self.buffered.pop_front() else { return };
            let Some(Handler::Buffered(envelope)) = self.held.get_mut(&delivery).map(|held| mem::replace(&mut held.handler, Handler::Running)) else { continue };
            let Some((_, reply)) = self.polls.remove(at) else { return };
            commands.push(Command::Answer { reply, answer: Ok(Answer::Work(envelope)) });
        }
    }

    fn call(&mut self) -> Option<Command> {
        let resting = self.rest.is_some_and(|until| until > self.now) || self.exited || self.flight.is_some();
        let request = (!resting).then(|| self.renewal().or_else(|| self.settlement()).or_else(|| self.firing()).or_else(|| self.leasing()).or_else(|| self.releasing()));
        request.flatten().map(Command::Call)
    }

    fn renewal(&mut self) -> Option<Request> {
        let (now, timeout) = (self.now, self.timeout);
        let due = self
            .held
            .values()
            .filter(|held| {
                let alive = match held.handler {
                    Handler::Running => timeout.is_none_or(|limit| now < held.since + limit),
                    Handler::Buffered(_) => true,
                    Handler::Cancelled | Handler::Settling => false,
                };
                alive && held.deadline <= now + HALF && held.busy.is_none_or(|until| until <= now)
            })
            .collect::<Vec<_>>();
        let until = due.iter().map(|held| held.deadline).min()?;
        let leases = due.into_iter().map(|held| held.lease.clone()).collect();
        self.flight = Some(Flight::Renew);
        Some(Request::Renew { at: now, until, leases })
    }

    fn settlement(&mut self) -> Option<Request> {
        let now = self.now;
        let (settlements, waiting) =
            self.owed.drain(..).partition::<VecDeque<_>, _>(|settlement| self.held.get(&settlement.lease.delivery).and_then(|held| held.busy).is_none_or(|until| until <= now));
        self.owed = waiting;
        let settlements = Vec::from(settlements);
        (!settlements.is_empty()).then(|| {
            self.flight = Some(Flight::Settle(settlements.clone()));
            Request::Settle { settlements }
        })
    }

    fn firing(&mut self) -> Option<Request> {
        let (cron, fired) = self.schedule.as_ref().filter(|_| self.stopping.is_none())?;
        let slot = cron.newest(self.wall).filter(|newest| Some(*newest) != *fired)?;
        self.flight = Some(Flight::Fire);
        Some(Request::Fire { slot })
    }

    fn leasing(&mut self) -> Option<Request> {
        let ready = match self.idle {
            Idle::Ready => true,
            Idle::Until(until) => until <= self.now,
            Idle::Asleep => false,
        };
        let slots = usize::from(self.polls.iter().map(|(slots, _)| *slots).max().unwrap_or(0));
        let free = match self.channel {
            Channel::Queue => slots.saturating_sub(self.buffered.len()),
            Channel::Stream => usize::from(slots > 0 && self.buffered.is_empty() && self.held.len() < 2),
        };
        let count = u16::try_from(free).ok().and_then(NonZero::new).filter(|_| ready && self.stopping.is_none())?;
        self.flight = Some(Flight::Lease { at: self.now });
        Some(Request::Lease { count })
    }

    fn releasing(&mut self) -> Option<Request> {
        (self.stopping.is_some() && !self.released && self.quiet()).then(|| {
            self.flight = Some(Flight::Release);
            Request::Release
        })
    }

    // --- [WAKE]

    fn wake(&self) -> Option<Instant> {
        let now = self.now;
        let idle = match self.idle {
            Idle::Until(until) => Some(until),
            Idle::Ready | Idle::Asleep => None,
        };
        let timed = self.held.values().filter(|held| matches!(held.handler, Handler::Running)).filter_map(|held| self.timeout.map(|limit| held.since + limit)).min();
        let held = self.held.values().flat_map(|held| [Some(held.deadline), held.deadline.checked_sub(HALF), held.busy]);
        let coming = self.schedule.as_ref().and_then(|(cron, _)| cron.following(self.wall)).map(|slot| now + slot.duration_since(self.wall).unsigned_abs());
        let ahead = iter::chain([self.rest, idle, self.stopping, coming], held).flatten().filter(|instant| *instant > now).min();
        iter::chain(timed, ahead).min()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn key(id: &str, name: &str) -> String { uuid::Uuid::from_bytes(Md5::digest(format!("{id}/key:{name}")).into()).hyphenated().to_string() }
