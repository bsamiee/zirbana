use core::{error::Error, mem, num::NonZero, ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use jsonrpsee_types::{ErrorCode, ErrorObjectOwned};
use serde_json::value::RawValue;
use tokio::time::Instant;

use super::connection::Responder;
use crate::protocol::{self, Hold, Method, ReleaseShared};
use crate::{LeaseKey, LeaseState, ReleaseMode, Status};

// --- [TYPES] ---------------------------------------------------------------------------

struct PendingHold {
    connection: usize,
    ttl_ms: Option<NonZero<u64>>,
    responder: Responder,
}

#[derive(Default)]
struct Holds {
    holders: BTreeSet<usize>,
    expires_at: Option<Instant>,
    grace_until: Option<Instant>,
}

impl Holds {
    fn cleanup_deadline(&self) -> Option<Instant> { self.expires_at.max(self.grace_until).filter(|_| self.holders.is_empty()) }

    fn release(&mut self, connection: usize, deadline: Option<Instant>) -> Option<()> {
        self.holders.take(&connection)?;
        self.grace_until = deadline;
        Some(())
    }
}

#[derive(Default)]
struct Cleanup {
    scheduled_at: Option<Instant>,
    attempts: u32,
    release: Option<Responder>,
    waiters: Vec<PendingHold>,
}

enum Lease<C> {
    Retained(Holds),
    Cleanup(Cleanup),
    Failed { attempts: u32, error: C },
}

impl<C> Lease<C> {
    fn cleanup_deadline(&self) -> Option<Instant> {
        match self {
            Self::Retained(holds) => holds.cleanup_deadline(),
            Self::Cleanup(Cleanup { scheduled_at, .. }) => *scheduled_at,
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

    // --- [CONNECTIONS]

    pub(super) fn disconnect(&mut self, connection: usize) {
        let deadline = Instant::now().checked_add(self.grace);
        self.connections -= 1;
        self.leases.values_mut().for_each(|lease| match lease {
            Lease::Retained(holds) => {
                holds.release(connection, deadline);
            }
            Lease::Cleanup(cleanup) => cleanup.waiters.retain(|waiter| waiter.connection != connection && waiter.responder.is_waiting()),
            Lease::Failed { .. } => (),
        });
    }

    pub(super) fn dispatch(&mut self, connection: usize, method: Method, params: Option<&RawValue>, responder: Responder) -> Result<(), ErrorObjectOwned> {
        let now = Instant::now();
        match method {
            Method::Hold => {
                let Hold { key, ttl_ms } = protocol::fields(params)?;
                self.hold(&key, PendingHold { connection, ttl_ms, responder }, now);
            }
            Method::Renew => {
                let Hold { key, ttl_ms } = protocol::fields(params)?;
                let ttl = ttl_ms.ok_or_else(|| protocol::invalid("ttl_ms"))?;
                match self.leases.get_mut(&key) {
                    Some(Lease::Retained(Holds { expires_at: Some(expires), .. })) if *expires > now => *expires = (*expires).max(now + Duration::from_millis(ttl.get())),
                    _ => return Err(protocol::invalid("key")),
                }
                responder.answer(Ok(&()));
            }
            Method::Release => {
                let ReleaseShared { key, mode } = protocol::fields(params)?;
                let lease = self.leases.get_mut(&key).ok_or_else(|| protocol::invalid("key"))?;
                let Lease::Retained(holds) = lease else { return Err(protocol::invalid("key")) };
                match mode {
                    ReleaseMode::Grace => holds.release(connection, now.checked_add(self.grace)),
                    ReleaseMode::Immediate => holds.release(connection, Some(now)),
                    ReleaseMode::Timed => holds.expires_at.as_mut().filter(|at| **at > now).map(|at| *at = now),
                }
                .ok_or_else(|| protocol::invalid("key"))?;
                match holds.cleanup_deadline() {
                    Some(deadline) if mode != ReleaseMode::Grace && deadline <= now =>
                        *lease = Lease::Cleanup(Cleanup { scheduled_at: Some(deadline), release: Some(responder), ..Cleanup::default() }),
                    _ => responder.answer(Ok(&())),
                }
            }
            Method::Status => responder.answer(Ok(&Status { connections: self.connections, leases: self.snapshot() })),
            Method::Ping => responder.answer(Ok(&())),
            Method::Acquire | Method::Cancel => return Err(ErrorCode::MethodNotFound.into()),
        }
        Ok(())
    }

    fn hold(&mut self, key: &LeaseKey, waiter: PendingHold, now: Instant) {
        let lease = self.leases.entry(key.clone()).or_insert_with(|| Lease::Retained(Holds::default()));
        match lease {
            Lease::Cleanup(Cleanup { waiters, .. }) => {
                waiters.retain(|pending| pending.responder.is_waiting());
                waiters.push(waiter);
            }
            Lease::Failed { attempts, .. } => *lease = Lease::Cleanup(Cleanup { scheduled_at: Some(now), attempts: *attempts, waiters: vec![waiter], ..Cleanup::default() }),
            Lease::Retained(holds) if let Some(deadline) = holds.cleanup_deadline().filter(|deadline| *deadline <= now) =>
                *lease = Lease::Cleanup(Cleanup { scheduled_at: Some(deadline), waiters: vec![waiter], ..Cleanup::default() }),
            Lease::Retained(Holds { holders, expires_at, grace_until }) => {
                let PendingHold { connection, ttl_ms, responder } = waiter;
                if responder.grant(key) {
                    holders.extend(ttl_ms.is_none().then_some(connection));
                    *expires_at = (*expires_at).max(ttl_ms.map(|ttl| now + Duration::from_millis(ttl.get())));
                } else if holders.is_empty() && expires_at.is_none() && grace_until.is_none() {
                    self.leases.remove(key);
                }
            }
        }
    }

    // --- [CLEANUP]

    pub(super) fn start_cleanup(&mut self) -> ControlFlow<Option<LeaseKey>, Duration> {
        let now = Instant::now();
        let next = self.leases.iter_mut().filter_map(|(key, lease)| Some((lease.cleanup_deadline()?, key, lease))).min_by_key(|(deadline, ..)| *deadline);
        match next {
            Some((deadline, key, lease)) if deadline <= now => {
                match lease {
                    Lease::Cleanup(Cleanup { scheduled_at, .. }) => *scheduled_at = None,
                    Lease::Retained(_) | Lease::Failed { .. } => *lease = Lease::Cleanup(Cleanup::default()),
                }
                ControlFlow::Break(Some(key.clone()))
            }
            _ if self.draining => ControlFlow::Break(None),
            later => ControlFlow::Continue(later.map_or(Duration::MAX, |(deadline, ..)| deadline - now)),
        }
    }

    pub(super) fn finish_cleanup(&mut self, key: LeaseKey, cleaned: Result<(), C>) {
        let Some(Lease::Cleanup(Cleanup { attempts, release, waiters, .. })) = self.leases.remove(&key) else { return };
        match cleaned {
            Ok(()) => {
                let now = Instant::now();
                release.into_iter().for_each(|responder| responder.answer(Ok(&())));
                waiters.into_iter().filter(|waiter| waiter.responder.is_waiting()).for_each(|waiter| self.hold(&key, waiter, now));
            }
            Err(error) => {
                let refusal = protocol::internal(format_args!("could not clean `{key}`: {}", Report::new(&error)));
                waiters.into_iter().map(|waiter| waiter.responder).chain(release).for_each(|responder| responder.answer(Err::<&(), _>(refusal.clone())));
                self.leases.insert(key, Lease::Failed { attempts: attempts.saturating_add(1), error });
            }
        }
    }

    // --- [SHUTDOWN]

    pub(super) fn is_idle(&self) -> bool { self.connections == 0 && self.leases.values().all(|lease| !matches!(lease, Lease::Cleanup(_)) && lease.cleanup_deadline().is_none()) }

    pub(super) fn drain(&mut self, clean_on_shutdown: bool) {
        self.draining = true;
        let Some(now) = clean_on_shutdown.then(Instant::now) else { return };
        self.leases.values_mut().for_each(|lease| match lease {
            Lease::Retained(holds) => *holds = Holds { grace_until: Some(holds.cleanup_deadline().map_or(now, |deadline| deadline.min(now))), ..Holds::default() },
            Lease::Failed { attempts, .. } => *lease = Lease::Cleanup(Cleanup { scheduled_at: Some(now), attempts: *attempts, ..Cleanup::default() }),
            Lease::Cleanup(_) => (),
        });
    }

    pub(super) fn finish(&mut self) -> (BTreeMap<LeaseKey, C>, BTreeMap<LeaseKey, LeaseState>) {
        let remaining = self.snapshot();
        let failed = mem::take(&mut self.leases).into_iter().filter_map(|(key, lease)| match lease {
            Lease::Failed { error, .. } => Some((key, error)),
            Lease::Cleanup(_) | Lease::Retained(_) => None,
        });
        (failed.collect(), remaining)
    }

    // --- [STATUS]

    fn snapshot(&self) -> BTreeMap<LeaseKey, LeaseState> {
        let now = Instant::now();
        let remaining = |until: Instant| u64::try_from(until.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
        let waiting = |waiters: &[PendingHold]| waiters.iter().filter(|waiter| waiter.responder.is_waiting()).count();
        let states = self.leases.iter().map(|(key, lease)| {
            let state = match lease {
                Lease::Retained(Holds { holders, expires_at, .. }) if !holders.is_empty() || *expires_at > Some(now) =>
                    LeaseState::Held { holders: holders.len(), expires_in_ms: expires_at.filter(|at| *at > now).map(remaining) },
                Lease::Retained(holds) => match holds.cleanup_deadline() {
                    Some(deadline) if deadline <= now => LeaseState::Queued { waiters: 0 },
                    deadline => LeaseState::Grace { expires_in_ms: deadline.map(remaining) },
                },
                Lease::Cleanup(Cleanup { scheduled_at: Some(_), waiters, .. }) => LeaseState::Queued { waiters: waiting(waiters) },
                Lease::Cleanup(Cleanup { waiters, .. }) => LeaseState::Cleaning { waiters: waiting(waiters) },
                Lease::Failed { attempts, error } => LeaseState::Failed { attempts: *attempts, reason: Report::new(error).to_string() },
            };
            (key.clone(), state)
        });
        states.collect()
    }
}
