use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use jsonrpsee_types::{ErrorCode, ErrorObjectOwned};
use serde_json::value::RawValue;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::Policy;
use crate::client::{Hold, Release, ReleaseMode};
use crate::protocol::{self, Method};
use crate::{LeaseKey, LeaseState, Status};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(serde::Serialize)]
#[serde(untagged)]
pub(super) enum Reply {
    Held(LeaseKey),
    Status(Status),
    Done,
}

struct Waiter {
    connection: usize,
    hold: Hold,
    answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>,
}

impl Waiter {
    fn is_waiting(&self) -> bool { !self.answer.is_closed() }
}

#[derive(Default)]
struct Cleanup {
    attempts: u32 = 0,
    releasing: Option<oneshot::Sender<Result<Reply, ErrorObjectOwned>>> = None,
    waiters: Vec<Waiter> = Vec::new(),
}

impl Cleanup {
    fn awaited(self, waiter: Waiter) -> Self { Self { waiters: self.waiters.into_iter().filter(Waiter::is_waiting).chain([waiter]).collect(), ..self } }
}

enum Lease {
    Held { holders: BTreeSet<usize>, until: Option<Instant> },
    Grace(Option<Instant>),
    Lapsed(Instant),
    Queued { since: Instant, cleanup: Cleanup },
    Cleaning(Cleanup),
    Failed { attempts: u32, retry: Option<Instant>, reason: String },
}

impl Lease {
    fn granted(earlier: Option<Self>, Waiter { connection, hold: Hold { key, ttl_ms }, answer }: Waiter, now: Instant) -> Option<Self> {
        match answer.send(Ok(Reply::Held(key))) {
            Err(_) => earlier,
            Ok(()) => {
                let (mut holders, until) = match earlier {
                    Some(Self::Held { holders, until }) => (holders, until),
                    Some(Self::Grace(until)) if ttl_ms.is_some() => (BTreeSet::new(), until),
                    _ => (BTreeSet::new(), None),
                };
                holders.extend(ttl_ms.is_none().then_some(connection));
                Some(Self::Held { holders, until: until.max(ttl_ms.map(|ttl| now + Duration::from_millis(ttl.get()))) })
            }
        }
    }

    fn leave(&mut self, connection: usize, grace: Option<Instant>) -> bool {
        let Self::Held { holders, until } = self else { return false };
        let left = holders.remove(&connection);
        if left && holders.is_empty() {
            *self = match *until {
                None => Self::Grace(grace),
                Some(_) => Self::Held { holders: BTreeSet::new(), until: (*until).max(grace) },
            };
        }
        left
    }
}

pub(super) struct Due {
    pub(super) wake: Option<Instant>,
    pub(super) idle: Option<Instant>,
    pub(super) drained: bool,
}

pub(super) struct SharedLeases {
    policy: Policy,
    connections: usize,
    leases: BTreeMap<LeaseKey, Lease>,
    idle_at: Option<Instant>,
}

impl SharedLeases {
    pub(super) const fn new(policy: Policy) -> Self { Self { policy, connections: 0, leases: BTreeMap::new(), idle_at: None } }

    pub(super) const fn connect(&mut self) { self.connections += 1; }

    pub(super) fn disconnect(&mut self, connection: usize) {
        let grace = Instant::now().checked_add(self.policy.grace);
        self.connections -= 1;
        self.leases.values_mut().for_each(|lease| {
            lease.leave(connection, grace);
        });
    }

    pub(super) fn call(&mut self, connection: usize, method: Method, params: Option<&RawValue>, answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>) -> Result<(), ErrorObjectOwned> {
        let now = Instant::now();
        self.lapse(now);
        let reply = match method {
            Method::Hold => {
                let hold = protocol::fields(params)?;
                self.hold(Waiter { connection, hold, answer }, now);
                return Ok(());
            }
            Method::Release => return self.release(connection, protocol::fields(params)?, answer, now),
            Method::Renew => {
                let Hold { key, ttl_ms } = protocol::fields(params)?;
                let ttl = ttl_ms.ok_or_else(|| protocol::invalid("ttl_ms"))?;
                match self.leases.get_mut(&key) {
                    Some(Lease::Held { until: Some(until), .. }) => *until = (*until).max(now + Duration::from_millis(ttl.get())),
                    _ => return Err(protocol::invalid("key")),
                }
                Reply::Done
            }
            Method::Status | Method::Ping if params.is_some() => return Err(protocol::invalid(".")),
            Method::Status => Reply::Status(Status { connections: self.connections, leases: self.snapshot() }),
            Method::Ping => Reply::Done,
            Method::Fixture | Method::Cancel => return Err(ErrorCode::MethodNotFound.into()),
        };
        drop(answer.send(Ok(reply)));
        Ok(())
    }

    fn hold(&mut self, waiter: Waiter, now: Instant) {
        let key = waiter.hold.key.clone();
        let next = match self.leases.remove(&key) {
            Some(Lease::Cleaning(cleanup)) => Some(Lease::Cleaning(cleanup.awaited(waiter))),
            Some(Lease::Queued { since, cleanup }) => Some(Lease::Queued { since, cleanup: cleanup.awaited(waiter) }),
            Some(Lease::Failed { attempts, .. }) => Some(Lease::Queued { since: now, cleanup: Cleanup { attempts, waiters: vec![waiter], .. } }),
            usable @ (None | Some(Lease::Held { .. } | Lease::Grace(_) | Lease::Lapsed(_))) => Lease::granted(usable, waiter, now),
        };
        self.leases.extend(next.map(|lease| (key, lease)));
    }

    fn release(&mut self, connection: usize, Release { key, mode }: Release, answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>, now: Instant) -> Result<(), ErrorObjectOwned> {
        let lease = self.leases.get_mut(&key).ok_or_else(|| protocol::invalid("key"))?;
        let released = match (&mut *lease, mode) {
            (held, ReleaseMode::Grace) => held.leave(connection, now.checked_add(self.policy.grace)),
            (Lease::Held { holders, .. }, ReleaseMode::Immediate) => holders.remove(&connection),
            (Lease::Held { until, .. }, ReleaseMode::Timed) => until.take().is_some(),
            _ => false,
        };
        released.ok_or_else(|| protocol::invalid("key"))?;
        if let Lease::Held { holders, until: None } = lease
            && holders.is_empty()
        {
            *lease = Lease::Queued { since: now, cleanup: Cleanup { releasing: Some(answer), .. } };
        } else {
            drop(answer.send(Ok(Reply::Done)));
        }
        Ok(())
    }

    fn lapse(&mut self, now: Instant) {
        self.leases.values_mut().for_each(|lease| match lease {
            Lease::Held { holders, until: Some(at) } if *at <= now && holders.is_empty() => *lease = Lease::Lapsed(*at),
            Lease::Held { until, .. } => *until = until.filter(|at| *at > now),
            Lease::Grace(Some(at)) if *at <= now => *lease = Lease::Lapsed(*at),
            Lease::Failed { attempts, retry: Some(at), .. } if *at <= now => *lease = Lease::Queued { since: *at, cleanup: Cleanup { attempts: *attempts, .. } },
            Lease::Grace(_) | Lease::Lapsed(_) | Lease::Queued { .. } | Lease::Cleaning(_) | Lease::Failed { .. } => (),
        });
    }

    pub(super) fn expire(&mut self) -> Due {
        let now = Instant::now();
        self.lapse(now);
        let quiet = self.connections == 0 && self.leases.values().all(|lease| matches!(lease, Lease::Failed { retry: None, .. }));
        self.idle_at = self.policy.idle.filter(|_| quiet).and_then(|idle| self.idle_at.or_else(|| now.checked_add(idle)));
        let deadlines = self.leases.values().filter_map(|lease| match lease {
            Lease::Held { until, .. } | Lease::Grace(until) | Lease::Failed { retry: until, .. } => *until,
            Lease::Lapsed(_) | Lease::Queued { .. } | Lease::Cleaning(_) => None,
        });
        let drained = self.connections == 0 && self.leases.values().all(|lease| matches!(lease, Lease::Grace(None) | Lease::Failed { retry: None, .. }));
        Due { wake: deadlines.min(), idle: self.idle_at, drained }
    }

    pub(super) fn schedule(&mut self, capacity: usize) -> Vec<LeaseKey> {
        let waiting = self.leases.iter_mut().filter_map(|(key, lease)| match lease {
            Lease::Lapsed(since) | Lease::Queued { since, .. } => Some((*since, key, lease)),
            Lease::Held { .. } | Lease::Grace(_) | Lease::Cleaning(_) | Lease::Failed { .. } => None,
        });
        let mut queue = waiting.collect::<Vec<_>>();
        queue.sort_by_key(|(since, ..)| *since);
        let started = queue.into_iter().take(capacity).map(|(_, key, lease)| {
            let cleanup = if let Lease::Queued { cleanup, .. } = lease { core::mem::take(cleanup) } else { Cleanup { .. } };
            *lease = Lease::Cleaning(cleanup);
            key.clone()
        });
        started.collect()
    }

    pub(super) fn cleaned(&mut self, key: &LeaseKey, failure: Option<String>) {
        let now = Instant::now();
        let Policy { cleanup_retries, retry_delay, .. } = self.policy;
        let next = self.leases.remove(key).and_then(|lease| match (lease, failure) {
            (Lease::Cleaning(Cleanup { attempts, releasing, waiters }), Some(reason)) => {
                let refusal = protocol::internal(format_args!("could not clean `{key}`: {reason}"));
                waiters.into_iter().map(|waiter| waiter.answer).chain(releasing).for_each(|answer| drop(answer.send(Err(refusal.clone()))));
                let delay = (attempts < cleanup_retries).then(|| retry_delay.saturating_mul(2_u32.saturating_pow(attempts)));
                Some(Lease::Failed { attempts: attempts.saturating_add(1), retry: delay.and_then(|delay| now.checked_add(delay)), reason })
            }
            (Lease::Cleaning(Cleanup { releasing, waiters, .. }), None) => {
                releasing.into_iter().for_each(|answer| drop(answer.send(Ok(Reply::Done))));
                waiters.into_iter().fold(None, |granted, waiter| Lease::granted(granted, waiter, now))
            }
            (other, _) => Some(other),
        });
        self.leases.extend(next.map(|lease| (key.clone(), lease)));
    }

    pub(super) fn drain(&mut self) {
        let now = Instant::now();
        self.policy.cleanup_retries = 0;
        let clean = self.policy.clean_on_shutdown;
        self.leases.values_mut().for_each(|lease| match lease {
            Lease::Held { .. } | Lease::Grace(_) if clean => *lease = Lease::Lapsed(now),
            Lease::Failed { attempts, .. } if clean => *lease = Lease::Queued { since: now, cleanup: Cleanup { attempts: *attempts, .. } },
            Lease::Failed { retry, .. } => *retry = None,
            Lease::Held { .. } | Lease::Grace(_) | Lease::Lapsed(_) | Lease::Queued { .. } | Lease::Cleaning(_) => (),
        });
    }

    pub(super) fn snapshot(&self) -> BTreeMap<LeaseKey, LeaseState> {
        let now = Instant::now();
        let remaining = |until: Instant| u64::try_from(until.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
        let waiting = |cleanup: &Cleanup| cleanup.waiters.iter().filter(|waiter| waiter.is_waiting()).count();
        let states = self.leases.iter().map(|(key, lease)| {
            let state = match lease {
                Lease::Held { holders, until } => LeaseState::Held { holders: holders.len(), expires_in_ms: until.map(remaining) },
                Lease::Grace(until) => LeaseState::Grace { expires_in_ms: until.map(remaining) },
                Lease::Lapsed(_) => LeaseState::Queued { waiters: 0 },
                Lease::Queued { cleanup, .. } => LeaseState::Queued { waiters: waiting(cleanup) },
                Lease::Cleaning(cleanup) => LeaseState::Cleaning { waiters: waiting(cleanup) },
                Lease::Failed { attempts, retry, reason } => LeaseState::Failed { attempts: *attempts, retry_in_ms: retry.map(remaining), reason: reason.clone() },
            };
            (key.clone(), state)
        });
        states.collect()
    }
}
