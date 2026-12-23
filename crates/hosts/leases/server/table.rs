use core::mem;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Report;

use bytes::Bytes;
use jsonrpsee_types::{ErrorCode, ErrorObjectOwned, Id};
use serde::Serialize;
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{Exclusive, Policy};
use crate::client::{Cancel, Handle, Hold, Lease, LeaseRequest, Release, ReleaseMode, Return};
use crate::protocol::{self, Incoming, Method};
use crate::{LeaseError, LeaseKey, LeaseState, Status};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SHARED]

pub(super) enum Command {
    Hold(Hold),
    Renew(Hold),
    Release(Release),
    Status,
    Ping,
}

#[derive(serde::Serialize)]
#[serde(untagged)]
pub(super) enum Reply {
    LeaseKey(LeaseKey),
    Status(Status),
    Done,
}

pub(super) struct Call {
    pub(super) connection: u64,
    pub(super) command: Command,
    pub(super) answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>,
}

struct Waiter {
    connection: u64,
    lifetime: Option<Duration>,
    answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>,
}

#[derive(Default)]
struct Waiters {
    acquiring: Vec<Waiter>,
    releasing: Vec<oneshot::Sender<Result<Reply, ErrorObjectOwned>>>,
}

enum SharedLease {
    Held { holders: BTreeSet<u64>, until: Option<Instant> },
    Grace(Option<Instant>),
    Queued { since: Instant, attempts: u32, required: bool, waiters: Waiters },
    Cleaning { attempts: u32, waiters: Waiters },
    Failed { attempts: u32, retry: Option<Instant>, reason: String },
}

pub(super) struct SharedLeases {
    policy: Policy,
    connections: BTreeSet<u64>,
    keys: BTreeMap<LeaseKey, SharedLease>,
    idle_deadline: Option<Instant>,
}

impl SharedLeases {
    pub(super) fn new(policy: Policy, now: Instant) -> Self { Self { policy, connections: BTreeSet::new(), keys: BTreeMap::new(), idle_deadline: policy.idle.and_then(|idle| now.checked_add(idle)) } }

    pub(super) fn connect(&mut self, connection: u64) {
        self.connections.insert(connection);
        self.idle_deadline = None;
    }

    pub(super) fn disconnect(&mut self, connection: u64, now: Instant) {
        self.connections.remove(&connection);
        self.expire(now);
        self.keys.values_mut().for_each(|state| match state {
            SharedLease::Held { holders, until } => {
                holders.remove(&connection);
                if holders.is_empty() && until.is_none() {
                    *state = SharedLease::Grace(now.checked_add(self.policy.grace));
                }
            }
            SharedLease::Queued { waiters, .. } | SharedLease::Cleaning { waiters, .. } => {
                waiters.acquiring.retain(|waiter| waiter.connection != connection);
                waiters.releasing.retain(|answer| !answer.is_closed());
            }
            SharedLease::Grace(_) | SharedLease::Failed { .. } => (),
        });
        self.refresh_idle(now);
    }

    pub(super) fn command(&mut self, Call { connection, command, answer }: Call, now: Instant) {
        if self.connections.contains(&connection) && !answer.is_closed() {
            self.expire(now);
            match command {
                Command::Hold(Hold { key, ttl_ms }) => self.hold(&key, Waiter { connection, lifetime: ttl_ms.map(duration), answer }, now),
                Command::Renew(Hold { key, ttl_ms }) => {
                    let reply = self.renew(&key, ttl_ms.map(duration), now);
                    drop(answer.send(reply));
                }
                Command::Release(release) => self.release(connection, release, answer, now),
                Command::Status => drop(answer.send(Ok(Reply::Status(Status { connections: self.connections.len(), leases: self.snapshot(now) })))),
                Command::Ping => drop(answer.send(Ok(Reply::Done))),
            }
        }
        self.refresh_idle(now);
    }

    fn hold(&mut self, key: &LeaseKey, waiter: Waiter, now: Instant) {
        match self.keys.get_mut(key) {
            Some(SharedLease::Cleaning { waiters, .. } | SharedLease::Queued { required: true, waiters, .. }) => waiters.acquiring.push(waiter),
            Some(state) => {
                *state = match mem::replace(state, SharedLease::Grace(None)) {
                    SharedLease::Failed { attempts, .. } => SharedLease::Queued { since: now, attempts, required: true, waiters: Waiters { acquiring: vec![waiter], ..Waiters::default() } },
                    previous => previous.admit(key, waiter, now),
                };
            }
            None => {
                let state = SharedLease::Held { holders: BTreeSet::new(), until: None }.admit(key, waiter, now);
                if !matches!(&state, SharedLease::Held { holders, until: None } if holders.is_empty()) {
                    self.keys.insert(key.clone(), state);
                }
            }
        }
    }

    fn renew(&mut self, key: &LeaseKey, lifetime: Option<Duration>, now: Instant) -> Result<Reply, ErrorObjectOwned> {
        let deadline = lifetime.and_then(|lifetime| now.checked_add(lifetime)).ok_or_else(|| protocol::invalid("ttl_ms"))?;
        match self.keys.get_mut(key) {
            Some(SharedLease::Held { until: Some(current), .. }) => {
                *current = (*current).max(deadline);
                Ok(Reply::Done)
            }
            _ => Err(protocol::invalid("key")),
        }
    }

    fn release(&mut self, connection: u64, Release { key, mode }: Release, answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>, now: Instant) {
        let released = self.keys.get_mut(&key).and_then(|state| {
            let (removed, last) = match state {
                SharedLease::Held { holders, until } => {
                    let removed = match mode {
                        ReleaseMode::Grace | ReleaseMode::Immediate => holders.remove(&connection),
                        ReleaseMode::Timed => until.take().is_some(),
                    };
                    (removed, holders.is_empty() && until.is_none())
                }
                _ => (false, false),
            };
            removed.then_some((state, last))
        });
        match released {
            Some((state, true)) => match mode {
                ReleaseMode::Grace => {
                    *state = SharedLease::Grace(now.checked_add(self.policy.grace));
                    drop(answer.send(Ok(Reply::Done)));
                }
                ReleaseMode::Immediate | ReleaseMode::Timed => {
                    *state = SharedLease::Queued { since: now, attempts: 0, required: true, waiters: Waiters { releasing: vec![answer], ..Waiters::default() } };
                }
            },
            Some((_, false)) => drop(answer.send(Ok(Reply::Done))),
            None => drop(answer.send(Err(protocol::invalid("key")))),
        }
    }

    pub(super) fn expire(&mut self, now: Instant) {
        self.keys.values_mut().for_each(|state| match state {
            SharedLease::Held { holders, until: Some(at) } if *at <= now && holders.is_empty() => *state = SharedLease::queued(*at, 0, false),
            SharedLease::Held { until, .. } if until.is_some_and(|at| at <= now) => *until = None,
            SharedLease::Grace(Some(at)) if *at <= now => *state = SharedLease::queued(*at, 0, false),
            SharedLease::Failed { attempts, retry: Some(at), .. } if *at <= now => *state = SharedLease::queued(*at, *attempts, true),
            _ => (),
        });
        self.refresh_idle(now);
    }

    pub(super) fn schedule(&mut self, capacity: usize) -> Vec<LeaseKey> {
        match capacity {
            0 => Vec::new(),
            _ => {
                let mut due = self
                    .keys
                    .iter_mut()
                    .filter_map(|(key, state)| match state {
                        SharedLease::Queued { since, .. } => Some((*since, key, state)),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                due.sort_unstable_by(|(left, key, _), (right, other, _)| (left, key).cmp(&(right, other)));
                due.into_iter()
                    .take(capacity)
                    .filter_map(|(_, key, state)| match state {
                        SharedLease::Queued { attempts, waiters, .. } => {
                            *state = SharedLease::Cleaning { attempts: *attempts, waiters: mem::take(waiters) };
                            Some(key.clone())
                        }
                        _ => None,
                    })
                    .collect()
            }
        }
    }

    pub(super) fn cleaned(&mut self, key: LeaseKey, failure: Option<String>, now: Instant, draining: bool) {
        if let Some(SharedLease::Cleaning { attempts, waiters }) = self.keys.remove(&key) {
            let refusal = || failure.as_ref().map(|reason| protocol::internal(format_args!("could not clean `{key}`: {reason}")));
            waiters.releasing.into_iter().for_each(|answer| drop(answer.send(refusal().map_or(Ok(Reply::Done), Err))));
            match failure {
                Some(reason) => {
                    waiters.acquiring.into_iter().for_each(|waiter| drop(waiter.answer.send(Err(protocol::internal(format_args!("could not clean `{key}`: {reason}"))))));
                    let attempts = attempts.saturating_add(1);
                    let retry = (!draining && attempts <= self.policy.cleanup_retries)
                        .then(|| self.policy.retry_delay.saturating_mul(1 << attempts.saturating_sub(1).min(16)))
                        .and_then(|delay| now.checked_add(delay));
                    self.keys.insert(key, SharedLease::Failed { attempts, retry, reason });
                }
                None => {
                    let state = waiters
                        .acquiring
                        .into_iter()
                        .filter(|waiter| self.connections.contains(&waiter.connection))
                        .fold(SharedLease::Held { holders: BTreeSet::new(), until: None }, |state, waiter| state.admit(&key, waiter, now));
                    if !matches!(&state, SharedLease::Held { holders, until: None } if holders.is_empty()) {
                        self.keys.insert(key, state);
                    }
                }
            }
        }
        self.refresh_idle(now);
    }

    pub(super) fn wake(&self) -> Option<Instant> { self.keys.values().filter_map(SharedLease::deadline).chain(self.idle_deadline).min() }

    pub(super) const fn idle_at(&self) -> Option<Instant> { self.idle_deadline }

    pub(super) fn defer_idle(&mut self, now: Instant, delay: Duration) { self.idle_deadline = self.policy.idle.and_then(|_| now.checked_add(delay)); }

    pub(super) fn drained(&self) -> bool { self.connections.is_empty() && self.keys.values().all(|state| matches!(state, SharedLease::Grace(None) | SharedLease::Failed { retry: None, .. })) }

    pub(super) fn drain(&mut self, now: Instant) {
        self.connections.clear();
        self.keys.values_mut().for_each(|state| match state {
            SharedLease::Failed { attempts, .. } if self.policy.clean_on_shutdown => *state = SharedLease::queued(now, *attempts, true),
            SharedLease::Held { .. } | SharedLease::Grace(_) if self.policy.clean_on_shutdown => *state = SharedLease::queued(now, 0, true),
            SharedLease::Failed { retry, .. } => *retry = None,
            _ => (),
        });
    }

    pub(super) fn snapshot(&self, now: Instant) -> BTreeMap<LeaseKey, LeaseState> {
        let remaining = |until: Instant| u64::try_from(until.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
        self.keys
            .iter()
            .map(|(key, state)| {
                (
                    key.clone(),
                    match state {
                        SharedLease::Held { holders, until } => LeaseState::Held { holders: holders.len(), expires_in_ms: until.map(remaining) },
                        SharedLease::Grace(until) => LeaseState::Grace { expires_in_ms: until.map(remaining) },
                        SharedLease::Queued { waiters, .. } => LeaseState::Queued { waiters: waiters.acquiring.len() },
                        SharedLease::Cleaning { waiters, .. } => LeaseState::Cleaning { waiters: waiters.acquiring.len() },
                        SharedLease::Failed { attempts, retry, reason } => LeaseState::Failed { attempts: *attempts, retry_in_ms: retry.map(remaining), reason: reason.clone() },
                    },
                )
            })
            .collect()
    }

    fn refresh_idle(&mut self, now: Instant) {
        self.idle_deadline = self
            .policy
            .idle
            .filter(|_| self.connections.is_empty() && self.keys.values().all(|state| matches!(state, SharedLease::Failed { retry: None, .. })))
            .and_then(|idle| self.idle_deadline.or_else(|| now.checked_add(idle)));
    }
}

impl SharedLease {
    fn queued(since: Instant, attempts: u32, required: bool) -> Self { Self::Queued { since, attempts, required, waiters: Waiters::default() } }

    const fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Held { until, .. } | Self::Grace(until) | Self::Failed { retry: until, .. } => *until,
            Self::Queued { .. } | Self::Cleaning { .. } => None,
        }
    }

    fn admit(self, key: &LeaseKey, Waiter { connection, lifetime, answer }: Waiter, now: Instant) -> Self {
        let requested = lifetime.map(|duration| now.checked_add(duration).ok_or_else(|| protocol::invalid("ttl_ms"))).transpose();
        match requested {
            Err(refused) => {
                drop(answer.send(Err(refused)));
                self
            }
            Ok(deadline) if answer.send(Ok(Reply::LeaseKey(key.clone()))).is_ok() => {
                let (mut holders, previous) = match self {
                    Self::Held { holders, until } => (holders, until),
                    _ => (BTreeSet::new(), None),
                };
                if lifetime.is_none() {
                    holders.insert(connection);
                }
                Self::Held { holders, until: previous.max(deadline) }
            }
            Ok(_) => self,
        }
    }
}

// --- [EXCLUSIVE]

pub(super) enum Job<R, L> {
    Acquire { id: Id<'static>, handle: Handle, request: LeaseRequest<R>, cancel: CancellationToken },
    Release { id: Option<Id<'static>>, handle: Handle, resource: L },
}

pub(super) enum Completed<L, V, E> {
    Acquired { id: Id<'static>, handle: Handle, ttl: Option<Duration>, result: Option<Result<(L, V), E>> },
    Released { id: Option<Id<'static>>, handle: Handle, resource: L, result: Result<(), E> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Open,
    Closing,
    Aborted,
}

pub(super) enum ExclusiveLease<L> {
    Live { resource: L, expires: Option<Instant> },
    Releasing,
}

impl<L> ExclusiveLease<L> {
    const fn expires(&self) -> Option<Instant> {
        match self {
            Self::Live { expires, .. } => *expires,
            Self::Releasing => None,
        }
    }
}

pub(super) struct ExclusiveLeases<R, L> {
    pub(super) resources: BTreeMap<Handle, ExclusiveLease<L>>,
    requests: BTreeMap<Id<'static>, Option<CancellationToken>>,
    pub(super) jobs: VecDeque<Job<R, L>>,
    next: Option<NonZero<u64>>,
    pub(super) cancelled: CancellationToken,
}

impl<R, L> ExclusiveLeases<R, L> {
    pub(super) fn new() -> Self { Self { resources: BTreeMap::new(), requests: BTreeMap::new(), jobs: VecDeque::new(), next: Some(NonZero::<u64>::MIN), cancelled: CancellationToken::new() } }

    pub(super) fn receive(&mut self, frame: Result<String, LeaseError>, decode: impl Fn(&[u8]) -> Result<LeaseRequest<R>, String>, limits: Exclusive) -> Result<Option<Bytes>, LeaseError> {
        let frame = match frame {
            Ok(line) => line,
            Err(error) => return protocol::refusal(&Id::Null, &protocol::parse_refusal(&error), limits.frame_limit).map(Some),
        };
        match protocol::incoming(&frame) {
            Err((id, error)) => protocol::refusal(&id, &error, limits.frame_limit).map(Some),
            Ok(Incoming::Notification(notification)) => {
                if Method::parse(&notification.method) == Some(Method::Cancel)
                    && let Some(raw) = notification.params
                    && let Ok(Cancel { id }) = protocol::decode(raw.get().as_bytes())
                    && let Some(Some(token)) = self.requests.get(&id)
                {
                    token.cancel();
                }
                Ok(None)
            }
            Ok(Incoming::Request(request)) => {
                let id = request.id.into_owned();
                let params = request.params.as_deref();
                let duplicate = self.requests.contains_key(&id);
                let admitted = match Method::parse(&request.method) {
                    _ if duplicate => Err(ErrorCode::InvalidRequest.into()),
                    Some(Method::Fixture) if self.jobs.len() >= limits.max_pending.get() => Err(ErrorCode::ServerIsBusy.into()),
                    Some(Method::Fixture) => protocol::params(params, decode).and_then(|requested| {
                        requested.ttl_ms.map(|ms| Instant::now().checked_add(Duration::from_millis(ms.get())).ok_or_else(|| protocol::invalid("ttl_ms"))).transpose()?;
                        let handle = self.next.ok_or_else(|| protocol::internal("no lease handles remain"))?;
                        self.next = handle.checked_add(1);
                        let cancel = self.cancelled.child_token();
                        self.requests.insert(id.clone(), Some(cancel.clone()));
                        self.jobs.push_back(Job::Acquire { id: id.clone(), handle: Handle(handle), request: requested, cancel });
                        Ok(())
                    }),
                    Some(Method::Release) if self.jobs.iter().take_while(|job| matches!(job, Job::Release { .. })).count() >= limits.max_pending.get() => Err(ErrorCode::ServerIsBusy.into()),
                    Some(Method::Release) =>
                        protocol::params(params, |bytes| protocol::decode::<Return>(bytes).map_err(protocol::field_path)).and_then(|Return { handle }| self.enqueue_release(handle, Some(id.clone()))),
                    _ => Err(ErrorCode::MethodNotFound.into()),
                };
                match admitted {
                    Ok(()) => Ok(None),
                    Err(error) if duplicate => protocol::refusal(&Id::Null, &error, limits.frame_limit).map(Some),
                    Err(error) => protocol::refusal(&id, &error, limits.frame_limit).map(Some),
                }
            }
        }
    }

    pub(super) fn completed<V: Serialize, E: core::error::Error>(
        &mut self,
        completed: Completed<L, V, E>,
        phase: Phase,
        limit: NonZero<usize>,
        failed_requests: &mut Vec<(Id<'static>, E)>,
    ) -> Result<Option<Bytes>, LeaseError> {
        match completed {
            Completed::Acquired { id, handle, ttl, result } => {
                let cancelled = self.requests.remove(&id).flatten().is_some_and(|token| token.is_cancelled());
                match result {
                    Some(Ok((resource, values))) => {
                        let admitted = match (phase, cancelled) {
                            (Phase::Aborted, _) | (_, true) => Err(cancelled_reply()),
                            _ => ttl
                                .map(|ttl| Instant::now().checked_add(ttl).ok_or_else(|| protocol::invalid("ttl_ms")))
                                .transpose()
                                .and_then(|expires| protocol::success(&id, &Lease { handle, values }, limit).map(|frame| (frame, expires))),
                        };
                        match admitted {
                            Ok((frame, expires)) => {
                                self.resources.insert(handle, ExclusiveLease::Live { resource, expires });
                                Ok(Some(frame))
                            }
                            Err(error) => {
                                self.resources.insert(handle, ExclusiveLease::Releasing);
                                self.jobs.push_front(Job::Release { id: None, handle, resource });
                                match phase {
                                    Phase::Aborted => Ok(None),
                                    Phase::Open | Phase::Closing => protocol::refusal(&id, &error, limit).map(Some),
                                }
                            }
                        }
                    }
                    Some(Err(error)) if !cancelled => failed_reply(id, handle, error, phase, limit, failed_requests),
                    Some(Err(_)) | None if phase == Phase::Aborted => Ok(None),
                    Some(Err(_)) | None => protocol::refusal(&id, &cancelled_reply(), limit).map(Some),
                }
            }
            Completed::Released { id, handle, resource, result } => {
                if let Some(id) = &id {
                    self.requests.remove(id);
                }
                match result {
                    Ok(()) => {
                        self.resources.remove(&handle);
                        id.filter(|_| phase != Phase::Aborted).map(|id| protocol::response(&id, &(), limit)).transpose()
                    }
                    Err(error) => {
                        self.resources.insert(handle, ExclusiveLease::Live { resource, expires: None });
                        match id {
                            Some(id) => failed_reply(id, handle, error, phase, limit, failed_requests),
                            None => {
                                tracing::warn!(%handle, error = %Report::new(&error), "lease operation failed");
                                Ok(None)
                            }
                        }
                    }
                }
            }
        }
    }

    fn enqueue_release(&mut self, handle: Handle, id: Option<Id<'static>>) -> Result<(), ErrorObjectOwned> {
        match self.resources.get_mut(&handle) {
            Some(slot @ ExclusiveLease::Live { .. }) => match mem::replace(slot, ExclusiveLease::Releasing) {
                ExclusiveLease::Live { resource, .. } => {
                    if let Some(id) = &id {
                        self.requests.insert(id.clone(), None);
                    }
                    self.jobs.push_front(Job::Release { id, handle, resource });
                    Ok(())
                }
                ExclusiveLease::Releasing => Err(ErrorCode::ServerIsBusy.into()),
            },
            Some(ExclusiveLease::Releasing) => Err(ErrorCode::ServerIsBusy.into()),
            None => Err(protocol::invalid("handle")),
        }
    }

    pub(super) fn expiry(&self) -> Option<Instant> { self.resources.values().filter_map(ExclusiveLease::expires).min() }

    pub(super) fn expire(&mut self, now: Instant) {
        self.jobs.extend(self.resources.iter_mut().filter_map(|(&handle, allocation)| match allocation.expires() {
            Some(at) if at <= now => match mem::replace(allocation, ExclusiveLease::Releasing) {
                ExclusiveLease::Live { resource, .. } => Some(Job::Release { id: None, handle, resource }),
                ExclusiveLease::Releasing => None,
            },
            _ => None,
        }));
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn duration(value: NonZero<u64>) -> Duration { Duration::from_millis(value.get()) }

fn failed_reply<E: core::error::Error>(
    id: Id<'static>,
    handle: Handle,
    error: E,
    phase: Phase,
    limit: NonZero<usize>,
    failed_requests: &mut Vec<(Id<'static>, E)>,
) -> Result<Option<Bytes>, LeaseError> {
    let report = Report::new(&error);
    tracing::warn!(%handle, error = %report, "lease operation failed");
    let frame = (phase != Phase::Aborted).then(|| protocol::refusal(&id, &protocol::internal(report), limit)).transpose();
    failed_requests.push((id, error));
    frame
}

fn cancelled_reply() -> ErrorObjectOwned { ErrorObjectOwned::owned(-32800, "Request cancelled", None::<()>) }
