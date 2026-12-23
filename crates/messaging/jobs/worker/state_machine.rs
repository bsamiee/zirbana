use core::num::NonZero;
use core::ops::RangeBounds;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
#[cfg(feature = "postgres")]
use std::sync::Weak;

use jiff::Timestamp;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::{Shutdown, WorkerConfig, WorkerEvent};
use crate::dead_letters::DeadLetterCause;
use crate::duration::PositiveDuration;
use crate::errors::{ErrorCode, JobsError};
use crate::job::{Cancellation, CancellationReason, Completion, Envelope, Lease, Outcome};
use crate::queue::QueueKind;
use crate::retry::{Attempts, RetryPolicy};
use crate::schedule::{Cron, MissedTimes};
use crate::workflow::{HandlerRequest, HandlerResponse, idempotency_key};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DEFAULT_LEASE: Duration = Duration::from_secs(30);
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "lowercase"))]
pub(crate) enum LeaseStatus {
    Applied,
    #[cfg(feature = "postgres")]
    Busy,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Disposition {
    Done,
    Retry(Duration),
    Release,
    Dead(DeadLetterCause),
}

impl Disposition {
    pub(crate) fn decide(retry: &RetryPolicy, lease: &Lease, outcome: Outcome) -> Self {
        let attempt = lease.attempt.get();
        match outcome {
            Outcome::Completed => Self::Done,
            Outcome::Failed => Self::Dead(DeadLetterCause::Failed),
            Outcome::Diverged => Self::Dead(DeadLetterCause::Diverged),
            Outcome::Retry { delay: _ } if attempt >= retry.attempts.get() => Self::Dead(DeadLetterCause::Attempts),
            Outcome::Retry { delay } => Self::Retry(delay.map_or_else(|| retry.backoff(&lease.id, lease.attempt), PositiveDuration::get)),
        }
    }

    #[cfg(feature = "postgres")]
    pub(crate) const fn parameters(self) -> (&'static str, Option<Duration>) {
        match self {
            Self::Done => ("done", None),
            Self::Retry(delay) => ("retry", Some(delay)),
            Self::Release => ("release", None),
            Self::Dead(DeadLetterCause::Failed) => ("failed", None),
            Self::Dead(DeadLetterCause::Attempts) => ("attempts", None),
            Self::Dead(DeadLetterCause::Diverged) => ("diverged", None),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Settlement {
    pub(crate) lease: Lease,
    pub(crate) disposition: Disposition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RequestKind {
    Lease,
    Renew,
    Settle,
    EnqueueScheduled,
    Release,
}

#[derive(Debug)]
pub(crate) enum Request {
    Lease { count: NonZero<u16>, duration: Duration, attempts: Attempts },
    Renew { at: Instant, leases: Vec<Lease>, duration: Duration },
    Settle { settlements: Vec<Settlement> },
    EnqueueScheduled { slot: Timestamp, first: bool },
    Release,
}

impl Request {
    pub(crate) const fn kind(&self) -> RequestKind {
        match self {
            Self::Lease { .. } => RequestKind::Lease,
            Self::Renew { .. } => RequestKind::Renew,
            Self::Settle { .. } => RequestKind::Settle,
            Self::EnqueueScheduled { .. } => RequestKind::EnqueueScheduled,
            Self::Release => RequestKind::Release,
        }
    }
}

#[derive(Debug)]
pub(crate) enum Response {
    Leased { envelopes: Vec<Envelope>, again: Option<Instant>, deadline: Option<Instant> },
    Renewed { at: Instant, statuses: Vec<(Lease, LeaseStatus)> },
    Settled(Vec<(Settlement, LeaseStatus)>),
    Scheduled { last: Timestamp },
    Released,
}

#[derive(Debug)]
pub(crate) enum Input {
    Tick,
    PollReceived {
        slots: u16,
        reply: oneshot::Sender<Result<WorkerEvent, JobsError>>,
    },
    UndeliveredEvent(Result<WorkerEvent, JobsError>),
    #[cfg(feature = "postgres")]
    Committing {
        lease: Lease,
        owner: Weak<()>,
        answer: oneshot::Sender<Result<(), JobsError>>,
    },
    #[cfg(feature = "postgres")]
    TransactionFailed {
        lease: Lease,
        error: JobsError,
    },
    Completed {
        completion: Completion,
        reply: oneshot::Sender<Result<(), JobsError>>,
    },
    HandlerRequested {
        request: HandlerRequest,
        reply: oneshot::Sender<Result<HandlerResponse, JobsError>>,
    },
    HandlerResponded {
        delivery: Option<String>,
        result: Result<HandlerResponse, JobsError>,
        reply: oneshot::Sender<Result<HandlerResponse, JobsError>>,
    },
    Changed,
    StoreResponded {
        request: RequestKind,
        result: Result<Response, JobsError>,
    },
    ShutdownRequested(Shutdown),
}

#[derive(Debug)]
pub(crate) enum Command {
    Request(Request),
    Handle { delivery: Option<String>, request: HandlerRequest, reply: oneshot::Sender<Result<HandlerResponse, JobsError>> },
    Deliver { reply: oneshot::Sender<Result<WorkerEvent, JobsError>>, event: Result<WorkerEvent, JobsError> },
    Complete { reply: oneshot::Sender<Result<(), JobsError>>, result: Result<(), JobsError> },
    Respond { reply: oneshot::Sender<Result<HandlerResponse, JobsError>>, result: Result<HandlerResponse, JobsError> },
    Wait { until: Option<Instant> },
    Exit,
}

#[derive(Debug)]
enum HandlerState {
    Buffered(Envelope),
    Running,
    Cancelled,
    Settling(Option<oneshot::Sender<Result<(), JobsError>>>),
}

impl HandlerState {
    const fn is_leased(&self) -> bool {
        match self {
            Self::Running | Self::Cancelled => true,
            Self::Buffered(_) | Self::Settling(_) => false,
        }
    }

    const fn is_delivered(&self) -> bool {
        match self {
            Self::Running | Self::Cancelled | Self::Settling(_) => true,
            Self::Buffered(_) => false,
        }
    }
}

#[derive(Debug)]
struct HeldJob {
    lease: Lease,
    leased_at: Instant,
    deadline: Instant,
    retry_at: Option<Instant>,
    handler: HandlerState,
}

impl HeldJob {
    fn release(&mut self) -> Settlement {
        let disposition = match self.handler {
            HandlerState::Buffered(_) => Disposition::Release,
            HandlerState::Running | HandlerState::Cancelled | HandlerState::Settling(_) => Disposition::Retry(Duration::ZERO),
        };
        self.settle(disposition, None)
    }

    fn settle(&mut self, disposition: Disposition, reply: Option<oneshot::Sender<Result<(), JobsError>>>) -> Settlement {
        self.handler = HandlerState::Settling(reply);
        Settlement { lease: self.lease.clone(), disposition }
    }
}

#[derive(Debug, Default)]
struct RequestsInFlight {
    lease: Option<(Instant, bool)>,
    renewing: BTreeSet<String>,
    settling: Vec<Settlement>,
    scheduling: bool,
    releasing: bool,
}

impl RequestsInFlight {
    fn is_empty(&self) -> bool { self.lease.is_none() && self.renewing.is_empty() && self.settling.is_empty() && !self.scheduling && !self.releasing }
}

#[derive(Debug, Clone, Copy)]
enum PollState {
    Ready,
    Until(Instant),
    Waiting,
}

#[derive(Debug)]
pub(crate) struct WorkerState {
    kind: QueueKind,
    retry: RetryPolicy,
    timeout: Option<Duration>,
    lease: Duration,
    poll_interval: Duration,
    schedule: Option<(Cron, Option<Timestamp>)>,
    missed: MissedTimes,
    now: Instant,
    wall: Timestamp,
    held: BTreeMap<String, HeldJob>,
    buffered: VecDeque<String>,
    waiting_polls: VecDeque<(u16, oneshot::Sender<Result<WorkerEvent, JobsError>>)>,
    events: VecDeque<Result<WorkerEvent, JobsError>>,
    pending_settlements: VecDeque<Settlement>,
    #[cfg(feature = "postgres")]
    committing: Vec<Weak<()>>,
    in_flight: RequestsInFlight,
    retry_after: BTreeMap<RequestKind, Instant>,
    poll_state: PollState,
    stopping: Option<Instant>,
    handling: usize,
    released: bool,
    exited: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkerState {
    // --- [OPEN]

    pub(crate) fn new(kind: QueueKind, config: WorkerConfig, now: Instant, wall: Timestamp) -> Self {
        Self {
            kind,
            retry: config.retry,
            timeout: config.timeout.map(PositiveDuration::get),
            lease: config.lease.map_or(DEFAULT_LEASE, PositiveDuration::get),
            poll_interval: config.poll_interval.map_or(POLL_INTERVAL, PositiveDuration::get),
            schedule: config.schedule.map(|cron| (cron, (config.missed == MissedTimes::Skip).then_some(wall))),
            missed: config.missed,
            now,
            wall,
            held: BTreeMap::new(),
            buffered: VecDeque::new(),
            waiting_polls: VecDeque::new(),
            events: VecDeque::new(),
            pending_settlements: VecDeque::new(),
            #[cfg(feature = "postgres")]
            committing: Vec::new(),
            in_flight: RequestsInFlight::default(),
            retry_after: BTreeMap::new(),
            poll_state: PollState::Ready,
            stopping: None,
            handling: 0,
            released: false,
            exited: false,
        }
    }

    pub(crate) fn step(&mut self, input: Input, observed_at: Instant, wall: Timestamp) -> Vec<Command> {
        (self.now, self.wall) = (observed_at, wall);
        let mut commands = Vec::new();
        match input {
            Input::Tick => {}
            Input::PollReceived { slots, reply } => self.waiting_polls.push_back((slots, reply)),
            Input::UndeliveredEvent(Ok(WorkerEvent::Work(envelope))) => {
                let delivery = &envelope.lease.delivery;
                let running = self.held.get_mut(delivery).filter(|held| held.lease == envelope.lease && matches!(held.handler, HandlerState::Running));
                match (running, self.stopping) {
                    (Some(held), Some(_)) if self.kind == QueueKind::Queue => self.pending_settlements.push_back(held.settle(Disposition::Release, None)),
                    (Some(_), Some(_)) => {
                        self.held.remove(delivery);
                    }
                    (Some(held), None) => {
                        self.buffered.push_front(held.lease.delivery.clone());
                        held.handler = HandlerState::Buffered(envelope);
                    }
                    (None, _) => {}
                }
            }
            Input::UndeliveredEvent(answer @ (Ok(WorkerEvent::Cancel(_) | WorkerEvent::Shutdown) | Err(_))) => self.events.push_front(answer),
            #[cfg(feature = "postgres")]
            Input::Committing { lease, owner, answer } =>
                if owner.strong_count() > 0 {
                    self.committing.push(owner);
                    self.remove_held(Some(&lease), &lease.delivery, &mut commands);
                    self.poll_state = PollState::Ready;
                    commands.push(Command::Complete { reply: answer, result: Ok(()) });
                },
            #[cfg(feature = "postgres")]
            Input::TransactionFailed { lease, error } => self.handler_failed(Some(&lease), &lease.delivery, &error),
            Input::Completed { completion: Completion { id, delivery, outcome }, reply } => match self.held.get_mut(&delivery) {
                Some(held) if held.lease.id == id && held.deadline > self.now && held.handler.is_leased() => {
                    self.pending_settlements.push_back(held.settle(Disposition::decide(&self.retry, &held.lease, outcome), Some(reply)));
                }
                Some(_) | None => commands.push(Command::Complete { reply, result: Err(JobsError::LeaseLost { id, delivery }) }),
            },
            Input::HandlerRequested { request, reply } => commands.push(match &request {
                HandlerRequest::Key { id, name } => Command::Respond { reply, result: Ok(HandlerResponse::Key(idempotency_key(id, name).to_string())) },
                HandlerRequest::Signal { queue: _, name: _, payload: _ } => {
                    self.handling += 1;
                    Command::Handle { delivery: None, request, reply }
                }
                HandlerRequest::Step { id, delivery, name: _, result: _ } | HandlerRequest::Sleep { id, delivery, duration: _ } | HandlerRequest::Wait { id, delivery, name: _, timeout: _ } =>
                    match self.held.get(delivery) {
                        Some(held) if held.lease.id == *id && held.deadline > self.now && held.handler.is_leased() => {
                            self.handling += 1;
                            Command::Handle { delivery: Some(delivery.clone()), request, reply }
                        }
                        Some(_) | None => Command::Respond { reply, result: Err(JobsError::LeaseLost { id: id.clone(), delivery: delivery.clone() }) },
                    },
            }),
            Input::HandlerResponded { delivery, result, reply } => {
                self.handling -= 1;
                self.poll_state = PollState::Ready;
                match (delivery, &result) {
                    (Some(released), Ok(HandlerResponse::Sleep(false) | HandlerResponse::Wait(None))) => self.remove_held(None, &released, &mut commands),
                    (Some(delivery), Err(failed)) => self.handler_failed(None, &delivery, failed),
                    _ => {}
                }
                commands.push(Command::Respond { reply, result });
            }
            Input::Changed => {
                self.poll_state = PollState::Ready;
                self.in_flight.lease.iter_mut().for_each(|(_, changed)| *changed = true);
            }
            Input::StoreResponded { request, result } => apply_response(self, request, result, &mut commands),
            Input::ShutdownRequested(shutdown) => {
                self.stopping.get_or_insert(self.now + shutdown.grace_period.get());
                match self.kind {
                    QueueKind::Queue => self.pending_settlements.extend(self.buffered.drain(..).filter_map(|delivery| self.held.get_mut(&delivery).map(HeldJob::release))),
                    QueueKind::Stream => self.buffered.drain(..).for_each(|delivery| {
                        self.held.remove(&delivery);
                    }),
                }
            }
        }

        #[cfg(feature = "postgres")]
        self.committing.retain(|active| active.strong_count() > 0);
        let (now, timeout) = (self.now, self.timeout);
        let timed = self.held.values_mut().filter(|held| matches!(held.handler, HandlerState::Running) && timeout.is_some_and(|limit| held.leased_at + limit <= now));
        self.events.extend(timed.map(|held| {
            held.handler = HandlerState::Cancelled;
            Ok(WorkerEvent::Cancel(Cancellation { lease: held.lease.clone(), reason: CancellationReason::Timeout }))
        }));
        expire_leases(self, ..=now, ..);

        self.stopping.into_iter().for_each(|until| {
            let ending = self.held.values_mut().filter(|held| now >= until && held.handler.is_leased());
            self.pending_settlements.extend(ending.filter_map(|held| {
                self.events.extend(matches!(held.handler, HandlerState::Running).then(|| Ok(WorkerEvent::Cancel(Cancellation { lease: held.lease.clone(), reason: CancellationReason::Shutdown }))));
                match self.kind {
                    QueueKind::Queue => Some(held.release()),
                    QueueKind::Stream => {
                        held.handler = HandlerState::Cancelled;
                        held.deadline = now;
                        None
                    }
                }
            }));
            let ended = self.released && self.is_idle() && !self.events.iter().any(|answer| matches!(answer, Ok(WorkerEvent::Shutdown)));
            match (ended, self.waiting_polls.iter().all(|(_, reply)| reply.is_closed()), self.events.is_empty()) {
                (true, true, true) => self.exited = true,
                (true, _, _) => self.events.push_back(Ok(WorkerEvent::Shutdown)),
                (false, _, _) => {}
            }
        });

        expire_leases(self, ..=now, ..);
        self.waiting_polls.retain(|(_, reply)| !reply.is_closed());
        commands.extend(iter::from_fn(|| {
            let event = (!self.exited && !self.waiting_polls.is_empty()).then(|| self.events.pop_front()).flatten()?;
            let (_, reply) = self.waiting_polls.pop_front()?;
            self.exited = matches!(event, Ok(WorkerEvent::Shutdown));
            Some(Command::Deliver { reply, event })
        }));
        let cutoff = self.stopping.map(|grace| grace + self.lease);
        self.exited |= cutoff.is_some_and(|until| until <= now);
        commands.extend(iter::from_fn(|| {
            let serial = self.kind == QueueKind::Stream && self.held.values().any(|held| held.handler.is_delivered());
            let at = self.waiting_polls.iter().position(|(slots, _)| *slots > 0 && !serial && !self.exited)?;
            let envelope = iter::from_fn(|| self.buffered.pop_front()).find_map(|delivery| {
                let held = self.held.get_mut(&delivery)?;
                let HandlerState::Buffered(_) = held.handler else { return None };
                match mem::replace(&mut held.handler, HandlerState::Running) {
                    HandlerState::Buffered(envelope) => Some(envelope),
                    HandlerState::Running | HandlerState::Cancelled | HandlerState::Settling(_) => None,
                }
            })?;
            let (_, reply) = self.waiting_polls.remove(at)?;
            Some(Command::Deliver { reply, event: Ok(WorkerEvent::Work(envelope)) })
        }));

        self.retry_after.retain(|_, until| *until > now);
        commands.extend(iter::from_fn(|| (!self.exited).then(|| self.next_request()).flatten().map(Command::Request)));
        let waiting = if self.exited {
            commands.retain(|command| !matches!(command, Command::Handle { .. }));
            Command::Exit
        } else {
            let idle = match self.poll_state {
                PollState::Until(until) => Some(until),
                PollState::Ready | PollState::Waiting => None,
            };
            let handler_timeout = self.held.values().filter(|held| matches!(held.handler, HandlerState::Running)).filter_map(|held| timeout.map(|limit| held.leased_at + limit)).min();
            let held = self.held.values().flat_map(|held| [Some(held.deadline), held.deadline.checked_sub(self.lease / 2), held.retry_at]);
            let coming = self
                .schedule
                .as_ref()
                .and_then(|(cron, _)| cron.following(self.wall))
                .and_then(|slot| now.checked_add(slot.duration_since(self.wall).max(jiff::SignedDuration::ZERO).unsigned_abs().min(Duration::from_mins(1))));
            let ahead = [idle, self.stopping, cutoff, coming].into_iter().chain(held).flatten().chain(self.retry_after.values().copied()).filter(|&instant| instant > now).min();
            Command::Wait { until: iter::chain(handler_timeout, ahead).min() }
        };
        commands.push(waiting);
        commands
    }

    fn remove_held(&mut self, lease: Option<&Lease>, delivery: &str, commands: &mut Vec<Command>) {
        self.held.get(delivery).is_some_and(|held| lease.is_none_or(|expected| held.lease == *expected)).then(|| self.held.remove(delivery)).flatten().into_iter().for_each(|held| {
            self.pending_settlements.retain(|settlement| settlement.lease != held.lease);
            match held.handler {
                HandlerState::Settling(Some(reply)) => commands.push(Command::Complete { reply, result: Err(JobsError::LeaseLost { id: held.lease.id, delivery: held.lease.delivery }) }),
                HandlerState::Settling(None) | HandlerState::Running | HandlerState::Cancelled | HandlerState::Buffered(_) => {}
            }
        });
    }

    fn handler_failed(&mut self, lease: Option<&Lease>, delivery: &String, error: &JobsError) {
        let expected = |held: &HeldJob| lease.is_none_or(|wanted| held.lease == *wanted);
        match error.code() {
            Some(ErrorCode::LeaseExpired) => match self.held.get(delivery) {
                Some(held) if expected(held) => expire_leases(self, .., delivery..=delivery),
                Some(_) | None => {}
            },
            Some(ErrorCode::NonDeterministic) => match self.held.get_mut(delivery) {
                Some(held) if held.handler.is_leased() && expected(held) => {
                    let running = matches!(held.handler, HandlerState::Running);
                    let settlement = held.settle(Disposition::Dead(DeadLetterCause::Diverged), None);
                    self.events.extend(running.then(|| Ok(WorkerEvent::Cancel(Cancellation { lease: settlement.lease.clone(), reason: CancellationReason::Lost }))));
                    self.pending_settlements.push_back(settlement);
                }
                Some(_) | None => {}
            },
            _ => {}
        }
    }

    // --- [REQUESTS]

    fn is_idle(&self) -> bool {
        let holding = self.held.values().any(|held| held.handler.is_delivered());
        #[cfg(feature = "postgres")]
        let committing = !self.committing.is_empty();
        #[cfg(not(feature = "postgres"))]
        let committing = false;
        self.in_flight.is_empty() && self.pending_settlements.is_empty() && self.handling == 0 && !holding && !committing
    }

    fn next_request(&mut self) -> Option<Request> {
        let (now, timeout, duration) = (self.now, self.timeout, self.lease);
        let stream = self.kind == QueueKind::Stream;
        let due = |kind| !self.retry_after.contains_key(&kind);
        let renew = || {
            let held = self.held.values().filter(|held| {
                let resumable = match &held.handler {
                    HandlerState::Buffered(_) | HandlerState::Running => true,
                    HandlerState::Cancelled => false,
                    HandlerState::Settling(reply) => self.stopping.is_none_or(|grace| now < grace) && reply.is_some(),
                };
                let in_time = matches!(held.handler, HandlerState::Buffered(_) | HandlerState::Settling(_)) || timeout.is_none_or(|limit| now < held.leased_at + limit);
                resumable
                    && in_time
                    && held.deadline > now
                    && held.deadline <= now + duration / 2
                    && held.retry_at.is_none_or(|until| until <= now)
                    && !self.in_flight.settling.iter().any(|sent| sent.lease.delivery == held.lease.delivery)
            });
            let leases = held.map(|held| held.lease.clone()).collect::<Vec<_>>();
            (!leases.is_empty()).then_some(Request::Renew { at: now, leases, duration })
        };
        let settle = |pending_settlements: &mut VecDeque<Settlement>| {
            let (settlements, waiting) = pending_settlements.drain(..).partition::<VecDeque<_>, _>(|settlement| {
                let delivery = &settlement.lease.delivery;
                !self.in_flight.renewing.contains(delivery) && self.held.get(delivery).and_then(|held| held.retry_at).is_none_or(|until| until <= now)
            });
            *pending_settlements = waiting;
            (!settlements.is_empty()).then(|| Request::Settle { settlements: settlements.into() })
        };
        let enqueue_scheduled = || {
            let (cron, last) = self.schedule.as_ref().filter(|_| self.stopping.is_none())?;
            let slot = match (self.missed, *last) {
                (MissedTimes::All, Some(last)) => cron.following(last).filter(|&next| next <= self.wall),
                (_, last) => cron.newest(self.wall).filter(|&newest| last.is_none_or(|last| last < newest)),
            };
            Some(Request::EnqueueScheduled { slot: slot?, first: self.missed == MissedTimes::All && last.is_none() })
        };
        let acquire = || {
            let ready = match self.poll_state {
                PollState::Ready => true,
                PollState::Until(until) => until <= now,
                PollState::Waiting => false,
            };
            let slots = self.waiting_polls.iter().map(|(slots, _)| *slots).max().unwrap_or_default();
            let free = match self.kind {
                QueueKind::Queue => slots.saturating_sub(u16::try_from(self.buffered.len()).unwrap_or(u16::MAX)),
                QueueKind::Stream => slots * u16::from(self.held.is_empty()),
            };
            let count = NonZero::new(free).filter(|_| ready && self.stopping.is_none())?;
            Some(Request::Lease { count, duration, attempts: self.retry.attempts })
        };
        let request = (due(RequestKind::Renew) && self.in_flight.renewing.is_empty() && (!stream || self.in_flight.settling.is_empty()))
            .then(renew)
            .flatten()
            .or_else(|| (due(RequestKind::Settle) && self.in_flight.settling.is_empty() && (!stream || self.in_flight.renewing.is_empty())).then(|| settle(&mut self.pending_settlements)).flatten())
            .or_else(|| (due(RequestKind::EnqueueScheduled) && !self.in_flight.scheduling && !stream).then(enqueue_scheduled).flatten())
            .or_else(|| (due(RequestKind::Lease) && self.in_flight.lease.is_none()).then(acquire).flatten())
            .or_else(|| (due(RequestKind::Release) && self.stopping.is_some() && !self.released && self.is_idle()).then_some(Request::Release))?;
        match &request {
            Request::Lease { .. } => self.in_flight.lease = Some((now, false)),
            Request::Renew { leases, .. } => self.in_flight.renewing.extend(leases.iter().map(|lease| lease.delivery.clone())),
            Request::Settle { settlements } => self.in_flight.settling.clone_from(settlements),
            Request::EnqueueScheduled { .. } => self.in_flight.scheduling = true,
            Request::Release => self.in_flight.releasing = true,
        }
        Some(request)
    }
}

// --- [RESPONSES]

fn apply_response(state: &mut WorkerState, kind: RequestKind, result: Result<Response, JobsError>, commands: &mut Vec<Command>) {
    let complete = |worker: &mut WorkerState, lease: &Lease, outcome| {
        let matched = worker.held.get(&lease.delivery).is_some_and(|held| held.lease == *lease && matches!(held.handler, HandlerState::Settling(_)));
        match matched.then(|| worker.held.remove(&lease.delivery)).flatten()?.handler {
            HandlerState::Settling(Some(reply)) => Some(Command::Complete { reply, result: outcome }),
            HandlerState::Settling(None) | HandlerState::Running | HandlerState::Cancelled | HandlerState::Buffered(_) => None,
        }
    };
    let (acquisition, settlements) = match kind {
        RequestKind::Lease => (state.in_flight.lease.take(), Vec::new()),
        RequestKind::Renew => {
            state.in_flight.renewing.clear();
            (None, Vec::new())
        }
        RequestKind::Settle => (None, mem::take(&mut state.in_flight.settling)),
        RequestKind::EnqueueScheduled => {
            state.in_flight.scheduling = false;
            (None, Vec::new())
        }
        RequestKind::Release => {
            state.in_flight.releasing = false;
            (None, Vec::new())
        }
    };
    let (asked, changed) = acquisition.unwrap_or((state.now, false));
    match result {
        Ok(Response::Leased { envelopes, again, deadline }) => {
            state.poll_state = match (changed || !envelopes.is_empty(), again) {
                (true, _) => PollState::Ready,
                (false, Some(until)) => PollState::Until(until),
                (false, None) => PollState::Waiting,
            };
            envelopes.into_iter().for_each(|envelope| {
                let lease = envelope.lease.clone();
                let delivery = lease.delivery.clone();
                let mut held = HeldJob { lease, leased_at: asked, deadline: deadline.unwrap_or(asked + state.lease), retry_at: None, handler: HandlerState::Buffered(envelope) };
                match (state.stopping, state.kind) {
                    (Some(_), QueueKind::Queue) => {
                        state.pending_settlements.push_back(held.release());
                        state.held.insert(delivery, held);
                    }
                    (Some(_), QueueKind::Stream) => {}
                    (None, _) => {
                        state.buffered.push_back(delivery.clone());
                        state.held.insert(delivery, held);
                    }
                }
            });
        }
        Ok(Response::Renewed { at, statuses }) => statuses.into_iter().for_each(|(lease, status)| match (state.held.get_mut(&lease.delivery).filter(|held| held.lease == lease), status) {
            (Some(held), LeaseStatus::Applied) => (held.deadline, held.retry_at) = (held.deadline.max(at + state.lease), None),
            #[cfg(feature = "postgres")]
            (Some(held), LeaseStatus::Busy) => held.retry_at = Some(state.now + state.poll_interval),
            (Some(held), LeaseStatus::Lost) if matches!(held.handler, HandlerState::Settling(_)) => held.deadline = held.deadline.min(state.now),
            (Some(_), LeaseStatus::Lost) => match state.kind {
                QueueKind::Queue => expire_leases(state, .., &lease.delivery..=&lease.delivery),
                QueueKind::Stream => expire_leases(state, .., ..),
            },
            (None, _) => {}
        }),
        Ok(Response::Settled(statuses)) => {
            state.poll_state = PollState::Ready;
            let mut remaining = settlements.into_iter().map(|settlement| (settlement.lease.delivery.clone(), settlement)).collect::<BTreeMap<_, _>>();
            statuses.into_iter().for_each(|(answer, status)| {
                let matched = remaining.get(&answer.lease.delivery).is_some_and(|pending| pending.lease == answer.lease).then(|| remaining.remove(&answer.lease.delivery)).flatten();
                match (matched, status) {
                    #[cfg(feature = "postgres")]
                    (Some(settlement), LeaseStatus::Busy) => match state.held.get_mut(&settlement.lease.delivery) {
                        Some(held) if held.lease == settlement.lease && matches!(held.handler, HandlerState::Settling(_)) => {
                            held.retry_at = Some(state.now + state.poll_interval);
                            state.pending_settlements.push_back(settlement);
                        }
                        Some(_) | None => {}
                    },
                    (Some(settlement), LeaseStatus::Applied) => commands.extend(complete(state, &settlement.lease, Ok(()))),
                    (Some(settlement), LeaseStatus::Lost) =>
                        commands.extend(complete(state, &settlement.lease, Err(JobsError::LeaseLost { id: settlement.lease.id.clone(), delivery: settlement.lease.delivery.clone() }))),
                    (None, _) => {}
                }
            });
            (!remaining.is_empty()).then(|| {
                state.retry_after.insert(RequestKind::Settle, state.now + state.poll_interval);
                state.pending_settlements.extend(remaining.into_values());
            });
        }
        Ok(Response::Scheduled { last }) => {
            state.poll_state = PollState::Ready;
            state.schedule.iter_mut().for_each(|(_, known)| *known = Some(last).max(*known));
        }
        Ok(Response::Released) => state.released = true,
        Err(failure) => {
            state.retry_after.insert(kind, state.now + state.poll_interval);
            #[cfg(feature = "postgres")]
            let uncertain = matches!(failure, JobsError::CommitUnknown { .. });
            #[cfg(not(feature = "postgres"))]
            let uncertain = false;
            match (kind, failure.is_transient(), uncertain) {
                (RequestKind::Settle, true, _) | (RequestKind::Settle, _, true) => {
                    state.pending_settlements.extend(settlements);
                }
                (RequestKind::Settle, false, false) => commands.extend(settlements.into_iter().filter_map(|settlement| complete(state, &settlement.lease, Err(failure.clone())))),
                (RequestKind::Release, true, _) if state.stopping.is_some_and(|until| until > state.now) => {}
                (RequestKind::Release, _, _) => {
                    state.released = true;
                    state.events.push_back(Err(failure));
                }
                (RequestKind::Lease, _, true) => {
                    state.retry_after.insert(RequestKind::Lease, state.now + state.lease);
                    state.events.push_back(Err(failure));
                }
                (RequestKind::Lease | RequestKind::Renew | RequestKind::EnqueueScheduled, false, false) => state.events.push_back(Err(failure)),
                (RequestKind::Lease | RequestKind::Renew | RequestKind::EnqueueScheduled, _, _) => {}
            }
        }
    }
}

fn expire_leases(state: &mut WorkerState, deadlines: impl RangeBounds<Instant>, deliveries: impl RangeBounds<String>) {
    let losses = state.held.extract_if(deliveries, |_, held| !matches!(held.handler, HandlerState::Settling(_)) && deadlines.contains(&held.deadline));
    let buffered = losses.fold(false, |dropped, (_, held)| match held.handler {
        HandlerState::Running => {
            state.events.push_back(Ok(WorkerEvent::Cancel(Cancellation { lease: held.lease, reason: CancellationReason::Lost })));
            dropped
        }
        HandlerState::Buffered(_) => true,
        HandlerState::Cancelled | HandlerState::Settling(_) => dropped,
    });
    buffered.then(|| state.buffered.retain(|delivery| state.held.contains_key(delivery)));
}
