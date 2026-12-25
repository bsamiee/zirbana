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
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, LOCAL, Segment};
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::{Scope, Start};
use zirbana_service_manager::{Control, Manager, ProcessState, ServiceId, ServiceManager, ServiceStatus};

use super::{Reply, declared};
use crate::DeploymentError;
use crate::accounts::requirements;
use crate::development::checkouts::locked;
use crate::disclosure::Kept;
use crate::host::{Host, Run};
use crate::machines::daemons::{manager, service_prefix};
use crate::operator::Operator;
use crate::ownership::checkout;
use crate::plan::Target;
use crate::state::Snapshot;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ConstParamTy, derive_more::Display)]
#[display(rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum DaemonAction {
    Status,
    Restart,
}

#[derive(Debug, Serialize)]
struct Report<'request> {
    action: DaemonAction,
    name: &'request Name,
    environment: &'request str,
    machine: Option<&'request Name>,
    instances: Vec<Installation>,
}

#[derive(Debug, Serialize)]
struct Installation {
    machine: Option<Name>,
    scope: Scope,
    supervisor: Manager,
    unit: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<ServiceStatus>,
    #[serde(skip)]
    services: Kept<ServiceManager>,
    #[serde(skip)]
    id: ServiceId,
}

type Found = Vec<Result<Installation, DeploymentError>>;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn operate<const ACTION: DaemonAction>(request: Daemon<ACTION>, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let Daemon { name, environment, machine } = &request;
    declared(lifetime, host, environment.name(), async |run, document| {
        let named = environment.environment(document)?;
        let answered = match named {
            None => {
                machine.is_none().ok_or_else(|| request.refused("select a named environment to use --machine"))?;
                let project = checkout(&document.backend, &host.root);
                let holding = OptionFuture::from((ACTION == DaemonAction::Restart).then(|| run.bounded(async || locked(&host.home, &project.name).await.map_err(DeploymentError::from))));
                let _holding = holding.await.transpose()?;
                let services = manager(Machine::Local, &host.home);
                run.bounded(async || request.act(run, installed(None, &services, &format!("{}{}", service_prefix(&project), name.name())).await).await).await?
            }
            Some(named) => {
                let operator = Operator::open(run, document, Some(named), host, requirements::Scope::Access).await?;
                match ACTION {
                    DaemonAction::Status => run.bounded(async || request.remote(run, &operator, named, &operator.state().await?).await).await?,
                    DaemonAction::Restart => {
                        let scope = zirbana_state::Scope::write([Address::from(name)]);
                        operator.claimed(run, scope, format!("daemon restart {name}"), async |claim| run.bounded(async || request.remote(run, &operator, named, &claim.state()).await).await).await?
                    }
                }
            }
        };
        let (instances, failures) = answered;
        let place = named.map_or(LOCAL, |named| named.id.name().as_ref());
        reply.send_partial(Report { action: ACTION, name: name.name(), environment: place, machine: machine.as_ref().map(Id::name), instances }, |_| failures)
    })
    .await
}

impl<const ACTION: DaemonAction> Daemon<ACTION> {
    fn refused(&self, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: self.name.to_string(), reason: reason.into() } }

    async fn remote(&self, run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot) -> Result<(Vec<Installation>, Vec<DeploymentError>), DeploymentError> {
        let is_held = |machine: &&zirbana::machine::Machine| state.record(&(&machine.id).into()).is_none_or(|record| !record.is_vacant());
        let recorded = state.declared.iter().flat_map(|prior| &prior.machines).filter(is_held);
        let machines = recorded.chain(&named.machines).unique_by(|machine| &machine.id).cloned().collect();
        let deployment = Environment { machines, ..named.clone() };
        let eligible = deployment.machines.iter().filter(|machine| machine.uses_ssh() && self.machine.as_ref().is_none_or(|selected| machine.id == *selected));
        let targets = NEVec::try_from_vec(eligible.collect()).ok_or_else(|| self.refused(format!("{} has no SSH machine{}", named.id, on(self.machine.as_ref().map(Id::name)))))?;
        let widened = (deployment.machines != named.machines).then(|| Operator::open(run, operator.document, Some(&deployment), operator.host, requirements::Scope::Access));
        let widened = OptionFuture::from(widened).await.transpose()?;
        let operator = widened.as_ref().unwrap_or(operator);
        let connections = operator.connections(&deployment);
        let unit = format!("{}{}", service_prefix(&operator.project), self.name.name());
        let reached = stream::iter(targets.iter().copied()).map(async |machine| {
            let target = machine.id.name();
            let found = async {
                let platform = Machine::Ssh(connections.client(machine, state).await?);
                let home = platform.home().await?;
                Ok(installed(Some(target), &manager(platform, &home), &unit).await)
            };
            found.await.unwrap_or_else(|error: DeploymentError| vec![Err(error.at(Segment::Machine(target.clone())))])
        });
        self.act(run, reached.buffered(run.parallel.get()).collect::<Vec<_>>().await.into_iter().flatten().collect()).await
    }

    async fn act(&self, run: &Run, found: Found) -> Result<(Vec<Installation>, Vec<DeploymentError>), DeploymentError> {
        match ACTION {
            DaemonAction::Status => {
                let observing = stream::iter(found).map(async |unit| match unit {
                    Ok(unit) => unit.operated(ACTION).await,
                    Err(error) => Err(error),
                });
                Ok(observing.buffered(run.parallel.get()).collect::<Vec<_>>().await.into_iter().partition_result())
            }
            DaemonAction::Restart => {
                let (units, failures): (Vec<_>, Vec<_>) = found.into_iter().partition_result();
                DeploymentError::all(failures)?;
                let unit = units.into_iter().exactly_one().map_err(|units| match units.map(|unit| format!("{} ({})", unit.place(), unit.scope)).join(", ") {
                    none if none.is_empty() => self.refused(format!("it has no installed unit{}", on(self.machine.as_ref().map(Id::name)))),
                    several => self.refused(format!("it has installations in {several}. Select one machine with --machine when they are on separate hosts")),
                })?;
                Ok((vec![unit.operated(ACTION).await?], Vec::new()))
            }
        }
    }
}

async fn installed(machine: Option<&Name>, services: &ServiceManager, name: &str) -> Found {
    let discover = async |scope| {
        let id = ServiceId::new(name.to_owned(), scope);
        let paths = [Start::Login, Start::Manual].map(|start| services.unit_path(&id, start));
        let mut units = services.installed(name, scope).await?.into_iter().filter(|file| file.service == id && paths.contains(&file.path)).map(|file| file.path);
        match (units.next(), units.next()) {
            (Some(first), Some(second)) => {
                let units = [first, second].into_iter().chain(units).map(|unit| unit.display().to_string()).join(", ");
                Err(DeploymentError::Destination { name: id.to_string(), reason: format!("it has several files, at {units}") })
            }
            (unit, _) => Ok(unit.map(|unit| Installation { machine: machine.cloned(), scope, supervisor: services.manager, unit, status: None, services: Kept(services.clone()), id })),
        }
    };
    let found = join_all([Scope::User, Scope::System].map(discover)).await;
    found.into_iter().filter_map(|unit| unit.map_err(|error| located(error, machine)).transpose()).collect()
}

impl Installation {
    fn place(&self) -> &str { self.machine.as_ref().map_or("this machine", AsRef::as_ref) }

    async fn operated(self, action: DaemonAction) -> Result<Self, DeploymentError> {
        let Self { services: Kept(services), id, unit, .. } = &self;
        let operating = async {
            let status = services.status(id.scope, &id.name).await?.unwrap_or_default();
            match (&status.fragment, action) {
                (Some(loaded), _) if !status.masked && loaded != unit =>
                    Err(DeploymentError::Destination { name: id.to_string(), reason: format!("it loads `{}`, and the project installed `{}`", loaded.display(), unit.display()) }),
                (_, DaemonAction::Status) => Ok(Some(status)),
                (_, DaemonAction::Restart) => Ok(services.control(id, Control::Restart).await.map(|()| None)?),
            }
        };
        match operating.await {
            Ok(status) => Ok(Self { status, ..self }),
            Err(error) => Err(located(error, self.machine.as_ref())),
        }
    }
}

fn located(error: DeploymentError, machine: Option<&Name>) -> DeploymentError { if let Some(name) = machine { error.at(Segment::Machine(name.clone())) } else { error } }

fn on(machine: Option<&Name>) -> String { machine.map_or_else(String::new, |machine| format!(" on {machine}")) }

impl Display for Report<'_> {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        writeln!(out, "Daemon {} in {}", self.name, self.environment)?;
        if self.instances.is_empty() {
            return writeln!(out, "  No observed installation{}", on(self.machine));
        }
        self.instances.iter().try_for_each(|instance| {
            write!(out, "  {} · {} · {} · {} · ", instance.place(), instance.scope, instance.supervisor, instance.unit.display())?;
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
