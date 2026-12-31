use core::{iter, num::NonZero};
use std::path::PathBuf;

use async_trait::async_trait;
use itertools::Itertools;
use zirbana::reference::ComputeTarget;
use zirbana_docker::{Docker, DockerError};
use zirbana_machine::{Machine, files::Content};
use zirbana_service_manager::{ServiceId, ServiceManager};

use self::containers::ContainerExecution;
use self::daemons::DaemonExecution;
use super::journal::Runs;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::docker::LocalEngine;
use crate::host::paths::{EngineHome, RESOURCE_PREFIX};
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

#[derive(Clone, Copy)]
pub(super) struct Hosts<'run> {
    pub(super) context: &'run Context<'run>,
    pub(super) state: &'run Snapshot,
}

impl<'run> Hosts<'run> {
    pub(super) fn availability(&self, registration: &Registration) -> Availability { registration.target.as_ref().map_or(Availability::Active, |on| self.state.target(on).availability) }

    pub(super) fn is_gone(&self, registration: &Registration) -> bool {
        registration.target.as_ref().and_then(ComputeTarget::try_as_machine_ref).is_some_and(|machine| !self.state.hosts.contains_key(machine))
    }

    pub(super) fn waits(&self, registration: &Registration) -> bool { !self.availability(registration).accepts_work() && !self.is_gone(registration) }

    pub(super) fn execution<'held>(&'held self, invocation: &'held Invocation) -> Box<dyn Execution + 'held> {
        match &invocation.registration.executable {
            Executable::Container(spec) => Box::new(ContainerExecution { hosts: self, invocation, spec }),
            Executable::Daemon(daemon) => Box::new(DaemonExecution { hosts: self, invocation, daemon }),
        }
    }

    async fn machine(&self, target: Option<&ComputeTarget>) -> Result<Machine, DeploymentError> {
        let Some(on) = target else { return Ok(Machine::LOCAL) };
        let machine = on.try_as_machine_ref().ok_or_else(|| refused(&on.into(), "has no machine that starts a command"))?;
        let absent = || DeploymentError::unplanned(machine.name());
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
}

// --- [EXECUTIONS]

#[async_trait(?Send)]
pub(super) trait Execution {
    async fn retain(&self, _: &Runs<'_>) -> Result<Option<Status>, DeploymentError> { Ok(None) }

    async fn start(&self, runs: &Runs<'_>) -> Result<Option<Status>, DeploymentError>;

    async fn observe(&self) -> Result<Option<Status>, DeploymentError>;

    async fn resume(&self, _: &Runs<'_>) -> Result<(), DeploymentError> { Ok(()) }

    async fn stop(&self, runs: &Runs<'_>) -> Result<Option<Status>, DeploymentError>;

    async fn remove(&self) -> Result<(), DeploymentError>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Invocation {
    pub(crate) fn name(&self) -> String { format!("{RESOURCE_PREFIX}run.{}", self.attempt.simple()) }
}

async fn uninstall(manager: &ServiceManager, id: &ServiceId, program: Option<PathBuf>) -> Result<(), DeploymentError> {
    manager.uninstall(&id.name).await?;
    let left = iter::once(manager.log_path(id)).chain(program).map(|path| (path, Content::Absent));
    Ok(manager.machine.with_privilege(id.scope.into()).place(left).await.map(drop)?)
}

fn explained(output: Result<String, String>, reason: Option<String>) -> (Option<String>, Option<String>) {
    match output {
        Ok(output) => (Some(output), reason),
        Err(failure) => (None, Some(reason.into_iter().chain([format!("output unavailable ({failure})")]).join(". "))),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::containers::Command;
