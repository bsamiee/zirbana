use core::{iter, num::NonZero, time::Duration};
use std::path::{Path, PathBuf};
use std::{io, process};

use async_trait::async_trait;
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::signal::unix::SignalKind;
use zirbana::app::process::Lifecycle;
use zirbana::reference::{Address, ComputeTarget};
use zirbana_docker::containers::runs::{self, Stage};
use zirbana_docker::containers::{Container, State};
use zirbana_docker::{ContainerSpec, Docker, DockerError};
use zirbana_machine::{Machine, Privilege, files::Content};
use zirbana_service_manager::runs::{Dispatch, Exit, ExitCause, Outcome};
use zirbana_service_manager::supervision::{Manager, Restart, Scope, Start};
use zirbana_service_manager::{Control, LogItem, LogQuery, LogStart, ProcessState, Service, ServiceId, ServiceManager, ServiceStatus, Trigger, UnitResult};
use zirbana_terminal::{capture::Capture, process::ExitStatus};

use super::journal::Runs;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::host::docker::LocalEngine;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::Component;
use crate::host::paths::{EngineHome, Location, RESOURCE_PREFIX};
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::{services_on, settings_path};
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::invocations::{Invocation, Skip, Status, Stop, Withdrawal};
use crate::state::work::registration::{Daemon, Executable, Program, Registration};

// --- [VALUES] --------------------------------------------------------------------------

const OUTPUT_BYTES: NonZero<usize> = NonZero::new(32 * 1024).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait(?Send)]
pub(super) trait Execution {
    async fn retain(&self, _: &Runs<'_>) -> Result<Option<Status>, DeploymentError> { Ok(None) }
    async fn start(&self, runs: &Runs<'_>) -> Result<Option<Status>, DeploymentError>;
    async fn observe(&self) -> Result<Option<Status>, DeploymentError>;
    async fn resume(&self, _: &Runs<'_>) -> Result<(), DeploymentError> { Ok(()) }
    async fn stop(&self, runs: &Runs<'_>) -> Result<Option<Status>, DeploymentError>;
    async fn remove(&self) -> Result<(), DeploymentError>;
}

#[derive(Clone, Copy)]
pub(super) struct Hosts<'run> {
    pub(super) context: &'run Context<'run>,
    pub(super) state: &'run Snapshot,
}

impl<'run> Hosts<'run> {
    pub(super) fn availability(&self, registration: &Registration) -> Availability { registration.target.as_ref().map_or(Availability::Active, |on| self.state.target(on).availability) }
    pub(super) fn waits(&self, registration: &Registration) -> bool { !self.availability(registration).accepts_work() && !self.is_gone(registration) }

    pub(super) fn is_gone(&self, registration: &Registration) -> bool {
        registration.target.as_ref().and_then(ComputeTarget::try_as_machine_ref).is_some_and(|machine| !self.state.hosts.contains_key(machine))
    }

    pub(super) async fn execution<'held>(&'held self, invocation: &'held Invocation) -> Result<Box<dyn Execution + 'held>, DeploymentError> {
        let machine = self.machine(invocation.registration.target.as_ref()).await?;
        let manager = if machine.is_local() { self.context.home().services() } else { services_on(machine).await? };
        match &invocation.registration.executable {
            Executable::Container(spec) => Ok(Box::new(ContainerExecution { hosts: self, invocation, spec, manager })),
            Executable::Daemon(daemon) => Ok(Box::new(DaemonExecution { invocation, daemon, manager })),
        }
    }

    pub(super) async fn retained(&self, workload: &Address, registration: &Registration) -> Result<Registration, DeploymentError> {
        let Executable::Daemon(deref!(Daemon { service, program: Program::Uploaded })) = &registration.executable else { return Ok(registration.clone()) };
        let (source, machine) = (Path::new(&service.program), self.machine(registration.target.as_ref()).await?);
        let digest = machine.with_privilege(service.id.scope.into()).contents::<[u8; 32]>([source]).await?.remove(source).ok_or_else(|| refused(workload, "its uploaded program is missing"))?;
        let daemon = Daemon { service: service.clone(), program: Program::Retained(digest) };
        Ok(Registration { executable: Executable::Daemon(Box::new(daemon)), ..registration.clone() })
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

// --- [CONTAINERS]

#[derive(Serialize, Deserialize)]
pub(crate) struct Command {
    run: runs::Run,
    socket: PathBuf,
    limit: Option<Duration>,
}

impl Duty for Command {
    const NAME: &'static str = "command";

    async fn perform(self, _: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        let docker = Docker::connect(zirbana_docker::Host::socket(&self.socket))?.with_request_timeout(Lifecycle::START_TIMEOUT.into());
        Ok(self.run.supervise(&docker, self.limit, OUTPUT_BYTES).await?)
    }
}

struct ContainerExecution<'held> {
    hosts: &'held Hosts<'held>,
    invocation: &'held Invocation,
    spec: &'held ContainerSpec,
    manager: ServiceManager,
}

impl ContainerExecution<'_> {
    fn unit(&self) -> ServiceId { ServiceId::new(self.invocation.name(), Scope::System) }
    fn privilege(&self) -> Privilege { self.hosts.context.home().scope().into() }
    fn recorded(&self, container: String) -> runs::Run { runs::Run { folder: self.hosts.context.home().path(Location::Workloads).join(self.invocation.attempt.simple().to_string()), container } }

    fn created(&self) -> Result<runs::Run, DeploymentError> {
        let container = self.invocation.container.clone().ok_or_else(|| refused(&self.invocation.run.workload, "has no recorded command container"))?;
        Ok(self.recorded(container))
    }

    async fn read(&self, run: &runs::Run, stage: Stage) -> Result<Option<Status>, DeploymentError> {
        let machine = &self.manager.machine;
        let withdrawn =
            if let Status::Stopping { reason: Stop::Withdrawn(withdrawal), .. } = self.invocation.run.status { Some(Status::Skipped { reason: Skip::Withdrawn(withdrawal) }) } else { None };
        let unstarted = |reason: String| Status::Exited { ended: Timestamp::now(), exit: None, output: Some(String::new()), reason: Some(reason) };
        Ok(Some(match stage {
            Stage::Absent | Stage::Ready | Stage::Started => {
                let is_supervised = if machine.is_local() { run.is_supervised().await? } else { self.invocation.unit(&self.manager, &self.unit()).await?.needs_stop() };
                if !is_supervised {
                    return Ok(None);
                }
                let container = self.hosts.docker(machine).await?.container(&run.container).await?.filter(Container::is_active);
                container.map_or_else(|| self.invocation.run.status.clone(), |container| self.invocation.running(container.started, None))
            }
            Stage::Withdrawn => withdrawn.unwrap_or(Status::Skipped { reason: Skip::Withdrawn(Withdrawal::Removed) }),
            Stage::Ended(Outcome::Exited { exit, at, output }) => {
                let (output, reason) = explained(output, None);
                Status::Exited { ended: at, exit: Some(exit), output, reason }
            }
            Stage::Ended(Outcome::Refused(reason)) => unstarted(reason),
            Stage::Ended(Outcome::Retired) => withdrawn.unwrap_or_else(|| unstarted("it did not start in time, and its container was removed".to_owned())),
            Stage::Ended(Outcome::Unknown) => Status::Unknown { reason: "Docker no longer holds the command's exit status".to_owned(), output: None },
        }))
    }

    async fn work(&self, docker: &Docker, run: runs::Run, sending: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let socket = docker.host().local_socket().unwrap_or_else(|| docker.host().engine_socket()).to_owned();
        let command = Command { run, socket, limit: self.invocation.registration.timeout.map(Into::into) };
        if !self.manager.machine.is_local() {
            let id = self.unit();
            let settings = settings_path(&self.hosts.context.project, &id.name);
            let unit = command.unit((id, settings), &engine_path(EngineHome::System))?;
            let unit = Service { start: Some(Start::Manual), trigger: Trigger::Continuous { restart: Restart::OnFailure, .. }, ..unit };
            self.manager.install(&unit).await?;
            return self.manager.control_with(&unit.id, Control::Start, sending).await;
        }
        let mut worker = self.hosts.context.host.engine.detached(&serde_json::to_vec(&command)?)?;
        worker.args(Command::arguments(Path::new("/dev/stdin")));
        sending().await?;
        let mut child = worker.spawn()?;
        drop(tokio::spawn(async move {
            let ended = child.wait().await;
            if !ended.as_ref().is_ok_and(process::ExitStatus::success) {
                tracing::warn!(?ended, "the worker of a local command did not end well");
            }
        }));
        Ok(())
    }
}

#[async_trait(?Send)]
impl Execution for ContainerExecution<'_> {
    async fn start(&self, runs: &Runs<'_>) -> Result<Option<Status>, DeploymentError> {
        let (machine, project, name) = (&self.manager.machine, &self.hosts.context.project, self.invocation.name());
        let docker = if machine.is_local() { Box::pin(self.hosts.engine()?.start(self.hosts.context.run, None)).await?.0 } else { self.hosts.docker(machine).await? };
        let recorded = self.invocation.container.as_ref();
        let held = docker.container(recorded.unwrap_or(&name)).await?;
        let is_own = held.iter().all(|held| held.state == State::Created && project.owns_invocation(held.labels(), &name));
        is_own.ok_or_else(|| refused(&runs.workload, "its command name is occupied by another or previously started container"))?;
        let container = match (recorded, held) {
            (Some(_), Some(held)) => held.id,
            (Some(_), None) => return Ok(Some(Status::Unknown { reason: "its prepared command container is no longer present".to_owned(), output: None })),
            (None, held) => {
                if let Some(held) = held {
                    runs.admit().await?;
                    docker.remove_stopped(&held.id).await?;
                }
                let spec = self.spec.clone().invocation(project, name, [Component::try_from(&runs.workload)?.label()]);
                runs.admit().await?;
                let container = docker.project(project, NonZero::<usize>::MIN).create(&spec).await?;
                runs.revise(|timeline| timeline.runs.get_mut(&self.invocation.run.id).map(|invocation| invocation.container.replace(container.clone()))).await?;
                container
            }
        };
        let prepared = self.recorded(container);
        runs.admit().await?;
        prepared.prepare(machine, self.privilege(), Dispatch::Start).await?;
        self.work(&docker, prepared, async || runs.send(self.invocation.run.id).await).await.map(|()| None)
    }

    async fn observe(&self) -> Result<Option<Status>, DeploymentError> {
        let run = self.created()?;
        self.read(&run, run.stage(&self.manager.machine, self.privilege()).await?).await
    }

    async fn resume(&self, runs: &Runs<'_>) -> Result<(), DeploymentError> {
        let (run, machine) = (self.created()?, &self.manager.machine);
        runs.admit().await?;
        match run.prepare(machine, self.privilege(), Dispatch::Retire).await? {
            Stage::Ended(_) | Stage::Withdrawn => Ok(()),
            Stage::Absent | Stage::Ready | Stage::Started => self.work(&self.hosts.docker(machine).await?, run, async || runs.admit().await).await,
        }
    }

    async fn stop(&self, runs: &Runs<'_>) -> Result<Option<Status>, DeploymentError> {
        let (run, machine) = (self.created()?, &self.manager.machine);
        runs.admit().await?;
        let observed = self.read(&run, run.withdraw(machine, self.privilege()).await?).await?;
        if observed.as_ref().is_some_and(Status::is_pending) {
            runs.admit().await?;
            self.hosts.docker(machine).await?.stop(&run.container).await?;
        }
        Ok(observed)
    }

    async fn remove(&self) -> Result<(), DeploymentError> {
        let (machine, name) = (&self.manager.machine, self.invocation.name());
        if !machine.is_local() {
            uninstall(&self.manager, &self.unit(), None).await?;
        }
        let docker = self.hosts.docker(machine).await?;
        match self.invocation.container.clone() {
            Some(container) => {
                docker.remove_stopped(&container).await?;
                Ok(self.recorded(container).remove(machine, self.privilege()).await?)
            }
            None => match docker.container(&name).await? {
                Some(held) if self.hosts.context.project.owns_invocation(held.labels(), &name) => Ok(docker.remove_stopped(&held.id).await?),
                Some(_) | None => Ok(()),
            },
        }
    }
}

// --- [DAEMONS]

struct DaemonExecution<'held> {
    invocation: &'held Invocation,
    daemon: &'held Daemon,
    manager: ServiceManager,
}

impl DaemonExecution<'_> {
    fn id(&self) -> ServiceId { ServiceId::new(self.invocation.name(), self.daemon.service.id.scope) }

    fn program(&self) -> Option<(PathBuf, [u8; 32])> {
        let ServiceId { name, scope } = self.id();
        match self.daemon.program {
            Program::Retained(digest) => Some((self.manager.folders(scope).programs.join(format!("{name}.bin")), digest)),
            Program::Installed | Program::Uploaded => None,
        }
    }

    async fn is_intact(&self) -> Result<bool, DeploymentError> {
        let Some((path, digest)) = self.program() else { return Ok(true) };
        Ok(self.manager.machine.with_privilege(self.daemon.service.id.scope.into()).contents::<[u8; 32]>([&path]).await?.get(&path) == Some(&digest))
    }

    async fn read(&self, recorded: &Status, status: ServiceStatus) -> Status {
        let limit = self.invocation.registration.timeout;
        let ended = match status.process {
            ProcessState::Ended(ended) => Some(ended),
            ProcessState::NotLoaded if !status.is_active() => None,
            ProcessState::NotLoaded | ProcessState::Running { .. } => return self.invocation.running(status.since, limit),
        };
        let exit = ended.map(|ended| {
            let is_alarmed = self.manager.manager == Manager::Launchd && limit.is_some() && ended == ExitStatus::Signalled(SignalKind::alarm().as_raw_value());
            let is_overdue = is_alarmed || status.result == Some(UnitResult::Timeout) || matches!(recorded, Status::Stopping { reason: Stop::Timeout, .. });
            let reported = status.result.filter(|result| *result != UnitResult::Success).map(|result| ExitCause::Runtime(result.to_string()));
            let status = match ended {
                ExitStatus::Exited(code) => code,
                ExitStatus::Signalled(signal) => 128 + signal.cast_unsigned(),
            };
            Exit { status, cause: if is_overdue { Some(ExitCause::TimeLimit) } else { reported } }
        });
        let (has_ended, lost) = match recorded {
            _ if exit.is_some() => (true, None),
            Status::Stopping { began: Some(_), reason } => (true, Some(format!("the engine stopped it ({reason}), and the machine kept no exit status"))),
            Status::Queued | Status::Starting { .. } | Status::Stopping { began: None, .. } => (false, Some("the machine could not confirm whether the command started".to_owned())),
            Status::Running { .. } | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => (false, Some("the machine no longer holds its exit status".to_owned())),
        };
        let (output, reason) = explained(output(&self.manager, &self.id()).await, lost);
        if has_ended { Status::Exited { ended: status.exited_at.unwrap_or_else(Timestamp::now), exit, output, reason } } else { Status::Unknown { reason: reason.unwrap_or_default(), output } }
    }
}

#[async_trait(?Send)]
impl Execution for DaemonExecution<'_> {
    async fn retain(&self, runs: &Runs<'_>) -> Result<Option<Status>, DeploymentError> {
        let Some((path, _)) = self.program() else { return Ok(None) };
        let is_intact = self.is_intact().await? || {
            runs.admit().await?;
            let program = Content::Copy(PathBuf::from(&self.daemon.service.program));
            self.manager.machine.with_privilege(self.daemon.service.id.scope.into()).place([(path, program)]).await?;
            self.is_intact().await?
        };
        Ok((!is_intact).then(|| Status::Unknown { reason: "its queued program is no longer available".to_owned(), output: None }))
    }

    async fn start(&self, runs: &Runs<'_>) -> Result<Option<Status>, DeploymentError> {
        let service = self.daemon.invocation(self.invocation.name(), self.invocation.registration.timeout);
        let retained = self.program().map(|(path, _)| path.into_os_string().into_string());
        let retained = retained.transpose().map_err(|path| io::Error::new(io::ErrorKind::InvalidFilename, path.display().to_string()))?;
        let service = Service { program: retained.unwrap_or_else(|| service.program.clone()), ..service };
        runs.admit().await?;
        self.manager.install(&service).await?;
        let starting = self.manager.control_with(&service.id, Control::Start, async || {
            self.is_intact().await?.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("queued program for {} is missing or changed", service.id)))?;
            runs.send(self.invocation.run.id).await
        });
        starting.await.map(|()| None)
    }

    async fn observe(&self) -> Result<Option<Status>, DeploymentError> {
        let status = self.invocation.unit(&self.manager, &self.id()).await?;
        Ok(Some(self.read(&self.invocation.run.status, status).await))
    }

    async fn stop(&self, runs: &Runs<'_>) -> Result<Option<Status>, DeploymentError> {
        let observed = self.observe().await?;
        let Some(pending) = observed.as_ref().filter(|status| status.is_pending()) else { return Ok(observed) };
        runs.admit().await?;
        let stopped = self.manager.stop(&self.id()).await?;
        Ok(Some(self.read(pending, stopped).await))
    }

    async fn remove(&self) -> Result<(), DeploymentError> { uninstall(&self.manager, &self.id(), self.program().map(|(path, _)| path)).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Invocation {
    pub(crate) fn name(&self) -> String { format!("{RESOURCE_PREFIX}run.{}", self.attempt.simple()) }

    async fn unit(&self, manager: &ServiceManager, id: &ServiceId) -> Result<ServiceStatus, DeploymentError> {
        manager.status(id).await?.ok_or_else(|| refused(&self.run.workload, "its service manager is offline"))
    }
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

async fn output(manager: &ServiceManager, id: &ServiceId) -> Result<String, String> {
    const LINES: usize = 1_000;
    let reading = async {
        let query = LogQuery { source: id.clone().into(), start: LogStart::Last(LINES), .. };
        let captured = manager.logs(&query).await?.map_err(DeploymentError::from).try_fold(Capture::new(OUTPUT_BYTES), async |mut captured, item| match item {
            LogItem::Entry(entry) => {
                captured.push(entry.message.as_bytes());
                captured.push(b"\n");
                Ok(captured)
            }
            LogItem::Unreadable { error, .. } => Err(error.into()),
            LogItem::Gap => Ok(captured),
        });
        Ok::<_, DeploymentError>(String::from_utf8_lossy_owned(captured.await?.finish().into()))
    };
    reading.await.map_err(|unread| unread.to_string())
}
