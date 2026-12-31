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
use zirbana_state::Scope;

use super::leadership::Leader;
use crate::DeploymentError;
use crate::errors::both;
use crate::host::{Host, Run};
use crate::operator::Context;
use crate::releases::machines;
use crate::releases::runs;
use crate::releases::runs::source::Deployed;
use crate::state::controllers::{Duty, Failure};
use crate::state::environment_address;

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
    fn from(outcome: Result<Self, DeploymentError>) -> Self { outcome.unwrap_or_else(|error| if error.is_postponed() { Self::Waiting } else { Self::Failed(Report::new(&error).to_string()) }) }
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
    pub fn new(lease: Duration, now: Instant) -> Self { Self { lease, entries: Duty::VARIANTS.iter().map(|duty| (*duty, Entry { due: now, failure: None })).collect() } }

    pub fn next(&self, lane: &[Duty]) -> Option<(Instant, Duty)> { lane.iter().filter_map(|duty| Some((self.entries.get(duty)?.due, *duty))).min() }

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

    pub fn failures(&self) -> BTreeMap<Duty, Failure> { self.entries.iter().filter_map(|(duty, entry)| Some((*duty, entry.failure.clone()?))).collect() }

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

    fn limit(self, declared: Option<quantities::Duration>) -> Option<quantities::Duration> {
        const REVIEW: quantities::Duration = quantities::Duration::from_secs(const { NonZero::new(15 * 60).unwrap() });
        match self {
            Self::Machines => None,
            Self::Controllers | Self::Drift | Self::Queues | Self::Backups | Self::Rehearsals | Self::Partitions | Self::Databases | Self::Addresses => declared.into_iter().chain([REVIEW]).min(),
            Self::Runs
            | Self::Restores
            | Self::Rollouts
            | Self::Clusters
            | Self::Failovers
            | Self::Entrances
            | Self::Grants
            | Self::Repair
            | Self::Scaling
            | Self::Commands
            | Self::SanitizedArchives => declared,
        }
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
                performed.as_ref().err().filter(|error| !error.is_postponed()).into_iter().for_each(|error| {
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
        let main = &self.controller.fleet.main;
        let machines = self.controller.operator(lifetime).ok().filter(|_| duty == Duty::Machines).map(|operator| &operator.environment.machines);
        let submitted = (duty == Duty::Runs).then(|| runs::changes(main, POLL).map(drop).boxed_local());
        let granted = (duty == Duty::Grants).then(|| {
            let releases = main.changes(&Scope::write([environment_address()]), POLL).map(drop).boxed();
            stream::unfold(Granted { releases, changes: None }, move |held| self.granted(lifetime, held)).boxed_local()
        });
        let changes = submitted.or(granted).or_else(|| machines.map(|machines| machines::requests(main, machines).boxed_local()));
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
            Some((deployed, _)) => Context::new(run, &deployed.host, &deployed.document).operator(&self.controller.configuration.environment)?.grant_changes(POLL).await,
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
            let operator = Context::new(run, &host, &self.controller.document).operator(environment)?;
            return Box::pin(operator.drive_pending_runs(&self.controller.fleet.main)).await.map(|_| Turn::Complete);
        }
        let Some((deployed, state)) = self.deployed(run).await? else { return Ok(Turn::Complete) };
        let Deployed { document, revision, .. } = &*deployed;
        let (host, run) = (&Host { started: Timestamp::now(), ..deployed.host.clone() }, &run.within(duty.limit(document.timeout)));
        let operator = Context::new(run, host, document).operator(environment)?;
        match duty {
            Duty::Runs => (),
            Duty::Restores => operator.continue_restores().await?,
            Duty::Rollouts => operator.advance_rollouts().await?,
            Duty::Machines => operator.advance_machines().await?,
            Duty::Clusters => operator.maintain_clusters().await?,
            Duty::Failovers => operator.advance_failovers().await?,
            Duty::Entrances => operator.attend_entrances().await?,
            Duty::Addresses => operator.follow_addresses().await?,
            Duty::Controllers => self.controller.attend(&operator, &state).await?,
            Duty::Grants => operator.settle_grants().await?,
            Duty::Drift => operator.follow_drift().await?,
            Duty::Repair => operator.repair(*revision).await?,
            Duty::Scaling => {
                let mut scaler = self.scaler.lock().await;
                let turn = Box::pin(scaler.advance(&operator, &state, self.controller.fleet.main.lease)).await;
                self.controller.unmet.send_replace(scaler.unmet.clone());
                turn?;
            }
            Duty::Commands => operator.dispatch_workloads().await?,
            Duty::Queues => operator.review_dead_letters().await?,
            Duty::Backups => {
                let settled = operator.settle_server_copies().await;
                let archived = Box::pin(operator.archive_shared_files()).await;
                let discarded = Box::pin(operator.discard_versions()).await;
                both(both(settled, archived), both(discarded, operator.review_backups().await))?;
            }
            Duty::SanitizedArchives => Box::pin(operator.sanitize_archives()).await?,
            Duty::Rehearsals => operator.review_rehearsals().await?,
            Duty::Partitions => operator.advance_partitions().await?,
            Duty::Databases => operator.maintain_databases().await?,
        }
        Ok(Turn::Complete)
    }
}
