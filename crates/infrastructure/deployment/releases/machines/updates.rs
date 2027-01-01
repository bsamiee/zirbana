use core::fmt;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use tokio::time::timeout;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_docker::containers::names;
use zirbana_docker::installation::{DISTRIBUTED, PACKAGES};
use zirbana_maintenance::{Answer, Boot, Maintenance, Stop, Updates};
use zirbana_provisioning::errors::StepError;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Obstacle, Until};
use zirbana_provisioning::record::Waiting;
use zirbana_service_manager::{ActiveState, Control, ProcessState, ServiceId, ServiceStatus};

use super::stages::{Lifecycle, RECHECK, action};
use super::{PROGRESS, disturbed, is_overdue, operation};
use crate::errors::failure::report;
use crate::host::paths::RESOURCE_PREFIX;
use crate::machines::aliases::Aliases;
use crate::machines::bootstrap::is_cleanup;
use crate::machines::daemons::{UnitName, service_prefix, services_on};
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::availability::{Availability, HostUpdate, UpdateOutcome};
use crate::state::invocations::{Invocation, Status};
use crate::state::work::Infrastructure;
use crate::state::work::lifecycle::{MachineAddition, MachineChange, MachineOperation, MachineStage};
use crate::state::work::steps::StepKind;
use crate::{DeploymentError, during};

// --- [VALUES] --------------------------------------------------------------------------

const LOOK: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Clone)]
#[serde(deny_unknown_fields)]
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

#[report(Clone, Copy, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STAGES]

impl Lifecycle<'_> {
    pub(super) async fn prepare(&self) -> Result<MachineStage, DeploymentError> {
        const UPDATE: Duration = Duration::from_hours(1);
        let packages = PACKAGES.into_iter().chain(DISTRIBUTED).map(str::to_owned).collect();
        let updates = Updates { packages, services: ["containerd", "docker"].map(str::to_owned).into(), retries_kernel: self.run.waits };
        let host = self.connect(&self.state()).await?;
        let (boot, services) = (Boot::observe(&host).await?, services_on(host.clone()).await?);
        let running = services.services(&service_prefix(&self.project)).await?.into_iter().filter(|(_, status)| is_running(status)).map(|(id, _)| id).collect();
        Ok(MachineStage::Updating { maintenance: Box::new(Maintenance::new(boot, updates, UPDATE)), running })
    }

    pub(super) async fn resume(&self, running: &BTreeSet<ServiceId>) -> Result<BTreeSet<Address>, DeploymentError> {
        if running.is_empty() {
            return Ok(BTreeSet::new());
        }
        let services = services_on(self.connect(&self.state()).await?).await?;
        let resuming = stream::iter(running).map(async |id: &ServiceId| {
            let Some(_) = services.status(id).await?.filter(|status| status.active.is_some() && !is_running(status)) else { return Ok::<_, DeploymentError>(None) };
            let started = services.control_with(id, Control::Start, async || Ok::<_, DeploymentError>(self.claim.admit().await?)).await;
            let is_down = started.is_err() || !services.status(id).await?.is_some_and(|status| is_running(&status));
            Ok(UnitName::read(&self.project, &id.name).filter(|_| is_down).and_then(|unit| if let UnitName::Daemon(daemon) = unit { Some(Address::from(&daemon)) } else { None }))
        });
        Ok(resuming.buffer_unordered(self.run.parallel.get()).try_collect::<Vec<_>>().await?.into_iter().flatten().collect())
    }

    pub(super) async fn update(&self, maintenance: Maintenance, running: BTreeSet<ServiceId>) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>> {
        let state = self.state();
        let stage = |maintenance| MachineStage::Updating { maintenance: Box::new(maintenance), running: running.clone() };
        let refused = if maintenance.since.or(maintenance.silent_since).is_none() { self.admit_update(&state, self.machine).await.err() } else { None };
        let outcome = match (refused, maintenance.work) {
            (Some(refusal), zirbana_maintenance::Work::Updates) => UpdateOutcome::Deferred { reason: refusal.to_string() },
            (Some(_), zirbana_maintenance::Work::Restart) => UpdateOutcome::RestartDue,
            (None, _) => {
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
                        return Ok(action(reason).at(stage(next))?);
                    }
                    zirbana_maintenance::Next::Wait(next) => return Ok(Next::Wait { stage: stage(next), until: Until::After(PROGRESS), reason: "its updates run or it restarts".to_owned() }),
                    zirbana_maintenance::Next::Restart { maintenance, .. } => return Ok(Next::Stage(stage(maintenance))),
                    zirbana_maintenance::Next::Stopped(stop) => UpdateOutcome::Stopped { reason: stop.to_string(), repeats: stop != Stop::Replaced },
                    zirbana_maintenance::Next::Complete { restarted: true } => UpdateOutcome::Restarted,
                    zirbana_maintenance::Next::Complete { restarted: false } => UpdateOutcome::Completed,
                }
            }
        };
        self.record_update(self.machine, outcome).await?;
        Ok(Next::Stage(MachineStage::returning(running)))
    }

    pub(super) async fn connect(&self, state: &Snapshot) -> Result<zirbana_machine::Machine, DeploymentError> {
        let client = self.client(self.machine, state).await?;
        (state.hosts.get(&self.machine.id) == Some(&client.host_key().to_string())).ok_or_else(|| DeploymentError::refused(self.name(), "its SSH host identity changed during maintenance"))?;
        Ok(client.into())
    }
}

// --- [ADMISSION]

impl<'run> Operator<'run> {
    pub(super) async fn next_update(&self, state: &Snapshot) -> Result<Option<&'run Machine>, DeploymentError> {
        let Some(window) = Window::current(self.environment).filter(|_| !state.is_stopped()) else { return Ok(None) };
        let is_repeated = |update: &HostUpdate| match update.outcome {
            UpdateOutcome::Stopped { repeats, .. } => repeats && update.at < window.opens,
            UpdateOutcome::Deferred { .. } => update.at < window.opens.max(Timestamp::now() - RECHECK),
            UpdateOutcome::Completed | UpdateOutcome::Restarted | UpdateOutcome::RestartDue => true,
        };
        let due = self.updates(state, window).filter(|(_, update, obstacle)| obstacle.is_none() && update.is_none_or(is_repeated)).map(|(machine, ..)| machine);
        for machine in due {
            let Err(refusal) = self.admit_update(state, machine).await else { return Ok(Some(machine)) };
            let outcome = UpdateOutcome::Deferred { reason: refusal.to_string() };
            self.claimed(zirbana_state::Scope::write([operation(machine)]), format_args!("defer {}", machine.id), async |claimed| claimed.record_update(machine, outcome).await).await?;
        }
        Ok(None)
    }

    fn updates<'state>(&self, state: &'state Snapshot, window: Window) -> impl Iterator<Item = (&'run Machine, Option<&'state HostUpdate>, Option<String>)> + use<'run, 'state> {
        let last = |machine: &Machine| state.condition(machine.id.name()).updated.as_ref().filter(|update| state.hosts.get(&machine.id) == Some(&update.host_key));
        let is_over = |update: &HostUpdate| update.at >= window.opens && matches!(update.outcome, UpdateOutcome::Completed | UpdateOutcome::Restarted | UpdateOutcome::RestartDue);
        let due = self.environment.hosts().filter(|machine| !is_builder(state, machine)).map(|machine| (machine, last(machine))).filter(|(_, update)| !update.is_some_and(is_over));
        due.sorted_by_key(|(machine, update)| (update.map(|update| update.at), &machine.id)).map(move |(machine, update)| {
            let obstacle = match state.target(machine).availability {
                _ if !is_recorded(state, machine) => Some("maintenance needs a recorded host with its current connection and capacity".to_owned()),
                Availability::Active => None,
                availability => Some(format!("it is {availability}")),
            };
            (machine, update, obstacle)
        })
    }

    async fn admit_update(&self, state: &Snapshot, machine: &Machine) -> Result<(), DeploymentError> {
        let name = machine.id.name();
        Window::current(self.environment).ok_or_else(|| DeploymentError::refused(name, "its window closed before the updates began"))?;
        let reasons = timeout(LOOK, Box::pin(self.interruptions(state, machine))).await.map_err(|_| DeploymentError::refused(name, format!("it did not say within {LOOK:?} what runs there")))??;
        reasons.is_empty().ok_or_else(|| DeploymentError::refused(name, reasons.iter().format(", ").to_string()))
    }

    async fn interruptions(&self, state: &Snapshot, machine: &Machine) -> Result<BTreeSet<String>, DeploymentError> {
        let frontend = self.entrance();
        let client = self.client(machine, state).await?;
        let docker = state.work(&StepKind::Runtime(machine.id.name()).into()).map(|_| self.engine(&client)).transpose()?;
        let services = services_on(client.into()).await?;
        let running = OptionFuture::from(docker.as_ref().map(|docker| docker.running_containers()));
        let is_here = |Invocation { run, .. }: &Invocation| run.status != Status::Queued && run.target.as_ref().and_then(ComputeTarget::try_as_machine_ref) == Some(&machine.id);
        let occupied = self.pending_workloads(|invocation| is_here(invocation).then_some(invocation.run.id));
        let (aliases, occupied, running, units) = tokio::join!(Aliases::read(self, state), occupied, running, services.services(RESOURCE_PREFIX));
        let shared = aliases.map_err(during("read the servers of other environments"))?.sharing(machine.id.name(), None);
        let occupied = occupied?.first().map(|_| "a scheduled or requested workload is running there".to_owned());
        let containers = running.transpose()?.into_iter().flatten().filter(|container| ![&self.project, &frontend].into_iter().any(|project| project.owns(container.labels.as_ref())));
        let containers = containers.map(|container| format!("it also interrupts container {}", names(&container).next().or(container.id.as_deref()).unwrap_or("without an ID or name")));
        let prefix = service_prefix(&self.project);
        let units = units?.into_iter().filter(|(unit, status)| status.needs_stop() && !unit.name.starts_with(&prefix) && !is_cleanup(&unit.name));
        let units = units.map(|(unit, _)| format!("it also interrupts service {}", unit.name));
        Ok(shared.into_iter().chain(occupied).chain(containers).chain(units).collect())
    }
}

// --- [COMMAND]

impl Operator<'_> {
    pub(crate) async fn maintain_machines(&self) -> Result<(MaintenanceReport, Option<DeploymentError>), DeploymentError> {
        let (environment, state) = (self.environment, self.state().await?);
        let window = Window::current(environment).filter(|_| !state.is_stopped());
        let is_updating = |state: &Snapshot, machine: &Machine| state.machine_operation(machine.id.name()).is_some_and(|open| *open.operation == MachineOperation::Change(MachineChange::Update));
        let left = window.into_iter().flat_map(|window| self.updates(&state, window)).filter(|(machine, ..)| !is_updating(&state, machine)).map(|(machine, _, obstacle)| (machine, obstacle));
        let updating = environment.machines.iter().filter(|machine| is_updating(&state, machine)).map(|machine| (machine, None)).chain(left).collect::<Vec<_>>();
        let updating = stream::iter(updating).then(async |(machine, obstacle)| {
            let updated = if obstacle.is_some() { Ok(obstacle) } else { self.update_machine(machine).await };
            (&machine.id, updated)
        });
        let updated = updating.collect::<Vec<_>>().await;

        let state = self.state().await?;
        let deferred = updated.iter().filter_map(|(machine, updated)| Some(((*machine).clone(), updated.as_ref().map_or_else(|failure| Some(failure.to_string()), Clone::clone)?))).collect();
        let failures = updated.into_iter().filter_map(|(machine, updated)| {
            let (failure, waiting) = (updated.err()?, state.machine_operation(machine.name()).and_then(|open| open.request.waiting()));
            let is_left = failure.awaited().is_some() && waiting.as_ref().is_some_and(Waiting::requires_action);
            Some(if is_left { DeploymentError::unresolved("the update of this machine") } else { failure }.at(machine))
        });
        let updated = |machine: &Machine| Some((machine.id.clone(), state.condition(machine.id.name()).updated.clone().filter(|update| window.is_none_or(|window| update.at >= window.opens))?));
        let report = MaintenanceReport {
            environment: self.name().clone(),
            window,
            hosts: environment.machines.iter().filter_map(updated).collect(),
            pending: environment.machines.iter().find(|machine| is_updating(&state, machine)).map(|machine| machine.id.clone()),
            deferred,
        };
        Ok((report, DeploymentError::all(failures).err()))
    }

    async fn update_machine(&self, machine: &Machine) -> Result<Option<String>, DeploymentError> {
        let state = self.state().await?;
        let is_open = state.machine_operation(machine.id.name()).is_some();
        if disturbed(&state, &self.environment.machines, Some(&machine.id)).is_some() || !is_open && Window::current(self.environment).is_none() {
            return Ok(Some("its window closed first, or another machine is updated, replaced or lost".to_owned()));
        }
        if !is_open {
            self.admit_update(&state, machine).await?;
        }
        self.change_machine(machine, MachineChange::Update.into()).await?;
        let state = self.state().await?;
        match state.condition(machine.id.name()).updated.as_ref().map(|update| &update.outcome) {
            Some(UpdateOutcome::Stopped { reason, .. } | UpdateOutcome::Deferred { reason }) => Err(DeploymentError::refused(machine.id.name(), reason)),
            Some(UpdateOutcome::Completed | UpdateOutcome::Restarted | UpdateOutcome::RestartDue) | None => Ok(None),
        }
    }
}

// --- [RECORDS]

impl Claimed<'_> {
    async fn record_update(&self, machine: &Machine, outcome: UpdateOutcome) -> Result<(), DeploymentError> {
        let updated = self.state().hosts.get(&machine.id).map(|host_key| HostUpdate { host_key: host_key.clone(), at: Timestamp::now(), outcome });
        Ok(self.claim.update(|draft| draft.conditions.entry(machine.id.clone()).or_default().updated = updated).await?)
    }
}

const fn is_running(status: &ServiceStatus) -> bool { matches!((status.active, status.process), (Some(ActiveState::Active), ProcessState::Running { .. })) }
fn is_builder(state: &Snapshot, machine: &Machine) -> bool { state.work_of::<MachineOperation>(&operation(machine)) == Some(&MachineOperation::Addition(MachineAddition::Build)) }

fn is_recorded(state: &Snapshot, machine: &Machine) -> bool {
    let applied = state.declared.iter().flat_map(|applied| &applied.machines).find(|applied| applied.id == machine.id);
    let is_current = applied.is_some_and(|applied| (&applied.capacity, &applied.connection, &applied.origin) == (&machine.capacity, &machine.connection, &machine.origin));
    is_current && state.hosts.contains_key(&machine.id)
}
