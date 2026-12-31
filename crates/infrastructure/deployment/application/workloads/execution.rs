use core::num::NonZero;
use core::ops::ControlFlow;

use async_trait::async_trait;
use itertools::Itertools;
use zirbana::reference::{Address, ComputeTarget};
use zirbana_docker::{Docker, DockerError};
use zirbana_machine::{Machine, files::Content};
use zirbana_service_manager::{ServiceId, ServiceManager};

use self::containers::ContainerExecution;
use self::daemons::DaemonExecution;
use super::journal::Runs;
use super::timeline::Observed;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::docker::LocalEngine;
use crate::host::paths::{EngineHome, RESOURCE_PREFIX};
use crate::machines::daemons::services_on;
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::invocations::{Invocation, Status};
use crate::state::work::registration::{Executable, Registration};

// --- [MODULES] -------------------------------------------------------------------------

mod containers;
mod daemons;

// --- [VALUES] --------------------------------------------------------------------------

const OUTPUT_BYTES: NonZero<usize> = NonZero::new(32 * 1024).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOSTS]

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Presence {
    Available,
    Cordoned,
    Unreachable,
    Removed,
}

impl Presence {
    pub(super) const fn keeps_waiting(self) -> bool { matches!(self, Self::Cordoned | Self::Unreachable) }
}

#[derive(Clone, Copy)]
pub(super) struct Hosts<'run> {
    pub(super) context: &'run Context<'run>,
    pub(super) state: &'run Snapshot,
}

impl<'run> Hosts<'run> {
    pub(super) fn presence(&self, registration: &Registration) -> Presence {
        let machine = match &registration.target {
            None => return Presence::Available,
            Some(ComputeTarget::Cluster(cluster)) => return self.state.record(&Address::from(cluster)).map_or(Presence::Removed, |_| Presence::Available),
            Some(ComputeTarget::Machine(machine)) => machine,
        };
        match self.context.declared_machine(machine, self.state).map(|declared| self.state.availability(declared)) {
            _ if !self.state.hosts.contains_key(machine) => Presence::Removed,
            None | Some(Availability::Off { .. } | Availability::Lost { .. } | Availability::Absent | Availability::Ordered { .. }) => Presence::Unreachable,
            Some(Availability::Cordoned { .. }) => Presence::Cordoned,
            Some(Availability::Active) => Presence::Available,
        }
    }

    pub(super) fn execution<'held>(&'held self, invocation: &'held Invocation) -> Box<dyn Execution + 'held> {
        match &invocation.registration.executable {
            Executable::Container(spec) => Box::new(ContainerExecution { hosts: self, invocation, spec }),
            Executable::Daemon(daemon) => Box::new(DaemonExecution { hosts: self, invocation, daemon }),
        }
    }

    async fn machine(&self, target: Option<&ComputeTarget>) -> Result<Machine, DeploymentError> {
        let machine = match target {
            None => return Ok(Machine::LOCAL),
            Some(ComputeTarget::Cluster(cluster)) => return Err(refused(&cluster.into(), "has no machine that starts a command")),
            Some(ComputeTarget::Machine(machine)) => machine,
        };
        let absent = || DeploymentError::Unplanned { name: machine.name().clone() };
        let operator = self.context.to_operator().ok_or_else(absent)?;
        Ok(Machine::from(operator.client(operator.declared_machine(machine, self.state).ok_or_else(absent)?, self.state).await?))
    }

    fn engine(&self) -> Result<LocalEngine<'run>, DockerError> {
        let home = EngineHome::User(&self.context.host.home);
        let bound = self.state.checkout.as_ref().and_then(|checkout| checkout.docker.as_ref());
        bound.map_or_else(|| LocalEngine::find(home), |engine| Ok(LocalEngine::at(home, engine.socket.clone())))
    }

    async fn docker(&self, machine: &Machine) -> Result<Docker, DeploymentError> {
        match machine.client() {
            Some(connection) => Ok(self.context.engine(connection)?.docker),
            None => self.engine()?.connect().await,
        }
    }

    pub(super) async fn services(&self, target: Option<&ComputeTarget>) -> Result<ServiceManager, DeploymentError> { services_on(self.machine(target).await?).await }
}

// --- [EXECUTIONS]

#[async_trait(?Send)]
pub(super) trait Execution {
    async fn retain(&self, _: &Runs<'_>) -> Result<ControlFlow<Status>, DeploymentError> { Ok(ControlFlow::Continue(())) }

    async fn start(&self, runs: &Runs<'_>) -> Result<ControlFlow<Status>, DeploymentError>;

    async fn observe(&self) -> Result<Observed, DeploymentError>;

    async fn resume(&self, _: &Runs<'_>) -> Result<(), DeploymentError> { Ok(()) }

    async fn stop(&self, runs: &Runs<'_>) -> Result<Observed, DeploymentError>;

    async fn remove(&self) -> Result<(), DeploymentError>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Invocation {
    pub(super) fn name(&self) -> String { format!("{RESOURCE_PREFIX}run.{}", self.attempt.simple()) }
}

async fn uninstall(manager: &ServiceManager, id: &ServiceId) -> Result<(), DeploymentError> {
    manager.uninstall(&id.name).await?;
    Ok(manager.machine.with_privilege(id.scope.into()).place([(manager.log_path(id), Content::Absent)]).await.map(drop)?)
}

fn explained(output: Result<String, String>, reason: Option<String>) -> (Option<String>, Option<String>) {
    match output {
        Ok(output) => (Some(output), reason),
        Err(failure) => (None, Some(reason.into_iter().chain([format!("output unavailable ({failure})")]).join(". "))),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::containers::Command;
