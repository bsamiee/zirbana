use core::fmt::{self, Display, Formatter};
use core::marker::ConstParamTy;
use std::path::PathBuf;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::machine::Reach;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, LOCAL, Segment};
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Control, Manager, ProcessState, ServiceId, ServiceManager, ServiceStatus};

use super::declared;
use crate::DeploymentError;
use crate::development::checkouts::locked;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};
use crate::machines::daemons::{manager, service_prefix};
use crate::operator::Operator;
use crate::ownership::checkout;
use crate::plan::Target;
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn operate<const ACTION: DaemonAction>(request: Daemon<ACTION>, lifetime: &Run, host: &Host) -> Result<(Report, Vec<DeploymentError>), DeploymentError> {
    let (instances, failures) = declared(lifetime, host, request.environment.name(), async |run, document| {
        let Some(named) = request.environment.environment(document)? else { return request.local(run, document, host).await };
        let operator = Operator::connecting(run, document, Some(named), host);
        match ACTION {
            DaemonAction::Status => run.bounded(async || request.remote(run, &operator, named, &operator.state().await?).await).await,
            DaemonAction::Restart => {
                let scope = zirbana_state::Scope::write([Address::from(&request.name)]).reading([Segment::Backup]);
                operator.claimed(run, scope, format!("daemon restart {}", request.name), async |claim| run.bounded(async || request.remote(run, &operator, named, &claim.state()).await).await).await
            }
        }
    })
    .await?;
    let environment = request.environment.name().map_or(LOCAL, AsRef::as_ref).to_owned();
    Ok((Report { action: ACTION, name: request.name.into(), environment, machine: request.machine.map(Name::from), instances }, failures))
}

impl<const ACTION: DaemonAction> Daemon<ACTION> {
    fn refused(&self, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: self.name.to_string(), reason: reason.into() } }

    async fn local(&self, run: &Run, document: &Document, host: &Host) -> Result<(Vec<Installation>, Vec<DeploymentError>), DeploymentError> {
        self.machine.is_none().ok_or_else(|| self.refused("select a named environment to use --machine"))?;
        let project = checkout(&document.backend, &host.root);
        run.bounded(async || {
            let _holding = OptionFuture::from((ACTION == DaemonAction::Restart).then(|| locked(EngineHome::User(&host.home), &project.name))).await.transpose()?;
            if ACTION == DaemonAction::Restart {
                let state = ClaimStore::local(document, host).read(&zirbana::literal!(Name, LOCAL)).await?;
                self.restartable(&state)?;
            }
            self.act(run, self.installed(None, &manager(Machine::Local, &host.home), &project).await).await
        })
        .await
    }

    async fn remote(&self, run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot) -> Result<(Vec<Installation>, Vec<DeploymentError>), DeploymentError> {
        if ACTION == DaemonAction::Restart {
            self.restartable(state)?;
            crate::continuity::service_restore::ensure_idle(state)?;
            crate::continuity::data::ensure_idle(state)?;
            let dependencies = crate::plan::placement(operator.document, named, &state.native())?.dependencies;
            let waiting = crate::continuity::replacement::writers(state, &dependencies)?;
            let relay = self.name.name().as_ref() == zirbana::daemon::OUTBOX_RELAY
                && crate::continuity::lost_machine::databases_awaiting(state)?
                    .iter()
                    .any(|database| state.home(&database.instance).is_some_and(|home| self.machine.as_ref().is_none_or(|selected| selected.name() == home)));
            (!relay && !waiting.contains_key(&Address::from(&self.name))).ok_or_else(|| self.refused("waits for data restoration"))?;
        }
        let is_held = |machine: &&zirbana::machine::Machine| state.record(&(&machine.id).into()).is_none_or(|record| !record.is_vacant());
        let recorded = state.declared.iter().flat_map(|prior| &prior.machines).filter(is_held);
        let machines = recorded.chain(&named.machines).unique_by(|machine| &machine.id).cloned().collect();
        let deployment = Environment { machines, ..named.clone() };
        let eligible = deployment.machines.iter().filter(|machine| machine.reach() != Reach::Priced && self.machine.as_ref().is_none_or(|selected| machine.id == *selected));
        let targets = NEVec::try_from_vec(eligible.collect()).ok_or_else(|| self.refused(format!("{} has no SSH machine{}", named.id, on(self.machine.as_ref().map(Id::name)))))?;
        let connections = operator.connections(&deployment);
        let reached = stream::iter(targets.iter().copied()).map(async |machine| {
            let name = machine.id.name();
            let reaching = async {
                let platform = Machine::Ssh(connections.client(machine, state).await?);
                let home = platform.home().await?;
                Ok(self.installed(Some(name), &manager(platform, &home), &operator.project).await)
            };
            let found = reaching.await.unwrap_or_else(|error: DeploymentError| vec![Err(error)]);
            found.into_iter().map(|unit| unit.map_err(|error| error.at(Segment::Machine(name.clone())))).collect::<Vec<_>>()
        });
        self.act(run, reached.buffered(run.parallel.get()).flat_map(stream::iter).collect().await).await
    }

    fn restartable(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        (!crate::workloads::recorded(state, &Address::from(&self.name))).ok_or_else(|| self.refused("runs on a calendar. Use `workload runs` to see its occurrences"))
    }

    async fn installed(&self, machine: Option<&Name>, services: &ServiceManager, project: &Project) -> Vec<Result<Unit, DeploymentError>> {
        let name = format!("{}{}", service_prefix(project), self.name.name());
        let discover = async |scope| {
            let id = ServiceId::new(name.clone(), scope);
            let files = services.installed(&name, scope).await?.into_iter().filter(|file| file.service == id).map(|file| file.path).collect::<Vec<_>>();
            match files.as_slice() {
                [] => Ok(None),
                [path] => Ok(Some(Unit { machine: machine.cloned(), services: services.clone(), id, path: path.clone() })),
                several => {
                    let places = several.iter().map(|path| path.display()).join(", ");
                    Err(DeploymentError::Destination { name: id.to_string(), reason: format!("it has several files, at {places}") })
                }
            }
        };
        join_all(Scope::ALL.map(discover)).await.into_iter().filter_map(Result::transpose).collect()
    }

    async fn act(&self, run: &Run, found: Vec<Result<Unit, DeploymentError>>) -> Result<(Vec<Installation>, Vec<DeploymentError>), DeploymentError> {
        match ACTION {
            DaemonAction::Status => {
                let observing = stream::iter(found).map(async |unit| unit?.operated(ACTION).await);
                Ok(observing.buffered(run.parallel.get()).collect::<Vec<_>>().await.into_iter().partition_result())
            }
            DaemonAction::Restart => {
                let (units, failures): (Vec<_>, Vec<_>) = found.into_iter().partition_result();
                DeploymentError::all(failures)?;
                let [unit] = <[Unit; 1]>::try_from(units).map_err(|units| match units.as_slice() {
                    [] => self.refused(format!("it has no installed unit{}", on(self.machine.as_ref().map(Id::name)))),
                    several => {
                        let places = several.iter().map(|unit| format!("{} ({})", place(unit.machine.as_ref()), unit.id.scope)).join(", ");
                        self.refused(format!("it has installations in {places}. Select one machine with --machine when they are on separate hosts"))
                    }
                })?;
                Ok((vec![unit.operated(ACTION).await?], Vec::new()))
            }
        }
    }
}

impl Unit {
    async fn operated(self, action: DaemonAction) -> Result<Installation, DeploymentError> {
        let Self { machine, services, id, path } = self;
        let operating = async {
            let status = services.status(id.scope, &id.name).await?.unwrap_or_default();
            match (&status.fragment, action) {
                (Some(loaded), _) if !status.masked && !services.owned_paths(&id).contains_key(loaded) =>
                    Err(DeploymentError::Destination { name: id.to_string(), reason: format!("it loads `{}`, and the project installed `{}`", loaded.display(), path.display()) }),
                (_, DaemonAction::Status) => Ok(Some(status)),
                (_, DaemonAction::Restart) => Ok(services.control(&id, Control::Restart).await.map(|()| None)?),
            }
        };
        match (operating.await, machine) {
            (Ok(status), machine) => Ok(Installation { machine, scope: id.scope, supervisor: services.manager, unit: path, status }),
            (Err(error), Some(machine)) => Err(error.at(Segment::Machine(machine))),
            (Err(error), None) => Err(error),
        }
    }
}

fn place(machine: Option<&Name>) -> &str { machine.map_or("this machine", AsRef::as_ref) }

fn on(machine: Option<&Name>) -> String { machine.map_or_else(String::new, |machine| format!(" on {machine}")) }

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
