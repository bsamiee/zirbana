use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use jsonrpsee_types::ErrorObjectOwned;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::Policy;
use crate::client::{Hold, Release, ReleaseMode};
use crate::{LeaseKey, LeaseState, Status, protocol};

// --- [TYPES] ---------------------------------------------------------------------------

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
    Held(LeaseKey),
    Status(Status),
    Done,
}

pub(super) struct Call {
    pub(super) connection: usize,
    pub(super) command: Command,
    pub(super) answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>,
}

struct Waiter {
    connection: usize,
    hold: Hold,
    answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>,
}

#[derive(Default)]
struct Waiters {
    acquiring: Vec<Waiter>,
    releasing: Option<oneshot::Sender<Result<Reply, ErrorObjectOwned>>>,
}

enum SharedLease {
    Held { holders: BTreeSet<usize>, until: Option<Instant> },
    Grace(Option<Instant>),
    Queued { since: Instant, attempts: u32, required: bool, waiters: Waiters },
    Cleaning { attempts: u32, waiters: Waiters },
    Failed { attempts: u32, retry: Option<Instant>, reason: String },
}

impl SharedLease {
    const FREE: Self = Self::Held { holders: BTreeSet::new(), until: None };

    fn queued(since: Instant, attempts: u32, required: bool) -> Self { Self::Queued { since, attempts, required, waiters: Waiters::default() } }

    const fn is_free(&self) -> bool { matches!(self, Self::Held { holders, until: None } if holders.is_empty()) }

    fn admit(self, Waiter { connection, hold: Hold { key, ttl_ms }, answer }: Waiter, now: Instant) -> Self {
        match (answer.send(Ok(Reply::Held(key))), self) {
            (Err(_), state) => state,
            (Ok(()), state) => {
                let (mut holders, until) = match state {
                    Self::Held { holders, until } => (holders, until),
                    _ => (BTreeSet::new(), None),
                };
                holders.extend(ttl_ms.is_none().then_some(connection));
                Self::Held { holders, until: until.max(ttl_ms.map(|ttl| after(now, ttl))) }
            }
        }
    }
}

pub(super) struct SharedLeases {
    policy: Policy,
    connections: usize,
    keys: BTreeMap<LeaseKey, SharedLease>,
    pub(super) idle_at: Option<Instant>,
}

impl SharedLeases {
    pub(super) const fn new(policy: Policy) -> Self { Self { policy, connections: 0, keys: BTreeMap::new(), idle_at: None } }

    pub(super) const fn connect(&mut self) { self.connections += 1; }

    pub(super) fn disconnect(&mut self, connection: usize, now: Instant) {
        self.connections -= 1;
        self.keys.values_mut().for_each(|state| match state {
            SharedLease::Held { holders, .. } => {
                holders.remove(&connection);
                if state.is_free() {
                    *state = SharedLease::Grace(now.checked_add(self.policy.grace));
                }
            }
            SharedLease::Queued { waiters, .. } | SharedLease::Cleaning { waiters, .. } => waiters.acquiring.retain(|waiter| waiter.connection != connection),
            SharedLease::Grace(_) | SharedLease::Failed { .. } => (),
        });
    }

    pub(super) fn command(&mut self, Call { connection, command, answer }: Call, now: Instant) {
        self.expire(now);
        match command {
            _ if answer.is_closed() => (),
            Command::Hold(hold) => self.hold(Waiter { connection, hold, answer }, now),
            Command::Renew(hold) => drop(answer.send(self.renew(hold, now))),
            Command::Release(release) => self.release(connection, release, answer, now),
            Command::Status => drop(answer.send(Ok(Reply::Status(Status { connections: self.connections, leases: self.snapshot(now) })))),
            Command::Ping => drop(answer.send(Ok(Reply::Done))),
        }
    }

    fn change(&mut self, key: &LeaseKey, step: impl FnOnce(SharedLease) -> SharedLease) {
        let changed = step(self.keys.remove(key).unwrap_or(SharedLease::FREE));
        if !changed.is_free() {
            self.keys.insert(key.clone(), changed);
        }
    }

    fn hold(&mut self, waiter: Waiter, now: Instant) {
        match self.keys.get_mut(&waiter.hold.key) {
            Some(SharedLease::Cleaning { waiters, .. } | SharedLease::Queued { required: true, waiters, .. }) => waiters.acquiring.push(waiter),
            _ => self.change(&waiter.hold.key.clone(), |state| match state {
                SharedLease::Failed { attempts, .. } => SharedLease::Queued { since: now, attempts, required: true, waiters: Waiters { acquiring: vec![waiter], releasing: None } },
                state => state.admit(waiter, now),
            }),
        }
    }

    fn renew(&mut self, Hold { key, ttl_ms }: Hold, now: Instant) -> Result<Reply, ErrorObjectOwned> {
        let deadline = after(now, ttl_ms.ok_or_else(|| protocol::invalid("ttl_ms"))?);
        match self.keys.get_mut(&key) {
            Some(SharedLease::Held { until: Some(until), .. }) => {
                *until = deadline.max(*until);
                Ok(Reply::Done)
            }
            _ => Err(protocol::invalid("key")),
        }
    }

    fn release(&mut self, connection: usize, Release { key, mode }: Release, answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>, now: Instant) {
        let released = match (self.keys.get_mut(&key), mode) {
            (Some(SharedLease::Held { until, .. }), ReleaseMode::Timed) => until.take().is_some(),
            (Some(SharedLease::Held { holders, .. }), ReleaseMode::Grace | ReleaseMode::Immediate) => holders.remove(&connection),
            _ => false,
        };
        match (self.keys.get_mut(&key).filter(|_| released), mode) {
            (None, _) => drop(answer.send(Err(protocol::invalid("key")))),
            (Some(state), ReleaseMode::Immediate | ReleaseMode::Timed) if state.is_free() =>
                *state = SharedLease::Queued { since: now, attempts: 0, required: true, waiters: Waiters { acquiring: Vec::new(), releasing: Some(answer) } },
            (Some(state), _) => {
                if state.is_free() {
                    *state = SharedLease::Grace(now.checked_add(self.policy.grace));
                }
                drop(answer.send(Ok(Reply::Done)));
            }
        }
    }

    pub(super) fn expire(&mut self, now: Instant) {
        self.keys.values_mut().for_each(|state| match state {
            SharedLease::Held { holders, until: Some(at) } if *at <= now && holders.is_empty() => *state = SharedLease::queued(*at, 0, false),
            SharedLease::Held { until, .. } => *until = until.filter(|at| *at > now),
            SharedLease::Grace(Some(at)) if *at <= now => *state = SharedLease::queued(*at, 0, false),
            SharedLease::Failed { attempts, retry: Some(at), .. } if *at <= now => *state = SharedLease::queued(*at, *attempts, true),
            SharedLease::Grace(_) | SharedLease::Queued { .. } | SharedLease::Cleaning { .. } | SharedLease::Failed { .. } => (),
        });
        let quiet = self.connections == 0 && self.keys.values().all(|state| matches!(state, SharedLease::Failed { retry: None, .. }));
        self.idle_at = self.policy.idle.filter(|_| quiet).and_then(|idle| self.idle_at.or_else(|| now.checked_add(idle)));
    }

    pub(super) fn schedule(&mut self, capacity: usize) -> Vec<LeaseKey> {
        let queued = self.keys.iter().filter_map(|(key, state)| match state {
            SharedLease::Queued { since, .. } => Some((*since, key.clone())),
            _ => None,
        });
        let due = queued.collect::<BTreeSet<_>>().into_iter().take(capacity).map(|(_, key)| key).collect::<Vec<_>>();
        due.iter().for_each(|key| {
            self.change(key, |state| match state {
                SharedLease::Queued { attempts, waiters, .. } => SharedLease::Cleaning { attempts, waiters },
                state => state,
            });
        });
        due
    }

    pub(super) fn cleaned(&mut self, key: &LeaseKey, failure: Option<String>, now: Instant) {
        let Policy { cleanup_retries, retry_delay, .. } = self.policy;
        self.change(key, |state| match (state, failure) {
            (SharedLease::Cleaning { attempts, waiters: Waiters { acquiring, releasing } }, Some(reason)) => {
                let refusal = protocol::internal(format_args!("could not clean `{key}`: {reason}"));
                acquiring.into_iter().map(|waiter| waiter.answer).chain(releasing).for_each(|answer| drop(answer.send(Err(refusal.clone()))));
                let retry = (attempts < cleanup_retries).then(|| retry_delay.saturating_mul(1 << attempts.min(16))).and_then(|delay| now.checked_add(delay));
                SharedLease::Failed { attempts: attempts.saturating_add(1), retry, reason }
            }
            (SharedLease::Cleaning { waiters: Waiters { acquiring, releasing }, .. }, None) => {
                releasing.into_iter().for_each(|answer| drop(answer.send(Ok(Reply::Done))));
                acquiring.into_iter().fold(SharedLease::FREE, |held, waiter| held.admit(waiter, now))
            }
            (state, _) => state,
        });
    }

    pub(super) fn wake(&self) -> Option<Instant> {
        let deadlines = self.keys.values().filter_map(|state| match state {
            SharedLease::Held { until, .. } | SharedLease::Grace(until) | SharedLease::Failed { retry: until, .. } => *until,
            SharedLease::Queued { .. } | SharedLease::Cleaning { .. } => None,
        });
        deadlines.min()
    }

    pub(super) fn drained(&self) -> bool { self.connections == 0 && self.keys.values().all(|state| matches!(state, SharedLease::Grace(None) | SharedLease::Failed { retry: None, .. })) }

    pub(super) fn drain(&mut self, now: Instant) {
        self.policy.cleanup_retries = 0;
        let clean = self.policy.clean_on_shutdown;
        self.keys.values_mut().for_each(|state| match state {
            SharedLease::Failed { attempts, .. } if clean => *state = SharedLease::queued(now, *attempts, true),
            SharedLease::Held { .. } | SharedLease::Grace(_) if clean => *state = SharedLease::queued(now, 0, true),
            SharedLease::Failed { retry, .. } => *retry = None,
            SharedLease::Held { .. } | SharedLease::Grace(_) | SharedLease::Queued { .. } | SharedLease::Cleaning { .. } => (),
        });
    }

    pub(super) fn snapshot(&self, now: Instant) -> BTreeMap<LeaseKey, LeaseState> {
        let remaining = |until: Instant| u64::try_from(until.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
        let states = self.keys.iter().map(|(key, state)| {
            let state = match state {
                SharedLease::Held { holders, until } => LeaseState::Held { holders: holders.len(), expires_in_ms: until.map(remaining) },
                SharedLease::Grace(until) => LeaseState::Grace { expires_in_ms: until.map(remaining) },
                SharedLease::Queued { waiters, .. } => LeaseState::Queued { waiters: waiters.acquiring.len() },
                SharedLease::Cleaning { waiters, .. } => LeaseState::Cleaning { waiters: waiters.acquiring.len() },
                SharedLease::Failed { attempts, retry, reason } => LeaseState::Failed { attempts: *attempts, retry_in_ms: retry.map(remaining), reason: reason.clone() },
            };
            (key.clone(), state)
        });
        states.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn after(now: Instant, ttl: NonZero<u64>) -> Instant { now + Duration::from_millis(ttl.get()) }
