use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, VecDeque};

use jiff::Timestamp;
use md5::{Digest, Md5};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::protocol::{Answer, Channel, Call, Cancel, Complete, Envelope, Lease, Outcome, PositiveDuration, Reason, Reply, Retry, Stop};
use crate::error::{Code, WorkerError};
use crate::schedule::Cron;

mod answers;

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
    #[cfg(feature = "postgres")]
    Busy,
    Lost,
}


// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const LEASE: Duration = Duration::from_secs(30);
pub(crate) const REST: Duration = Duration::from_secs(1);
pub(crate) const RENEW_AFTER: Duration = Duration::from_secs(LEASE.as_secs() / 2);

// --- [MODELS] --------------------------------------------------------------------------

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

    #[cfg(feature = "postgres")]
    pub(crate) const fn parameters(self) -> (&'static str, Option<Duration>) {
        match self {
            Self::Done => ("done", None),
            Self::Retry(delay) => ("retry", Some(delay)),
            Self::Dead(Cause::Failed) => ("failed", None),
            Self::Dead(Cause::Attempts) => ("attempts", None),
            Self::Dead(Cause::Diverged) => ("diverged", None),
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
        #[cfg(feature = "postgres")]
        deadline: Option<Instant>,
    },
    Renew {
        at: Instant,
        #[cfg(feature = "postgres")]
        deadline: Instant,
        leases: Vec<Lease>,
    },
    Settle {
        settlements: Vec<Settlement>,
        #[cfg(feature = "postgres")]
        deadline: Option<Instant>,
    },
    Fire {
        slot: Timestamp,
        #[cfg(feature = "postgres")]
        deadline: Option<Instant>,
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
    #[cfg(feature = "postgres")]
    RenewalDue,
}

#[derive(Debug)]
pub(crate) enum Event {
    Tick,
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
        self.settle(Next::Retry(Duration::ZERO))
    }

    fn settle(&mut self, next: Next) -> Settlement {
        self.handler = Handler::Settling;
        Settlement { lease: self.lease.clone(), next }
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

    pub(crate) fn step(&mut self, event: Event, now: Instant, wall: Timestamp) -> Vec<Command> {
        (self.now, self.wall) = (now, wall);
        let mut commands = Vec::new();
        match event {
            Event::Tick => {}
            Event::Asked { slots, reply } => self.polls.push_back((slots, reply)),
            Event::Unread(Ok(Answer::Work(envelope))) => {
                let delivery = &envelope.lease.delivery;
                let running = self.held.get_mut(delivery).filter(|held| held.lease == envelope.lease && matches!(held.handler, Handler::Running));
                match (running, self.stopping) {
                    (Some(held), Some(_)) if self.channel == Channel::Queue => self.owed.push_back(held.release()),
                    (Some(_), Some(_)) => {
                        self.held.remove(delivery);
                    }
                    (Some(held), None) => {
                        self.buffered.push_front(held.lease.delivery.clone());
                        held.handler = Handler::Buffered(envelope);
                    }
                    (None, _) => {}
                }
            }
            Event::Unread(answer @ (Ok(Answer::Cancel(_) | Answer::Shutdown) | Err(_))) => self.answers.push_front(answer),
            Event::Completed { complete: Complete { id, delivery, outcome }, reply } => match self.held.get_mut(&delivery) {
                Some(held) if held.lease.id == id && held.deadline > self.now && held.handler.leased() => {
                    self.owed.push_back(held.settle(Next::of(&self.retry, held.lease.attempt, outcome)));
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
                    Some(held) if held.lease.id == *id && held.deadline > self.now && held.handler.leased() => {
                        self.journaling += 1;
                        Command::Journal { delivery: Some(delivery.clone()), call, reply }
                    }
                    Some(_) | None => Command::Replied { reply, result: Err(WorkerError::Unheld { id: id.clone(), delivery: delivery.clone() }) },
                },
            }),
            Event::Journaled { delivery, result, reply } => {
                self.journaling -= 1;
                self.idle = Idle::Ready;
                match (delivery, &result) {
                    (Some(released), Ok(Reply::Sleep(false) | Reply::Wait(None))) => {
                        self.held.remove(&released);
                    }
                    (Some(delivery), Err(failed)) => match failed.code() {
                        Some(Code::Lapsed) => answers::lose(self, .., &delivery..=&delivery),
                        Some(Code::Diverged) => self.held.get_mut(&delivery).filter(|held| held.handler.leased()).into_iter().for_each(|held| {
                            let running = matches!(held.handler, Handler::Running);
                            let settlement = held.settle(Next::Dead(Cause::Diverged));
                            self.answers.extend(running.then(|| Ok(Answer::Cancel(Cancel { lease: settlement.lease.clone(), reason: Reason::Lost }))));
                            self.owed.push_back(settlement);
                        }),
                        _ => {}
                    },
                    _ => {}
                }
                commands.push(Command::Replied { reply, result });
            }
            Event::Sent => self.idle = Idle::Ready,
            Event::Answered { result } => answers::answered(self, result, &mut commands),
            Event::ShutdownAsked(stop) => {
                self.stopping.get_or_insert(self.now + stop.grace.get());
                match self.channel {
                    Channel::Queue => self.owed.extend(self.buffered.drain(..).filter_map(|delivery| self.held.get_mut(&delivery).map(Held::release))),
                    Channel::Stream => self.buffered.drain(..).for_each(|delivery| {
                        self.held.remove(&delivery);
                    }),
                }
            }
        }

        let (now, timeout) = (self.now, self.timeout);
        let timed = self.held.values_mut().filter(|held| matches!(held.handler, Handler::Running) && timeout.is_some_and(|limit| held.since + limit <= now));
        self.answers.extend(timed.map(|held| {
            held.handler = Handler::Cancelled;
            Ok(Answer::Cancel(Cancel { lease: held.lease.clone(), reason: Reason::Timeout }))
        }));
        answers::lose(self, ..=now, ..);

        self.stopping.into_iter().for_each(|until| {
            let ending = self.held.values_mut().filter(|held| now >= until && held.handler.leased());
            self.owed.extend(ending.map(|held| {
                self.answers.extend(matches!(held.handler, Handler::Running).then(|| Ok(Answer::Cancel(Cancel { lease: held.lease.clone(), reason: Reason::Shutdown }))));
                held.release()
            }));
            let ended = self.released && self.quiet() && !self.answers.iter().any(|answer| matches!(answer, Ok(Answer::Shutdown)));
            match (ended, self.polls.iter().all(|(_, reply)| reply.is_closed()), self.answers.is_empty()) {
                (true, true, true) => self.exited = true,
                (true, _, _) => self.answers.push_back(Ok(Answer::Shutdown)),
                (false, _, _) => {}
            }
        });

        self.polls.retain(|(_, reply)| !reply.is_closed());
        commands.extend(iter::from_fn(|| {
            let answer = (!self.exited && !self.polls.is_empty()).then(|| self.answers.pop_front()).flatten()?;
            let (_, reply) = self.polls.pop_front()?;
            self.exited = matches!(answer, Ok(Answer::Shutdown));
            Some(Command::Answer { reply, answer })
        }));
        let cutoff = self.stopping.map(|grace| grace + LEASE);
        self.exited |= cutoff.is_some_and(|until| until <= now);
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
        let waiting = if self.exited {
            commands.retain(|command| !matches!(command, Command::Journal { .. }));
            Command::Exit
        } else {
            let idle = match self.idle {
                Idle::Until(until) => Some(until),
                Idle::Ready | Idle::Asleep => None,
            };
            let handler_timeout = self.held.values().filter(|held| matches!(held.handler, Handler::Running)).filter_map(|held| timeout.map(|limit| held.since + limit)).min();
            let held = self.held.values().flat_map(|held| [Some(held.deadline), held.deadline.checked_sub(RENEW_AFTER), held.busy]);
            let coming = self.schedule.as_ref().and_then(|(cron, _)| cron.following(self.wall)).map(|slot| now + slot.duration_since(self.wall).unsigned_abs());
            let ahead = iter::chain([self.rest, idle, self.stopping, cutoff, coming], held).flatten().filter(|&instant| instant > now).min();
            Command::Wait { until: iter::chain(handler_timeout, ahead).min() }
        };
        commands.push(waiting);
        commands
    }

    // --- [REQUESTS]

    fn quiet(&self) -> bool {
        let holding = self.held.values().any(|held| held.handler.handed());
        self.flight.is_none() && self.owed.is_empty() && self.journaling == 0 && !holding
    }

    fn call(&mut self) -> Option<Request> {
        let (now, timeout) = (self.now, self.timeout);
        let renewals = self.held.values().filter(|held| {
            let resumable = match held.handler {
                Handler::Running => true,
                Handler::Buffered(_) => true,
                Handler::Cancelled => false,
                Handler::Settling => self.stopping.is_none_or(|grace| now < grace) && self.replies.contains_key(&held.lease.delivery),
            };
            let in_time = matches!(held.handler, Handler::Buffered(_)) || timeout.is_none_or(|limit| now < held.since + limit);
            resumable && in_time && held.deadline > now
        });
        #[cfg(feature = "postgres")]
        let deadline = renewals.clone().filter_map(|held| {
            let due = held.deadline.checked_sub(RENEW_AFTER)?;
            Some(held.busy.map_or(due, |until| due.max(until)))
        }).filter(|&due| due > now).min();
        let mut due = renewals.filter(|held| held.deadline <= now + RENEW_AFTER && held.busy.is_none_or(|until| until <= now));
        due.next()
            .map(|first| Request::Renew {
                at: now,
                #[cfg(feature = "postgres")]
                deadline: due.clone().map(|held| held.deadline).fold(first.deadline, Instant::min),
                leases: iter::once(first).chain(due).map(|held| held.lease.clone()).collect(),
            })
            .or_else(|| {
                let (settlements, waiting) =
                    self.owed.drain(..).partition::<VecDeque<_>, _>(|settlement| self.held.get(&settlement.lease.delivery).and_then(|held| held.busy).is_none_or(|until| until <= now));
                self.owed = waiting;
                (!settlements.is_empty()).then(|| Request::Settle {
                    settlements: settlements.into(),
                    #[cfg(feature = "postgres")]
                    deadline,
                })
            })
            .or_else(|| {
                let (cron, fired) = self.schedule.as_ref().filter(|_| self.stopping.is_none())?;
                let slot = cron.newest(self.wall).filter(|&newest| fired.is_none_or(|previous| previous < newest))?;
                Some(Request::Fire {
                    slot,
                    #[cfg(feature = "postgres")]
                    deadline,
                })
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
                    Channel::Stream => usize::from(slots > 0 && self.held.is_empty()),
                };
                let count = u16::try_from(free).ok().and_then(NonZero::new).filter(|_| ready && self.stopping.is_none())?;
                Some(Request::Lease {
                    count,
                    #[cfg(feature = "postgres")]
                    deadline,
                })
            })
            .or_else(|| (self.stopping.is_some() && !self.released && self.quiet()).then_some(Request::Release))
            .inspect(|request| {
                self.flight = Some(match request {
                    Request::Renew { .. } => Flight::Renew,
                    Request::Settle { settlements, .. } => Flight::Settle(settlements.clone()),
                    Request::Fire { .. } => Flight::Fire,
                    Request::Lease { .. } => Flight::Lease { at: now },
                    Request::Release => Flight::Release,
                });
            })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn key(id: &str, name: &str) -> String { uuid::Uuid::from_bytes(Md5::digest(format!("{id}/key:{name}")).into()).hyphenated().to_string() }
