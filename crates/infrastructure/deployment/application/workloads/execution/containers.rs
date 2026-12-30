use core::ops::ControlFlow;
use core::time::Duration;
use std::io::Seek;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::process;
use zirbana::app::process::Ready;
use zirbana_docker::containers::runs::{self, Stage};
use zirbana_docker::containers::supervision::{Dispatch, Outcome};
use zirbana_docker::containers::{Container, State};
use zirbana_docker::{ContainerSpec, Docker};
use zirbana_machine::{Machine, Privilege};
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Activation, Control, Service, ServiceId, ServiceManager, Trigger};

use super::super::journal::Runs;
use super::super::timeline::Observed;
use super::{Execution, Hosts, OUTPUT_BYTES, explained, install, supervisor, uninstall};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::Component;
use crate::host::paths::{EngineHome, Location};
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::settings_path;
use crate::state::invocations::{Invocation, Skip, Status};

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

enum Worker {
    Process(process::Command),
    Unit(ServiceManager, ServiceId),
}

impl Worker {
    async fn start(self, sending: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        match self {
            Self::Unit(manager, id) => manager.control_with(&id, Control::Start, sending).await,
            Self::Process(mut command) => {
                sending().await?;
                let mut child = command.spawn()?;
                let worker = child.id();
                drop(tokio::spawn(async move {
                    match child.wait().await {
                        Ok(status) if status.success() => (),
                        Ok(status) => tracing::warn!(?worker, %status, "local workload worker exited unsuccessfully"),
                        Err(error) => tracing::warn!(?worker, %error, "could not reap the local workload worker"),
                    }
                }));
                Ok(())
            }
        }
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

    fn home(&self) -> EngineHome<'_> { self.invocation.registration.target.as_ref().map_or(EngineHome::User(&self.hosts.host.home), |_| EngineHome::System) }

    fn privilege(&self) -> Privilege { self.home().scope().into() }

    fn recorded(&self, container: String) -> runs::Run { runs::Run { folder: self.home().path(Location::Workloads).join(self.invocation.attempt.simple().to_string()), container } }

    fn created(&self) -> Result<runs::Run, DeploymentError> {
        let container = self.invocation.container.clone().ok_or_else(|| refused(&self.invocation.run.workload, "has no recorded command container"))?;
        Ok(self.recorded(container))
    }

    // --- [OUTCOMES]

    fn status(&self, stage: Stage) -> Option<Status> {
        let unstarted = |reason: String| Status::Exited { ended: Timestamp::now(), code: None, signal: None, timed_out: false, output: Some(String::new()), reason: Some(reason) };
        match stage {
            Stage::Absent | Stage::Ready | Stage::Started => None,
            Stage::Withdrawn => Some(self.invocation.withdrawn().unwrap_or(Status::Skipped { reason: Skip::Removed })),
            Stage::Ended(Outcome::Exited { exit, at, timed_out, output }) => {
                let (output, reason) = explained(output, exit.cause.map(|cause| cause.to_string()));
                Some(Status::Exited { ended: at, code: Some(exit.status), signal: None, timed_out, output, reason })
            }
            Stage::Ended(Outcome::Refused { reason }) => Some(unstarted(reason)),
            Stage::Ended(Outcome::Retired) => Some(self.invocation.withdrawn().unwrap_or_else(|| unstarted("it did not start in time, and its container was removed".to_owned()))),
            Stage::Ended(Outcome::Missing) => Some(Status::Unknown { reason: "Docker no longer holds the command's exit status".to_owned(), output: None }),
        }
    }

    async fn observed(&self, machine: &Machine, run: &runs::Run, stage: Stage) -> Result<Observed, DeploymentError> {
        if let Some(status) = self.status(stage) {
            return Ok(Observed::Ended(status));
        }
        let is_supervised = match machine.client() {
            None => run.is_supervised().await?,
            Some(_) => {
                let unit = supervisor(machine.clone()).await?.status(&ServiceId::new(self.invocation.name(), Scope::System)).await?;
                unit.ok_or_else(|| refused(&self.invocation.run.workload, "its service manager is offline"))?.needs_stop()
            }
        };
        if !is_supervised {
            return Ok(Observed::Unsupervised);
        }
        let container = self.hosts.docker(machine).await?.container(&run.container).await?;
        Ok(container.filter(Container::is_active).map_or(Observed::Awaiting, |container| Observed::Running(container.started)))
    }

    // --- [STARTUP]

    async fn create(&self, docker: &Docker, runs: &Runs<'_>) -> Result<ControlFlow<Status, String>, DeploymentError> {
        let (project, name) = (self.hosts.project, self.invocation.name());
        let occupied = || refused(&runs.workload, "its command name is occupied by another or previously started container");
        let is_own = |held: &Container| held.state == State::Created && project.owns_invocation(held.labels(), &name);
        if let Some(recorded) = &self.invocation.container {
            return match docker.container(recorded).await? {
                Some(held) if is_own(&held) => Ok(ControlFlow::Continue(held.id)),
                Some(_) => Err(occupied()),
                None => Ok(ControlFlow::Break(Status::Unknown { reason: "its prepared command container is no longer present".to_owned(), output: None })),
            };
        }
        if let Some(held) = docker.container(&name).await? {
            is_own(&held).ok_or_else(occupied)?;
            runs.admit().await?;
            docker.remove_stopped(&held.id).await?;
        }
        let spec = ContainerSpec { project: project.clone(), ..self.spec.clone() }.invocation(name, [Component::try_from(&runs.workload)?.label()]);
        runs.admit().await?;
        let container = docker.create(&spec).await?;
        runs.revise(|timeline| timeline.created(self.invocation.run.id, container.clone())).await?;
        Ok(ControlFlow::Continue(container))
    }

    async fn worker(&self, machine: Machine, docker: &Docker, run: runs::Run) -> Result<Worker, DeploymentError> {
        let socket = docker.host().local_socket().unwrap_or_else(|| docker.host().engine_socket()).to_owned();
        let command = Command { run, socket, limit: self.invocation.registration.timeout.map(Into::into) };
        match machine.client() {
            None => {
                let mut settings = tempfile::tempfile()?;
                serde_json::to_writer(&settings, &command)?;
                settings.rewind()?;
                let mut worker = process::Command::new(&self.hosts.host.engine.path);
                worker.as_std_mut().setsid(true);
                worker.args(Command::arguments(Path::new("/dev/stdin"))).stdin(settings).stdout(Stdio::null()).stderr(Stdio::null());
                Ok(Worker::Process(worker))
            }
            Some(_) => {
                let name = self.invocation.name();
                let settings = settings_path(self.hosts.project, &name);
                let unit = command.unit((ServiceId::new(name, Scope::System), settings), &engine_path(EngineHome::System))?;
                let unit = Service { start: Activation::OnRequest, trigger: Trigger::Continuous { restart: Restart::OnFailure, .. }, ..unit };
                let manager = supervisor(machine).await?;
                install(&manager, &unit).await?;
                Ok(Worker::Unit(manager, unit.id))
            }
        }
    }
}

#[async_trait(?Send)]
impl Execution for ContainerExecution<'_> {
    async fn start(&self, run: &Run, runs: &Runs<'_>) -> Result<ControlFlow<Status>, DeploymentError> {
        let machine = self.machine().await?;
        let docker = match machine.client() {
            None => Box::pin(self.hosts.engine()?.start(run, None)).await?.0,
            Some(_) => self.hosts.docker(&machine).await?,
        };
        let container = match self.create(&docker, runs).await? {
            ControlFlow::Continue(container) => container,
            ControlFlow::Break(status) => return Ok(ControlFlow::Break(status)),
        };
        let prepared = self.recorded(container);
        runs.admit().await?;
        prepared.prepare(&machine, self.privilege(), Dispatch::Start).await?;
        let sending = async || {
            runs.revise(|timeline| timeline.record(self.invocation.run.id, Status::Starting { sent: Timestamp::now() })).await?;
            runs.admit().await
        };
        self.worker(machine, &docker, prepared).await?.start(sending).await.map(ControlFlow::Continue)
    }

    async fn outcome(&self) -> Result<Option<Status>, DeploymentError> { Ok(self.status(self.created()?.stage(&self.machine().await?, self.privilege()).await?)) }

    async fn observe(&self) -> Result<Observed, DeploymentError> {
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
                self.worker(machine, &docker, run).await?.start(async || runs.admit().await).await
            }
        }
    }

    async fn stop(&self, runs: &Runs<'_>) -> Result<Observed, DeploymentError> {
        let (machine, run) = (self.machine().await?, self.created()?);
        runs.admit().await?;
        let stage = run.withdraw(&machine, self.privilege()).await?;
        let observed = self.observed(&machine, &run, stage).await?;
        if let Observed::Running(_) = observed {
            runs.admit().await?;
            self.hosts.docker(&machine).await?.stop(&run.container).await?;
        }
        Ok(observed)
    }

    async fn remove(&self) -> Result<(), DeploymentError> {
        let (machine, name) = (self.machine().await?, self.invocation.name());
        if machine.client().is_some() {
            uninstall(&supervisor(machine.clone()).await?, &ServiceId::new(name.clone(), Scope::System)).await?;
        }
        let docker = self.hosts.docker(&machine).await?;
        match self.invocation.container.clone() {
            Some(container) => {
                docker.remove_stopped(&container).await?;
                Ok(self.recorded(container).remove(&machine, self.privilege()).await?)
            }
            None => match docker.container(&name).await? {
                Some(held) if self.hosts.project.owns_invocation(held.labels(), &name) => Ok(docker.remove_stopped(&held.id).await?),
                Some(_) | None => Ok(()),
            },
        }
    }
}
