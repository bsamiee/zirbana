use core::error::Error;
use core::mem;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use jsonrpsee_types::{ErrorCode, ErrorObjectOwned};
use serde_json::value::RawValue;
use tokio::time::Instant;

use super::connections::Call;
use crate::client::{Hold, Release, ReleaseMode};
use crate::protocol::{self, Method};
use crate::{LeaseKey, LeaseState, Status};

// --- [TYPES] ---------------------------------------------------------------------------

struct Waiter {
    connection: usize,
    hold: Hold,
    call: Call,
}

#[derive(Default)]
struct Use {
    holders: BTreeSet<usize>,
    limit: Option<Instant>,
    grace: Option<Instant>,
}

#[derive(Default)]
struct Cleanup {
    queued: Option<Instant>,
    attempts: u32,
    releasing: Option<Call>,
    waiters: Vec<Waiter>,
}

enum Lease<C> {
    Used(Use),
    Unused(Cleanup),
    Failed { attempts: u32, error: C },
}

impl<C> Lease<C> {
    fn due(&self) -> Option<Instant> {
        match self {
            Self::Used(Use { holders, limit, grace }) => (*limit).max(*grace).filter(|_| holders.is_empty()),
            Self::Unused(Cleanup { queued, .. }) => *queued,
            Self::Failed { .. } => None,
        }
    }
}

pub(super) struct SharedLeases<C> {
    pub(super) connections: usize,
    draining: bool,
    grace: Duration,
    leases: BTreeMap<LeaseKey, Lease<C>>,
}

impl<C: Error> SharedLeases<C> {
    pub(super) const fn new(grace: Duration) -> Self { Self { connections: 0, draining: false, grace, leases: BTreeMap::new() } }

    pub(super) fn disconnect(&mut self, connection: usize) {
        let left = Instant::now().checked_add(self.grace);
        self.connections -= 1;
        self.leases.values_mut().for_each(|lease| {
            if let Lease::Used(Use { holders, grace, .. }) = lease
                && holders.remove(&connection)
            {
                *grace = left;
            }
        });
    }

    pub(super) fn call(&mut self, connection: usize, method: Method, params: Option<&RawValue>, call: Call) -> Result<(), ErrorObjectOwned> {
        let now = Instant::now();
        match method {
            Method::Hold => self.hold(Waiter { connection, hold: protocol::fields(params)?, call }, now),
            Method::Renew => {
                let Hold { key, ttl_ms } = protocol::fields(params)?;
                let ttl = ttl_ms.ok_or_else(|| protocol::invalid("ttl_ms"))?;
                match self.leases.get_mut(&key) {
                    Some(Lease::Used(Use { limit, .. })) if *limit > Some(now) => *limit = (*limit).max(Some(now + Duration::from_millis(ttl.get()))),
                    _ => return Err(protocol::invalid("key")),
                }
                call.answer(Ok(&()));
            }
            Method::Release => {
                let Release { key, mode } = protocol::fields(params)?;
                let Some(Lease::Used(Use { holders, limit, grace })) = self.leases.get_mut(&key) else { return Err(protocol::invalid("key")) };
                let is_released = match mode {
                    ReleaseMode::Grace | ReleaseMode::Immediate => holders.remove(&connection),
                    ReleaseMode::Timed => limit.take_if(|at| *at > now).is_some(),
                };
                is_released.ok_or_else(|| protocol::invalid("key"))?;
                *grace = if mode == ReleaseMode::Grace { now.checked_add(self.grace) } else { Some(now) };
                if mode != ReleaseMode::Grace && holders.is_empty() && *limit <= Some(now) {
                    self.leases.insert(key, Lease::Unused(Cleanup { queued: Some(now), releasing: Some(call), ..Cleanup::default() }));
                } else {
                    call.answer(Ok(&()));
                }
            }
            Method::Status => call.answer(Ok(&Status { connections: self.connections, leases: self.snapshot() })),
            Method::Ping => call.answer(Ok(&())),
            Method::Fixture | Method::Cancel => return Err(ErrorCode::MethodNotFound.into()),
        }
        Ok(())
    }

    fn hold(&mut self, waiter: Waiter, now: Instant) {
        let lease = self.leases.entry(waiter.hold.key.clone()).or_insert_with(|| Lease::Used(Use::default()));
        match lease {
            Lease::Used(Use { holders, limit, .. }) => {
                let Waiter { connection, hold: Hold { key, ttl_ms }, call } = waiter;
                holders.extend(ttl_ms.is_none().then_some(connection));
                *limit = (*limit).max(ttl_ms.map(|ttl| now + Duration::from_millis(ttl.get())));
                call.answer(Ok(&key));
            }
            Lease::Unused(Cleanup { waiters, .. }) => waiters.push(waiter),
            Lease::Failed { attempts, .. } => *lease = Lease::Unused(Cleanup { queued: Some(now), attempts: *attempts, waiters: vec![waiter], ..Cleanup::default() }),
        }
    }

    pub(super) fn start(&mut self) -> ControlFlow<Option<LeaseKey>, Duration> {
        let now = Instant::now();
        let next = self.leases.iter_mut().filter_map(|(key, lease)| lease.due().map(|at| (at, key, lease))).min_by_key(|(at, ..)| *at);
        match next {
            Some((at, key, lease)) if at <= now => {
                match lease {
                    Lease::Unused(Cleanup { queued, .. }) => *queued = None,
                    Lease::Used(_) | Lease::Failed { .. } => *lease = Lease::Unused(Cleanup::default()),
                }
                ControlFlow::Break(Some(key.clone()))
            }
            _ if self.draining => ControlFlow::Break(None),
            later => ControlFlow::Continue(later.map_or(Duration::MAX, |(at, ..)| at - now)),
        }
    }

    pub(super) fn cleaned(&mut self, key: LeaseKey, cleaned: Result<(), C>) {
        let Some(Lease::Unused(Cleanup { attempts, releasing, waiters, .. })) = self.leases.remove(&key) else { return };
        match cleaned {
            Ok(()) => {
                let now = Instant::now();
                releasing.into_iter().for_each(|call| call.answer(Ok(&())));
                waiters.into_iter().filter(|waiter| waiter.call.is_waiting()).for_each(|waiter| self.hold(waiter, now));
            }
            Err(error) => {
                let refusal = protocol::internal(format_args!("could not clean `{key}`: {}", Report::new(&error)));
                waiters.into_iter().map(|waiter| waiter.call).chain(releasing).for_each(|call| call.answer(Err::<&(), _>(refusal.clone())));
                self.leases.insert(key, Lease::Failed { attempts: attempts.saturating_add(1), error });
            }
        }
    }

    pub(super) fn is_unused(&self) -> bool { self.connections == 0 && self.leases.values().all(|lease| !matches!(lease, Lease::Unused(_)) && lease.due().is_none()) }

    pub(super) fn drain(&mut self, cleans: bool) {
        let now = Instant::now();
        self.draining = true;
        self.leases.values_mut().filter(|_| cleans).for_each(|lease| {
            let due = lease.due().map_or(now, |due| due.min(now));
            match lease {
                Lease::Used(held) => *held = Use { grace: Some(due), ..Use::default() },
                Lease::Failed { attempts, .. } => *lease = Lease::Unused(Cleanup { queued: Some(now), attempts: *attempts, ..Cleanup::default() }),
                Lease::Unused(_) => (),
            }
        });
    }

    pub(super) fn finish(&mut self) -> (BTreeMap<LeaseKey, C>, BTreeMap<LeaseKey, LeaseState>) {
        let remaining = self.snapshot();
        let failed = mem::take(&mut self.leases).into_iter().filter_map(|(key, lease)| if let Lease::Failed { error, .. } = lease { Some((key, error)) } else { None });
        (failed.collect(), remaining)
    }

    fn snapshot(&self) -> BTreeMap<LeaseKey, LeaseState> {
        let now = Instant::now();
        let remaining = |until: Instant| u64::try_from(until.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
        let waiting = |waiters: &[Waiter]| waiters.iter().filter(|waiter| waiter.call.is_waiting()).count();
        let states = self.leases.iter().map(|(key, lease)| {
            let state = match lease {
                Lease::Used(Use { holders, limit, .. }) if !holders.is_empty() || *limit > Some(now) =>
                    LeaseState::Held { holders: holders.len(), expires_in_ms: limit.filter(|at| *at > now).map(remaining) },
                Lease::Used(_) if lease.due().is_some_and(|at| at <= now) => LeaseState::Queued { waiters: 0 },
                Lease::Used(_) => LeaseState::Grace { expires_in_ms: lease.due().map(remaining) },
                Lease::Unused(Cleanup { queued: Some(_), waiters, .. }) => LeaseState::Queued { waiters: waiting(waiters) },
                Lease::Unused(Cleanup { waiters, .. }) => LeaseState::Cleaning { waiters: waiting(waiters) },
                Lease::Failed { attempts, error } => LeaseState::Failed { attempts: *attempts, reason: Report::new(error).to_string() },
            };
            (key.clone(), state)
        });
        states.collect()
    }
}
