use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Weak;

use jiff::{SignedDuration, Timestamp};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::{Shutdown, WorkerConfig, WorkerEvent};
use crate::duration::PositiveDuration;
use crate::errors::{ErrorCode, JobsError};
use crate::job::{Cancellation, CancellationReason, Completion, DeadLetterCause, Envelope, Lease, Outcome};
use crate::retry::RetryPolicy;
use crate::schedule::{MissedTimes, Schedule};
use crate::workflow::{HandlerRequest, HandlerResponse, idempotency_key};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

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
    fn decide(retry: &RetryPolicy, lease: &Lease, outcome: Outcome) -> Self {
        match outcome {
            Outcome::Completed => Self::Done,
            Outcome::Failed => Self::Dead(DeadLetterCause::Failed),
            Outcome::Diverged => Self::Dead(DeadLetterCause::Diverged),
            Outcome::Retry { delay: _ } if lease.attempt.get() >= retry.attempts.get() => Self::Dead(DeadLetterCause::Attempts),
            Outcome::Retry { delay } => Self::Retry(delay.map_or_else(|| retry.backoff(&lease.id, lease.attempt), PositiveDuration::get)),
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
}

#[derive(Debug)]
pub(crate) enum Request {
    Lease { count: NonZero<u16>, duration: Duration, attempts: NonZero<u32> },
    Renew { at: Instant, leases: Vec<Lease>, duration: Duration },
    Settle { settlements: Vec<Settlement> },
    EnqueueScheduled { name: Option<String>, slot: Timestamp, first: bool },
}

impl Request {
    pub(crate) const fn kind(&self) -> RequestKind {
        match self {
            Self::Lease { .. } => RequestKind::Lease,
            Self::Renew { .. } => RequestKind::Renew,
            Self::Settle { .. } => RequestKind::Settle,
            Self::EnqueueScheduled { .. } => RequestKind::EnqueueScheduled,
        }
    }
}

#[derive(Debug)]
pub(crate) enum Response {
    Leased { envelopes: Vec<Envelope>, deadline: Instant, again: Option<Instant> },
    Renewed { at: Instant, statuses: Vec<(Lease, LeaseStatus)> },
    Settled(Vec<(Settlement, LeaseStatus)>),
    Scheduled { last: Timestamp },
}

// --- [TRANSITIONS]

#[derive(Debug)]
pub(crate) enum Input {
    Tick,
    Polled(Option<u16>),
    #[cfg(feature = "postgres")]
    Committing {
        lease: Lease,
        owner: Weak<()>,
        reply: oneshot::Sender<Result<(), JobsError>>,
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
    Deliver(Result<WorkerEvent, JobsError>),
    Complete { reply: oneshot::Sender<Result<(), JobsError>>, result: Result<(), JobsError> },
    Respond { reply: oneshot::Sender<Result<HandlerResponse, JobsError>>, result: Result<HandlerResponse, JobsError> },
    Wait { until: Option<Instant> },
    Exit(Result<(), JobsError>),
}

// --- [STATE]

#[derive(Debug)]
enum HandlerState {
    Buffered(Envelope),
    Running,
    Cancelled,
    Settling(Option<oneshot::Sender<Result<(), JobsError>>>),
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
    const fn is_handled(&self) -> bool { matches!(self.handler, HandlerState::Running | HandlerState::Cancelled) }

    fn settle(&mut self, disposition: Disposition, reply: Option<oneshot::Sender<Result<(), JobsError>>>) -> Settlement {
        self.handler = HandlerState::Settling(reply);
        Settlement { lease: self.lease.clone(), disposition }
    }

    fn cancel(&mut self, reason: CancellationReason) -> Option<Result<WorkerEvent, JobsError>> {
        (matches!(self.handler, HandlerState::Running) || matches!(self.handler, HandlerState::Cancelled) && reason != CancellationReason::Timeout).then(|| {
            self.handler = HandlerState::Cancelled;
            Ok(WorkerEvent::Cancel(Cancellation { lease: self.lease.clone(), reason }))
        })
    }
}

#[derive(Debug, Default)]
struct RequestsInFlight {
    lease: Option<(Instant, bool)>,
    renewing: BTreeSet<String>,
    settling: BTreeMap<String, Settlement>,
    scheduling: bool,
}

#[derive(Debug)]
struct ScheduleState {
    schedule: Schedule,
    missed: MissedTimes,
    opened: Timestamp,
    last: Option<Timestamp>,
}

#[derive(Debug)]
pub(crate) struct WorkerState {
    retry: RetryPolicy,
    timeout: Option<Duration>,
    lease: Duration,
    poll_interval: Duration,
    schedule: Option<ScheduleState>,
    now: Instant,
    wall: Timestamp,
    poll: Option<u16>,
    held: BTreeMap<String, HeldJob>,
    buffered: VecDeque<String>,
    events: VecDeque<Result<WorkerEvent, JobsError>>,
    unsettled: Vec<Settlement>,
    committing: Vec<Weak<()>>,
    in_flight: RequestsInFlight,
    handling: usize,
    retry_after: BTreeMap<RequestKind, Instant>,
    next_lease: Option<Instant>,
    stopping: Option<Instant>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkerState {
    pub(crate) fn new(config: WorkerConfig, now: Instant, wall: Timestamp) -> Self {
        Self {
            retry: config.retry,
            timeout: config.timeout.map(PositiveDuration::get),
            lease: config.lease.get(),
            poll_interval: config.poll_interval.get(),
            schedule: config.schedule.map(|schedule| ScheduleState { schedule, missed: config.missed, opened: wall, last: (config.missed == MissedTimes::Skip).then_some(wall) }),
            now,
            wall,
            poll: None,
            held: BTreeMap::new(),
            buffered: VecDeque::new(),
            events: VecDeque::new(),
            unsettled: Vec::new(),
            committing: Vec::new(),
            in_flight: RequestsInFlight::default(),
            handling: 0,
            retry_after: BTreeMap::new(),
            next_lease: Some(now),
            stopping: None,
        }
    }

    pub(crate) fn step(&mut self, input: Input, now: Instant, wall: Timestamp, can_deliver: bool) -> Vec<Command> {
        (self.now, self.wall) = (now, wall);
        let mut commands = Vec::new();
        self.apply(input, &mut commands);
        self.committing.retain(|active| active.strong_count() > 0);
        self.retry_after.retain(|_, until| *until > now);
        self.end_overdue();
        commands.extend(can_deliver.then(|| self.next_event()).flatten().map(Command::Deliver));
        commands.extend(iter::from_fn(|| self.next_request()).map(Command::Request));
        let cutoff = self.stopping.map(|until| until + self.lease);
        commands.push(match cutoff {
            Some(_) if self.events.is_empty() && self.is_idle() => Command::Exit(Ok(())),
            Some(until) if until <= now => {
                let leases = self.held.values().map(|held| held.lease.clone()).collect();
                Command::Exit(Err(JobsError::IncompleteShutdown { leases }))
            }
            _ => Command::Wait { until: self.next_wake(cutoff) },
        });
        commands
    }

    // --- [INPUTS]

    fn apply(&mut self, input: Input, commands: &mut Vec<Command>) {
        match input {
            Input::Tick => {}
            Input::Polled(slots) => self.poll = slots,
            #[cfg(feature = "postgres")]
            Input::Committing { lease, owner, reply } => {
                self.committing.push(owner);
                self.held.remove(&lease.delivery);
                self.next_lease = Some(self.now);
                commands.push(Command::Complete { reply, result: Ok(()) });
            }
            #[cfg(feature = "postgres")]
            Input::TransactionFailed { lease, error } => self.handler_failed(&lease.delivery, &error),
            Input::Completed { completion: Completion { id, delivery, outcome }, reply } => match self.running(&id, &delivery) {
                Some(held) => {
                    let lease = held.lease.clone();
                    let settlement = held.settle(Disposition::Done, Some(reply));
                    self.unsettled.push(Settlement { disposition: Disposition::decide(&self.retry, &lease, outcome), ..settlement });
                }
                None => commands.push(Command::Complete { reply, result: Err(JobsError::LeaseLost { id, delivery }) }),
            },
            Input::HandlerRequested { request, reply } => {
                let delivery = match &request {
                    HandlerRequest::Key { id, name } => return commands.push(Command::Respond { reply, result: Ok(HandlerResponse::Key(idempotency_key(id, name).to_string())) }),
                    HandlerRequest::Signal { .. } => None,
                    HandlerRequest::Step { id, delivery, .. } | HandlerRequest::Sleep { id, delivery, .. } | HandlerRequest::Wait { id, delivery, .. } => {
                        if self.running(id, delivery).is_none() {
                            return commands.push(Command::Respond { reply, result: Err(JobsError::LeaseLost { id: id.clone(), delivery: delivery.clone() }) });
                        }
                        Some(delivery.clone())
                    }
                };
                self.handling += 1;
                commands.push(Command::Handle { delivery, request, reply });
            }
            Input::HandlerResponded { delivery, result, reply } => {
                self.handling -= 1;
                self.next_lease = Some(self.now);
                match (delivery, &result) {
                    (Some(suspended), Ok(HandlerResponse::Sleep(false) | HandlerResponse::Wait(None))) => drop(self.held.remove(&suspended)),
                    (Some(delivery), Err(failed)) => self.handler_failed(&delivery, failed),
                    _ => {}
                }
                commands.push(Command::Respond { reply, result });
            }
            Input::Changed => self.lease_again(),
            Input::StoreResponded { request, result } => self.answered(request, result, commands),
            Input::ShutdownRequested(shutdown) => {
                self.stopping.get_or_insert(self.now + shutdown.grace_period.get());
                self.unsettled.extend(self.buffered.drain(..).filter_map(|delivery| self.held.get_mut(&delivery).map(|held| held.settle(Disposition::Release, None))));
            }
        }
    }

    fn running(&mut self, id: &str, delivery: &str) -> Option<&mut HeldJob> {
        let now = self.now;
        self.held.get_mut(delivery).filter(|held| held.lease.id == id && held.deadline > now && held.is_handled())
    }

    fn handler_failed(&mut self, delivery: &str, error: &JobsError) {
        match (error.code(), self.held.get_mut(delivery).filter(|held| held.is_handled())) {
            (Some(ErrorCode::LeaseExpired), Some(held)) => {
                self.events.extend(held.cancel(CancellationReason::Lost));
                self.held.remove(delivery);
            }
            (Some(ErrorCode::NonDeterministic), Some(held)) => {
                self.events.extend(held.cancel(CancellationReason::Lost));
                self.unsettled.push(held.settle(Disposition::Dead(DeadLetterCause::Diverged), None));
            }
            _ => {}
        }
    }

    // --- [TIME]

    fn end_overdue(&mut self) {
        let (now, timeout) = (self.now, self.timeout);
        let timed = self.held.values_mut().filter(|held| timeout.is_some_and(|limit| held.leased_at + limit <= now));
        self.events.extend(timed.filter_map(|held| held.cancel(CancellationReason::Timeout)));
        let expired = self.held.extract_if(.., |_, held| held.deadline <= now && !matches!(held.handler, HandlerState::Settling(_)));
        self.events.extend(expired.filter_map(|(_, mut held)| held.cancel(CancellationReason::Lost)));
        if self.stopping.is_some_and(|until| until <= now) {
            self.held.values_mut().filter(|held| held.is_handled()).for_each(|held| {
                self.events.extend(held.cancel(CancellationReason::Shutdown));
                self.unsettled.push(held.settle(Disposition::Release, None));
            });
        }
    }

    fn next_wake(&self, cutoff: Option<Instant>) -> Option<Instant> {
        let occurrence = self.schedule.as_ref().and_then(|state| state.schedule.cron().following(self.wall)).and_then(|slot| {
            let wait = slot.duration_since(self.wall).clamp(SignedDuration::ZERO, SignedDuration::from_mins(1));
            self.now.checked_add(wait.unsigned_abs())
        });
        let leases = self.held.values().flat_map(|held| [Some(held.deadline), held.deadline.checked_sub(self.lease / 2), held.retry_at]);
        let coming = [self.next_lease, self.stopping, cutoff, occurrence].into_iter().chain(leases).flatten().chain(self.retry_after.values().copied()).filter(|at| *at > self.now);
        let running = self.held.values().filter(|held| matches!(held.handler, HandlerState::Running));
        coming.chain(self.timeout.into_iter().flat_map(|limit| running.clone().map(move |held| held.leased_at + limit))).min()
    }

    fn is_idle(&self) -> bool {
        let RequestsInFlight { lease, renewing, settling, scheduling } = &self.in_flight;
        lease.is_none() && renewing.is_empty() && settling.is_empty() && !scheduling && self.unsettled.is_empty() && self.held.is_empty() && self.committing.is_empty() && self.handling == 0
    }

    // --- [EVENTS]

    fn next_event(&mut self) -> Option<Result<WorkerEvent, JobsError>> {
        let slots = self.poll?;
        let event = self.events.pop_front().or_else(|| (slots > 0).then(|| self.next_buffered()).flatten().map(|envelope| Ok(WorkerEvent::Work(envelope))))?;
        self.poll = None;
        Some(event)
    }

    fn next_buffered(&mut self) -> Option<Envelope> {
        iter::from_fn(|| self.buffered.pop_front()).find_map(|delivery| {
            let held = self.held.get_mut(&delivery)?;
            match mem::replace(&mut held.handler, HandlerState::Running) {
                HandlerState::Buffered(envelope) => Some(envelope),
                other @ (HandlerState::Running | HandlerState::Cancelled | HandlerState::Settling(_)) => {
                    held.handler = other;
                    None
                }
            }
        })
    }

    // --- [REQUESTS]

    fn next_request(&mut self) -> Option<Request> {
        let is_due = |kind| !self.retry_after.contains_key(&kind);
        let [renews, settles, schedules, leases] = [RequestKind::Renew, RequestKind::Settle, RequestKind::EnqueueScheduled, RequestKind::Lease].map(is_due);
        (renews && self.in_flight.renewing.is_empty())
            .then(|| self.renewal())
            .flatten()
            .or_else(|| (settles && self.in_flight.settling.is_empty()).then(|| self.settlement()).flatten())
            .or_else(|| (schedules && !self.in_flight.scheduling && self.stopping.is_none()).then(|| self.occurrence()).flatten())
            .or_else(|| (leases && self.in_flight.lease.is_none() && self.stopping.is_none()).then(|| self.acquisition()).flatten())
    }

    fn renewal(&mut self) -> Option<Request> {
        let is_renewable = |held: &&HeldJob| {
            let is_wanted = match &held.handler {
                HandlerState::Buffered(_) | HandlerState::Running => true,
                HandlerState::Cancelled => false,
                HandlerState::Settling(reply) => reply.is_some() && self.stopping.is_none_or(|until| self.now < until),
            };
            is_wanted
                && held.deadline > self.now
                && held.deadline <= self.now + self.lease / 2
                && held.retry_at.is_none_or(|until| until <= self.now)
                && !self.in_flight.settling.contains_key(&held.lease.delivery)
        };
        let leases = self.held.values().filter(is_renewable).map(|held| held.lease.clone()).collect::<Vec<_>>();
        self.in_flight.renewing = leases.iter().map(|lease| lease.delivery.clone()).collect();
        (!leases.is_empty()).then_some(Request::Renew { at: self.now, leases, duration: self.lease })
    }

    fn settlement(&mut self) -> Option<Request> {
        let is_ready = |settlement: &mut Settlement| {
            let delivery = &settlement.lease.delivery;
            !self.in_flight.renewing.contains(delivery) && self.held.get(delivery).and_then(|held| held.retry_at).is_none_or(|until| until <= self.now)
        };
        let settlements = self.unsettled.extract_if(.., is_ready).collect::<Vec<_>>();
        self.in_flight.settling = settlements.iter().map(|settlement| (settlement.lease.delivery.clone(), settlement.clone())).collect();
        (!settlements.is_empty()).then_some(Request::Settle { settlements })
    }

    fn occurrence(&mut self) -> Option<Request> {
        let ScheduleState { schedule, missed, opened, last } = self.schedule.as_ref()?;
        let cron = schedule.cron();
        let slot = match (missed, *last) {
            (MissedTimes::All, Some(last)) => cron.following(last),
            (MissedTimes::All, None) => cron.newest(*opened).or_else(|| cron.newest(self.wall)),
            (MissedTimes::Newest | MissedTimes::Skip, last) => cron.newest(self.wall).filter(|&newest| last.is_none_or(|last| last < newest)),
        }
        .filter(|&slot| slot <= self.wall)?;
        self.in_flight.scheduling = true;
        Some(Request::EnqueueScheduled { name: schedule.name().map(str::to_owned), slot, first: *missed == MissedTimes::All && last.is_none() })
    }

    fn lease_again(&mut self) {
        self.next_lease = Some(self.now);
        self.in_flight.lease = self.in_flight.lease.map(|(asked, _)| (asked, true));
    }

    fn acquisition(&mut self) -> Option<Request> {
        let free = self.poll?.saturating_sub(u16::try_from(self.buffered.len()).unwrap_or(u16::MAX));
        let count = NonZero::new(free).filter(|_| self.next_lease.is_some_and(|at| at <= self.now))?;
        self.in_flight.lease = Some((self.now, false));
        Some(Request::Lease { count, duration: self.lease, attempts: self.retry.attempts })
    }

    // --- [RESPONSES]

    fn answered(&mut self, kind: RequestKind, result: Result<Response, JobsError>, commands: &mut Vec<Command>) {
        let mut sent = BTreeMap::new();
        let mut asked = None;
        match kind {
            RequestKind::Lease => asked = self.in_flight.lease.take(),
            RequestKind::Renew => self.in_flight.renewing.clear(),
            RequestKind::Settle => sent = mem::take(&mut self.in_flight.settling),
            RequestKind::EnqueueScheduled => self.in_flight.scheduling = false,
        }
        match result {
            Ok(Response::Leased { envelopes, deadline, again }) => {
                let (leased_at, changed) = asked.unwrap_or((self.now, false));
                self.next_lease = if changed || !envelopes.is_empty() { Some(self.now) } else { again };
                envelopes.into_iter().for_each(|envelope| {
                    let (lease, delivery) = (envelope.lease.clone(), envelope.lease.delivery.clone());
                    let mut held = HeldJob { lease, leased_at, deadline, retry_at: None, handler: HandlerState::Buffered(envelope) };
                    match self.stopping {
                        Some(_) => self.unsettled.push(held.settle(Disposition::Release, None)),
                        None => self.buffered.push_back(delivery.clone()),
                    }
                    self.held.insert(delivery, held);
                });
            }
            Ok(Response::Renewed { at, statuses }) => statuses.into_iter().for_each(|(lease, status)| {
                let Some(held) = self.held.get_mut(&lease.delivery) else { return };
                match status {
                    LeaseStatus::Applied => (held.deadline, held.retry_at) = (held.deadline.max(at + self.lease), None),
                    #[cfg(feature = "postgres")]
                    LeaseStatus::Busy => held.retry_at = Some(self.now + self.poll_interval),
                    LeaseStatus::Lost => held.deadline = held.deadline.min(self.now),
                }
            }),
            Ok(Response::Settled(statuses)) => {
                self.lease_again();
                statuses.into_iter().for_each(|(Settlement { lease, .. }, status)| {
                    let Some(settlement) = sent.remove(&lease.delivery) else { return };
                    match status {
                        LeaseStatus::Applied => commands.extend(self.finished(&settlement, None)),
                        LeaseStatus::Lost => commands.extend(self.finished(&settlement, Some(JobsError::LeaseLost { id: lease.id, delivery: lease.delivery }))),
                        #[cfg(feature = "postgres")]
                        LeaseStatus::Busy => {
                            self.held.get_mut(&lease.delivery).into_iter().for_each(|held| held.retry_at = Some(self.now + self.poll_interval));
                            self.unsettled.push(settlement);
                        }
                    }
                });
            }
            Ok(Response::Scheduled { last }) => {
                self.lease_again();
                self.schedule.iter_mut().for_each(|schedule| schedule.last = Some(last).max(schedule.last));
            }
            Err(failure) => {
                self.retry_after.insert(kind, self.now + self.poll_interval);
                match kind {
                    _ if failure.retry_settlement() => self.unsettled.extend(sent.into_values()),
                    RequestKind::Settle => commands.extend(sent.into_values().filter_map(|settlement| self.finished(&settlement, Some(failure.clone())))),
                    RequestKind::Lease | RequestKind::Renew | RequestKind::EnqueueScheduled => self.events.push_back(Err(failure)),
                }
            }
        }
    }

    fn finished(&mut self, settlement: &Settlement, failure: Option<JobsError>) -> Option<Command> {
        match self.held.remove(&settlement.lease.delivery)?.handler {
            HandlerState::Settling(reply) => Some(Command::Complete { reply: reply?, result: failure.map_or(Ok(()), Err) }),
            HandlerState::Buffered(_) | HandlerState::Running | HandlerState::Cancelled => None,
        }
    }
}
