use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};

use futures::StreamExt;
use futures::stream::{self, BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use strum::VariantArray;
use tokio::time::{Instant, sleep};
use zirbana::quantities;
use zirbana_state::Scope;

use super::leadership::Leader;
use crate::DeploymentError;
use crate::host::{Host, Run, boxed, take_turns};
use crate::observation::ticks;
use crate::operator::Context;
use crate::releases::machines;
use crate::releases::runs;
use crate::releases::runs::source::Deployed;
use crate::state::controllers::{Duty, Failure, Leadership};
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

impl From<Result<(), DeploymentError>> for Turn {
    fn from(outcome: Result<(), DeploymentError>) -> Self {
        match outcome {
            Ok(()) => Self::Complete,
            Err(error) if error.is_postponed() => Self::Waiting,
            Err(error) => Self::Failed(error.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    lease: Duration,
    due: BTreeMap<Duty, Instant>,
    pub(super) leadership: Leadership,
}

impl Schedule {
    pub fn new(lease: Duration, now: Instant) -> Self { Self { lease, due: Duty::VARIANTS.iter().map(|duty| (*duty, now)).collect(), leadership: Leadership::default() } }

    pub fn next(&self) -> HashMap<Duty, (Instant, Duty)> { self.due.iter().map(|(duty, due)| (duty.lane(), (*due, *duty))).into_grouping_map().min() }

    pub fn begin(mut self, duty: Duty) -> Self {
        self.due.remove(&duty);
        self
    }

    pub fn after(mut self, duty: Duty, turn: Turn, now: Instant, at: Timestamp) -> Self {
        let former = self.leadership.failures.remove(&duty);
        let failure = match turn {
            Turn::Complete => None,
            Turn::Waiting => former,
            Turn::Failed(reason) => Some(Failure { since: former.map_or(at, |failure| failure.since), reason }),
        };
        let pause = duty.period(self.lease).min(failure.as_ref().map_or(Duration::MAX, |_| self.lease / 6));
        self.due.entry(duty).or_insert(now + pause);
        self.leadership.failures.extend(failure.map(|failure| (duty, failure)));
        self
    }

    pub fn overdue(&self, at: Timestamp) -> Leadership {
        let Leadership { failures, unmet } = self.leadership.clone();
        Leadership {
            failures: failures.into_iter().filter(|(_, failure)| failure.since + self.lease <= at).collect(),
            unmet: unmet.into_iter().filter(|(_, unmet)| unmet.since + self.lease / 6 <= at).collect(),
        }
    }
}

impl Duty {
    const fn lane(self) -> Self { if let Self::Restores | Self::Rollouts | Self::Grants | Self::Drift | Self::Repair = self { Self::Runs } else { self } }

    fn period(self, lease: Duration) -> Duration {
        match self {
            Self::Commands | Self::Scaling => Duration::from_secs(1),
            Self::Runs | Self::Restores | Self::Rollouts | Self::Machines | Self::Failovers | Self::Entrances | Self::Grants | Self::Controllers => lease / 6,
            Self::Clusters => Duration::from_hours(12),
            Self::Drift | Self::Repair | Self::Queues | Self::Backups | Self::SanitizedArchives | Self::Rehearsals | Self::Partitions | Self::Databases | Self::Addresses => lease,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [TURNS]

impl Leader<'_> {
    pub(super) async fn perform_duties(&self, lifetime: &Run) {
        let mut looks = pin!(ticks(POLL / 4).take_until(lifetime.interrupted()).map(|now| Ok(self.due_turns(lifetime, now))));
        let performing = async {
            while !lifetime.is_interrupted() {
                self.controller.report("take the turns of the leader", take_turns(looks.as_mut()).await);
            }
        };
        tokio::select! {
            () = performing => (),
            () = self.follow_changes(lifetime) => (),
        }
    }

    fn reschedule(&self, change: impl FnOnce(Schedule) -> Schedule) {
        self.controller.leading.send_if_modified(|schedule| {
            *schedule = schedule.take().map(change);
            false
        });
    }

    fn due_turns(&self, lifetime: &Run, now: Instant) -> Vec<(Duty, impl Future<Output = Result<(), DeploymentError>>)> {
        let next = self.controller.leading.borrow().as_ref().map_or_default(Schedule::next);
        let due = next.into_iter().filter(|(_, (due, _))| *due <= now);
        due.map(|(lane, (_, duty))| (lane, boxed(|| self.take_turn(lifetime, duty)))).collect()
    }

    async fn take_turn(&self, lifetime: &Run, duty: Duty) -> Result<(), DeploymentError> {
        self.reschedule(|schedule| schedule.begin(duty));
        let performed = lifetime.renewed().without_waiting().connected(async |run| self.perform(duty, run).await).await;
        performed.as_ref().err().filter(|error| !error.is_postponed()).into_iter().for_each(|error| {
            tracing::warn!(environment = %self.controller.configuration.environment, %duty, %error, "a duty of the leader failed");
        });
        self.reschedule(|schedule| schedule.after(duty, performed.into(), Instant::now(), Timestamp::now()));
        Ok(())
    }

    async fn perform(&self, duty: Duty, run: &Run) -> Result<(), DeploymentError> {
        const REVIEW: quantities::Duration = quantities::Duration::from_secs(const { NonZero::new(15 * 60).unwrap() });
        let (controller, started) = (self.controller, Timestamp::now());
        let (environment, fleet) = (&controller.configuration.environment, &controller.fleet);
        if duty == Duty::Runs {
            let host = Host { started, ..controller.host.clone() };
            return Box::pin(Context::new(run, &host, &controller.document).operator(environment)?.drive_pending_runs(&fleet.main)).await;
        }
        let Some((deployed, state)) = self.deployed(run).await? else { return Ok(()) };
        let Deployed { document, revision, .. } = &*deployed;
        let (host, limited) = (Host { started, ..deployed.host.clone() }, run.within(document.timeout));
        let (operator, reviewing) = (Context::new(&limited, &host, document).operator(environment)?, limited.within(Some(REVIEW)));
        let reviewer = operator.with_run(&reviewing);
        match duty {
            Duty::Runs => Ok(()),
            Duty::Restores => operator.continue_restores().await,
            Duty::Rollouts => operator.advance_rollouts(|_| true).await,
            Duty::Machines => operator.with_run(run).advance_machines().await,
            Duty::Clusters => operator.maintain_clusters().await,
            Duty::Failovers => operator.advance_failovers().await,
            Duty::Entrances => operator.attend_entrances().await,
            Duty::Addresses => reviewer.follow_addresses().await,
            Duty::Controllers => controller.attend(&reviewer, &state).await,
            Duty::Grants => operator.settle_grants().await,
            Duty::Drift => reviewer.follow_drift().await,
            Duty::Repair => operator.repair(*revision).await,
            Duty::Scaling => {
                let mut scaler = self.scaler.lock().await;
                let advanced = Box::pin(scaler.advance(&operator, state, fleet.main.lease)).await;
                self.reschedule(|schedule| Schedule { leadership: Leadership { unmet: scaler.unmet.clone(), ..schedule.leadership }, ..schedule });
                advanced
            }
            Duty::Commands => operator.dispatch_workloads().await,
            Duty::Queues => reviewer.review_dead_letters().await,
            Duty::Backups => {
                Box::pin(reviewer.expire_versions(&state, false)).await;
                DeploymentError::collected([reviewer.settle_server_copies().await, Box::pin(reviewer.archive_shared_files()).await, reviewer.review_backups().await])
            }
            Duty::SanitizedArchives => Box::pin(operator.sanitize_archives()).await,
            Duty::Rehearsals => reviewer.review_rehearsals().await,
            Duty::Partitions => reviewer.advance_partitions().await,
            Duty::Databases => reviewer.maintain_databases().await,
        }
    }
}

// --- [CHANGES]

impl Leader<'_> {
    async fn follow_changes(&self, lifetime: &Run) {
        let main = &self.controller.fleet.main;
        let wake = |duty| self.reschedule(|schedule| Schedule { due: schedule.due.into_iter().chain([(duty, Instant::now())]).collect(), ..schedule });
        let runs = runs::changes(main, POLL).for_each(async |_| wake(Duty::Runs));
        let requests = self.controller.operator(lifetime).ok().map(|operator| machines::requests(main, &operator.environment.machines));
        let machines = stream::iter(requests).flatten().for_each(async |()| wake(Duty::Machines));
        let grants = async {
            let mut releases = pin!(main.changes(&Scope::write([environment_address()]), POLL));
            while !lifetime.is_interrupted() {
                match self.grant_changes(lifetime).await {
                    Some(changes) => changes.chain(stream::pending()).take_until(releases.next()).for_each(async |()| wake(Duty::Grants)).await,
                    None => sleep(self.controller.period()).await,
                }
            }
        };
        tokio::join!(runs, machines, grants);
    }

    async fn grant_changes(&self, lifetime: &Run) -> Option<BoxStream<'static, ()>> {
        let renewed = lifetime.renewed();
        let following = renewed.connected(async |run| match self.deployed(run).await? {
            Some((deployed, _)) => Context::new(run, &deployed.host, &deployed.document).operator(&self.controller.configuration.environment)?.grant_changes(POLL).await,
            None => Ok(stream::pending().boxed()),
        });
        self.controller.report("follow the grants of other backends", following.await)
    }
}
