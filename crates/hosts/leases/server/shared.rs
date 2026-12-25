use core::error::Error;
use core::mem;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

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

struct Cleanup {
    attempts: u32 = 0,
    releasing: Option<oneshot::Sender<Result<Reply, ErrorObjectOwned>>> = None,
    waiters: Vec<Waiter> = Vec::new(),
}

impl Cleanup {
    fn awaited(self, waiter: Waiter) -> Self { Self { waiters: self.waiters.into_iter().filter(Waiter::is_waiting).chain([waiter]).collect(), ..self } }
}

enum Lease<C> {
    Held { holders: BTreeSet<usize>, until: Option<Instant> },
    Grace(Option<Instant>),
    Queued { since: Instant, cleanup: Cleanup },
    Cleaning(Cleanup),
    Failed { attempts: u32, error: C },
}

impl<C> Lease<C> {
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
                let until = until.max(ttl_ms.map(|ttl| now + Duration::from_millis(ttl.get())));
                Some(Self::Held { holders, until: until.filter(|at| *at > now) })
            }
        }
    }

    const fn due(&self) -> Option<Instant> {
        match self {
            Self::Held { holders, until } if holders.is_empty() => *until,
            Self::Grace(until) => *until,
            Self::Queued { since, .. } => Some(*since),
            Self::Held { .. } | Self::Cleaning(_) | Self::Failed { .. } => None,
        }
    }

    fn lapse(&mut self, now: Instant) -> &mut Self {
        match self {
            Self::Held { holders, until: Some(at) } if *at <= now && holders.is_empty() => *self = Self::Grace(Some(*at)),
            Self::Held { until, .. } => *until = until.filter(|at| *at > now),
            Self::Grace(_) | Self::Queued { .. } | Self::Cleaning(_) | Self::Failed { .. } => (),
        }
        self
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

pub(super) struct SharedLeases<C> {
    policy: Policy,
    connections: usize,
    leases: BTreeMap<LeaseKey, Lease<C>>,
    draining: bool,
}

impl<C: Error> SharedLeases<C> {
    pub(super) const fn new(policy: Policy) -> Self { Self { policy, connections: 0, leases: BTreeMap::new(), draining: false } }

    pub(super) const fn connect(&mut self) { self.connections += 1; }

    pub(super) fn disconnect(&mut self, connection: usize) {
        let now = Instant::now();
        let grace = now.checked_add(self.policy.grace);
        self.connections -= 1;
        self.leases.values_mut().for_each(|lease| {
            lease.lapse(now).leave(connection, grace);
        });
    }

    pub(super) fn call(&mut self, connection: usize, method: Method, params: Option<&RawValue>, answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>) -> Result<(), ErrorObjectOwned> {
        let now = Instant::now();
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
                match self.leases.get_mut(&key).map(|lease| lease.lapse(now)) {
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
            usable @ (None | Some(Lease::Held { .. } | Lease::Grace(_))) => Lease::granted(usable, waiter, now),
        };
        self.leases.extend(next.map(|lease| (key, lease)));
    }

    fn release(&mut self, connection: usize, Release { key, mode }: Release, answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>, now: Instant) -> Result<(), ErrorObjectOwned> {
        let lease = self.leases.get_mut(&key).map(|lease| lease.lapse(now)).ok_or_else(|| protocol::invalid("key"))?;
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

    pub(super) fn start(&mut self) -> ControlFlow<Option<LeaseKey>, Duration> {
        let now = Instant::now();
        let next = self.leases.iter_mut().filter_map(|(key, lease)| lease.due().map(|at| (at, key, lease))).min_by_key(|(at, ..)| *at);
        match next {
            Some((at, key, lease)) if at <= now => {
                if let Lease::Queued { cleanup, .. } = mem::replace(lease, Lease::Cleaning(Cleanup { .. })) {
                    *lease = Lease::Cleaning(cleanup);
                }
                ControlFlow::Break(Some(key.clone()))
            }
            _ if self.draining => ControlFlow::Break(None),
            later => ControlFlow::Continue(later.map_or(Duration::MAX, |(at, ..)| at - now)),
        }
    }

    pub(super) fn cleaned(&mut self, key: LeaseKey, cleaned: Result<(), C>) {
        let Some(Lease::Cleaning(Cleanup { attempts, releasing, waiters })) = self.leases.remove(&key) else { return };
        let next = match cleaned {
            Ok(()) => {
                releasing.into_iter().for_each(|answer| drop(answer.send(Ok(Reply::Done))));
                let now = Instant::now();
                waiters.into_iter().fold(None, |granted, waiter| Lease::granted(granted, waiter, now))
            }
            Err(error) => {
                let refusal = protocol::internal(format_args!("could not clean `{key}`: {}", Report::new(&error)));
                waiters.into_iter().map(|waiter| waiter.answer).chain(releasing).for_each(|answer| drop(answer.send(Err(refusal.clone()))));
                Some(Lease::Failed { attempts: attempts.saturating_add(1), error })
            }
        };
        self.leases.extend(next.map(|lease| (key, lease)));
    }

    pub(super) fn is_unused(&self) -> bool { self.connections == 0 && self.leases.values().all(|lease| matches!(lease, Lease::Grace(None) | Lease::Failed { .. })) }

    pub(super) fn drain(&mut self) {
        let (now, clean) = (Instant::now(), self.policy.clean_on_shutdown);
        self.draining = true;
        self.leases.values_mut().filter(|_| clean).for_each(|lease| match lease {
            Lease::Held { .. } | Lease::Grace(_) => *lease = Lease::Grace(Some(lease.due().map_or(now, |due| due.min(now)))),
            Lease::Failed { attempts, .. } => *lease = Lease::Queued { since: now, cleanup: Cleanup { attempts: *attempts, .. } },
            Lease::Queued { .. } | Lease::Cleaning(_) => (),
        });
    }

    pub(super) fn finish(&mut self) -> (BTreeMap<LeaseKey, C>, BTreeMap<LeaseKey, LeaseState>) {
        let remaining = self.snapshot();
        let failed = mem::take(&mut self.leases).into_iter().filter_map(|(key, lease)| match lease {
            Lease::Failed { error, .. } => Some((key, error)),
            Lease::Held { .. } | Lease::Grace(_) | Lease::Queued { .. } | Lease::Cleaning(_) => None,
        });
        (failed.collect(), remaining)
    }

    fn snapshot(&mut self) -> BTreeMap<LeaseKey, LeaseState> {
        let now = Instant::now();
        let remaining = |until: Instant| u64::try_from(until.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
        let waiting = |cleanup: &Cleanup| cleanup.waiters.iter().filter(|waiter| waiter.is_waiting()).count();
        let states = self.leases.iter_mut().map(|(key, lease)| {
            let state = match lease.lapse(now) {
                Lease::Held { holders, until } => LeaseState::Held { holders: holders.len(), expires_in_ms: until.map(remaining) },
                Lease::Grace(Some(at)) if *at <= now => LeaseState::Queued { waiters: 0 },
                Lease::Grace(until) => LeaseState::Grace { expires_in_ms: until.map(remaining) },
                Lease::Queued { cleanup, .. } => LeaseState::Queued { waiters: waiting(cleanup) },
                Lease::Cleaning(cleanup) => LeaseState::Cleaning { waiters: waiting(cleanup) },
                Lease::Failed { attempts, error } => LeaseState::Failed { attempts: *attempts, reason: Report::new(&*error).to_string() },
            };
            (key.clone(), state)
        });
        states.collect()
    }
}
