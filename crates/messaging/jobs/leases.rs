use core::num::NonZero;
use core::ops::RangeBounds;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
#[cfg(feature = "postgres")]
use std::sync::Weak;

use jiff::Timestamp;
use md5::{Digest, Md5};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::errors::{Code, Fault};
use crate::protocol::{Answer, Attempts, Call, Cancel, Channel, Complete, DeadCause, Envelope, Lease, Outcome, PositiveDuration, Reason, Reply, Retry, Stop};
use crate::schedule::Cron;
use crate::worker::Config;

// --- [TYPES] ---------------------------------------------------------------------------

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

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    Done,
    Retry(Duration),
    Release,
    Dead(DeadCause),
}

impl Next {
    pub(crate) fn of(retry: &Retry, lease: &Lease, outcome: Outcome) -> Self {
        let attempt = lease.attempt.get();
        let backoff = || {
            let cap = retry.cap.get().as_micros();
            let scale = 1_u128 << (attempt - 1).min(u64::BITS - 1);
            let ceiling = retry.initial.get().as_micros().saturating_mul(scale).min(cap);
            let chosen = if retry.jitter {
                let seed = Md5::new().chain_update(&lease.id).chain_update(attempt.to_be_bytes());
                let fraction = u128::from_be_bytes(seed.finalize().into()) >> u64::BITS;
                let half = ceiling.midpoint(0);
                (half + ((fraction * (ceiling - half)) >> u64::BITS)).max(1)
            } else {
                ceiling
            };
            Duration::from_micros(u64::try_from(chosen).unwrap_or(u64::MAX))
        };
        match outcome {
            Outcome::Completed => Self::Done,
            Outcome::Failed => Self::Dead(DeadCause::Failed),
            Outcome::Diverged => Self::Dead(DeadCause::Diverged),
            Outcome::Retry { delay: _ } if attempt >= retry.attempts.get() => Self::Dead(DeadCause::Attempts),
            Outcome::Retry { delay } => Self::Retry(delay.map_or_else(backoff, PositiveDuration::get)),
        }
    }

    #[cfg(feature = "postgres")]
    pub(crate) const fn parameters(self) -> (&'static str, Option<Duration>) {
        match self {
            Self::Done => ("done", None),
            Self::Retry(delay) => ("retry", Some(delay)),
            Self::Release => ("release", None),
            Self::Dead(DeadCause::Failed) => ("failed", None),
            Self::Dead(DeadCause::Attempts) => ("attempts", None),
            Self::Dead(DeadCause::Diverged) => ("diverged", None),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Settlement {
    pub(crate) lease: Lease,
    pub(crate) next: Next,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Lane {
    Lease,
    Renew,
    Settle,
    Fire,
    Release,
}

#[derive(Debug)]
pub(crate) enum Request {
    Lease { count: NonZero<u16>, duration: Duration, attempts: Attempts },
    Renew { at: Instant, leases: Vec<Lease>, duration: Duration },
    Settle { settlements: Vec<Settlement> },
    Fire { slot: Timestamp },
    Release,
}

impl Request {
    pub(crate) const fn lane(&self) -> Lane {
        match self {
            Self::Lease { .. } => Lane::Lease,
            Self::Renew { .. } => Lane::Renew,
            Self::Settle { .. } => Lane::Settle,
            Self::Fire { .. } => Lane::Fire,
            Self::Release => Lane::Release,
        }
    }
}

#[derive(Debug)]
pub(crate) enum Answered {
    Leased { envelopes: Vec<Envelope>, again: Option<Instant>, deadline: Option<Instant> },
    Renewed { at: Instant, statuses: Vec<(Lease, Status)> },
    Settled(Vec<(Settlement, Status)>),
    Fired { slot: Timestamp },
    Released,
}

#[derive(Debug)]
pub(crate) enum Event {
    Tick,
    Asked {
        slots: u16,
        reply: oneshot::Sender<Result<Answer, Fault>>,
    },
    Unread(Result<Answer, Fault>),
    #[cfg(feature = "postgres")]
    Committing {
        lease: Lease,
        owner: Weak<()>,
        answer: oneshot::Sender<Result<(), Fault>>,
    },
    #[cfg(feature = "postgres")]
    DirectFault {
        lease: Lease,
        error: Fault,
    },
    Completed {
        complete: Complete,
        reply: oneshot::Sender<Result<(), Fault>>,
    },
    Called {
        call: Call,
        reply: oneshot::Sender<Result<Reply, Fault>>,
    },
    Journaled {
        delivery: Option<String>,
        result: Result<Reply, Fault>,
        reply: oneshot::Sender<Result<Reply, Fault>>,
    },
    Sent,
    Answered {
        lane: Lane,
        result: Result<Answered, Fault>,
    },
    ShutdownAsked(Stop),
}

#[derive(Debug)]
pub(crate) enum Command {
    Call(Request),
    Journal { delivery: Option<String>, call: Call, reply: oneshot::Sender<Result<Reply, Fault>> },
    Answer { reply: oneshot::Sender<Result<Answer, Fault>>, answer: Result<Answer, Fault> },
    Completed { reply: oneshot::Sender<Result<(), Fault>>, result: Result<(), Fault> },
    Replied { reply: oneshot::Sender<Result<Reply, Fault>>, result: Result<Reply, Fault> },
    Wait { until: Option<Instant> },
    Exit,
}

#[derive(Debug)]
enum Handler {
    Buffered(Envelope),
    Running,
    Cancelled,
    Settling(Option<oneshot::Sender<Result<(), Fault>>>),
}

impl Handler {
    const fn leased(&self) -> bool {
        match self {
            Self::Running | Self::Cancelled => true,
            Self::Buffered(_) | Self::Settling(_) => false,
        }
    }

    const fn handed(&self) -> bool {
        match self {
            Self::Running | Self::Cancelled | Self::Settling(_) => true,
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
        let next = match self.handler {
            Handler::Buffered(_) => Next::Release,
            Handler::Running | Handler::Cancelled | Handler::Settling(_) => Next::Retry(Duration::ZERO),
        };
        self.settle(next, None)
    }

    fn settle(&mut self, next: Next, reply: Option<oneshot::Sender<Result<(), Fault>>>) -> Settlement {
        self.handler = Handler::Settling(reply);
        Settlement { lease: self.lease.clone(), next }
    }
}

#[derive(Debug, Default)]
struct Flights {
    lease: Option<(Instant, bool)>,
    renewing: BTreeSet<String>,
    settling: Vec<Settlement>,
    firing: bool,
    releasing: bool,
}

impl Flights {
    fn quiet(&self) -> bool { self.lease.is_none() && self.renewing.is_empty() && self.settling.is_empty() && !self.firing && !self.releasing }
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
    lease: Duration,
    poll_interval: Duration,
    schedule: Option<(Cron, Option<Timestamp>)>,
    now: Instant,
    wall: Timestamp,
    held: BTreeMap<String, Held>,
    buffered: VecDeque<String>,
    polls: VecDeque<(u16, oneshot::Sender<Result<Answer, Fault>>)>,
    answers: VecDeque<Result<Answer, Fault>>,
    owed: VecDeque<Settlement>,
    #[cfg(feature = "postgres")]
    committing: Vec<Weak<()>>,
    flights: Flights,
    rest: BTreeMap<Lane, Instant>,
    idle: Idle,
    stopping: Option<Instant>,
    journaling: usize,
    released: bool,
    exited: bool,
}

impl Machine {
    // --- [OPEN]

    pub(crate) fn new(channel: Channel, config: Config, now: Instant, wall: Timestamp) -> Self {
        Self {
            channel,
            retry: config.retry,
            timeout: config.timeout.map(PositiveDuration::get),
            lease: config.lease.map_or(LEASE, PositiveDuration::get),
            poll_interval: config.poll_interval.map_or(REST, PositiveDuration::get),
            schedule: config.schedule.map(|cron| (cron, None)),
            now,
            wall,
            held: BTreeMap::new(),
            buffered: VecDeque::new(),
            polls: VecDeque::new(),
            answers: VecDeque::new(),
            owed: VecDeque::new(),
            #[cfg(feature = "postgres")]
            committing: Vec::new(),
            flights: Flights::default(),
            rest: BTreeMap::new(),
            idle: Idle::Ready,
            stopping: None,
            journaling: 0,
            released: false,
            exited: false,
        }
    }

    pub(crate) fn step(&mut self, event: Event, observed_at: Instant, wall: Timestamp) -> Vec<Command> {
        (self.now, self.wall) = (observed_at, wall);
        let mut commands = Vec::new();
        match event {
            Event::Tick => {}
            Event::Asked { slots, reply } => self.polls.push_back((slots, reply)),
            Event::Unread(Ok(Answer::Work(envelope))) => {
                let delivery = &envelope.lease.delivery;
                let running = self.held.get_mut(delivery).filter(|held| held.lease == envelope.lease && matches!(held.handler, Handler::Running));
                match (running, self.stopping) {
                    (Some(held), Some(_)) if self.channel == Channel::Queue => self.owed.push_back(held.settle(Next::Release, None)),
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
            #[cfg(feature = "postgres")]
            Event::Committing { lease, owner, answer } =>
                if owner.strong_count() > 0 {
                    self.committing.push(owner);
                    self.release_held(Some(&lease), &lease.delivery, &mut commands);
                    self.idle = Idle::Ready;
                    commands.push(Command::Completed { reply: answer, result: Ok(()) });
                },
            #[cfg(feature = "postgres")]
            Event::DirectFault { lease, error } => self.journal_fault(Some(&lease), &lease.delivery, &error),
            Event::Completed { complete: Complete { id, delivery, outcome }, reply } => match self.held.get_mut(&delivery) {
                Some(held) if held.lease.id == id && held.deadline > self.now && held.handler.leased() => {
                    self.owed.push_back(held.settle(Next::of(&self.retry, &held.lease, outcome), Some(reply)));
                }
                Some(_) | None => commands.push(Command::Completed { reply, result: Err(Fault::Unheld { id, delivery }) }),
            },
            Event::Called { call, reply } => commands.push(match &call {
                Call::Key { id, name } => Command::Replied { reply, result: Ok(Reply::Key(key(id, name).to_string())) },
                Call::Emit { queue: _, name: _, payload: _ } => {
                    self.journaling += 1;
                    Command::Journal { delivery: None, call, reply }
                }
                Call::Step { id, delivery, name: _, result: _ } | Call::Sleep { id, delivery, duration: _ } | Call::Wait { id, delivery, name: _, timeout: _ } => match self.held.get(delivery) {
                    Some(held) if held.lease.id == *id && held.deadline > self.now && held.handler.leased() => {
                        self.journaling += 1;
                        Command::Journal { delivery: Some(delivery.clone()), call, reply }
                    }
                    Some(_) | None => Command::Replied { reply, result: Err(Fault::Unheld { id: id.clone(), delivery: delivery.clone() }) },
                },
            }),
            Event::Journaled { delivery, result, reply } => {
                self.journaling -= 1;
                self.idle = Idle::Ready;
                match (delivery, &result) {
                    (Some(released), Ok(Reply::Sleep(false) | Reply::Wait(None))) => self.release_held(None, &released, &mut commands),
                    (Some(delivery), Err(failed)) => self.journal_fault(None, &delivery, failed),
                    _ => {}
                }
                commands.push(Command::Replied { reply, result });
            }
            Event::Sent => {
                self.idle = Idle::Ready;
                self.flights.lease.iter_mut().for_each(|(_, changed)| *changed = true);
            }
            Event::Answered { lane, result } => answered(self, lane, result, &mut commands),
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

        #[cfg(feature = "postgres")]
        self.committing.retain(|active| active.strong_count() > 0);
        let (now, timeout) = (self.now, self.timeout);
        let timed = self.held.values_mut().filter(|held| matches!(held.handler, Handler::Running) && timeout.is_some_and(|limit| held.since + limit <= now));
        self.answers.extend(timed.map(|held| {
            held.handler = Handler::Cancelled;
            Ok(Answer::Cancel(Cancel { lease: held.lease.clone(), reason: Reason::Timeout }))
        }));
        lose(self, ..=now, ..);

        self.stopping.into_iter().for_each(|until| {
            let ending = self.held.values_mut().filter(|held| now >= until && held.handler.leased());
            self.owed.extend(ending.filter_map(|held| {
                self.answers.extend(matches!(held.handler, Handler::Running).then(|| Ok(Answer::Cancel(Cancel { lease: held.lease.clone(), reason: Reason::Shutdown }))));
                match self.channel {
                    Channel::Queue => Some(held.release()),
                    Channel::Stream => {
                        held.handler = Handler::Cancelled;
                        held.deadline = now;
                        None
                    }
                }
            }));
            let ended = self.released && self.quiet() && !self.answers.iter().any(|answer| matches!(answer, Ok(Answer::Shutdown)));
            match (ended, self.polls.iter().all(|(_, reply)| reply.is_closed()), self.answers.is_empty()) {
                (true, true, true) => self.exited = true,
                (true, _, _) => self.answers.push_back(Ok(Answer::Shutdown)),
                (false, _, _) => {}
            }
        });

        lose(self, ..=now, ..);
        self.polls.retain(|(_, reply)| !reply.is_closed());
        commands.extend(iter::from_fn(|| {
            let answer = (!self.exited && !self.polls.is_empty()).then(|| self.answers.pop_front()).flatten()?;
            let (_, reply) = self.polls.pop_front()?;
            self.exited = matches!(answer, Ok(Answer::Shutdown));
            Some(Command::Answer { reply, answer })
        }));
        let cutoff = self.stopping.map(|grace| grace + self.lease);
        self.exited |= cutoff.is_some_and(|until| until <= now);
        commands.extend(iter::from_fn(|| {
            let serial = self.channel == Channel::Stream && self.held.values().any(|held| held.handler.handed());
            let at = self.polls.iter().position(|(slots, _)| *slots > 0 && !serial && !self.exited)?;
            let envelope = iter::from_fn(|| self.buffered.pop_front()).find_map(|delivery| {
                let held = self.held.get_mut(&delivery)?;
                let Handler::Buffered(_) = held.handler else { return None };
                match mem::replace(&mut held.handler, Handler::Running) {
                    Handler::Buffered(envelope) => Some(envelope),
                    Handler::Running | Handler::Cancelled | Handler::Settling(_) => None,
                }
            })?;
            let (_, reply) = self.polls.remove(at)?;
            Some(Command::Answer { reply, answer: Ok(Answer::Work(envelope)) })
        }));

        self.rest.retain(|_, until| *until > now);
        commands.extend(iter::from_fn(|| (!self.exited).then(|| self.request()).flatten().map(Command::Call)));
        let waiting = if self.exited {
            commands.retain(|command| !matches!(command, Command::Journal { .. }));
            Command::Exit
        } else {
            let idle = match self.idle {
                Idle::Until(until) => Some(until),
                Idle::Ready | Idle::Asleep => None,
            };
            let handler_timeout = self.held.values().filter(|held| matches!(held.handler, Handler::Running)).filter_map(|held| timeout.map(|limit| held.since + limit)).min();
            let held = self.held.values().flat_map(|held| [Some(held.deadline), held.deadline.checked_sub(self.lease / 2), held.busy]);
            let coming = self
                .schedule
                .as_ref()
                .and_then(|(cron, _)| cron.following(self.wall))
                .and_then(|slot| now.checked_add(slot.duration_since(self.wall).max(jiff::SignedDuration::ZERO).unsigned_abs().min(Duration::from_mins(1))));
            let ahead = [idle, self.stopping, cutoff, coming].into_iter().chain(held).flatten().chain(self.rest.values().copied()).filter(|&instant| instant > now).min();
            Command::Wait { until: iter::chain(handler_timeout, ahead).min() }
        };
        commands.push(waiting);
        commands
    }

    fn release_held(&mut self, lease: Option<&Lease>, delivery: &str, commands: &mut Vec<Command>) {
        self.held.get(delivery).is_some_and(|held| lease.is_none_or(|expected| held.lease == *expected)).then(|| self.held.remove(delivery)).flatten().into_iter().for_each(|held| {
            self.owed.retain(|settlement| settlement.lease != held.lease);
            match held.handler {
                Handler::Settling(Some(reply)) => commands.push(Command::Completed { reply, result: Err(Fault::Unheld { id: held.lease.id, delivery: held.lease.delivery }) }),
                Handler::Settling(None) | Handler::Running | Handler::Cancelled | Handler::Buffered(_) => {}
            }
        });
    }

    fn journal_fault(&mut self, lease: Option<&Lease>, delivery: &String, error: &Fault) {
        let expected = |held: &Held| lease.is_none_or(|wanted| held.lease == *wanted);
        match error.code() {
            Some(Code::Lapsed) => match self.held.get(delivery) {
                Some(held) if expected(held) => lose(self, .., delivery..=delivery),
                Some(_) | None => {}
            },
            Some(Code::Diverged) => match self.held.get_mut(delivery) {
                Some(held) if held.handler.leased() && expected(held) => {
                    let running = matches!(held.handler, Handler::Running);
                    let settlement = held.settle(Next::Dead(DeadCause::Diverged), None);
                    self.answers.extend(running.then(|| Ok(Answer::Cancel(Cancel { lease: settlement.lease.clone(), reason: Reason::Lost }))));
                    self.owed.push_back(settlement);
                }
                Some(_) | None => {}
            },
            _ => {}
        }
    }

    // --- [REQUESTS]

    fn quiet(&self) -> bool {
        let holding = self.held.values().any(|held| held.handler.handed());
        #[cfg(feature = "postgres")]
        let committing = !self.committing.is_empty();
        #[cfg(not(feature = "postgres"))]
        let committing = false;
        self.flights.quiet() && self.owed.is_empty() && self.journaling == 0 && !holding && !committing
    }

    fn request(&mut self) -> Option<Request> {
        let (now, timeout, duration) = (self.now, self.timeout, self.lease);
        let stream = self.channel == Channel::Stream;
        let due = |lane| !self.rest.contains_key(&lane);
        let renew = || {
            let held = self.held.values().filter(|held| {
                let resumable = match &held.handler {
                    Handler::Buffered(_) | Handler::Running => true,
                    Handler::Cancelled => false,
                    Handler::Settling(reply) => self.stopping.is_none_or(|grace| now < grace) && reply.is_some(),
                };
                let in_time = matches!(held.handler, Handler::Buffered(_) | Handler::Settling(_)) || timeout.is_none_or(|limit| now < held.since + limit);
                resumable
                    && in_time
                    && held.deadline > now
                    && held.deadline <= now + duration / 2
                    && held.busy.is_none_or(|until| until <= now)
                    && !self.flights.settling.iter().any(|sent| sent.lease.delivery == held.lease.delivery)
            });
            let leases = held.map(|held| held.lease.clone()).collect::<Vec<_>>();
            (!leases.is_empty()).then_some(Request::Renew { at: now, leases, duration })
        };
        let settle = |owed: &mut VecDeque<Settlement>| {
            let (settlements, waiting) = owed.drain(..).partition::<VecDeque<_>, _>(|settlement| {
                let delivery = &settlement.lease.delivery;
                !self.flights.renewing.contains(delivery) && self.held.get(delivery).and_then(|held| held.busy).is_none_or(|until| until <= now)
            });
            *owed = waiting;
            (!settlements.is_empty()).then(|| Request::Settle { settlements: settlements.into() })
        };
        let fire = || {
            let (cron, fired) = self.schedule.as_ref().filter(|_| self.stopping.is_none())?;
            let slot = cron.newest(self.wall).filter(|&newest| fired.is_none_or(|previous| previous < newest))?;
            Some(Request::Fire { slot })
        };
        let acquire = || {
            let ready = match self.idle {
                Idle::Ready => true,
                Idle::Until(until) => until <= now,
                Idle::Asleep => false,
            };
            let slots = self.polls.iter().map(|(slots, _)| *slots).max().unwrap_or_default();
            let free = match self.channel {
                Channel::Queue => slots.saturating_sub(u16::try_from(self.buffered.len()).unwrap_or(u16::MAX)),
                Channel::Stream => slots * u16::from(self.held.is_empty()),
            };
            let count = NonZero::new(free).filter(|_| ready && self.stopping.is_none())?;
            Some(Request::Lease { count, duration, attempts: self.retry.attempts })
        };
        let request = (due(Lane::Renew) && self.flights.renewing.is_empty() && (!stream || self.flights.settling.is_empty()))
            .then(renew)
            .flatten()
            .or_else(|| (due(Lane::Settle) && self.flights.settling.is_empty() && (!stream || self.flights.renewing.is_empty())).then(|| settle(&mut self.owed)).flatten())
            .or_else(|| (due(Lane::Fire) && !self.flights.firing && !stream).then(fire).flatten())
            .or_else(|| (due(Lane::Lease) && self.flights.lease.is_none()).then(acquire).flatten())
            .or_else(|| (due(Lane::Release) && self.stopping.is_some() && !self.released && self.quiet()).then_some(Request::Release))?;
        match &request {
            Request::Lease { .. } => self.flights.lease = Some((now, false)),
            Request::Renew { leases, .. } => self.flights.renewing.extend(leases.iter().map(|lease| lease.delivery.clone())),
            Request::Settle { settlements } => self.flights.settling.clone_from(settlements),
            Request::Fire { .. } => self.flights.firing = true,
            Request::Release => self.flights.releasing = true,
        }
        Some(request)
    }
}

// --- [RESULTS] -------------------------------------------------------------------------

fn answered(machine: &mut Machine, lane: Lane, result: Result<Answered, Fault>, commands: &mut Vec<Command>) {
    let complete = |state: &mut Machine, lease: &Lease, outcome| {
        let matched = state.held.get(&lease.delivery).is_some_and(|held| held.lease == *lease && matches!(held.handler, Handler::Settling(_)));
        match matched.then(|| state.held.remove(&lease.delivery)).flatten()?.handler {
            Handler::Settling(Some(reply)) => Some(Command::Completed { reply, result: outcome }),
            Handler::Settling(None) | Handler::Running | Handler::Cancelled | Handler::Buffered(_) => None,
        }
    };
    let (acquisition, settlements) = match lane {
        Lane::Lease => (machine.flights.lease.take(), Vec::new()),
        Lane::Renew => {
            machine.flights.renewing.clear();
            (None, Vec::new())
        }
        Lane::Settle => (None, mem::take(&mut machine.flights.settling)),
        Lane::Fire => {
            machine.flights.firing = false;
            (None, Vec::new())
        }
        Lane::Release => {
            machine.flights.releasing = false;
            (None, Vec::new())
        }
    };
    let (asked, changed) = acquisition.unwrap_or((machine.now, false));
    match result {
        Ok(Answered::Leased { envelopes, again, deadline }) => {
            machine.idle = match (changed || !envelopes.is_empty(), again) {
                (true, _) => Idle::Ready,
                (false, Some(until)) => Idle::Until(until),
                (false, None) => Idle::Asleep,
            };
            envelopes.into_iter().for_each(|envelope| {
                let lease = envelope.lease.clone();
                let delivery = lease.delivery.clone();
                let mut held = Held { lease, since: asked, deadline: deadline.unwrap_or(asked + machine.lease), busy: None, handler: Handler::Buffered(envelope) };
                match (machine.stopping, machine.channel) {
                    (Some(_), Channel::Queue) => {
                        machine.owed.push_back(held.release());
                        machine.held.insert(delivery, held);
                    }
                    (Some(_), Channel::Stream) => {}
                    (None, _) => {
                        machine.buffered.push_back(delivery.clone());
                        machine.held.insert(delivery, held);
                    }
                }
            });
        }
        Ok(Answered::Renewed { at, statuses }) => statuses.into_iter().for_each(|(lease, status)| match (machine.held.get_mut(&lease.delivery).filter(|held| held.lease == lease), status) {
            (Some(held), Status::Applied) => (held.deadline, held.busy) = (held.deadline.max(at + machine.lease), None),
            #[cfg(feature = "postgres")]
            (Some(held), Status::Busy) => held.busy = Some(machine.now + machine.poll_interval),
            (Some(held), Status::Lost) if matches!(held.handler, Handler::Settling(_)) => held.deadline = held.deadline.min(machine.now),
            (Some(_), Status::Lost) => match machine.channel {
                Channel::Queue => lose(machine, .., &lease.delivery..=&lease.delivery),
                Channel::Stream => lose(machine, .., ..),
            },
            (None, _) => {}
        }),
        Ok(Answered::Settled(statuses)) => {
            machine.idle = Idle::Ready;
            let mut remaining = settlements.into_iter().map(|settlement| (settlement.lease.delivery.clone(), settlement)).collect::<BTreeMap<_, _>>();
            statuses.into_iter().for_each(|(answer, status)| {
                let matched = remaining.get(&answer.lease.delivery).is_some_and(|pending| pending.lease == answer.lease).then(|| remaining.remove(&answer.lease.delivery)).flatten();
                match (matched, status) {
                    #[cfg(feature = "postgres")]
                    (Some(settlement), Status::Busy) => match machine.held.get_mut(&settlement.lease.delivery) {
                        Some(held) if held.lease == settlement.lease && matches!(held.handler, Handler::Settling(_)) => {
                            held.busy = Some(machine.now + machine.poll_interval);
                            machine.owed.push_back(settlement);
                        }
                        Some(_) | None => {}
                    },
                    (Some(settlement), Status::Applied) => commands.extend(complete(machine, &settlement.lease, Ok(()))),
                    (Some(settlement), Status::Lost) =>
                        commands.extend(complete(machine, &settlement.lease, Err(Fault::Unheld { id: settlement.lease.id.clone(), delivery: settlement.lease.delivery.clone() }))),
                    (None, _) => {}
                }
            });
            (!remaining.is_empty()).then(|| {
                machine.rest.insert(Lane::Settle, machine.now + machine.poll_interval);
                machine.owed.extend(remaining.into_values());
            });
        }
        Ok(Answered::Fired { slot }) => {
            machine.idle = Idle::Ready;
            machine.schedule.iter_mut().for_each(|(_, fired)| *fired = Some(slot));
        }
        Ok(Answered::Released) => machine.released = true,
        Err(failure) => {
            machine.rest.insert(lane, machine.now + machine.poll_interval);
            #[cfg(feature = "postgres")]
            let uncertain = matches!(failure, Fault::CommitUnknown { .. });
            #[cfg(not(feature = "postgres"))]
            let uncertain = false;
            match (lane, failure.transient(), uncertain) {
                (Lane::Settle, true, _) | (Lane::Settle, _, true) => {
                    machine.owed.extend(settlements);
                }
                (Lane::Settle, false, false) => commands.extend(settlements.into_iter().filter_map(|settlement| complete(machine, &settlement.lease, Err(failure.clone())))),
                (Lane::Release, true, _) if machine.stopping.is_some_and(|until| until > machine.now) => {}
                (Lane::Release, _, _) => {
                    machine.released = true;
                    machine.answers.push_back(Err(failure));
                }
                (Lane::Lease, _, true) => {
                    machine.rest.insert(Lane::Lease, machine.now + machine.lease);
                    machine.answers.push_back(Err(failure));
                }
                (Lane::Lease | Lane::Renew | Lane::Fire, false, false) => machine.answers.push_back(Err(failure)),
                (Lane::Lease | Lane::Renew | Lane::Fire, _, _) => {}
            }
        }
    }
}

fn lose(machine: &mut Machine, deadlines: impl RangeBounds<Instant>, deliveries: impl RangeBounds<String>) {
    let losses = machine.held.extract_if(deliveries, |_, held| !matches!(held.handler, Handler::Settling(_)) && deadlines.contains(&held.deadline));
    let buffered = losses.fold(false, |dropped, (_, held)| match held.handler {
        Handler::Running => {
            machine.answers.push_back(Ok(Answer::Cancel(Cancel { lease: held.lease, reason: Reason::Lost })));
            dropped
        }
        Handler::Buffered(_) => true,
        Handler::Cancelled | Handler::Settling(_) => dropped,
    });
    buffered.then(|| machine.buffered.retain(|delivery| machine.held.contains_key(delivery)));
}

pub(crate) fn key(id: &str, name: &str) -> uuid::Uuid { uuid::Uuid::from_bytes(Md5::new().chain_update(id).chain_update(b"/key:").chain_update(name).finalize().into()) }
