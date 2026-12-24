use core::fmt::{self, Display, Formatter};
use core::marker::ConstParamTy;
use std::path::PathBuf;

use async_trait::async_trait;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, LOCAL};
use zirbana_machine::Machine;
use zirbana_service_manager::{Control, Manager, ProcessState, Scope, ServiceId, ServiceManager, ServiceStatus, Start};

use super::{Effect, Reply, Request, defined};
use crate::accounts::{Accounts, Secrets};
use crate::host::{Host, Run, processors, released};
use crate::journal::{OperationAction, OperationOutcome, OperationTarget};
use crate::machines::connections::Connections;
use crate::machines::daemons::{manager, service_prefix};
use crate::ownership::{checkout, project};
use crate::plan::Target;
use crate::state::Snapshot;
use crate::{DeploymentError, inventory, remote};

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
pub struct DaemonReport<'request> {
    pub action: DaemonAction,
    pub name: &'request Name,
    pub environment: &'request str,
    pub machine: Option<&'request Name>,
    pub instances: Vec<DaemonInstance>,
}

#[derive(Debug, Serialize)]
pub struct DaemonInstance {
    pub machine: Option<Name>,
    pub scope: Scope,
    pub supervisor: Manager,
    pub unit: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<ServiceStatus>,
}

struct Installation {
    machine: Option<Name>,
    manager: ServiceManager,
    id: ServiceId,
    unit: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error("select a named environment to use --machine")]
    LocalMachine,
    #[error("environment `{environment}` has no SSH machine{}", .machine.as_ref().map_or_else(String::new, |machine| format!(" `{machine}`")))]
    Machine { environment: Name, machine: Option<Id<{ Kind::Machine }>> },
    #[error("`{name}` has no installed unit in `{environment}`{}", .machine.as_ref().map_or_else(String::new, |target| format!(" on `{target}`")))]
    Missing { name: Id<{ Kind::Daemon }>, environment: String, machine: Option<Id<{ Kind::Machine }>> },
    #[error("`{name}` has installations in {}. Select one machine with --machine when they are on separate hosts", .locations.iter().format(", "))]
    Ambiguous { name: Id<{ Kind::Daemon }>, locations: Vec<String> },
    #[error("found multiple files for {id} at {}", .units.iter().map(|unit| unit.display()).format(", "))]
    MultipleUnits { id: ServiceId, units: Vec<PathBuf> },
    #[error("{id} loads `{}`. The project installed `{}`", .loaded.display(), .installed.display())]
    ReplacedUnit { id: ServiceId, loaded: PathBuf, installed: PathBuf },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl<const ACTION: DaemonAction> Request for Daemon<ACTION> {
    const NAME: &'static str = match ACTION {
        DaemonAction::Status => "daemon status",
        DaemonAction::Restart => "daemon restart",
    };
    const ABOUT: &'static str = match ACTION {
        DaemonAction::Status => "Read the supervisor's state of an installed daemon",
        DaemonAction::Restart => "Ask the supervisor to restart an installed daemon",
    };
    const EFFECT: Effect = match ACTION {
        DaemonAction::Status => Effect::Read,
        DaemonAction::Restart => Effect::Run,
    };

    async fn answer(self, runtime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(runtime, host, async |run, definition| {
            let document = definition.document();
            let named = self.environment.environment(document)?;
            let environment = named.map_or(LOCAL, |named| named.id.name().as_ref());
            let mut report = DaemonReport { action: ACTION, name: self.name.name(), environment, machine: self.machine.as_ref().map(Id::name), instances: Vec::new() };
            let failures = match named {
                Some(named) => self.named(run, (document, named, host), &mut report).await?,
                None => self.local(run, document, host, &mut report).await?,
            };
            reply.send_partial(report, |_| failures)
        })
        .await
    }
}

impl<const ACTION: DaemonAction> Daemon<ACTION> {
    async fn local(&self, run: &mut Run, document: &Document, host: &Host, report: &mut DaemonReport<'_>) -> Result<Option<DeploymentError>, DeploymentError> {
        self.machine.is_none().then_some(()).ok_or(DaemonError::LocalMachine)?;
        let ownership = checkout(&document.backend, &host.root);
        let _holding = match ACTION {
            DaemonAction::Status => None,
            DaemonAction::Restart => Some(run.bounded(async || host.register(&ownership).await).await?),
        };
        let name = format!("{}{}", service_prefix(&ownership), self.name.name());
        run.bounded(async || self.complete(report, installed(None, &manager(Machine::Local, &host.home), &name).await).await).await
    }

    async fn named(&self, run: &mut Run, context: (&Document, &Environment, &Host), report: &mut DaemonReport<'_>) -> Result<Option<DeploymentError>, DeploymentError> {
        let (document, named, host) = context;
        let target = named.id.name();
        let inputs = run.bounded(async || Ok::<_, DeploymentError>(inventory::access_inputs(document, named, host).await)).await?;
        let storage = run.bounded(async || remote::environment_store(document, host, &inputs.0).await).await?;
        match ACTION {
            DaemonAction::Status => run.bounded(async || self.remote(context, &storage.read(target).await?, inputs, report).await).await,
            DaemonAction::Restart => {
                let holder = host.claimant(format_args!("daemon restart {}", self.name));
                let claim = storage.open(target, &holder).await?;
                let result = run.bounded(async || self.remote(context, &claim.state(), inputs, report).await).await;
                match released(claim, result).await {
                    Err(error) if !report.instances.is_empty() => Ok(Some(error)),
                    outcome => outcome,
                }
            }
        }
    }

    async fn remote(
        &self,
        (document, named, host): (&Document, &Environment, &Host),
        state: &Snapshot,
        inputs: (Secrets, bool),
        report: &mut DaemonReport<'_>,
    ) -> Result<Option<DeploymentError>, DeploymentError> {
        let deployment = Environment { machines: machines(named, state), ..named.clone() };
        let eligible = deployment.machines.iter().filter(|machine| machine.uses_ssh() && self.machine.as_ref().is_none_or(|selected| machine.id == *selected));
        let Some(targets) = NEVec::try_from_vec(eligible.collect()) else {
            return Err(DaemonError::Machine { environment: named.id.name().clone(), machine: self.machine.clone() }.into());
        };
        let (held, native) = if deployment.machines == named.machines { inputs } else { inventory::access_inputs(document, &deployment, host).await };
        let accounts = Accounts::new(&held.names, native);
        let ownership = project(&document.backend, named.id.name());
        let connections = Connections::new(&ownership, &deployment, &accounts, &held.names);
        let name = format!("{}{}", service_prefix(&ownership), self.name.name());
        let reached = stream::iter(targets.iter().copied())
            .map(async |machine| {
                let target = machine.id.name();
                let found = async {
                    let access = remote::server::observe(&connections, machine, state).await?;
                    let platform = Machine::Ssh(access.connected(target)?);
                    let home = platform.home().await?;
                    Ok(installed(Some(target), &manager(platform, &home), &name).await)
                };
                found.await.unwrap_or_else(|error| vec![Err(on_machine(Some(target), error))])
            })
            .buffered(processors()?.get())
            .collect::<Vec<_>>()
            .await;
        self.complete(report, reached.into_iter().flatten().collect()).await
    }

    async fn complete(&self, report: &mut DaemonReport<'_>, found: Vec<Result<Installation, DeploymentError>>) -> Result<Option<DeploymentError>, DeploymentError> {
        let (units, failures): (Vec<_>, Vec<_>) = found.into_iter().partition_result();
        match ACTION {
            DaemonAction::Status => {
                let observed = stream::iter(units).map(async |unit| unit.answer(ACTION).await).buffered(processors()?.get()).collect::<Vec<_>>().await;
                let (instances, unavailable): (Vec<_>, Vec<_>) = observed.into_iter().partition_result();
                report.instances = instances;
                Ok(DeploymentError::all(failures.into_iter().chain(unavailable)).err())
            }
            DaemonAction::Restart => {
                DeploymentError::all(failures)?;
                let unit = units.into_iter().exactly_one().map_err(|remaining| {
                    let locations = remaining.map(|unit| format!("{} ({})", machine_name(unit.machine.as_ref()), unit.id.scope)).collect::<Vec<_>>();
                    match locations.as_slice() {
                        [] => DaemonError::Missing { name: self.name.clone(), environment: report.environment.to_owned(), machine: self.machine.clone() },
                        _ => DaemonError::Ambiguous { name: self.name.clone(), locations },
                    }
                })?;
                report.instances.push(unit.answer(ACTION).await?);
                Ok(None)
            }
        }
    }
}

fn machines(named: &Environment, state: &Snapshot) -> Vec<zirbana::machine::Machine> {
    let recorded = state.contents.declared.iter().flat_map(|prior| &prior.machines).filter(|machine| {
        state
            .journal()
            .latest_where(&OperationTarget::Machine(machine.id.clone()), |id, operation| {
                matches!(id.action, OperationAction::Create | OperationAction::Adopt | OperationAction::Apply | OperationAction::Retire) && operation.outcome() == Some(&OperationOutcome::Applied)
            })
            .is_none_or(|(id, _)| id.action != OperationAction::Retire)
    });
    recorded.chain(&named.machines).unique_by(|machine| &machine.id).cloned().collect()
}

async fn installed(machine: Option<&Name>, manager: &ServiceManager, name: &str) -> Vec<Result<Installation, DeploymentError>> {
    let discover = async |scope| {
        let id = ServiceId::new(name.to_owned(), scope);
        let paths = [Start::Login, Start::Manual].map(|start| manager.unit_path(&id, start));
        let units = manager.installed(name, scope).await?.into_iter().filter(|file| file.service == id && paths.contains(&file.path)).map(|file| file.path).collect::<Vec<_>>();
        match units.as_slice() {
            [] => Ok(None),
            [unit] => Ok(Some(Installation { machine: machine.cloned(), manager: manager.clone(), id, unit: unit.clone() })),
            _ => Err(DaemonError::MultipleUnits { id, units }.into()),
        }
    };
    futures::future::join_all([Scope::User, Scope::System].map(discover)).await.into_iter().filter_map(|result| result.map_err(|error| on_machine(machine, error)).transpose()).collect()
}

impl Installation {
    async fn answer(self, action: DaemonAction) -> Result<DaemonInstance, DeploymentError> {
        let Self { machine, manager, id, unit } = self;
        let act = async {
            let status = manager.status(id.scope, &id.name).await?;
            if let (false, Some(loaded)) = (status.masked, &status.fragment)
                && loaded != &unit
            {
                return Err(DaemonError::ReplacedUnit { id: id.clone(), loaded: loaded.clone(), installed: unit.clone() }.into());
            }
            match action {
                DaemonAction::Status => Ok(Some(status)),
                DaemonAction::Restart => {
                    manager.control(&id, Control::Restart).await?;
                    Ok(None)
                }
            }
        };
        let status = act.await.map_err(|error| on_machine(machine.as_ref(), error))?;
        Ok(DaemonInstance { machine, scope: id.scope, supervisor: manager.manager, unit, status })
    }
}

fn on_machine(machine: Option<&Name>, error: DeploymentError) -> DeploymentError {
    match machine {
        Some(name) => DeploymentError::Machines(NEVec::new((name.clone(), error))),
        None => error,
    }
}

fn machine_name(machine: Option<&Name>) -> &str { machine.map_or("this machine", AsRef::<str>::as_ref) }

impl Display for DaemonReport<'_> {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        writeln!(out, "Daemon {} in {}", self.name, self.environment)?;
        if self.instances.is_empty() {
            return match self.machine {
                Some(name) => writeln!(out, "  No observed installation on {name}"),
                None => writeln!(out, "  No observed installation"),
            };
        }
        self.instances.iter().try_for_each(|instance| {
            let DaemonInstance { machine, scope, supervisor, unit, status } = instance;
            write!(out, "  {} · {scope} · {supervisor} · {} · ", machine_name(machine.as_ref()), unit.display())?;
            let Some(native) = status else { return writeln!(out, "restart accepted") };
            match native.process {
                ProcessState::NotLoaded => write!(out, "no running process"),
                ProcessState::Running { pid } => write!(out, "running with PID {pid}"),
                ProcessState::Exited { code } => write!(out, "exited with code {code}"),
                ProcessState::Signalled { signal } => write!(out, "terminated by signal {signal}"),
            }?;
            if let Some(active) = native.active {
                write!(out, " · {active}")?;
            }
            if let Some(restarts) = native.restarts {
                write!(out, " · automatic restarts {restarts}")?;
            }
            if native.masked {
                write!(out, " · masked")?;
            }
            if native.needs_reload {
                write!(out, " · supervisor needs reload")?;
            }
            writeln!(out)
        })
    }
}
