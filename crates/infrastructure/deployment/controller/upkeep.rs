use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::reference::{Id, Kind, Segment};
use zirbana_machine::maintenance::{Command, Maintenance, Observation, Outstanding, Resolution, Stage, Stop, System, Update, Work};
use zirbana_state::{Scope, StateFailure};

use self::workloads::{Host, Workloads};
use crate::accounts::suppliers::unsupported_by;
use crate::changes::operation_timeout;
use crate::definition::target;
use crate::host::Run;
use crate::machines::connections::Connections;
use crate::operator::Operator;
use crate::state::renames::remap;
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

mod workloads;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORT]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaintenanceReport {
    pub environment: Name,
    pub window: Option<Window>,
    pub open: bool,
    pub hosts: Vec<Maintained>,
    pub pending: Option<Id<{ Kind::Machine }>>,
    pub uncertain: Option<Outstanding>,
    pub deferred: BTreeMap<Name, String>,
}

impl MaintenanceReport {
    fn new(named: &Environment, state: &Snapshot, opened: Option<Window>, deferred: BTreeMap<Name, String>, failure: Option<&DeploymentError>) -> Self {
        let progress = state.upkeep.as_deref();
        let window = opened.or_else(|| progress?.window);
        let hosts = progress.into_iter().flat_map(|progress| progress.completed(state)).filter(|host| window.is_some_and(|window| host.completed >= window.opens));
        let uncertain = failure.into_iter().flat_map(|failure| failure.leaves(None)).find_map(|(_, leaf)| match leaf {
            DeploymentError::Foreign(source) if let Some(Stop::Uncertain(outstanding)) = source.downcast_ref() => Some(*outstanding),
            _ => None,
        });
        Self {
            environment: named.id.name().clone(),
            window,
            open: opened.is_some_and(Window::is_open),
            hosts: hosts.cloned().collect(),
            pending: progress.and_then(|progress| Some(progress.active.as_ref()?.machine.clone())),
            uncertain,
            deferred,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Window {
    #[schemars(with = "String")]
    pub opens: Timestamp,
    #[schemars(with = "String")]
    pub closes: Timestamp,
}

impl Window {
    fn current(named: &Environment) -> Option<Self> {
        let (opens, closes) = named.maintenance.as_ref()?.window(Timestamp::now())?;
        Some(Self { opens, closes })
    }

    fn is_open(self) -> bool { Timestamp::now() < self.closes }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Maintained {
    pub machine: Id<{ Kind::Machine }>,
    pub rebooted: bool,
    #[schemars(with = "String")]
    pub completed: Timestamp,
}

// --- [PROGRESS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Progress {
    window: Option<Window>,
    done: BTreeMap<Name, Completed>,
    active: Option<HostUpdate>,
}

impl Progress {
    fn completed<'state>(&'state self, state: &'state Snapshot) -> impl Iterator<Item = &'state Maintained> {
        self.done.iter().filter(move |(name, done)| state.hosts.get(*name) == Some(&done.host_key)).map(|(_, done)| &done.outcome)
    }

    pub(crate) fn forget(&mut self, name: &Name) {
        self.done.remove(name);
        drop(self.active.take_if(|update| update.machine.name() == name));
    }

    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, StateFailure> {
        let done = remap(self.done, |_, Completed { host_key, outcome }| {
            let machine = outcome.machine.renamed(renames);
            Ok((machine.name().clone(), Completed { host_key, outcome: Maintained { machine, ..outcome } }))
        })?;
        let active = self.active.map(|update| HostUpdate { machine: update.machine.renamed(renames), ..update });
        Ok(Self { done, active, ..self })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Completed {
    host_key: String,
    outcome: Maintained,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HostUpdate {
    machine: Id<{ Kind::Machine }>,
    host_key: String,
    maintenance: Maintenance,
    workloads: Workloads,
}

impl HostUpdate {
    const fn reboot(&self) -> Option<Timestamp> {
        match self.maintenance.stage() {
            Stage::Rebooting(requested) => Some(requested),
            Stage::Waiting(_) | Stage::Updating => None,
        }
    }
}

// --- [SCHEDULE]

#[derive(Clone, Copy)]
struct Target<'run> {
    machine: &'run Machine,
    host_key: &'run str,
}

impl<'run> Target<'run> {
    fn recorded(state: &'run Snapshot, machine: &'run Machine) -> Option<Self> {
        let applied = state.declared.as_ref()?.machines.iter().find(|applied| applied.id == machine.id)?;
        let is_current = applied.capacity == machine.capacity && applied.connection == machine.connection && applied.origin == machine.origin;
        state.hosts.get(machine.id.name()).filter(|_| is_current).map(|host_key| Self { machine, host_key })
    }

    fn within(self) -> Duration { operation_timeout(&(&self.machine.id).into()) }
}

struct Schedule<'run> {
    active: Option<&'run HostUpdate>,
    due: Vec<Target<'run>>,
    deferred: BTreeMap<Name, String>,
}

impl<'run> Schedule<'run> {
    fn new(named: &'run Environment, state: &'run Snapshot, window: Option<Window>) -> Self {
        let (progress, window) = (state.upkeep.as_deref().filter(|_| !state.is_stopped()), window.filter(|_| !state.is_stopped()));
        let active = progress.and_then(|progress| progress.active.as_ref());
        let completed = progress.into_iter().flat_map(|progress| progress.completed(state)).map(|host| (&host.machine, host.completed)).collect::<BTreeMap<_, _>>();
        let waiting = named.machines.iter().filter(|machine| machine.reach() != Reach::Priced && active.is_none_or(|update| update.machine != machine.id));
        let due = waiting
            .map(|machine| (completed.get(&machine.id), machine))
            .filter(|(last, _)| window.is_some_and(|window| last.is_none_or(|last| *last < window.opens)))
            .sorted_by_key(|&(last, machine)| (last, machine.id.name()));
        let (due, deferred) = due.partition_map(|(_, machine)| match Target::recorded(state, machine) {
            Some(target) => Either::Left(target),
            None => Either::Right((machine.id.name().clone(), "maintenance needs a recorded host with its current connection and capacity".to_owned())),
        });
        Self { active, due, deferred }
    }
}

// --- [CAMPAIGN]

enum Turn {
    Decide(HostUpdate),
    Wait(HostUpdate),
    End,
}

struct Campaign<'run> {
    connections: Connections<'run>,
    claim: &'run Claim,
    state: &'run Snapshot,
    window: Option<Window>,
    poll: Option<Duration>,
    decision: Option<(Uuid, Resolution)>,
}

impl Campaign<'_> {
    fn is_open(&self) -> bool { self.window.is_some_and(Window::is_open) }

    fn active(&self) -> Option<HostUpdate> { self.claim.state().upkeep.as_ref()?.active.clone() }

    async fn record(&self, change: impl FnOnce(&mut Progress)) -> Result<(), DeploymentError> {
        self.claim
            .update(|state| {
                let progress = state.upkeep.get_or_insert_default();
                progress.window = self.window.or(progress.window);
                change(progress);
                Ok(())
            })
            .await
    }

    async fn save(&self, update: &HostUpdate) -> Result<(), DeploymentError> { self.record(|progress| progress.active = Some(update.clone())).await }

    async fn run(&self, run: &Run) -> Result<(BTreeMap<Name, String>, Option<DeploymentError>), DeploymentError> {
        let named = self.connections.environment;
        let Schedule { active, due, deferred } = Schedule::new(named, self.state, self.window);
        let resuming = match (active, self.decision) {
            (None, Some((invocation, _))) => return Err(unsupported_by(named.id.name(), format!("no package command awaits a decision for {invocation}"))),
            (active, _) => active.map(|update| {
                let name = update.machine.name();
                let target = named.machines.iter().find(|machine| machine.id == update.machine).and_then(|machine| Target::recorded(self.state, machine));
                let target = target.filter(|target| target.host_key == update.host_key);
                (name, target.ok_or_else(|| unsupported_by(name, "the host of a pending maintenance operation no longer matches its recorded identity")))
            }),
        };
        let beginning = due.into_iter().map(|target| (target.machine.id.name(), Ok(target))).take_while(|_| self.is_open() && self.active().is_none());
        let maintaining = stream::iter(resuming.into_iter().chain(beginning)).filter_map(async |(name, target)| {
            let maintained = async { self.maintain(target?).await };
            Some((name, maintained.await.err()?))
        });
        let mut maintaining = Box::pin(maintaining).take_until(Box::pin(run.interrupted()));
        let failures = maintaining.by_ref().collect::<Vec<_>>().await;
        let cancelled = maintaining.take_result().map(|cancel| run.ended(cancel));
        let reasons = failures.iter().map(|(name, error)| (Name::clone(name), Report::new(error).to_string()));
        let deferred = deferred.into_iter().chain(reasons).collect();
        let failed = DeploymentError::all(failures.into_iter().map(|(name, error)| error.at(Segment::Machine(name.clone()))));
        Ok((deferred, cancelled.or(failed.err())))
    }

    async fn maintain(&self, target: Target<'_>) -> Result<(), DeploymentError> {
        let until = Instant::now() + target.within();
        let (mut host, mut update) = match (self.active(), self.decision) {
            (Some(update), None) => (None, update),
            (Some(update), Some(decision)) => {
                let host = Host::open(self, target).await?;
                self.decide(&host, &update.maintenance, decision).await?;
                (Some(host), update)
            }
            (None, _) => {
                let host = Host::open(self, target).await?;
                let maintenance = Maintenance::new(&System::observe(&host.machine).await?, Uuid::new_v4());
                let update = HostUpdate { machine: target.machine.id.clone(), host_key: target.host_key.to_owned(), maintenance, workloads: Workloads::default() };
                (Some(host), update)
            }
        };
        loop {
            update = match (self.advance(target, &mut host, update).await?, self.poll) {
                (Turn::Decide(next), _) => next,
                (Turn::Wait(next), Some(poll)) if next.reboot().is_some() || Instant::now() < until => {
                    sleep(poll).await;
                    next
                }
                (Turn::Wait(_) | Turn::End, _) => return Ok(()),
            };
        }
    }

    async fn advance<'host>(&'host self, target: Target<'host>, host: &mut Option<Host<'host>>, update: HostUpdate) -> Result<Turn, DeploymentError> {
        let reboot = update.reboot();
        let observing = async {
            let open = match host.take().filter(|open| reboot.is_none() && !open.is_closed()) {
                Some(open) => open,
                None => Host::open(self, target).await?,
            };
            let observation = update.maintenance.observe(&open.machine).await?;
            Ok::<_, DeploymentError>((open, observation))
        };
        let is_awaited = |error: &DeploymentError| {
            let is_transient = matches!(error.class(), FailureClass::Retry | FailureClass::Unavailable);
            is_transient && reboot.is_some_and(|requested| Timestamp::now() < requested + target.within())
        };
        match observing.await {
            Err(error) if is_awaited(&error) => {
                tracing::debug!(%error, machine = %update.machine, "waiting for a rebooting host");
                Ok(Turn::Wait(update))
            }
            observed => {
                let (open, observation) = observed?;
                self.perform(host.insert(open), update, observation).await
            }
        }
    }

    async fn decide(&self, host: &Host<'_>, maintenance: &Maintenance, (invocation, resolution): (Uuid, Resolution)) -> Result<(), DeploymentError> {
        let environment = self.connections.environment.id.name();
        let Observation { system, update } = maintenance.observe(&host.machine).await?;
        match update {
            Update::Uncertain(outstanding) if outstanding.invocation == invocation => {
                self.claim.require_current().await?;
                let advice = format!("resolve package command {invocation}. Run maintain {environment} without a decision to read the current outcome");
                outstanding.resolve(&host.machine, resolution).await.map_err(|error| DeploymentError::from(error).during(advice))
            }
            Update::Uncertain(outstanding) => Err(DeploymentError::from(Stop::Uncertain(outstanding)).during(format!("apply the decision for {invocation}"))),
            Update::Absent if system.boot.host != maintenance.attempt.host => Err(Stop::Replaced.into()),
            Update::Absent | Update::Running | Update::Interrupted | Update::Finished | Update::Failed(_) =>
                Err(unsupported_by(environment, format!("no package command awaits a decision for {invocation}"))),
        }
    }

    async fn perform(&self, host: &Host<'_>, update: HostUpdate, observation: Observation) -> Result<Turn, DeploymentError> {
        let current = match self.poll {
            Some(_) if self.is_open() => update.maintenance.retry(&observation.system),
            Some(_) | None => update.maintenance,
        };
        let (maintenance, command) = current.step(observation, Timestamp::now());
        let next = HostUpdate { maintenance, ..update };
        match command {
            Command::Wait => {
                self.save(&next).await?;
                Ok(Turn::Wait(next))
            }
            Command::Stop(stop) => Err(stop.into()),
            Command::Restore(stop) => {
                let restoring = async {
                    self.claim.require_current().await?;
                    let reset = next.maintenance.attempt.reset(&host.machine).await.map_err(DeploymentError::from);
                    DeploymentError::cleaned(host.restore(&next.workloads).await, reset)?;
                    self.save(&next).await
                };
                DeploymentError::cleaned(stop.map_or(Ok(()), |stop| Err(stop.into())), restoring.await)?;
                Ok(Turn::Decide(next))
            }
            Command::Start(_) if !self.is_open() => Ok(Turn::End),
            Command::Start(work) => match host.admit().await? {
                _ if !self.is_open() => Ok(Turn::End),
                admitted => {
                    let next = HostUpdate { workloads: admitted, ..next };
                    self.save(&next).await?;
                    next.maintenance.start(&host.machine, work).await?;
                    tracing::info!(machine = %next.machine, ?work, "started the work of a maintenance window");
                    Ok(Turn::Wait(next))
                }
            },
            Command::Finish { rebooted } => {
                host.restore(&next.workloads).await?;
                let HostUpdate { machine, host_key, .. } = next;
                let (name, outcome) = (machine.name().clone(), Maintained { machine, rebooted, completed: Timestamp::now() });
                let finishing = self.record(|progress| {
                    progress.active = None;
                    progress.done.insert(name, Completed { host_key, outcome });
                });
                finishing.await.map(|()| Turn::End)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl From<Stop> for DeploymentError {
    fn from(stop: Stop) -> Self { Self::foreign(FailureClass::Refused, stop) }
}

pub(crate) fn unavailable(state: &Snapshot) -> Option<&Name> {
    let HostUpdate { machine, host_key, maintenance, .. } = state.upkeep.as_ref()?.active.as_ref()?;
    let is_working = match maintenance.stage() {
        Stage::Waiting(_) => false,
        Stage::Updating | Stage::Rebooting(_) => true,
    };
    Some(machine.name()).filter(|name| is_working && state.hosts.get(*name) == Some(host_key))
}

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &crate::host::Host) -> Result<(), DeploymentError> {
    campaign(run, document, environment, host, None, None).await?.1.map_or(Ok(()), Err)
}

pub(crate) async fn maintain(
    run: &Run,
    document: &Document,
    environment: &Name,
    host: &crate::host::Host,
    decision: Option<(Uuid, Resolution)>,
) -> Result<(MaintenanceReport, Option<DeploymentError>), DeploymentError> {
    const POLL: Duration = Duration::from_secs(5);
    campaign(run, document, environment, host, Some(POLL), decision).await
}

async fn campaign(
    run: &Run,
    document: &Document,
    environment: &Name,
    host: &crate::host::Host,
    poll: Option<Duration>,
    decision: Option<(Uuid, Resolution)>,
) -> Result<(MaintenanceReport, Option<DeploymentError>), DeploymentError> {
    let named = target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let (earlier, opened) = (operator.state().await?, Window::current(named));
    let Schedule { active, due, deferred } = Schedule::new(named, &earlier, opened);
    let is_resuming = active.is_some_and(|update| poll.is_some() || opened.is_some() || update.maintenance.stage() != Stage::Waiting(Work::Updates));
    if decision.is_none() && due.is_empty() && !is_resuming {
        return Ok((MaintenanceReport::new(named, &earlier, opened, deferred, None), None));
    }
    operator
        .claimed(run, Scope::everything(), format_args!("maintain {environment}"), async |claim| {
            let (state, window) = (claim.state(), Window::current(named));
            let campaign = Campaign { connections: operator.connections(named), claim, state: &state, window, poll, decision };
            let (reasons, failure) = campaign.run(run).await?;
            Ok((MaintenanceReport::new(named, &claim.state(), window, reasons, failure.as_ref()), failure))
        })
        .await
}
