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
    hold: Option<Hold>,
    answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>,
}

#[derive(Default)]
struct Lease {
    phase: Phase,
    holders: BTreeSet<usize>,
    until: Option<Instant>,
    attempts: u32,
    waiters: Vec<Waiter>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Held,
    Grace,
    Queued(Instant),
    Cleaning,
    Failed(String),
}

impl Lease {
    const fn is_free(&self) -> bool { matches!(self.phase, Phase::Held) && self.holders.is_empty() && self.until.is_none() }

    fn retire(&mut self, until: Option<Instant>) {
        if self.is_free() {
            self.enter(Phase::Grace, until);
        }
    }

    fn enter(&mut self, phase: Phase, until: Option<Instant>) { (self.phase, self.until) = (phase, until); }

    fn hold(&mut self, connection: usize, hold: Hold, answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>, now: Instant) {
        if matches!(self.phase, Phase::Failed(_)) {
            self.enter(Phase::Queued(now), None);
        }
        let waits = match self.phase {
            Phase::Cleaning => true,
            Phase::Queued(_) => self.attempts > 0 || !self.waiters.is_empty(),
            Phase::Held | Phase::Grace | Phase::Failed(_) => false,
        };
        let until = hold.ttl_ms.map(|ttl| now + Duration::from_millis(ttl.get()));
        if waits {
            self.waiters.push(Waiter { connection, hold: Some(hold), answer });
        } else if answer.send(Ok(Reply::Held(hold.key))).is_ok() {
            self.holders.extend(until.is_none().then_some(connection));
            self.enter(Phase::Held, self.until.filter(|_| matches!(self.phase, Phase::Held)).max(until));
        }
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
            lease.waiters.retain(|waiter| waiter.connection != connection || waiter.hold.is_none());
            lease.holders.remove(&connection);
            lease.retire(grace);
        });
    }

    pub(super) fn call(&mut self, connection: usize, method: Method, params: Option<&RawValue>, answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>) -> Result<(), ErrorObjectOwned> {
        let now = Instant::now();
        self.expire();
        let reply = match method {
            Method::Hold => {
                let hold = protocol::fields::<Hold>(params)?;
                self.leases.entry(hold.key.clone()).or_default().hold(connection, hold, answer, now);
                return Ok(());
            }
            Method::Release => {
                let Release { key, mode } = protocol::fields(params)?;
                let held = self.leases.get_mut(&key).filter(|lease| matches!(lease.phase, Phase::Held));
                let released = held.and_then(|lease| if mode == ReleaseMode::Timed { lease.until.take().is_some() } else { lease.holders.remove(&connection) }.then_some(lease));
                let lease = released.ok_or_else(|| protocol::invalid("key"))?;
                if lease.is_free() && mode != ReleaseMode::Grace {
                    lease.enter(Phase::Queued(now), None);
                    lease.waiters.push(Waiter { connection, hold: None, answer });
                    return Ok(());
                }
                lease.retire(now.checked_add(self.policy.grace));
                Reply::Done
            }
            Method::Renew => {
                let Hold { key, ttl_ms } = protocol::fields(params)?;
                let ttl = ttl_ms.ok_or_else(|| protocol::invalid("ttl_ms"))?;
                let held = self.leases.get_mut(&key).filter(|lease| matches!(lease.phase, Phase::Held));
                let until = held.and_then(|lease| lease.until.as_mut()).ok_or_else(|| protocol::invalid("key"))?;
                *until = (*until).max(now + Duration::from_millis(ttl.get()));
                Reply::Done
            }
            Method::Status | Method::Ping if params.is_some() => return Err(protocol::invalid(".")),
            Method::Status => Reply::Status(Status { connections: self.connections, leases: self.snapshot() }),
            Method::Ping => Reply::Done,
            Method::Fixture | Method::Cancel => return Err(ErrorCode::MethodNotFound.into()),
        };
        answer.send(Ok(reply)).map_err(|_| ErrorCode::InternalError.into())
    }

    pub(super) fn expire(&mut self) -> Due {
        let now = Instant::now();
        self.leases.values_mut().for_each(|lease| {
            if let Some(at) = lease.until.take_if(|at| *at <= now)
                && lease.holders.is_empty()
            {
                lease.enter(Phase::Queued(at), None);
            }
        });
        let quiet = self.connections == 0 && self.leases.values().all(|lease| matches!(lease.phase, Phase::Failed(_)) && lease.until.is_none());
        self.idle_at = self.policy.idle.filter(|_| quiet).and_then(|idle| self.idle_at.or_else(|| now.checked_add(idle)));
        Due {
            wake: self.leases.values().filter_map(|lease| lease.until).min(),
            idle: self.idle_at,
            drained: self.connections == 0 && self.leases.values().all(|lease| matches!(lease.phase, Phase::Grace | Phase::Failed(_)) && lease.until.is_none()),
        }
    }

    pub(super) fn schedule(&mut self, capacity: usize) -> Vec<LeaseKey> {
        let mut queued = self.leases.iter_mut().filter_map(|(key, lease)| if let Phase::Queued(since) = lease.phase { Some((since, key, lease)) } else { None }).collect::<Vec<_>>();
        queued.sort_by_key(|(since, ..)| *since);
        let started = queued.into_iter().take(capacity).map(|(_, key, lease)| {
            lease.phase = Phase::Cleaning;
            key.clone()
        });
        started.collect()
    }

    pub(super) fn cleaned(&mut self, key: &LeaseKey, failure: Option<String>) {
        let now = Instant::now();
        let mut lease = self.leases.remove(key).unwrap_or_default();
        let waiters = core::mem::take(&mut lease.waiters);
        if let Some(reason) = failure {
            let refusal = protocol::internal(format_args!("could not clean `{key}`: {reason}"));
            waiters.into_iter().for_each(|waiter| drop(waiter.answer.send(Err(refusal.clone()))));
            let retry = (lease.attempts < self.policy.cleanup_retries).then(|| self.policy.retry_delay.saturating_mul(1 << lease.attempts.min(16)));
            lease = Lease { phase: Phase::Failed(reason), until: retry.and_then(|delay| now.checked_add(delay)), attempts: lease.attempts.saturating_add(1), ..Lease::default() };
        } else {
            lease = Lease::default();
            waiters.into_iter().for_each(|Waiter { connection, hold, answer }| match hold {
                Some(hold) => lease.hold(connection, hold, answer, now),
                None => drop(answer.send(Ok(Reply::Done))),
            });
        }
        if !lease.is_free() {
            self.leases.insert(key.clone(), lease);
        }
    }

    pub(super) fn drain(&mut self) {
        let now = Instant::now();
        self.policy.cleanup_retries = 0;
        let clean = self.policy.clean_on_shutdown;
        self.leases.values_mut().for_each(|lease| match lease.phase {
            Phase::Held | Phase::Grace | Phase::Failed(_) if clean => lease.enter(Phase::Queued(now), None),
            Phase::Failed(_) => lease.until = None,
            Phase::Held | Phase::Grace | Phase::Queued(_) | Phase::Cleaning => (),
        });
    }

    pub(super) fn snapshot(&self) -> BTreeMap<LeaseKey, LeaseState> {
        let now = Instant::now();
        let states = self.leases.iter().map(|(key, lease)| {
            let remaining = lease.until.map(|until| u64::try_from(until.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX));
            let waiters = lease.waiters.iter().filter(|waiter| waiter.hold.is_some()).count();
            let state = match &lease.phase {
                Phase::Held => LeaseState::Held { holders: lease.holders.len(), expires_in_ms: remaining },
                Phase::Grace => LeaseState::Grace { expires_in_ms: remaining },
                Phase::Queued(_) => LeaseState::Queued { waiters },
                Phase::Cleaning => LeaseState::Cleaning { waiters },
                Phase::Failed(reason) => LeaseState::Failed { attempts: lease.attempts, retry_in_ms: remaining, reason: reason.clone() },
            };
            (key.clone(), state)
        });
        states.collect()
    }
}
