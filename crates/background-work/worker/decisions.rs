use core::num::NonZero;
use core::ops::RangeBounds;
use core::str::FromStr;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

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
    Asked { slots: u16, reply: oneshot::Sender<Result<Answer, WorkerError>> },
    Unread(Result<Answer, WorkerError>),
    Completed { complete: Complete, reply: oneshot::Sender<Result<(), WorkerError>> },
    Called { call: Call, reply: oneshot::Sender<Result<Reply, WorkerError>> },
    Journaled { delivery: Option<String>, result: Result<Reply, WorkerError>, reply: oneshot::Sender<Result<Reply, WorkerError>> },
    Sent,
    Answered { result: Result<Answered, WorkerError> },
    ShutdownAsked(Stop),
}

#[derive(Debug)]
pub(crate) enum Command {
    Call(Request),
    Journal { delivery: Option<String>, call: Call, reply: oneshot::Sender<Result<Reply, WorkerError>> },
    Answer { reply: oneshot::Sender<Result<Answer, WorkerError>>, answer: Result<Answer, WorkerError> },
    Completed { reply: oneshot::Sender<Result<(), WorkerError>>, result: Result<(), WorkerError> },
    Replied { reply: oneshot::Sender<Result<Reply, WorkerError>>, result: Result<Reply, WorkerError> },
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

impl Held {
    fn release(&mut self) -> Settlement {
        self.handler = Handler::Settling;
        Settlement { lease: self.lease.clone(), next: Next::Retry(Duration::ZERO) }
    }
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
    polls: VecDeque<(u16, oneshot::Sender<Result<Answer, WorkerError>>)>,
    answers: VecDeque<Result<Answer, WorkerError>>,
    owed: VecDeque<Settlement>,
    replies: BTreeMap<String, oneshot::Sender<Result<(), WorkerError>>>,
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
        match event {
            Event::Tick { now, wall } => (self.now, self.wall) = (now, wall),
            Event::Asked { slots, reply } => self.polls.push_back((slots, reply)),
            Event::Unread(Ok(Answer::Work(envelope))) => {
                let delivery = &envelope.lease.delivery;
                let running = self.held.get_mut(delivery).filter(|held| held.lease == envelope.lease && matches!(held.handler, Handler::Running));
                match (running, self.stopping) {
                    (Some(held), Some(_)) => self.owed.push_back(held.release()),
                    (Some(held), None) => {
                        self.buffered.push_front(held.lease.delivery.clone());
                        held.handler = Handler::Buffered(envelope);
                    }
                    (None, _) => {}
                }
            }
            Event::Unread(answer @ (Ok(Answer::Cancel(_) | Answer::Shutdown) | Err(_))) => self.answers.push_front(answer),
            Event::Completed { complete: Complete { id, delivery, outcome }, reply } => match self.held.get_mut(&delivery) {
                Some(held) if held.lease.id == id && held.handler.leased() => {
                    held.handler = Handler::Settling;
                    self.owed.push_back(Settlement { lease: held.lease.clone(), next: Next::of(&self.retry, held.lease.attempt, outcome) });
                    self.replies.insert(delivery, reply);
                }
                Some(_) | None => commands.push(Command::Completed { reply, result: Err(WorkerError::Unheld { id, delivery }) }),
            },
            Event::Called { call, reply } => commands.push(match &call {
                Call::Key { id, name } => Command::Replied { reply, result: Ok(Reply::Key(key(id, name))) },
                Call::Emit { queue: _, name: _, payload: _ } => {
                    self.journaling += 1;
                    Command::Journal { delivery: None, call, reply }
                }
                Call::Step { id, delivery, name: _, result: _ } | Call::Sleep { id, delivery, duration: _ } | Call::Wait { id, delivery, name: _, timeout: _ } => match self.held.get(delivery) {
                    Some(held) if held.lease.id == *id && held.handler.leased() => {
                        self.journaling += 1;
                        Command::Journal { delivery: Some(delivery.clone()), call, reply }
                    }
                    Some(_) | None => Command::Replied { reply, result: Err(WorkerError::Unheld { id: id.clone(), delivery: delivery.clone() }) },
                },
            }),
            Event::Journaled { delivery, result, reply } => {
                self.journaling -= 1;
                self.idle = Idle::Ready;
                let suspended = match &result {
                    Ok(Reply::Sleep(false) | Reply::Wait(None)) => delivery,
                    Ok(Reply::Step { result: _ } | Reply::Sleep(true) | Reply::Wait(Some(_)) | Reply::Emit(_) | Reply::Key(_)) | Err(_) => None,
                };
                suspended.into_iter().for_each(|released| drop(self.held.remove(&released)));
                commands.push(Command::Replied { reply, result });
            }
            Event::Sent => self.idle = Idle::Ready,
            Event::Answered { result } => self.answered(result, &mut commands),
            Event::ShutdownAsked(stop) => {
                self.stopping.get_or_insert(self.now + stop.grace.get());
                self.owed.extend(self.buffered.drain(..).filter_map(|delivery| self.held.get_mut(&delivery).map(Held::release)));
            }
        }

        let (now, timeout) = (self.now, self.timeout);
        let timed = self.held.values_mut().filter(|held| matches!(held.handler, Handler::Running) && timeout.is_some_and(|limit| held.since + limit <= now));
        self.answers.extend(timed.map(|held| {
            held.handler = Handler::Cancelled;
            Ok(Answer::Cancel(Cancel { lease: held.lease.clone(), reason: Reason::Timeout }))
        }));
        self.lose(..=now, .., &mut commands);

        self.stopping.into_iter().for_each(|until| {
            let ending = self.held.values_mut().filter(|held| now >= until && held.handler.leased());
            self.owed.extend(ending.map(|held| {
                self.answers.extend(matches!(held.handler, Handler::Running).then(|| Ok(Answer::Cancel(Cancel { lease: held.lease.clone(), reason: Reason::Shutdown }))));
                held.release()
            }));
            let ended = self.released && self.quiet() && !self.answers.iter().any(|answer| matches!(answer, Ok(Answer::Shutdown)));
            self.answers.extend(ended.then_some(Ok(Answer::Shutdown)));
        });

        self.polls.retain(|(_, reply)| !reply.is_closed());
        commands.extend(iter::from_fn(|| {
            let answer = (!self.exited && !self.polls.is_empty()).then(|| self.answers.pop_front()).flatten()?;
            let (_, reply) = self.polls.pop_front()?;
            self.exited = matches!(answer, Ok(Answer::Shutdown));
            Some(Command::Answer { reply, answer })
        }));
        let serial = match self.channel {
            Channel::Queue => false,
            Channel::Stream => self.held.values().any(|held| held.handler.handed()),
        };
        commands.extend(iter::from_fn(|| {
            let at = self.polls.iter().position(|(slots, _)| *slots > 0 && !serial && !self.exited)?;
            let envelope = iter::from_fn(|| self.buffered.pop_front()).find_map(|delivery| match mem::replace(&mut self.held.get_mut(&delivery)?.handler, Handler::Running) {
                Handler::Buffered(envelope) => Some(envelope),
                Handler::Running | Handler::Cancelled | Handler::Settling => None,
            })?;
            let (_, reply) = self.polls.remove(at)?;
            Some(Command::Answer { reply, answer: Ok(Answer::Work(envelope)) })
        }));

        let resting = self.rest.is_some_and(|until| until > now) || self.exited || self.flight.is_some();
        commands.extend((!resting).then(|| self.call()).flatten().map(Command::Call));
        commands.push(if self.exited {
            Command::Exit
        } else {
            let idle = match self.idle {
                Idle::Until(until) => Some(until),
                Idle::Ready | Idle::Asleep => None,
            };
            let handler_timeout = self.held.values().filter(|held| matches!(held.handler, Handler::Running)).filter_map(|held| timeout.map(|limit| held.since + limit)).min();
            let held = self.held.values().flat_map(|held| [Some(held.deadline), held.deadline.checked_sub(HALF), held.busy]);
            let coming = self.schedule.as_ref().and_then(|(cron, _)| cron.following(self.wall)).map(|slot| now + slot.duration_since(self.wall).unsigned_abs());
            let ahead = iter::chain([self.rest, idle, self.stopping, coming], held).flatten().filter(|&instant| instant > now).min();
            Command::Wait { until: iter::chain(handler_timeout, ahead).min() }
        });
        commands
    }

    // --- [ANSWERS]

    fn answered(&mut self, result: Result<Answered, WorkerError>, commands: &mut Vec<Command>) {
        let complete = |machine: &mut Self, delivery: &str, outcome| {
            machine.held.remove(delivery);
            machine.replies.remove(delivery).map(|reply| Command::Completed { reply, result: outcome })
        };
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
                envelopes.into_iter().for_each(|envelope| {
                    let lease = envelope.lease.clone();
                    let delivery = lease.delivery.clone();
                    let mut held = Held { lease, since: asked, deadline: asked + LEASE, busy: None, handler: Handler::Buffered(envelope) };
                    match self.stopping {
                        Some(_) => self.owed.push_back(held.release()),
                        None => self.buffered.push_back(delivery.clone()),
                    }
                    self.held.insert(delivery, held);
                });
            }
            Ok(Answered::Renewed { at, statuses }) => statuses.into_iter().for_each(|(lease, status)| match (self.held.get_mut(&lease.delivery).filter(|held| held.lease == lease), status) {
                (Some(held), Status::Applied) => (held.deadline, held.busy) = (held.deadline.max(at + LEASE), None),
                (Some(held), Status::Busy) => held.busy = Some(self.now + REST),
                (Some(_), Status::Lost) => self.lose(.., &lease.delivery..=&lease.delivery, commands),
                (None, Status::Applied | Status::Busy | Status::Lost) => {}
            }),
            Ok(Answered::Settled(statuses)) => {
                self.idle = Idle::Ready;
                statuses.into_iter().for_each(|(settlement, status)| {
                    let Lease { id, delivery, attempt: _ } = &settlement.lease;
                    let busy = self.held.get_mut(delivery).filter(|_| status == Status::Busy);
                    busy.into_iter().for_each(|held| held.busy = Some(self.now + REST));
                    let retry = self.channel == Channel::Stream && matches!(settlement.next, Next::Retry(_)) && status != Status::Busy;
                    match status {
                        Status::Busy => self.owed.push_back(settlement),
                        Status::Applied => commands.extend(complete(self, delivery, Ok(()))),
                        Status::Lost => commands.extend(complete(self, delivery, Err(WorkerError::Unheld { id: id.clone(), delivery: delivery.clone() }))),
                    }
                    retry.then(|| mem::take(&mut self.buffered)).into_iter().flatten().for_each(|ahead| drop(self.held.remove(&ahead)));
                });
            }
            Ok(Answered::Fired { slot }) => {
                self.idle = Idle::Ready;
                self.schedule.iter_mut().for_each(|(_, fired)| *fired = Some(slot));
            }
            Ok(Answered::Released) => self.released = true,
            Err(failure) => {
                self.rest = Some(self.now + REST);
                match (flight, failure.transient()) {
                    (Some(Flight::Settle(settlements)), true) => settlements.into_iter().rev().for_each(|settlement| self.owed.push_front(settlement)),
                    (Some(Flight::Settle(settlements)), false) => commands.extend(settlements.into_iter().filter_map(|settlement| complete(self, &settlement.lease.delivery, Err(failure.clone())))),
                    (Some(Flight::Release), false) => {
                        self.released = true;
                        self.answers.push_back(Err(failure));
                    }
                    (Some(Flight::Lease { at: _ } | Flight::Renew | Flight::Fire), false) => self.answers.push_back(Err(failure)),
                    (Some(Flight::Lease { at: _ } | Flight::Renew | Flight::Fire | Flight::Release) | None, true) | (None, false) => {}
                }
            }
        }
    }

    fn lose(&mut self, deadlines: impl RangeBounds<Instant>, deliveries: impl RangeBounds<String>, commands: &mut Vec<Command>) {
        let settling = match &self.flight {
            Some(Flight::Settle(settlements)) => settlements.iter().map(|settlement| &settlement.lease.delivery).collect::<BTreeSet<_>>(),
            Some(Flight::Lease { at: _ } | Flight::Renew | Flight::Fire | Flight::Release) | None => BTreeSet::new(),
        };
        let losses = self.held.extract_if(deliveries, |delivery, held| deadlines.contains(&held.deadline) && !settling.contains(delivery));
        losses.for_each(|(delivery, held)| match (held.handler, held.lease) {
            (Handler::Running, lease) => self.answers.push_back(Ok(Answer::Cancel(Cancel { lease, reason: Reason::Lost }))),
            (Handler::Buffered(_), _) => self.buffered.retain(|buffered| buffered != &delivery),
            (Handler::Settling, lease) => {
                self.owed.retain(|settlement| settlement.lease.delivery != delivery);
                let unheld = WorkerError::Unheld { id: lease.id, delivery: lease.delivery };
                commands.extend(self.replies.remove(&delivery).map(|reply| Command::Completed { reply, result: Err(unheld) }));
            }
            (Handler::Cancelled, _) => {}
        });
    }

    // --- [REQUESTS]

    fn quiet(&self) -> bool {
        let holding = self.held.values().any(|held| held.handler.handed());
        self.flight.is_none() && self.owed.is_empty() && self.journaling == 0 && !holding
    }

    fn call(&mut self) -> Option<Request> {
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
        due.iter()
            .map(|held| held.deadline)
            .min()
            .map(|until| Request::Renew { at: now, until, leases: due.into_iter().map(|held| held.lease.clone()).collect() })
            .or_else(|| {
                let (settlements, waiting) =
                    self.owed.drain(..).partition::<VecDeque<_>, _>(|settlement| self.held.get(&settlement.lease.delivery).and_then(|held| held.busy).is_none_or(|until| until <= now));
                self.owed = waiting;
                (!settlements.is_empty()).then(|| Request::Settle { settlements: settlements.into() })
            })
            .or_else(|| {
                let (cron, fired) = self.schedule.as_ref().filter(|_| self.stopping.is_none())?;
                let slot = cron.newest(self.wall).filter(|&newest| Some(newest) != *fired)?;
                Some(Request::Fire { slot })
            })
            .or_else(|| {
                let ready = match self.idle {
                    Idle::Ready => true,
                    Idle::Until(until) => until <= now,
                    Idle::Asleep => false,
                };
                let slots = usize::from(self.polls.iter().map(|(slots, _)| *slots).max().unwrap_or(0));
                let free = match self.channel {
                    Channel::Queue => slots.saturating_sub(self.buffered.len()),
                    Channel::Stream => usize::from(slots > 0 && self.buffered.is_empty() && self.held.len() < 2),
                };
                let count = u16::try_from(free).ok().and_then(NonZero::new).filter(|_| ready && self.stopping.is_none())?;
                Some(Request::Lease { count })
            })
            .or_else(|| (self.stopping.is_some() && !self.released && self.quiet()).then_some(Request::Release))
            .inspect(|request| {
                self.flight = Some(match request {
                    Request::Renew { at: _, until: _, leases: _ } => Flight::Renew,
                    Request::Settle { settlements } => Flight::Settle(settlements.clone()),
                    Request::Fire { slot: _ } => Flight::Fire,
                    Request::Lease { count: _ } => Flight::Lease { at: now },
                    Request::Release => Flight::Release,
                });
            })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn key(id: &str, name: &str) -> String { uuid::Uuid::from_bytes(Md5::digest(format!("{id}/key:{name}")).into()).hyphenated().to_string() }
