use core::fmt::{self, Display, Formatter};
use std::path::PathBuf;

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{InstalledService, Manager, ProcessState, ServiceId, ServiceManager, ServiceStatus};

use super::workloads::recorded;
use crate::DeploymentError;
use crate::continuity::lost_machine::Awaited;
use crate::errors::refused;
use crate::host::each;
use crate::host::paths::EngineHome;
use crate::machines::daemons::{UnitName, services_on};
use crate::operator::{Claimed, Context, Operator};
use crate::state::Snapshot;
use crate::state::checkouts::locked;
use crate::state::work::continuity::Database;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DaemonReport {
    pub daemon: Id<{ Kind::Daemon }>,
    pub environment: Name,
    pub machine: Option<Id<{ Kind::Machine }>>,
    pub instances: Vec<DaemonInstance>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DaemonInstance {
    pub machine: Option<Name>,
    pub scope: Scope,
    pub supervisor: Manager,
    pub unit: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<ServiceStatus>,
}

impl Display for DaemonReport {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        writeln!(out, "Daemon {} in {}", self.daemon.name(), self.environment)?;
        if self.instances.is_empty() {
            return writeln!(out, "  No observed installation{}", on(self.machine.as_ref()));
        }
        self.instances.iter().try_for_each(|instance| {
            write!(out, "  {} · {} · {} · {} · ", place(instance.machine.as_ref()), instance.scope, instance.supervisor, instance.unit.display())?;
            let Some(ServiceStatus { process, active, restarts, masked, needs_reload, .. }) = &instance.status else { return writeln!(out, "restart accepted") };
            match process {
                ProcessState::NotLoaded => write!(out, "no running process"),
                ProcessState::Running { pid } => write!(out, "running with PID {pid}"),
                ProcessState::Ended(status) => write!(out, "{status}"),
            }?;
            active.iter().try_for_each(|active| write!(out, " · {active}"))?;
            restarts.iter().try_for_each(|restarts| write!(out, " · automatic restarts {restarts}"))?;
            [(*masked, "masked"), (*needs_reload, "supervisor needs reload")].into_iter().filter(|(holds, _)| *holds).try_for_each(|(_, state)| write!(out, " · {state}"))?;
            writeln!(out)
        })
    }
}

struct Lookup<'run> {
    context: &'run Context<'run>,
    daemon: &'run Id<{ Kind::Daemon }>,
    machine: Option<&'run Id<{ Kind::Machine }>>,
}

impl Lookup<'_> {
    fn refused(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.daemon.into(), reason) }

    fn report(&self, instances: Vec<DaemonInstance>) -> DaemonReport { DaemonReport { daemon: self.daemon.clone(), environment: self.context.name(), machine: self.machine.cloned(), instances } }

    // --- [UNITS]

    async fn here(&self) -> Result<Vec<Result<(ServiceManager, DaemonInstance), DeploymentError>>, DeploymentError> {
        self.machine.is_none().ok_or_else(|| self.refused("select a named environment to use --machine"))?;
        Ok(self.installed(None, &EngineHome::User(&self.context.host.home).services()).await)
    }

    async fn on_machines(&self, operator: &Operator<'_>, state: &Snapshot) -> Result<Vec<Result<(ServiceManager, DaemonInstance), DeploymentError>>, DeploymentError> {
        let is_present = |machine: &&zirbana::machine::Machine| state.record(&(&machine.id).into()).is_none_or(|record| !record.is_vacant());
        let recorded = state.declared.iter().flat_map(|prior| &prior.machines).filter(is_present);
        let machines = recorded.chain(&operator.environment.machines).unique_by(|machine| &machine.id).cloned().collect();
        let environment = Environment { machines, ..operator.environment.clone() };
        let targets = NEVec::try_from_vec(self.targets(&environment).collect()).ok_or_else(|| self.refused(format!("{} has no SSH machine{}", environment.id, on(self.machine))))?;
        let operator = operator.with_environment(&environment);
        let installed = each(targets, operator.run.parallel, async |machine| {
            let reaching = async { services_on(operator.client(machine, state).await?.into()).await };
            let installed = match reaching.await {
                Ok(services) => self.installed(Some(machine.id.name()), &services).await,
                Err(silent) => vec![Err(silent)],
            };
            installed.into_iter().map(|unit| unit.map_err(|error| error.at(Address::from(&machine.id)))).collect::<Vec<_>>()
        });
        Ok(installed.await.into_iter().flatten().collect())
    }

    fn targets<'named>(&self, environment: &'named Environment) -> impl Iterator<Item = &'named zirbana::machine::Machine> {
        environment.hosts().filter(|machine| self.machine.is_none_or(|selected| machine.id == *selected))
    }

    fn unit(&self, scope: Scope) -> ServiceId { UnitName::Daemon(self.daemon.clone()).id(&self.context.project, scope) }

    async fn installed(&self, machine: Option<&Name>, services: &ServiceManager) -> Vec<Result<(ServiceManager, DaemonInstance), DeploymentError>> {
        let reading = Scope::ALL.map(async |scope| {
            let id = self.unit(scope);
            let refused = |reason: String| DeploymentError::Destination { name: id.to_string(), reason };
            let files = services.installed(&id.name, scope).await?.into_iter().filter(|file| file.service == id);
            let file = files.at_most_one().map_err(|several| refused(format!("it has several files, at {}", several.format_with(", ", |file, write| write(&file.path.display())))))?;
            let Some(InstalledService { path, .. }) = file else { return Ok(None) };
            let status = services.status(&id).await?.unwrap_or_default();
            let foreign = status.fragment.as_ref().filter(|loaded| !status.masked && !services.owned_paths(&id).contains_key(*loaded));
            foreign.map_or(Ok(()), |loaded| Err(refused(format!("it loads `{}`, and the project installed `{}`", loaded.display(), path.display()))))?;
            Ok::<_, DeploymentError>(Some((services.clone(), DaemonInstance { machine: machine.cloned(), scope, supervisor: services.manager, unit: path, status: Some(status) })))
        });
        join_all(reading).await.into_iter().filter_map(Result::transpose).collect()
    }

    // --- [RESTART]

    fn require_continuous(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        (!recorded(state, &self.daemon.into())).ok_or_else(|| self.refused("runs on a calendar. Use `workload runs` to see its occurrences"))
    }

    fn require_data(&self, operator: &Operator<'_>, state: &Snapshot) -> Result<(), DeploymentError> {
        state.require_idle(operator.name(), None)?;
        let is_written = |database: &Database| state.writer(&database.instance).is_ok_and(|server| self.machine.is_none_or(|selected| server.machine == Some(selected)));
        let relay = HostDuty::try_from(self.daemon.name()) == Ok(HostDuty::OutboxRelay) && Awaited::of(state).databases(state).iter().any(is_written);
        (!relay && !operator.waiting_writers(state)?.contains(&Address::from(self.daemon))).ok_or_else(|| self.refused("waits for data restoration"))
    }

    async fn restart(
        &self,
        installed: Vec<Result<(ServiceManager, DaemonInstance), DeploymentError>>,
        admit: impl AsyncFnOnce() -> Result<(), DeploymentError>,
    ) -> Result<DaemonReport, DeploymentError> {
        let [(services, instance)] = <[_; 1]>::try_from(DeploymentError::collected(installed)?).map_err(|units| match units.as_slice() {
            [] => self.refused(format!("it has no installed unit{}", on(self.machine))),
            several => {
                let places = several.iter().format_with(", ", |(_, DaemonInstance { machine, scope, .. }), write| write(&format_args!("{} ({scope})", place(machine.as_ref()))));
                self.refused(format!("it has installations in {places}. Select one machine with --machine when they are on separate hosts"))
            }
        })?;
        services.restart(&self.unit(instance.scope), admit).await.map_err(|error: DeploymentError| match &instance.machine {
            Some(machine) => error.at(Segment::Machine(machine.clone())),
            None => error,
        })?;
        Ok(self.report(vec![DaemonInstance { status: None, ..instance }]))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn daemon_status(&self, daemon: &Id<{ Kind::Daemon }>, machine: Option<&Id<{ Kind::Machine }>>) -> Result<(DaemonReport, Vec<DeploymentError>), DeploymentError> {
        let lookup = Lookup { context: self, daemon, machine };
        let observing = async || match self.to_operator() {
            Some(operator) => lookup.on_machines(&operator, &operator.state().await?).await,
            None => lookup.here().await,
        };
        let installed = self.run.bounded(observing).await?.into_iter().map_ok(|(_, instance)| instance);
        let (instances, unread) = installed.partition_result();
        Ok((lookup.report(instances), unread))
    }

    pub async fn restart_daemon(&self, daemon: &Id<{ Kind::Daemon }>, machine: Option<&Id<{ Kind::Machine }>>) -> Result<DaemonReport, DeploymentError> {
        let lookup = Lookup { context: self, daemon, machine };
        let Some(operator) = self.to_operator() else {
            let restarting = async || {
                let _holding = locked(self.home(), &self.project.name).await?;
                lookup.require_continuous(&self.state().await?)?;
                lookup.restart(lookup.here().await?, async || Ok(())).await
            };
            return self.run.bounded(restarting).await;
        };
        let duties = lookup.targets(operator.environment).map(|machine| Address::from(&machine.id).child(Segment::Daemon(daemon.name().clone())));
        let scope = zirbana_state::Scope::write([Address::from(daemon)]).reading([Segment::Backup]).reading(duties);
        operator.finish_restores().await?;
        let restarting = async |claimed: &Claimed<'_>| {
            let state = claimed.state();
            lookup.require_continuous(&state)?;
            lookup.require_data(claimed, &state)?;
            lookup.restart(lookup.on_machines(claimed, &state).await?, async || Ok(claimed.claim.admit().await?)).await
        };
        operator.claimed(scope, format_args!("daemon restart {daemon}"), async |claimed| self.run.bounded(async || restarting(claimed).await).await).await
    }
}

// --- [TEXT]

fn place(machine: Option<&Name>) -> &str { machine.map_or("this machine", AsRef::as_ref) }

fn on(machine: Option<&Id<{ Kind::Machine }>>) -> impl Display { fmt::from_fn(move |out| machine.map_or(Ok(()), |machine| write!(out, " on {}", machine.name()))) }
