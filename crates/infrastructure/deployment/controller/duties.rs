use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::Path;

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use strum::VariantArray;
use tokio::time::{Instant, sleep};
use zirbana::decoding::read;
use zirbana::quantities;
use zirbana_state::Scope;

use super::leadership::Leader;
use crate::DeploymentError;
use crate::application::workloads::{Command, Local};
use crate::continuity::ArchiveAccess;
use crate::continuity::schedule::Scheduled;
use crate::host::duty::{self, Output};
use crate::host::{Run, boxed, take_turns};
use crate::observation::monitoring::Monitor;
use crate::observation::{supervisor, ticks};
use crate::operator::Context;
use crate::releases::machines;
use crate::releases::runs;
use crate::releases::runs::source::Deployed;
use crate::services::members::Attendance;
use crate::services::poolers::Routing;
use crate::services::postgres::queues::relays::Relay;
use crate::state::controllers::{Duty, Failure, Leadership};
use crate::state::environment_address;
use crate::state::work::duties::StoreRetention;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    lease: Duration,
    due: BTreeMap<Duty, Instant>,
    pub(super) leadership: Leadership,
}

impl Schedule {
    pub fn new(lease: Duration, now: Instant) -> Self { Self { lease, due: Duty::VARIANTS.iter().map(|duty| (*duty, now)).collect(), leadership: Leadership::default() } }

    pub fn due(&self, now: Instant) -> Vec<(Duty, Duty)> {
        let next = self.due.iter().map(|(duty, due)| (duty.pace(self.lease).0, (*due, *duty))).into_grouping_map().min();
        next.into_iter().filter(|(_, (due, _))| *due <= now).map(|(lane, (_, duty))| (lane, duty)).collect()
    }

    pub fn overdue(&self, at: Timestamp) -> Leadership {
        let Leadership { failures, unmet } = self.leadership.clone();
        Leadership {
            failures: failures.into_iter().filter(|(_, failure)| failure.since + self.lease <= at).collect(),
            unmet: unmet.into_iter().filter(|(_, unmet)| unmet.since + self.lease / 6 <= at).collect(),
        }
    }

    pub fn begin(mut self, duty: Duty) -> Self {
        self.due.remove(&duty);
        self
    }

    pub fn after(mut self, duty: Duty, performed: Result<(), DeploymentError>, now: Instant, at: Timestamp) -> Self {
        let former = self.leadership.failures.remove(&duty);
        let failure = match performed {
            Ok(()) => None,
            Err(error) if error.is_postponed() => former,
            Err(error) => Some(Failure { since: former.map_or(at, |failure| failure.since), reason: error.to_string() }),
        };
        let pause = duty.pace(self.lease).1.min(failure.as_ref().map_or(Duration::MAX, |_| self.lease / 6));
        self.due.entry(duty).or_insert(now + pause);
        self.leadership.failures.extend(failure.map(|failure| (duty, failure)));
        self
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [TURNS]

impl Leader<'_> {
    const POLL: Duration = Duration::from_secs(1);

    pub(super) async fn perform_duties(&self, lifetime: &Run) {
        let turns = |now| {
            let due = self.controller.leading.borrow().as_ref().map_or_default(|schedule| schedule.due(now));
            due.into_iter().map(|(lane, duty)| (lane, boxed(|| self.take_turn(lifetime, duty)))).collect::<Vec<_>>()
        };
        let mut looks = pin!(ticks(Self::POLL / 4).take_until(lifetime.interrupted()).map(|now| Ok(turns(now))));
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

    async fn take_turn(&self, lifetime: &Run, duty: Duty) -> Result<(), DeploymentError> {
        self.reschedule(|schedule| schedule.begin(duty));
        let performed = lifetime.renewed().since(Timestamp::now()).without_waiting().connected(async |run| self.perform(duty, run).await).await;
        self.controller.report(format_args!("carry out the duty `{duty}`"), performed.clone());
        self.reschedule(|schedule| schedule.after(duty, performed, Instant::now(), Timestamp::now()));
        Ok(())
    }

    async fn perform(&self, duty: Duty, run: &Run) -> Result<(), DeploymentError> {
        const REVIEW: quantities::Duration = quantities::Duration::from_secs(const { NonZero::new(15 * 60).unwrap() });
        let (controller, fleet) = (self.controller, &self.controller.fleet);
        if duty == Duty::Runs {
            return Box::pin(controller.operator(run)?.drive_pending_runs(&fleet.main)).await;
        }
        let Some((deployed, state)) = self.deployed(run).await? else { return Ok(()) };
        let (Deployed { document, host, revision, .. }, limited) = (&*deployed, run.within(deployed.document.timeout));
        let (operator, reviewing) = (Context::new(&limited, host, document).operator(&controller.configuration.environment)?, limited.within(Some(REVIEW)));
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

impl Duty {
    fn pace(self, lease: Duration) -> (Self, Duration) {
        match self {
            Self::Commands | Self::Scaling => (self, Duration::from_secs(1)),
            Self::Runs | Self::Machines | Self::Failovers | Self::Entrances | Self::Controllers => (self, lease / 6),
            Self::Restores | Self::Rollouts | Self::Grants => (Self::Runs, lease / 6),
            Self::Drift | Self::Repair => (Self::Runs, lease),
            Self::Queues | Self::Backups | Self::SanitizedArchives | Self::Rehearsals | Self::Partitions | Self::Databases | Self::Addresses => (self, lease),
            Self::Clusters => (self, Duration::from_hours(12)),
        }
    }
}

// --- [CHANGES]

impl Leader<'_> {
    async fn follow_changes(&self, lifetime: &Run) {
        let main = &self.controller.fleet.main;
        let wake = |duty| self.reschedule(|schedule| Schedule { due: schedule.due.into_iter().chain([(duty, Instant::now())]).collect(), ..schedule });
        let runs = runs::changes(main, Self::POLL).for_each(async |_| wake(Duty::Runs));
        let requests = self.controller.operator(lifetime).ok().map(|operator| machines::requests(main, &operator.environment.machines));
        let machines = stream::iter(requests).flatten().for_each(async |()| wake(Duty::Machines));
        let grants = async {
            let mut releases = pin!(main.changes(&Scope::write([environment_address()]), Self::POLL));
            while !lifetime.is_interrupted() {
                let following = async |run: &Run| match self.deployed(run).await? {
                    Some((deployed, _)) => Context::new(run, &deployed.host, &deployed.document).operator(&self.controller.configuration.environment)?.grant_changes(Self::POLL).await,
                    None => Ok(stream::pending().boxed()),
                };
                match self.controller.report("follow the grants of other backends", lifetime.renewed().connected(following).await) {
                    Some(changes) => changes.chain(stream::pending()).take_until(releases.next()).for_each(async |()| wake(Duty::Grants)).await,
                    None => sleep(self.controller.period()).await,
                }
            }
        };
        tokio::join!(runs, machines, grants);
    }
}

// --- [HOSTS]

macro_rules! perform {
    ($name:ident($settings:expr, $run:expr, $output:expr) { $($duty:ty),+ $(,)? }) => {
        match $name {
            $(<$duty as duty::Duty>::NAME => Box::pin(duty::Duty::perform(read::<$duty>($settings)?, $run, $output)).await,)+
            _ => Err(DeploymentError::refused($name, "is no duty of the engine")),
        }
    };
}

pub async fn maintain(run: &Run, name: &str, settings: &Path, output: &mut Output<'_>) -> Result<(), DeploymentError> {
    let settings = fs_err::tokio::read(settings).await?;
    perform!(name(&settings, run, output) { Attendance, Command, Local, Monitor, Relay, Routing, Scheduled, StoreRetention<ArchiveAccess>, supervisor::Settings })
}
