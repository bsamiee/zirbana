use core::ops::ControlFlow;
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures::TryStreamExt;
use jiff::Timestamp;
use tokio::signal::unix::SignalKind;
use zirbana::reference::Address;
use zirbana_machine::files::Content;
use zirbana_service_manager::supervision::Manager;
use zirbana_service_manager::{Control, LogItem, LogQuery, LogStart, ProcessState, Service, ServiceId, ServiceManager, ServiceStatus, UnitResult};
use zirbana_terminal::{capture::Capture, process::ExitStatus};

use super::super::journal::Runs;
use super::super::timeline::Observed;
use super::{Execution, Hosts, OUTPUT_BYTES, explained, install, uninstall};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::state::invocations::{Invocation, Status};
use crate::state::work::registration::{Daemon, Executable, Program, Registration};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct DaemonExecution<'held> {
    pub(super) hosts: &'held Hosts<'held>,
    pub(super) invocation: &'held Invocation,
    pub(super) daemon: &'held Daemon,
}

impl DaemonExecution<'_> {
    async fn services(&self) -> Result<ServiceManager, DeploymentError> { self.hosts.services(self.invocation.registration.target.as_ref()).await }

    fn id(&self) -> ServiceId { ServiceId::new(self.invocation.name(), self.daemon.service.id.scope) }

    // --- [PROGRAM]

    fn program(&self, manager: &ServiceManager) -> Option<(PathBuf, [u8; 32])> {
        let ServiceId { name, scope } = self.id();
        match self.daemon.program {
            Program::Retained(digest) => Some((manager.folders(scope).programs.join(format!("{name}.bin")), digest)),
            Program::Installed | Program::Uploaded => None,
        }
    }

    async fn is_intact(&self, manager: &ServiceManager) -> Result<Option<bool>, DeploymentError> {
        let Some((path, digest)) = self.program(manager) else { return Ok(Some(true)) };
        let mut found = manager.machine.with_privilege(self.daemon.service.id.scope.into()).contents::<[u8; 32]>([path.as_path()]).await?;
        Ok(found.remove(&path).map(|found| found == digest))
    }

    // --- [OUTCOMES]

    async fn observed(&self, manager: &ServiceManager) -> Result<Observed, DeploymentError> {
        let id = self.id();
        let status = manager.status(&id).await?.ok_or_else(|| refused(&self.invocation.run.workload, "its service manager is offline"))?;
        Ok(match status.process {
            ProcessState::Running { .. } => Observed::Running(status.since),
            ProcessState::NotLoaded if status.is_active() => Observed::Running(status.since),
            ProcessState::NotLoaded => Observed::Ended(self.forgotten(output(manager, &id).await)),
            ProcessState::Ended(exit) => Observed::Ended(self.exited(manager.manager, exit, status, output(manager, &id).await)),
        })
    }

    fn exited(&self, manager: Manager, exit: ExitStatus, status: ServiceStatus, output: Result<String, String>) -> Status {
        let (code, signal) = match exit {
            ExitStatus::Exited(code) => (Some(code), None),
            ExitStatus::Signalled(signal) => (None, Some(signal)),
        };
        let is_alarmed = manager == Manager::Launchd && self.invocation.registration.timeout.is_some() && signal == Some(SignalKind::alarm().as_raw_value());
        let timed_out = self.invocation.is_overdue() || status.result == Some(UnitResult::Timeout) || is_alarmed;
        let (output, reason) = explained(output, status.result.filter(|result| *result != UnitResult::Success).map(|result| result.to_string()));
        Status::Exited { ended: status.exited_at.unwrap_or_else(Timestamp::now), code, signal, timed_out, output, reason }
    }

    fn stopped(&self, output: Result<String, String>) -> Status {
        let (output, reason) = explained(output, Some("the engine stopped it, and the machine kept no exit status".to_owned()));
        Status::Exited { ended: Timestamp::now(), code: None, signal: None, timed_out: self.invocation.is_overdue(), output, reason }
    }

    fn forgotten(&self, output: Result<String, String>) -> Status {
        let lost = match self.invocation.run.status {
            Status::Stopping { began: Some(_), .. } => return self.stopped(output),
            Status::Queued | Status::Starting { .. } | Status::Stopping { began: None, .. } => "the machine could not confirm whether the command started",
            Status::Running { .. } | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => "the machine no longer holds its exit status",
        };
        let (output, reason) = explained(output, Some(lost.to_owned()));
        Status::Unknown { reason: reason.unwrap_or_default(), output }
    }
}

#[async_trait(?Send)]
impl Execution for DaemonExecution<'_> {
    async fn retain(&self, runs: &Runs<'_>) -> Result<ControlFlow<Status>, DeploymentError> {
        let Program::Retained(_) = self.daemon.program else { return Ok(ControlFlow::Continue(())) };
        let manager = self.services().await?;
        let is_intact = match (self.is_intact(&manager).await?, self.program(&manager)) {
            (None, Some((path, _))) => {
                runs.admit().await?;
                manager.machine.with_privilege(self.daemon.service.id.scope.into()).place([(path, Content::Copy(PathBuf::from(&self.daemon.service.program)))]).await?;
                self.is_intact(&manager).await?
            }
            (found, _) => found,
        };
        Ok(match is_intact {
            Some(true) => ControlFlow::Continue(()),
            Some(false) | None => ControlFlow::Break(Status::Unknown { reason: "its queued program is no longer available".to_owned(), output: None }),
        })
    }

    async fn start(&self, _: &Run, runs: &Runs<'_>) -> Result<ControlFlow<Status>, DeploymentError> {
        let manager = self.services().await?;
        let service = self.daemon.invocation(self.invocation.name(), self.invocation.registration.timeout);
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, format!("program path for {} is not UTF-8 text", service.id));
        let program = self.program(&manager).map(|(path, _)| path.into_os_string().into_string().map_err(|_| invalid())).transpose()?;
        let service = Service { program: program.unwrap_or_else(|| service.program.clone()), ..service };
        runs.admit().await?;
        install(&manager, &service).await?;
        let starting = manager.control_with(&service.id, Control::Start, async || {
            let is_intact = self.is_intact(&manager).await? == Some(true);
            is_intact.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("queued program for {} is missing or changed", service.id)))?;
            runs.revise(|timeline| timeline.record(self.invocation.run.id, Status::Starting { sent: Timestamp::now() })).await?;
            runs.admit().await
        });
        starting.await.map(ControlFlow::Continue)
    }

    async fn observe(&self) -> Result<Observed, DeploymentError> { self.observed(&self.services().await?).await }

    async fn stop(&self, runs: &Runs<'_>) -> Result<Observed, DeploymentError> {
        let (manager, id) = (self.services().await?, self.id());
        let observed = self.observed(&manager).await?;
        let Observed::Running(_) = observed else { return Ok(observed) };
        runs.admit().await?;
        let status = manager.stop(&id).await?;
        Ok(match status.process {
            ProcessState::Running { .. } => Observed::Running(status.since),
            ProcessState::NotLoaded => Observed::Ended(self.stopped(output(&manager, &id).await)),
            ProcessState::Ended(exit) => Observed::Ended(self.exited(manager.manager, exit, status, output(&manager, &id).await)),
        })
    }

    async fn remove(&self) -> Result<(), DeploymentError> {
        let manager = self.services().await?;
        uninstall(&manager, &self.id()).await?;
        match self.program(&manager) {
            Some((path, _)) => Ok(manager.machine.with_privilege(self.daemon.service.id.scope.into()).place([(path, Content::Absent)]).await.map(drop)?),
            None => Ok(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Hosts<'_> {
    pub(in crate::application::workloads) async fn retained(&self, workload: &Address, registration: &Registration) -> Result<Registration, DeploymentError> {
        let Executable::Daemon(daemon) = &registration.executable else { return Ok(registration.clone()) };
        let Program::Uploaded = daemon.program else { return Ok(registration.clone()) };
        let (source, machine) = (Path::new(&daemon.service.program), self.machine(registration.target.as_ref()).await?);
        let digest = machine.with_privilege(daemon.service.id.scope.into()).contents::<[u8; 32]>([source]).await?.remove(source).ok_or_else(|| refused(workload, "its uploaded program is missing"))?;
        let daemon = Daemon { service: daemon.service.clone(), program: Program::Retained(digest) };
        Ok(Registration { executable: Executable::Daemon(Box::new(daemon)), ..registration.clone() })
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
    reading.await.map_err(|unread| Report::new(unread).to_string())
}
