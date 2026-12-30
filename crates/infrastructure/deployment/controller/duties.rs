use core::num::NonZero;
use core::time::Duration;
use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::StreamExt;
use futures::future::OptionFuture;
use futures::stream::{self, BoxStream, LocalBoxStream};
use jiff::Timestamp;
use strum::VariantArray;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until};
use zirbana::quantities;
use zirbana_provisioning::errors::{Pending, StepError};
use zirbana_state::{Scope, StateFailure};

use super::Controller;
use super::leadership::Leader;
use crate::application::workloads;
use crate::clusters::k3s;
use crate::containers::volumes::versions;
use crate::continuity::{failover, recovery, sanitized, server_copies, shared};
use crate::definition::target;
use crate::errors::both;
use crate::grants;
use crate::host::{Host, Run};
use crate::network::ingress;
use crate::observation::monitoring;
use crate::plan::drift;
use crate::releases::runs::{self, Deployed};
use crate::releases::{addresses, machines, rollback, rollouts};
use crate::services::postgres::maintenance;
use crate::state::controllers::{Duty, Failure};
use crate::state::environment_address;
use crate::{Cancel, DeploymentError};

// --- [VALUES] --------------------------------------------------------------------------

const POLL: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Turn {
    Complete,
    Waiting,
    Failed(String),
}

impl From<Result<Self, DeploymentError>> for Turn {
    fn from(outcome: Result<Self, DeploymentError>) -> Self { outcome.unwrap_or_else(|error| if is_awaited(&error) { Self::Waiting } else { Self::Failed(Report::new(&error).to_string()) }) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    due: Instant,
    failure: Option<Failure>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    lease: Duration,
    entries: BTreeMap<Duty, Entry>,
}

impl Schedule {
    #[must_use]
    pub fn new(lease: Duration, now: Instant) -> Self { Self { lease, entries: Duty::VARIANTS.iter().map(|duty| (*duty, Entry { due: now, failure: None })).collect() } }

    #[must_use]
    pub fn next(&self, lane: &[Duty]) -> Option<(Instant, Duty)> { lane.iter().filter_map(|duty| Some((self.entries.get(duty)?.due, *duty))).min() }

    #[must_use]
    pub fn after(mut self, duty: Duty, turn: Turn, now: Instant, at: Timestamp) -> Self {
        let former = self.entries.remove(&duty).and_then(|entry| entry.failure);
        let failure = match turn {
            Turn::Complete => None,
            Turn::Waiting => former,
            Turn::Failed(reason) => Some(Failure { since: former.map_or(at, |failure| failure.since), reason }),
        };
        let pause = if failure.is_some() { duty.period(self.lease).min(self.lease / 6) } else { duty.period(self.lease) };
        self.entries.insert(duty, Entry { due: now + pause, failure });
        self
    }

    #[must_use]
    pub fn failures(&self) -> BTreeMap<Duty, Failure> { self.entries.iter().filter_map(|(duty, entry)| Some((*duty, entry.failure.clone()?))).collect() }

    #[must_use]
    pub fn overdue(&self, at: Timestamp) -> BTreeMap<Duty, Failure> {
        self.failures().into_iter().filter(|(_, failure)| Duration::try_from(at.duration_since(failure.since)).is_ok_and(|age| age >= self.lease)).collect()
    }
}

impl Duty {
    const TURNS: &'static [Self] = &[Self::Runs, Self::Restores, Self::Rollouts, Self::Grants, Self::Drift, Self::Repair];

    pub fn lanes() -> impl Iterator<Item = &'static [Self]> { iter::once(Self::TURNS).chain(Self::VARIANTS.iter().filter(|duty| !Self::TURNS.contains(duty)).map(slice::from_ref)) }

    fn period(self, lease: Duration) -> Duration {
        match self {
            Self::Commands | Self::Scaling => Duration::from_secs(1),
            Self::Runs | Self::Restores | Self::Rollouts | Self::Machines | Self::Failovers | Self::Entrances | Self::Grants | Self::Controllers => lease / 6,
            Self::Clusters => Duration::from_hours(12),
            Self::Drift | Self::Repair | Self::Queues | Self::Backups | Self::SanitizedArchives | Self::Rehearsals | Self::Partitions | Self::Databases | Self::Addresses => lease,
        }
    }

    fn limit(self) -> Option<quantities::Duration> {
        const REVIEW: quantities::Duration = quantities::Duration::from_secs(const { NonZero::new(15 * 60).unwrap() });
        matches!(self, Self::Controllers | Self::Drift | Self::Queues | Self::Backups | Self::Rehearsals | Self::Partitions | Self::Databases | Self::Addresses).then_some(REVIEW)
    }
}

struct Granted {
    releases: BoxStream<'static, ()>,
    changes: Option<BoxStream<'static, ()>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Leader<'_> {
    pub(super) async fn take_turns(&self, lifetime: &Run, lane: &[Duty]) {
        let (wanted, mut wanting) = watch::channel(BTreeSet::<Duty>::new());
        let changes = stream::select_all(lane.iter().filter_map(|duty| self.changes(lifetime, *duty))).chain(stream::pending());
        let following = changes.for_each(async |duty| {
            wanted.send_modify(|duties| {
                duties.insert(duty);
            });
        });
        let performing = async {
            while let Some((due, next)) = self.next(lane) {
                let duty = tokio::select! {
                    biased;
                    _ = lifetime.interrupted() => break,
                    () = sleep_until(due) => next,
                    Some(duty) = async { wanting.wait_for(|duties| !duties.is_empty()).await.ok()?.first().copied() } => duty,
                };
                wanted.send_if_modified(|duties| {
                    duties.remove(&duty);
                    false
                });
                let performed = lifetime.renewed().without_waiting().connected(async |run| self.perform(duty, run).await).await;
                performed.as_ref().err().filter(|error| !is_awaited(error)).into_iter().for_each(|error| {
                    tracing::warn!(environment = %self.controller.configuration.environment, %duty, error = %Report::new(error), "a duty of the leader failed");
                });
                self.controller.leading.send_if_modified(|schedule| {
                    *schedule = schedule.take().map(|schedule| schedule.after(duty, performed.into(), Instant::now(), Timestamp::now()));
                    false
                });
            }
        };
        tokio::select! {
            () = performing => (),
            () = following => (),
        }
    }

    fn next(&self, lane: &[Duty]) -> Option<(Instant, Duty)> { self.controller.leading.borrow().as_ref()?.next(lane) }

    fn changes<'leader>(&'leader self, lifetime: &'leader Run, duty: Duty) -> Option<LocalBoxStream<'leader, Duty>> {
        let Controller { configuration, connection, document, .. } = self.controller;
        let main = || connection.partition(|fleet| fleet.main.clone());
        let machines = target::environment(document, &configuration.environment).ok().filter(|_| duty == Duty::Machines).map(|named| &named.machines);
        let submitted = (duty == Duty::Runs).then(|| runs::changes(&main(), POLL).map(drop).boxed_local());
        let releases = || main().changes(&Scope::write([environment_address()]), POLL).map(drop).boxed();
        let granted = (duty == Duty::Grants).then(|| stream::unfold(Granted { releases: releases(), changes: None }, move |held| self.granted(lifetime, held)).boxed_local());
        let changes = submitted.or(granted).or_else(|| machines.map(|machines| machines::wishes(&main(), machines).boxed_local()));
        changes.map(|changes| changes.map(move |()| duty).boxed_local())
    }

    async fn granted(&self, lifetime: &Run, mut held: Granted) -> Option<((), Granted)> {
        loop {
            match &mut held.changes {
                None => held.changes = self.follow(lifetime).await,
                Some(changes) => tokio::select! {
                    biased;
                    Some(()) = held.releases.next() => held.changes = None,
                    Some(()) = changes.next() => break Some(((), held)),
                    else => break None,
                },
            }
        }
    }

    async fn follow(&self, lifetime: &Run) -> Option<BoxStream<'static, ()>> {
        let renewed = lifetime.renewed();
        let following = renewed.connected(async |run| match self.deployed(run).await? {
            Some((deployed, _)) => grants::changes(run, &deployed.document, &self.controller.configuration.environment, &deployed.host, POLL).await,
            None => Ok(stream::empty().boxed()),
        });
        let followed = self.controller.report("follow the grants of other backends", following.await);
        OptionFuture::from(followed.is_none().then(|| sleep(self.controller.period()))).await;
        followed
    }

    async fn perform(&self, duty: Duty, run: &Run) -> Result<Turn, DeploymentError> {
        let environment = &self.controller.configuration.environment;
        if duty == Duty::Runs {
            let host = Host { started: Timestamp::now(), ..self.controller.host.clone() };
            let fleet = self.controller.connection.current();
            return Box::pin(runs::drive_pending(run, &self.controller.document, environment, &fleet.main, &host)).await.map(|_| Turn::Complete);
        }
        let Some((deployed, state)) = self.deployed(run).await? else { return Ok(Turn::Complete) };
        let Deployed { document, revision, .. } = &*deployed;
        let limit = if duty == Duty::Machines { None } else { document.timeout.into_iter().chain(duty.limit()).min() };
        let (host, run) = (&Host { started: Timestamp::now(), ..deployed.host.clone() }, &run.within(limit));
        match duty {
            Duty::Runs => (),
            Duty::Restores => recovery::tick(run, document, environment, host).await?,
            Duty::Rollouts => rollouts::tick(run, document, environment, host).await?,
            Duty::Machines => machines::tick(run, document, environment, host).await?,
            Duty::Clusters => k3s::tick(run, document, environment, host).await?,
            Duty::Failovers => failover::tick(run, document, environment, host).await?,
            Duty::Entrances => ingress::tick(run, document, environment, host).await?,
            Duty::Addresses => addresses::tick(run, document, environment, host).await?,
            Duty::Controllers => self.controller.attend(run, document, host, &state).await?,
            Duty::Grants => grants::tick(run, document, environment, host).await?,
            Duty::Drift => drift::tick(run, document, environment, host).await?,
            Duty::Repair => rollback::reconcile(run, document, environment, host, *revision).await?,
            Duty::Scaling => {
                let mut scaler = self.scaler.lock().await;
                let turn = Box::pin(scaler.tick(run, document, environment, host, (&state, self.controller.leadership.lease))).await;
                self.controller.unmet.send_replace(scaler.unmet.clone());
                turn?;
            }
            Duty::Commands => workloads::tick(run, document, environment, host).await?,
            Duty::Queues => monitoring::dead_letters(run, document, environment, host).await?,
            Duty::Backups => {
                let settled = server_copies::settle(run, document, environment, host).await;
                let archived = Box::pin(shared::tick(run, document, environment, host)).await;
                let discarded = Box::pin(versions::tick(run, document, environment, host)).await;
                both(both(settled, archived), both(discarded, monitoring::backups(run, document, environment, host).await))?;
            }
            Duty::SanitizedArchives => Box::pin(sanitized::tick(run, document, environment, host)).await?,
            Duty::Rehearsals => monitoring::rehearsals(run, document, environment, host).await?,
            Duty::Partitions => maintenance::advance_structures(run, document, environment, host).await?,
            Duty::Databases => maintenance::tick(run, document, environment, host).await?,
        }
        Ok(Turn::Complete)
    }
}

pub(crate) fn is_awaited(error: &DeploymentError) -> bool {
    error.leaves(None).all(|(_, leaf)| match leaf {
        DeploymentError::Store(StateFailure::Held { .. } | StateFailure::Changed { .. }) | DeploymentError::Ended { cancel: Cancel::Requested | Cancel::Signal(_), .. } => true,
        leaf => matches!(leaf.pending(), Some(Pending::Stopped | Pending::Unobserved | Pending::Underway | Pending::Awaiting(_))),
    })
}
