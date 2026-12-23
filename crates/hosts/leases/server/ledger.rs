use core::mem;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use jsonrpsee_types::ErrorObjectOwned;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::Policy;
use crate::client::{Hold, Release, ReleaseMode};
use crate::{Label, LeaseState, Status, wire};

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
    Label(Label),
    Status(Status),
    Done,
}

pub(super) struct Call {
    pub(super) connection: u64,
    pub(super) command: Command,
    pub(super) answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>,
}

struct Acquisition {
    connection: u64,
    lifetime: Option<Duration>,
    answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>,
}

#[derive(Default)]
struct Waiters {
    acquiring: Vec<Acquisition>,
    releasing: Vec<oneshot::Sender<Result<Reply, ErrorObjectOwned>>>,
}

enum Occupancy {
    Held { holders: BTreeSet<u64>, until: Option<Instant> },
    Grace(Option<Instant>),
    Queued { since: Instant, attempts: u32, required: bool, waiters: Waiters },
    Cleaning { attempts: u32, waiters: Waiters },
    Failed { attempts: u32, retry: Option<Instant>, reason: String },
}

pub(super) struct Ledger {
    policy: Policy,
    connections: BTreeSet<u64>,
    labels: BTreeMap<Label, Occupancy>,
    idle_deadline: Option<Instant>,
}

impl Ledger {
    pub(super) fn new(policy: Policy, now: Instant) -> Self {
        Self { policy, connections: BTreeSet::new(), labels: BTreeMap::new(), idle_deadline: policy.idle.and_then(|idle| now.checked_add(idle)) }
    }

    pub(super) fn connect(&mut self, connection: u64) {
        self.connections.insert(connection);
        self.idle_deadline = None;
    }

    pub(super) fn disconnect(&mut self, connection: u64, now: Instant) {
        self.connections.remove(&connection);
        self.expire(now);
        self.labels.values_mut().for_each(|state| match state {
            Occupancy::Held { holders, until } => {
                holders.remove(&connection);
                if holders.is_empty() && until.is_none() {
                    *state = Occupancy::Grace(now.checked_add(self.policy.grace));
                }
            }
            Occupancy::Queued { waiters, .. } | Occupancy::Cleaning { waiters, .. } => {
                waiters.acquiring.retain(|waiter| waiter.connection != connection);
                waiters.releasing.retain(|answer| !answer.is_closed());
            }
            Occupancy::Grace(_) | Occupancy::Failed { .. } => (),
        });
        self.refresh_idle(now);
    }

    pub(super) fn command(&mut self, Call { connection, command, answer }: Call, now: Instant) {
        if self.connections.contains(&connection) && !answer.is_closed() {
            self.expire(now);
            match command {
                Command::Hold(Hold { label, ttl_ms }) => self.hold(&label, Acquisition { connection, lifetime: ttl_ms.map(duration), answer }, now),
                Command::Renew(Hold { label, ttl_ms }) => {
                    let reply = self.renew(&label, ttl_ms.map(duration), now);
                    drop(answer.send(reply));
                }
                Command::Release(release) => self.release(connection, release, answer, now),
                Command::Status => drop(answer.send(Ok(Reply::Status(Status { connections: self.connections.len(), leases: self.snapshot(now) })))),
                Command::Ping => drop(answer.send(Ok(Reply::Done))),
            }
        }
        self.refresh_idle(now);
    }

    fn hold(&mut self, label: &Label, waiter: Acquisition, now: Instant) {
        match self.labels.get_mut(label) {
            Some(Occupancy::Cleaning { waiters, .. } | Occupancy::Queued { required: true, waiters, .. }) => waiters.acquiring.push(waiter),
            Some(state) => {
                *state = match mem::replace(state, Occupancy::Grace(None)) {
                    Occupancy::Failed { attempts, .. } => Occupancy::Queued { since: now, attempts, required: true, waiters: Waiters { acquiring: vec![waiter], ..Waiters::default() } },
                    previous => previous.admit(label, waiter, now),
                };
            }
            None => {
                let state = Occupancy::Held { holders: BTreeSet::new(), until: None }.admit(label, waiter, now);
                if !matches!(&state, Occupancy::Held { holders, until: None } if holders.is_empty()) {
                    self.labels.insert(label.clone(), state);
                }
            }
        }
    }

    fn renew(&mut self, label: &Label, lifetime: Option<Duration>, now: Instant) -> Result<Reply, ErrorObjectOwned> {
        let deadline = lifetime.and_then(|lifetime| now.checked_add(lifetime)).ok_or_else(|| wire::invalid("ttl_ms"))?;
        match self.labels.get_mut(label) {
            Some(Occupancy::Held { until: Some(current), .. }) => {
                *current = (*current).max(deadline);
                Ok(Reply::Done)
            }
            _ => Err(wire::invalid("label")),
        }
    }

    fn release(&mut self, connection: u64, Release { label, mode }: Release, answer: oneshot::Sender<Result<Reply, ErrorObjectOwned>>, now: Instant) {
        let released = self.labels.get_mut(&label).and_then(|state| {
            let (removed, last) = match state {
                Occupancy::Held { holders, until } => {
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
                    *state = Occupancy::Grace(now.checked_add(self.policy.grace));
                    drop(answer.send(Ok(Reply::Done)));
                }
                ReleaseMode::Immediate | ReleaseMode::Timed => {
                    *state = Occupancy::Queued { since: now, attempts: 0, required: true, waiters: Waiters { releasing: vec![answer], ..Waiters::default() } };
                }
            },
            Some((_, false)) => drop(answer.send(Ok(Reply::Done))),
            None => drop(answer.send(Err(wire::invalid("label")))),
        }
    }

    pub(super) fn expire(&mut self, now: Instant) {
        self.labels.values_mut().for_each(|state| match state {
            Occupancy::Held { holders, until: Some(at) } if *at <= now && holders.is_empty() => *state = Occupancy::queued(*at, 0, false),
            Occupancy::Held { until, .. } if until.is_some_and(|at| at <= now) => *until = None,
            Occupancy::Grace(Some(at)) if *at <= now => *state = Occupancy::queued(*at, 0, false),
            Occupancy::Failed { attempts, retry: Some(at), .. } if *at <= now => *state = Occupancy::queued(*at, *attempts, true),
            _ => (),
        });
        self.refresh_idle(now);
    }

    pub(super) fn schedule(&mut self, capacity: usize) -> Vec<Label> {
        match capacity {
            0 => Vec::new(),
            _ => {
                let mut due = self
                    .labels
                    .iter_mut()
                    .filter_map(|(label, state)| match state {
                        Occupancy::Queued { since, .. } => Some((*since, label, state)),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                due.sort_unstable_by(|(left, label, _), (right, other, _)| (left, label).cmp(&(right, other)));
                due.into_iter()
                    .take(capacity)
                    .filter_map(|(_, label, state)| match state {
                        Occupancy::Queued { attempts, waiters, .. } => {
                            *state = Occupancy::Cleaning { attempts: *attempts, waiters: mem::take(waiters) };
                            Some(label.clone())
                        }
                        _ => None,
                    })
                    .collect()
            }
        }
    }

    pub(super) fn cleaned(&mut self, label: Label, failure: Option<String>, now: Instant, draining: bool) {
        if let Some(Occupancy::Cleaning { attempts, waiters }) = self.labels.remove(&label) {
            let refusal = || failure.as_ref().map(|reason| wire::internal(format_args!("could not clean session `{label}`: {reason}")));
            waiters.releasing.into_iter().for_each(|answer| drop(answer.send(refusal().map_or(Ok(Reply::Done), Err))));
            match failure {
                Some(reason) => {
                    waiters.acquiring.into_iter().for_each(|waiter| drop(waiter.answer.send(Err(wire::internal(format_args!("could not clean session `{label}`: {reason}"))))));
                    let attempts = attempts.saturating_add(1);
                    let retry = (!draining && attempts <= self.policy.cleanup_retries)
                        .then(|| self.policy.retry_delay.saturating_mul(1 << attempts.saturating_sub(1).min(16)))
                        .and_then(|delay| now.checked_add(delay));
                    self.labels.insert(label, Occupancy::Failed { attempts, retry, reason });
                }
                None => {
                    let state = waiters
                        .acquiring
                        .into_iter()
                        .filter(|waiter| self.connections.contains(&waiter.connection))
                        .fold(Occupancy::Held { holders: BTreeSet::new(), until: None }, |state, waiter| state.admit(&label, waiter, now));
                    if !matches!(&state, Occupancy::Held { holders, until: None } if holders.is_empty()) {
                        self.labels.insert(label, state);
                    }
                }
            }
        }
        self.refresh_idle(now);
    }

    pub(super) fn wake(&self) -> Option<Instant> { self.labels.values().filter_map(Occupancy::deadline).chain(self.idle_deadline).min() }

    pub(super) const fn idle_at(&self) -> Option<Instant> { self.idle_deadline }

    pub(super) fn defer_idle(&mut self, now: Instant, delay: Duration) { self.idle_deadline = self.policy.idle.and_then(|_| now.checked_add(delay)); }

    pub(super) fn drained(&self) -> bool { self.connections.is_empty() && self.labels.values().all(|state| matches!(state, Occupancy::Grace(None) | Occupancy::Failed { retry: None, .. })) }

    pub(super) fn drain(&mut self, now: Instant) {
        self.connections.clear();
        self.labels.values_mut().for_each(|state| match state {
            Occupancy::Failed { attempts, .. } if self.policy.clean_on_shutdown => *state = Occupancy::queued(now, *attempts, true),
            Occupancy::Held { .. } | Occupancy::Grace(_) if self.policy.clean_on_shutdown => *state = Occupancy::queued(now, 0, true),
            Occupancy::Failed { retry, .. } => *retry = None,
            _ => (),
        });
    }

    pub(super) fn snapshot(&self, now: Instant) -> BTreeMap<Label, LeaseState> {
        let remaining = |until: Instant| u64::try_from(until.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX);
        self.labels
            .iter()
            .map(|(label, state)| {
                (
                    label.clone(),
                    match state {
                        Occupancy::Held { holders, until } => LeaseState::Held { holders: holders.len(), expires_in_ms: until.map(remaining) },
                        Occupancy::Grace(until) => LeaseState::Grace { expires_in_ms: until.map(remaining) },
                        Occupancy::Queued { waiters, .. } => LeaseState::Queued { waiters: waiters.acquiring.len() },
                        Occupancy::Cleaning { waiters, .. } => LeaseState::Cleaning { waiters: waiters.acquiring.len() },
                        Occupancy::Failed { attempts, retry, reason } => LeaseState::Failed { attempts: *attempts, retry_in_ms: retry.map(remaining), reason: reason.clone() },
                    },
                )
            })
            .collect()
    }

    fn refresh_idle(&mut self, now: Instant) {
        self.idle_deadline = self
            .policy
            .idle
            .filter(|_| self.connections.is_empty() && self.labels.values().all(|state| matches!(state, Occupancy::Failed { retry: None, .. })))
            .and_then(|idle| self.idle_deadline.or_else(|| now.checked_add(idle)));
    }
}

impl Occupancy {
    fn queued(since: Instant, attempts: u32, required: bool) -> Self { Self::Queued { since, attempts, required, waiters: Waiters::default() } }

    const fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Held { until, .. } | Self::Grace(until) | Self::Failed { retry: until, .. } => *until,
            Self::Queued { .. } | Self::Cleaning { .. } => None,
        }
    }

    fn admit(self, label: &Label, Acquisition { connection, lifetime, answer }: Acquisition, now: Instant) -> Self {
        let requested = lifetime.map(|duration| now.checked_add(duration).ok_or_else(|| wire::invalid("ttl_ms"))).transpose();
        match requested {
            Err(refused) => {
                drop(answer.send(Err(refused)));
                self
            }
            Ok(deadline) if answer.send(Ok(Reply::Label(label.clone()))).is_ok() => {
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

const fn duration(value: NonZero<u64>) -> Duration { Duration::from_millis(value.get()) }
