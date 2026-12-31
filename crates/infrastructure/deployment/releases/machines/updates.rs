use core::fmt;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::containers::names;
use zirbana_machine::docker::{DISTRIBUTED, PACKAGES};
use zirbana_maintenance::{Answer, Boot, Maintenance, Stop, Updates};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Obstacle, Until};
use zirbana_provisioning::record::Waiting;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{ActiveState, Control, ProcessState, ServiceId, ServiceStatus};

use super::stages::{Lifecycle, RECHECK, action};
use super::{PROGRESS, disturbed, is_overdue, operation};
use crate::DeploymentError;
use crate::errors::unsupported_by;
use crate::host::ownership::ingress_project;
use crate::host::paths::RESOURCE_PREFIX;
use crate::machines::aliases::Aliases;
use crate::machines::bootstrap::is_cleanup;
use crate::machines::daemons::{UnitName, service_prefix, services_on};
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::availability::{Availability, HostUpdate, UpdateOutcome};
use crate::state::work::Infrastructure;
use crate::state::work::lifecycle::{MachineAddition, MachineChange, MachineOperation, MachineStage};
use crate::state::work::steps::StepKind;

// --- [VALUES] --------------------------------------------------------------------------

const LOOK: Duration = Duration::from_mins(1);

const UPDATE: Duration = Duration::from_hours(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORT]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaintenanceReport {
    pub environment: Name,
    pub window: Option<Window>,
    pub hosts: BTreeMap<Id<{ Kind::Machine }>, HostUpdate>,
    pub pending: Option<Id<{ Kind::Machine }>>,
    pub deferred: BTreeMap<Id<{ Kind::Machine }>, String>,
}

impl fmt::Display for MaintenanceReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.window {
            Some(window) => writeln!(out, "Maintenance in {} from {} to {}", self.environment, window.opens, window.closes)?,
            None => writeln!(out, "{} has no open maintenance window", self.environment)?,
        }
        self.hosts.iter().try_for_each(|(machine, update)| writeln!(out, "  {machine} was {update}"))?;
        self.pending.iter().try_for_each(|pending| writeln!(out, "  Maintenance is pending on {pending}"))?;
        self.deferred.iter().try_for_each(|(machine, reason)| writeln!(out, "  Deferred {machine}. {reason}"))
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
    fn current(environment: &Environment) -> Option<Self> {
        let (opens, closes) = environment.maintenance.as_ref()?.window(Timestamp::now())?;
        Some(Self { opens, closes })
    }
}

// --- [SCHEDULE]

#[derive(Default)]
struct Schedule<'run> {
    due: Vec<&'run Machine>,
    deferred: BTreeMap<Id<{ Kind::Machine }>, String>,
}

impl<'run> Schedule<'run> {
    fn new(environment: &'run Environment, state: &Snapshot, window: Window, is_requested: bool) -> Self {
        let last = |machine: &Machine| state.condition(machine.id.name())?.updated.as_ref().filter(|update| state.hosts.get(&machine.id) == Some(&update.host_key));
        let is_due = |machine: &&Machine| {
            let is_repeated = |update: &HostUpdate| match update.outcome {
                _ if update.at < window.opens => true,
                UpdateOutcome::Stopped { .. } => is_requested,
                UpdateOutcome::Deferred { .. } => is_requested || Timestamp::now() > update.at + RECHECK,
                UpdateOutcome::Completed | UpdateOutcome::Restarted | UpdateOutcome::RestartDue => false,
            };
            !is_builder(state, machine) && last(machine).is_none_or(is_repeated)
        };
        let due = environment.hosts().filter(is_due).sorted_by_key(|machine| (last(machine).map(|update| update.at), &machine.id));
        let (due, deferred) = due.partition_map(|machine| match (state.availability(machine), last(machine).map(|update| &update.outcome)) {
            _ if !is_recorded(state, machine) => Either::Right((machine.id.clone(), "maintenance needs a recorded host with its current connection and capacity".to_owned())),
            (Availability::Active, Some(UpdateOutcome::Stopped { reason, repeats: false })) if !is_requested => Either::Right((machine.id.clone(), reason.clone())),
            (Availability::Active, _) => Either::Left(machine),
            (availability, _) => Either::Right((machine.id.clone(), format!("it is {availability}"))),
        });
        Self { due, deferred }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STAGES]

impl Lifecycle<'_> {
    pub(super) async fn prepare(&self) -> Result<MachineStage, DeploymentError> {
        let (packages, services) = (PACKAGES.into_iter().chain(DISTRIBUTED), ["containerd", "docker"]);
        let updates = Updates { packages: packages.map(str::to_owned).collect(), services: services.map(str::to_owned).into(), retries_kernel: self.is_requested };
        let host = self.connect(&self.state()).await?;
        let (boot, services) = (Boot::observe(&host).await?, services_on(host.clone()).await?);
        let prefix = service_prefix(&self.project);
        let running = async |scope| {
            let listed = services.statuses(scope, &prefix, None).await?.unwrap_or_default();
            Ok::<_, DeploymentError>(listed.into_iter().filter(|(_, status)| is_running(status)).map(move |(name, _)| ServiceId { name, scope }))
        };
        let running = running(Scope::System).await?.chain(running(Scope::User).await?).collect();
        Ok(MachineStage::Updating { maintenance: Box::new(Maintenance::new(boot, updates, UPDATE)), running })
    }

    pub(super) async fn resume(&self, running: &BTreeSet<ServiceId>) -> Result<BTreeSet<Address>, DeploymentError> {
        if running.is_empty() {
            return Ok(BTreeSet::new());
        }
        let host = self.connect(&self.state()).await?;
        let services = services_on(host.clone()).await?;
        let resuming = stream::iter(running).map(async |id: &ServiceId| {
            let stopped = services.status(id).await?.filter(|status| status.active.is_some() && !is_running(status));
            let resumed = OptionFuture::from(stopped.map(|_| services.control_with(id, Control::Start, async || Ok::<_, DeploymentError>(self.claim.admit().await?)))).await;
            let is_down = match resumed {
                None => false,
                Some(started) => started.is_err() || !services.status(id).await?.is_some_and(|status| is_running(&status)),
            };
            let daemon = UnitName::read(&self.project, &id.name).and_then(|unit| unit.daemon());
            Ok::<_, DeploymentError>(daemon.filter(|_| is_down).map(|daemon| Address::from(&daemon)))
        });
        Ok(resuming.buffer_unordered(self.run.parallel.get()).try_collect::<Vec<_>>().await?.into_iter().flatten().collect())
    }

    pub(super) async fn update(&self, maintenance: Maintenance, running: BTreeSet<ServiceId>) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>> {
        let state = self.state();
        let stage = |maintenance| MachineStage::Updating { maintenance: Box::new(maintenance), running: running.clone() };
        let refusal = match (maintenance.since, maintenance.silent_since) {
            (None, None) if Window::current(self.environment).is_none() => Some("its window closed before the updates began".to_owned()),
            (None, None) => self.admit_update(&state, self.machine).await.err().map(|refusal| Report::new(refusal).to_string()),
            (Some(_), _) | (_, Some(_)) => None,
        };
        match (refusal, maintenance.work) {
            (Some(reason), zirbana_maintenance::Work::Updates) => return Ok(self.conclude(UpdateOutcome::Deferred { reason }, running).await?),
            (Some(_), zirbana_maintenance::Work::Restart) => return Ok(self.conclude(UpdateOutcome::RestartDue, running).await?),
            (None, zirbana_maintenance::Work::Updates | zirbana_maintenance::Work::Restart) => (),
        }
        let looking = async { Ok::<_, DeploymentError>(maintenance.perform(&self.connect(&state).await?).await?) };
        let answer = match timeout(LOOK, looking).await {
            Err(_) => Answer::Unreachable,
            Ok(Err(error)) if error.class().is_transient() => Answer::Unreachable,
            Ok(answer) => answer?,
        };
        let now = Timestamp::now();
        match maintenance.next(answer, now) {
            zirbana_maintenance::Next::Wait(next) if let Some(since) = next.silent_since.filter(|since| is_overdue(self.machine, *since, now)) => {
                let reason = format!("it has not answered since {since}. If it is lost, state so with `zirbana machine fence {} {}`", self.environment.id.name(), self.machine.id);
                Ok(action(reason).at(stage(next))?)
            }
            zirbana_maintenance::Next::Wait(next) => Ok(Next::Wait { stage: stage(next), until: Until::After(PROGRESS), reason: "its updates run or it restarts".to_owned() }),
            zirbana_maintenance::Next::Restart { maintenance, .. } => Ok(Next::Stage(stage(maintenance))),
            zirbana_maintenance::Next::Stopped(stop) => {
                let repeats = stop != Stop::Replaced;
                Ok(self.conclude(UpdateOutcome::Stopped { reason: stop.to_string(), repeats }, running).await?)
            }
            zirbana_maintenance::Next::Complete { restarted } => Ok(self.conclude(if restarted { UpdateOutcome::Restarted } else { UpdateOutcome::Completed }, running).await?),
        }
    }

    async fn conclude(&self, outcome: UpdateOutcome, running: BTreeSet<ServiceId>) -> Result<Next<MachineStage, Outputs<Infrastructure>>, DeploymentError> {
        self.record_update(self.machine, outcome).await?;
        Ok(Next::Stage(MachineStage::returning(running)))
    }

    pub(super) async fn connect(&self, state: &Snapshot) -> Result<zirbana_machine::Machine, DeploymentError> {
        let client = self.client(self.machine, state).await?;
        let host_key = self.enrolled(self.machine, state, &client).await?;
        (state.hosts.get(&self.machine.id) == Some(&host_key)).ok_or_else(|| unsupported_by(self.name(), "its SSH host identity changed during maintenance"))?;
        Ok(client.into())
    }
}

// --- [ADMISSION]

impl<'run> Operator<'run> {
    pub(super) async fn next_update(&self, state: &Snapshot) -> Result<Option<&'run Machine>, DeploymentError> {
        let Some(window) = Window::current(self.environment).filter(|_| !state.is_stopped()) else { return Ok(None) };
        let admitted = stream::iter(Schedule::new(self.environment, state, window, false).due).map(Ok).try_filter_map(async |machine| match self.admit_update(state, machine).await {
            Ok(()) => Ok::<_, DeploymentError>(Some(machine)),
            Err(refusal) => {
                let outcome = UpdateOutcome::Deferred { reason: Report::new(refusal).to_string() };
                self.claimed(zirbana_state::Scope::write([operation(machine)]), format_args!("defer {}", machine.id), async |claimed| claimed.record_update(machine, outcome).await).await?;
                Ok(None)
            }
        });
        pin!(admitted).try_next().await
    }

    async fn admit_update(&self, state: &Snapshot, machine: &Machine) -> Result<(), DeploymentError> {
        let name = machine.id.name();
        let reasons = timeout(LOOK, Box::pin(self.interruptions(state, machine))).await.map_err(|_| unsupported_by(name, format!("it did not say within {LOOK:?} what runs there")))??;
        reasons.is_empty().ok_or_else(|| unsupported_by(name, reasons.iter().format(", ").to_string()))
    }

    async fn interruptions(&self, state: &Snapshot, machine: &Machine) -> Result<BTreeSet<String>, DeploymentError> {
        let frontend = ingress_project(&self.project);
        let client = self.client(machine, state).await?;
        let runtime = state.work(&StepKind::Runtime(machine.id.name()).into());
        let docker = runtime.map(|_| self.engine(&client)).transpose()?;
        let host = zirbana_machine::Machine::from(client);
        let services = services_on(host.clone()).await?;
        let active = async |scope| Ok::<_, DeploymentError>(services.statuses(scope, RESOURCE_PREFIX, None).await?.unwrap_or_default());
        let (aliases, occupied, running, system, user) =
            tokio::join!(Aliases::read(self, state), self.busy_machines(), OptionFuture::from(docker.as_ref().map(|docker| docker.running_containers())), active(Scope::System), active(Scope::User));
        let shared = aliases.map_err(|error| error.during("read the servers of other environments"))?.sharing(machine.id.name(), None);
        let occupied = occupied?.contains(&machine.id).then(|| "a scheduled or requested workload is running there".to_owned());
        let containers = running.transpose()?.into_iter().flatten().filter(|container| ![&self.project, &frontend].into_iter().any(|project| project.owns(container.labels.as_ref())));
        let containers = containers.map(|container| format!("it also interrupts container {}", names(&container).next().or(container.id.as_deref()).unwrap_or("without an ID or name")));
        let prefix = service_prefix(&self.project);
        let units = system?.into_iter().chain(user?).filter(|(unit, status)| status.needs_stop() && !unit.starts_with(&prefix) && !is_cleanup(unit));
        let units = units.map(|(unit, _)| format!("it also interrupts service {unit}"));
        Ok(shared.into_iter().chain(occupied).chain(containers).chain(units).collect())
    }
}

// --- [COMMAND]

impl Operator<'_> {
    pub(crate) async fn maintain_machines(&self) -> Result<(MaintenanceReport, Option<DeploymentError>), DeploymentError> {
        let (environment, state) = (self.environment, self.state().await?);
        let window = Window::current(environment).filter(|_| !state.is_stopped());
        let Schedule { due, deferred } = window.map_or_default(|window| Schedule::new(environment, &state, window, true));
        let is_updating = |state: &Snapshot, machine: &Machine| state.machine_operation(machine.id.name()).is_some_and(|open| *open.operation == MachineOperation::Change(MachineChange::Update));
        let updating = environment.machines.iter().filter(|machine| is_updating(&state, machine)).chain(due).collect::<Vec<_>>();
        let updated = stream::iter(updating.iter().copied()).map(Ok).try_take_while(|&machine| self.may_update(machine));
        let updated = updated.and_then(async |machine| Ok((&machine.id, self.update_machine(machine).await))).try_collect::<BTreeMap<_, _>>().await?;

        let state = self.state().await?;
        let untouched = updating.iter().filter(|machine| !updated.contains_key(&machine.id));
        let untouched = untouched.map(|machine| (machine.id.clone(), "its window closed first, or another machine is updated, replaced or lost".to_owned())).collect::<Vec<_>>();
        let failures = updated.into_iter().filter_map(|(machine, updated)| Some((machine, updated.err()?))).map(|(machine, failure)| {
            let waiting = state.machine_operation(machine.name()).and_then(|open| open.request.waiting());
            let (reason, is_left) = (Report::new(&failure).to_string(), failure.is_awaited() && waiting.as_ref().is_some_and(Waiting::requires_action));
            let failure = if is_left { DeploymentError::Unresolved("the update of this machine") } else { failure };
            ((machine.clone(), reason), failure.at(machine))
        });
        let (reasons, failures): (Vec<_>, Vec<_>) = failures.unzip();
        let updated = |machine: &Machine| Some((machine.id.clone(), state.condition(machine.id.name())?.updated.clone().filter(|update| window.is_none_or(|window| update.at >= window.opens))?));
        let report = MaintenanceReport {
            environment: self.name().clone(),
            window,
            hosts: environment.machines.iter().filter_map(updated).collect(),
            pending: environment.machines.iter().find(|machine| is_updating(&state, machine)).map(|machine| machine.id.clone()),
            deferred: deferred.into_iter().chain(untouched).chain(reasons).collect(),
        };
        Ok((report, DeploymentError::all(failures).err()))
    }

    async fn may_update(&self, machine: &Machine) -> Result<bool, DeploymentError> {
        let state = self.state().await?;
        let is_alone = disturbed(&state, &self.environment.machines, &machine.id).is_none();
        Ok(is_alone && (state.machine_operation(machine.id.name()).is_some() || Window::current(self.environment).is_some()))
    }

    async fn update_machine(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        if state.machine_operation(machine.id.name()).is_none() {
            self.admit_update(&state, machine).await?;
        }
        self.change_machine(machine, Some(MachineChange::Update.into()), None).await?;
        match self.state().await?.condition(machine.id.name()).and_then(|condition| condition.updated.as_ref()).map(|update| &update.outcome) {
            Some(UpdateOutcome::Stopped { reason, .. } | UpdateOutcome::Deferred { reason }) => Err(unsupported_by(machine.id.name(), reason.clone())),
            Some(UpdateOutcome::Completed | UpdateOutcome::Restarted | UpdateOutcome::RestartDue) | None => Ok(()),
        }
    }
}

// --- [RECORDS]

impl Claimed<'_> {
    async fn record_update(&self, machine: &Machine, outcome: UpdateOutcome) -> Result<(), DeploymentError> {
        let updated = self.state().hosts.get(&machine.id).map(|host_key| HostUpdate { host_key: host_key.clone(), at: Timestamp::now(), outcome });
        let recording = self.claim.update(|draft| {
            draft.conditions.entry(machine.id.clone()).or_default().updated = updated;
            Ok(())
        });
        recording.await
    }
}

const fn is_running(status: &ServiceStatus) -> bool { matches!((status.active, status.process), (Some(ActiveState::Active), ProcessState::Running { .. })) }

fn is_recorded(state: &Snapshot, machine: &Machine) -> bool {
    let applied = state.declared.iter().flat_map(|applied| &applied.machines).find(|applied| applied.id == machine.id);
    let is_current = applied.is_some_and(|applied| (&applied.capacity, &applied.connection, &applied.origin) == (&machine.capacity, &machine.connection, &machine.origin));
    is_current && state.hosts.contains_key(&machine.id)
}

fn is_builder(state: &Snapshot, machine: &Machine) -> bool { state.work_of::<MachineOperation>(&operation(machine)) == Some(&MachineOperation::Addition(MachineAddition::Build)) }
