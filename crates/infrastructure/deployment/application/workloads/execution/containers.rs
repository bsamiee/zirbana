use core::num::NonZero;
use core::time::Duration;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana::app::process::Ready;
use zirbana_docker::containers::runs::{self, Stage};
use zirbana_docker::containers::{Container, State};
use zirbana_docker::{ContainerSpec, Docker};
use zirbana_machine::{Machine, Privilege};
use zirbana_service_manager::runs::{Dispatch, ExitCause, Outcome};
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Activation, Control, Service, ServiceId, Trigger};

use super::super::journal::Runs;
use super::{Execution, Hosts, OUTPUT_BYTES, explained, uninstall};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::Component;
use crate::host::paths::{EngineHome, Location};
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::{services_on, settings_path};
use crate::state::invocations::{Invocation, Skip, Status, Withdrawal};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPERVISION]

#[derive(Serialize, Deserialize)]
pub(crate) struct Command {
    run: runs::Run,
    socket: PathBuf,
    limit: Option<Duration>,
}

impl Duty for Command {
    const NAME: &'static str = "command";

    async fn perform(self, _: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        let docker = Docker::connect(zirbana_docker::Host::socket(&self.socket))?.with_request_timeout(Ready::within().into());
        Ok(self.run.supervise(&docker, self.limit, OUTPUT_BYTES).await?)
    }
}

// --- [EXECUTIONS]

pub(super) struct ContainerExecution<'held> {
    pub(super) hosts: &'held Hosts<'held>,
    pub(super) invocation: &'held Invocation,
    pub(super) spec: &'held ContainerSpec,
}

impl ContainerExecution<'_> {
    async fn machine(&self) -> Result<Machine, DeploymentError> { self.hosts.machine(self.invocation.registration.target.as_ref()).await }

    fn privilege(&self) -> Privilege { self.hosts.context.home().scope().into() }

    fn recorded(&self, container: String) -> runs::Run { runs::Run { folder: self.hosts.context.home().path(Location::Workloads).join(self.invocation.attempt.simple().to_string()), container } }

    fn created(&self) -> Result<runs::Run, DeploymentError> {
        let container = self.invocation.container.clone().ok_or_else(|| refused(&self.invocation.run.workload, "has no recorded command container"))?;
        Ok(self.recorded(container))
    }

    // --- [OUTCOMES]

    fn status(&self, stage: Stage) -> Option<Status> {
        let unstarted = |reason: String| Status::Exited { ended: Timestamp::now(), code: None, signal: None, timed_out: false, output: Some(String::new()), reason: Some(reason) };
        match stage {
            Stage::Absent | Stage::Ready | Stage::Started => None,
            Stage::Withdrawn => Some(self.invocation.withdrawn().unwrap_or(Status::Skipped { reason: Skip::Withdrawn(Withdrawal::Removed) })),
            Stage::Ended(Outcome::Exited { exit, at, output }) => {
                let timed_out = exit.cause == Some(ExitCause::TimeLimit);
                let (output, reason) = explained(output, exit.cause.filter(|_| !timed_out).map(|cause| cause.to_string()));
                Some(Status::Exited { ended: at, code: Some(exit.status), signal: None, timed_out, output, reason })
            }
            Stage::Ended(Outcome::Refused(reason)) => Some(unstarted(reason)),
            Stage::Ended(Outcome::Retired) => Some(self.invocation.withdrawn().unwrap_or_else(|| unstarted("it did not start in time, and its container was removed".to_owned()))),
            Stage::Ended(Outcome::Unknown) => Some(Status::Unknown { reason: "Docker no longer holds the command's exit status".to_owned(), output: None }),
        }
    }

    async fn observed(&self, machine: &Machine, run: &runs::Run, stage: Stage) -> Result<Option<Status>, DeploymentError> {
        let ended = self.status(stage);
        if ended.is_some() {
            return Ok(ended);
        }
        let is_supervised = match machine.client() {
            None => run.is_supervised().await?,
            Some(_) => {
                let unit = services_on(machine.clone()).await?.status(&ServiceId::new(self.invocation.name(), Scope::System)).await?;
                unit.ok_or_else(|| refused(&self.invocation.run.workload, "its service manager is offline"))?.needs_stop()
            }
        };
        if !is_supervised {
            return Ok(None);
        }
        let container = self.hosts.docker(machine).await?.container(&run.container).await?.filter(Container::is_active);
        Ok(Some(container.map_or_else(|| self.invocation.run.status.clone(), |container| self.invocation.running(container.started, None))))
    }

    // --- [STARTUP]

    async fn create(&self, docker: &Docker, runs: &Runs<'_>) -> Result<Result<String, Status>, DeploymentError> {
        let (project, name) = (&self.hosts.context.project, self.invocation.name());
        let occupied = || refused(&runs.workload, "its command name is occupied by another or previously started container");
        let is_own = |held: &Container| held.state == State::Created && project.owns_invocation(held.labels(), &name);
        if let Some(recorded) = &self.invocation.container {
            return match docker.container(recorded).await? {
                Some(held) if is_own(&held) => Ok(Ok(held.id)),
                Some(_) => Err(occupied()),
                None => Ok(Err(Status::Unknown { reason: "its prepared command container is no longer present".to_owned(), output: None })),
            };
        }
        if let Some(held) = docker.container(&name).await? {
            is_own(&held).ok_or_else(occupied)?;
            runs.admit().await?;
            docker.remove_stopped(&held.id).await?;
        }
        let spec = self.spec.clone().invocation(project, name, [Component::try_from(&runs.workload)?.label()]);
        runs.admit().await?;
        let container = docker.project(project, NonZero::<usize>::MIN).create(&spec).await?;
        runs.revise(|timeline| timeline.runs.get_mut(&self.invocation.run.id).map(|invocation| invocation.container.replace(container.clone()))).await?;
        Ok(Ok(container))
    }

    async fn work(&self, machine: Machine, docker: &Docker, run: runs::Run, sending: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let socket = docker.host().local_socket().unwrap_or_else(|| docker.host().engine_socket()).to_owned();
        let command = Command { run, socket, limit: self.invocation.registration.timeout.map(Into::into) };
        if machine.client().is_some() {
            let name = self.invocation.name();
            let settings = settings_path(&self.hosts.context.project, &name);
            let unit = command.unit((ServiceId::new(name, Scope::System), settings), &engine_path(EngineHome::System))?;
            let unit = Service { start: Activation::OnRequest, trigger: Trigger::Continuous { restart: Restart::OnFailure, .. }, ..unit };
            let manager = services_on(machine).await?;
            manager.install(&unit).await?;
            return manager.control_with(&unit.id, Control::Start, sending).await;
        }
        let mut worker = self.hosts.context.host.engine.detached(&serde_json::to_vec(&command)?)?;
        worker.args(Command::arguments(Path::new("/dev/stdin")));
        sending().await?;
        let mut child = worker.spawn()?;
        drop(tokio::spawn(async move {
            let ended = child.wait().await;
            if !ended.as_ref().is_ok_and(ExitStatus::success) {
                tracing::warn!(?ended, "the worker of a local command did not end well");
            }
        }));
        Ok(())
    }
}

#[async_trait(?Send)]
impl Execution for ContainerExecution<'_> {
    async fn start(&self, runs: &Runs<'_>) -> Result<Option<Status>, DeploymentError> {
        let machine = self.machine().await?;
        let docker = match machine.client() {
            None => Box::pin(self.hosts.engine()?.start(self.hosts.context.run, None)).await?.0,
            Some(_) => self.hosts.docker(&machine).await?,
        };
        let container = match self.create(&docker, runs).await? {
            Ok(container) => container,
            Err(lost) => return Ok(Some(lost)),
        };
        let prepared = self.recorded(container);
        runs.admit().await?;
        prepared.prepare(&machine, self.privilege(), Dispatch::Start).await?;
        let sending = async || {
            runs.revise(|timeline| timeline.record(self.invocation.run.id, Status::Starting { sent: Timestamp::now() })).await?;
            runs.admit().await
        };
        self.work(machine, &docker, prepared, sending).await.map(|()| None)
    }

    async fn observe(&self) -> Result<Option<Status>, DeploymentError> {
        let (machine, run) = (self.machine().await?, self.created()?);
        let stage = run.stage(&machine, self.privilege()).await?;
        self.observed(&machine, &run, stage).await
    }

    async fn resume(&self, runs: &Runs<'_>) -> Result<(), DeploymentError> {
        let (machine, run) = (self.machine().await?, self.created()?);
        runs.admit().await?;
        match run.prepare(&machine, self.privilege(), Dispatch::Retire).await? {
            Stage::Ended(_) | Stage::Withdrawn => Ok(()),
            Stage::Absent | Stage::Ready | Stage::Started => {
                let docker = self.hosts.docker(&machine).await?;
                self.work(machine, &docker, run, async || runs.admit().await).await
            }
        }
    }

    async fn stop(&self, runs: &Runs<'_>) -> Result<Option<Status>, DeploymentError> {
        let (machine, run) = (self.machine().await?, self.created()?);
        runs.admit().await?;
        let stage = run.withdraw(&machine, self.privilege()).await?;
        let observed = self.observed(&machine, &run, stage).await?;
        if observed.as_ref().is_some_and(Status::is_pending) {
            runs.admit().await?;
            self.hosts.docker(&machine).await?.stop(&run.container).await?;
        }
        Ok(observed)
    }

    async fn remove(&self) -> Result<(), DeploymentError> {
        let (machine, name) = (self.machine().await?, self.invocation.name());
        if machine.client().is_some() {
            uninstall(&services_on(machine.clone()).await?, &ServiceId::new(name.clone(), Scope::System), None).await?;
        }
        let docker = self.hosts.docker(&machine).await?;
        match self.invocation.container.clone() {
            Some(container) => {
                docker.remove_stopped(&container).await?;
                Ok(self.recorded(container).remove(&machine, self.privilege()).await?)
            }
            None => match docker.container(&name).await? {
                Some(held) if self.hosts.context.project.owns_invocation(held.labels(), &name) => Ok(docker.remove_stopped(&held.id).await?),
                Some(_) | None => Ok(()),
            },
        }
    }
}
