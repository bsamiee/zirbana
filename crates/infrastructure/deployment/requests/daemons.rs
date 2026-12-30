use core::fmt::{self, Display, Formatter};
use core::marker::ConstParamTy;
use std::path::PathBuf;

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, LOCAL, Segment};
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Control, Manager, ProcessState, ServiceId, ServiceManager, ServiceStatus};

use super::{Answered, Declaration, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::continuity::recovery;
use crate::definition::target::Target;
use crate::host::ownership::checkout;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};
use crate::machines::daemons::{manager, service_prefix};
use crate::operator::Operator;
use crate::state::checkouts::locked;
use crate::state::{ClaimStore, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Daemon<const ACTION: DaemonAction> {
    #[arg(help = "The daemon's address, such as daemon:sync")]
    pub name: Id<{ Kind::Daemon }>,
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(long, help = "Limit the operation to this machine in a named environment, such as machine:worker-1")]
    pub machine: Option<Id<{ Kind::Machine }>>,
}

impl<const ACTION: DaemonAction> Operation for Daemon<ACTION>
where Self: Declaration
{
    type Answer<'answer> = Single<Report>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let (instances, failures) = declared(lifetime, host, self.environment.name(), async |run, document| {
            let named = self.environment.environment(document)?;
            let operator = Operator::connecting(run, document, named, host);
            match (ACTION, named) {
                (DaemonAction::Status, None) => run.bounded(async || Ok::<_, DeploymentError>(statuses(run, self.local(document, host).await?).await)).await,
                (DaemonAction::Status, Some(named)) => run.bounded(async || Ok::<_, DeploymentError>(statuses(run, self.remote(run, &operator, named, &operator.state().await?).await?).await)).await,
                (DaemonAction::Restart, None) =>
                    run.bounded(async || {
                        let _holding = locked(EngineHome::User(&host.home), &checkout(&document.backend, &host.root).name).await?;
                        self.refuse_scheduled(&ClaimStore::local(document, host).read(&zirbana::literal!(Name, LOCAL)).await?)?;
                        self.restart(self.local(document, host).await?, async || Ok(())).await
                    })
                    .await,
                (DaemonAction::Restart, Some(named)) => {
                    let duties = self.targets(named).map(|machine| Address::from(&machine.id).child(Segment::Daemon(self.name.name().clone())));
                    let scope = zirbana_state::Scope::write([Address::from(&self.name)]).reading([Segment::Backup]).reading(duties);
                    recovery::go_on(run, &operator).await?;
                    let restarting = operator.claimed(run, scope, format!("daemon restart {}", self.name), async |claim| {
                        run.bounded(async || {
                            let state = claim.state();
                            self.refuse_scheduled(&state)?;
                            self.refuse_waiting(&operator, named, &state)?;
                            self.restart(self.remote(run, &operator, named, &state).await?, async || Ok(claim.admit().await?)).await
                        })
                        .await
                    });
                    restarting.await
                }
            }
        })
        .await?;
        let environment = self.environment.name().map_or(LOCAL, AsRef::as_ref).to_owned();
        reply.send_partial(Report { action: ACTION, name: self.name.into(), environment, machine: self.machine.map(Name::from), instances }, |_| failures)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ConstParamTy, derive_more::Display, schemars::JsonSchema)]
#[display(rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum DaemonAction {
    Status,
    Restart,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Report {
    pub action: DaemonAction,
    pub name: Name,
    pub environment: String,
    pub machine: Option<Name>,
    pub instances: Vec<Installation>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Installation {
    pub machine: Option<Name>,
    pub scope: Scope,
    pub supervisor: Manager,
    pub unit: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<ServiceStatus>,
}

struct Unit {
    machine: Option<Name>,
    services: ServiceManager,
    id: ServiceId,
    path: PathBuf,
}

impl Unit {
    fn refused(&self, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: self.id.to_string(), reason: reason.into() } }

    async fn observed(self) -> Result<Installation, DeploymentError> {
        let status = self.services.status(&self.id).await?.unwrap_or_default();
        let foreign = status.fragment.as_ref().filter(|loaded| !status.masked && !self.services.owned_paths(&self.id).contains_key(*loaded));
        foreign.map_or(Ok(()), |loaded| Err(self.refused(format!("it loads `{}`, and the project installed `{}`", loaded.display(), self.path.display()))))?;
        Ok(Installation { status: Some(status), ..self.into() })
    }

    async fn restarted(self, admit: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<Installation, DeploymentError> {
        let status = self.services.status(&self.id).await?.unwrap_or_default();
        (!status.needs_reload).ok_or_else(|| self.refused("reload the supervisor before restarting it"))?;
        let is_ours = self.services.manager != Manager::Systemd || self.services.loaded(&self.id, &status).is_some();
        is_ours.ok_or_else(|| self.refused(format!("systemd must load the project's unit at `{}` without overrides before restart", self.path.display())))?;
        self.services.control_with(&self.id, Control::Restart, admit).await?;
        Ok(self.into())
    }
}

impl From<Unit> for Installation {
    fn from(Unit { machine, services, id, path }: Unit) -> Self { Self { machine, scope: id.scope, supervisor: services.manager, unit: path, status: None } }
}

impl<const ACTION: DaemonAction> Daemon<ACTION> {
    fn refused(&self, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: self.name.to_string(), reason: reason.into() } }

    // --- [DISCOVERY]

    async fn local(&self, document: &Document, host: &Host) -> Result<Vec<Result<Unit, DeploymentError>>, DeploymentError> {
        self.machine.is_none().ok_or_else(|| self.refused("select a named environment to use --machine"))?;
        Ok(self.installed(None, &manager(Machine::LOCAL, &host.home), &checkout(&document.backend, &host.root)).await)
    }

    async fn remote(&self, run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot) -> Result<Vec<Result<Unit, DeploymentError>>, DeploymentError> {
        let is_held = |machine: &&zirbana::machine::Machine| state.record(&(&machine.id).into()).is_none_or(|record| !record.is_vacant());
        let recorded = state.declared.iter().flat_map(|prior| &prior.machines).filter(is_held);
        let machines = recorded.chain(&named.machines).unique_by(|machine| &machine.id).cloned().collect();
        let deployment = Environment { machines, ..named.clone() };
        let targets = NEVec::try_from_vec(self.targets(&deployment).collect()).ok_or_else(|| self.refused(format!("{} has no SSH machine{}", named.id, on(self.machine.as_ref().map(Id::name)))))?;
        let connections = operator.connections(&deployment);
        let reached = stream::iter(targets.iter().copied()).map(async |machine| {
            let name = machine.id.name();
            let reaching = async {
                let platform = Machine::from(connections.client(machine, state).await?);
                let home = platform.home().await?;
                Ok(self.installed(Some(name), &manager(platform, &home), &operator.project).await)
            };
            let found = reaching.await.unwrap_or_else(|error: DeploymentError| vec![Err(error)]);
            found.into_iter().map(|unit| unit.map_err(|error| at(Some(name), error))).collect::<Vec<_>>()
        });
        Ok(reached.buffered(run.parallel.get()).flat_map(stream::iter).collect().await)
    }

    fn targets<'named>(&self, named: &'named Environment) -> impl Iterator<Item = &'named zirbana::machine::Machine> {
        named.hosts().filter(|machine| self.machine.as_ref().is_none_or(|selected| machine.id == *selected))
    }

    async fn installed(&self, machine: Option<&Name>, services: &ServiceManager, project: &Project) -> Vec<Result<Unit, DeploymentError>> {
        let name = format!("{}{}", service_prefix(project), self.name.name());
        let discover = async |scope| {
            let id = ServiceId::new(name.clone(), scope);
            let files = services.installed(&name, scope).await?.into_iter().filter(|file| file.service == id);
            let held = files.at_most_one().map_err(|several| {
                let places = several.format_with(", ", |file, write| write(&file.path.display()));
                DeploymentError::Destination { name: id.to_string(), reason: format!("it has several files, at {places}") }
            })?;
            Ok::<_, DeploymentError>(held.map(|file| Unit { machine: machine.cloned(), services: services.clone(), id: file.service, path: file.path }))
        };
        join_all(Scope::ALL.map(discover)).await.into_iter().filter_map(Result::transpose).collect()
    }

    // --- [RESTART]

    fn refuse_scheduled(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        (!crate::application::workloads::recorded(state, &Address::from(&self.name))).ok_or_else(|| self.refused("runs on a calendar. Use `workload runs` to see its occurrences"))
    }

    fn refuse_waiting(&self, operator: &Operator<'_>, named: &Environment, state: &Snapshot) -> Result<(), DeploymentError> {
        state.require_idle(&operator.name(), None)?;
        let dependencies = crate::definition::target::placement(operator.document, named, &state.native())?.dependencies;
        let waiting = crate::continuity::replacement::writers(state, &dependencies);
        let relay = HostDuty::try_from(self.name.name()) == Ok(HostDuty::OutboxRelay)
            && crate::continuity::lost_machine::Awaited::of(state)
                .databases(state)
                .iter()
                .any(|database| state.writer(&database.instance).is_ok_and(|server| self.machine.as_ref().is_none_or(|selected| server.machine == Some(selected))));
        (!relay && !waiting.contains_key(&Address::from(&self.name))).ok_or_else(|| self.refused("waits for data restoration"))
    }

    async fn restart(&self, found: Vec<Result<Unit, DeploymentError>>, admit: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(Vec<Installation>, Vec<DeploymentError>), DeploymentError> {
        let [unit] = <[Unit; 1]>::try_from(DeploymentError::collected(found)?).map_err(|units| match units.as_slice() {
            [] => self.refused(format!("it has no installed unit{}", on(self.machine.as_ref().map(Id::name)))),
            several => {
                let places = several.iter().format_with(", ", |unit, write| write(&format_args!("{} ({})", place(unit.machine.as_ref()), unit.id.scope)));
                self.refused(format!("it has installations in {places}. Select one machine with --machine when they are on separate hosts"))
            }
        })?;
        let machine = unit.machine.clone();
        let restarted = unit.restarted(admit).await.map_err(|error| at(machine.as_ref(), error))?;
        Ok((vec![restarted], Vec::new()))
    }
}

impl Display for Report {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        writeln!(out, "Daemon {} in {}", self.name, self.environment)?;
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

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn statuses(run: &Run, found: Vec<Result<Unit, DeploymentError>>) -> (Vec<Installation>, Vec<DeploymentError>) {
    let observing = stream::iter(found).map(async |unit| {
        let unit = unit?;
        let machine = unit.machine.clone();
        unit.observed().await.map_err(|error| at(machine.as_ref(), error))
    });
    observing.buffered(run.parallel.get()).collect::<Vec<_>>().await.into_iter().partition_result()
}

fn at(machine: Option<&Name>, error: DeploymentError) -> DeploymentError {
    match machine {
        Some(machine) => error.at(Segment::Machine(machine.clone())),
        None => error,
    }
}

fn place(machine: Option<&Name>) -> &str { machine.map_or("this machine", AsRef::as_ref) }

fn on(machine: Option<&Name>) -> String { machine.map_or_else(String::new, |machine| format!(" on {machine}")) }

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    daemon status: Read Daemon<{ DaemonAction::Status }>, "Read the supervisor's state of an installed daemon";
    daemon restart: Run Daemon<{ DaemonAction::Restart }>, "Ask the supervisor to restart an installed daemon";
}
