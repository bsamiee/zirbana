use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use serde::{Deserialize, Serialize};
use tokio::task;
use uuid::Uuid;
use zirbana::app::process::Ready;
use zirbana_docker::containers::exec::Exit;
use zirbana_docker::containers::supervision::{Dispatch, Outcome};
use zirbana_docker::{Docker, DockerError, Host};
use zirbana_filesystem::replacement::{self, Content, Placement};
use zirbana_filesystem::{Lock, existing, replace};
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Scope;

use super::execution::captured_output;
use super::{OUTPUT_BYTES, Skip, Status};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const OUTCOME: &str = "outcome";
const READY: &str = "ready";
const REASON: &str = "reason";
const STARTED: &str = "started";
const WITHDRAWN: &str = "withdrawn";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Receipt {
    id: String,
    status: Status,
}

enum Ticket {
    Missing,
    Ready,
    Started,
    Completed(Status),
}

// --- [CONTROLLER]

#[derive(Serialize, Deserialize)]
pub(super) struct Attempt {
    folder: PathBuf,
    scope: Scope,
}

impl Attempt {
    pub(super) fn new(home: EngineHome<'_>, attempt: Uuid) -> Self { Self { folder: home.path(Location::Directory(Directory::Workloads)).join(attempt.simple().to_string()), scope: home.scope() } }

    pub(super) const fn command(self, id: String, socket: PathBuf, within: Option<Duration>) -> Command { Command { attempt: self, id, socket, within } }

    pub(super) async fn is_held(&self) -> io::Result<bool> {
        let folder = self.folder.clone();
        task::spawn_blocking(move || Lock::is_held(&folder)).await?
    }

    pub(super) async fn prepare(&self, machine: &Machine, id: &str) -> Result<(), DeploymentError> {
        match self.ticket(machine, id).await? {
            Ticket::Missing => Ok(machine.write(&self.folder.join(READY), id.as_bytes(), 0o600, self.scope.into()).await?),
            Ticket::Ready | Ticket::Started | Ticket::Completed(_) => Ok(()),
        }
    }

    pub(super) async fn recover(&self, machine: &Machine, id: &str) -> Result<Option<Status>, DeploymentError> {
        match self.ticket(machine, id).await? {
            Ticket::Completed(status) => return Ok(Some(status)),
            Ticket::Ready | Ticket::Started => (),
            Ticket::Missing => machine.write(&self.folder.join(STARTED), id.as_bytes(), 0o600, self.scope.into()).await?,
        }
        Ok(None)
    }

    pub(super) async fn cancel(&self, machine: &Machine, id: &str, reason: Skip) -> Result<Option<Status>, DeploymentError> {
        match self.ticket(machine, id).await? {
            Ticket::Completed(status) => return Ok(Some(status)),
            Ticket::Started | Ticket::Missing => return Ok(None),
            Ticket::Ready => (),
        }
        let privilege = self.scope.into();
        let [ready, withdrawn] = [READY, WITHDRAWN].map(|name| self.folder.join(name));
        machine.write(&self.folder.join(REASON), &serde_json::to_vec(&reason)?, 0o600, privilege).await?;
        let moved = machine.exec([Path::new("mv"), &ready, &withdrawn], &[], privilege).await;
        match self.ticket(machine, id).await? {
            Ticket::Completed(status @ Status::Skipped { .. }) => {
                match machine {
                    Machine::Local => fs_err::tokio::File::open(&self.folder).await?.sync_all().await?,
                    Machine::Ssh(_) => drop(machine.exec([Path::new("sync"), &self.folder], &[], privilege).await?),
                }
                Ok(Some(status))
            }
            Ticket::Completed(status) => Ok(Some(status)),
            Ticket::Started => Ok(None),
            Ticket::Missing | Ticket::Ready => moved.map(|_| None).map_err(DeploymentError::from),
        }
    }

    pub(super) async fn read(&self, machine: &Machine, id: &str) -> Result<Option<Status>, DeploymentError> {
        Ok(match self.ticket(machine, id).await? {
            Ticket::Completed(status) => Some(status),
            Ticket::Missing | Ticket::Ready | Ticket::Started => None,
        })
    }

    async fn ticket(&self, machine: &Machine, id: &str) -> Result<Ticket, DeploymentError> {
        let [ready, withdrawn, reason, started, outcome] = [READY, WITHDRAWN, REASON, STARTED, OUTCOME].map(|name| self.folder.join(name));
        let files = machine.read_all([ready.as_path(), &withdrawn, &reason, &started, &outcome], self.scope.into()).await?;
        match (files.get(&outcome), files.get(&started), files.get(&withdrawn), files.get(&ready)) {
            (Some(bytes), ..) => {
                let Receipt { id: recorded, status } = zirbana::decoding::read(bytes)?;
                self.require_owner(recorded.as_bytes(), id)?;
                Ok(Ticket::Completed(status))
            }
            (_, Some(owner), ..) => {
                self.require_owner(owner, id)?;
                Ok(Ticket::Started)
            }
            (_, _, Some(owner), _) => {
                self.require_owner(owner, id)?;
                let reason = files.get(&reason).ok_or_else(|| io::Error::new(ErrorKind::InvalidData, format!("missing withdrawal reason in `{}`", self.folder.display())))?;
                Ok(Ticket::Completed(Status::Skipped { reason: zirbana::decoding::read(reason)? }))
            }
            (_, _, _, Some(owner)) => {
                self.require_owner(owner, id)?;
                Ok(Ticket::Ready)
            }
            (None, None, None, None) => Ok(Ticket::Missing),
        }
    }

    fn require_owner(&self, recorded: &[u8], id: &str) -> io::Result<()> {
        (recorded == id.as_bytes()).ok_or_else(|| {
            let owner = String::from_utf8_lossy(recorded);
            io::Error::new(ErrorKind::InvalidData, format!("the attempt in `{}` belongs to container `{owner}`, expected `{id}`", self.folder.display()))
        })
    }

    pub(super) async fn remove(&self, machine: &Machine) -> Result<(), DeploymentError> {
        match machine {
            Machine::Local => {
                let acquire = || self.lock();
                let locked = acquire.retry(ExponentialBuilder::default().with_jitter()).when(|error| error.kind() == ErrorKind::WouldBlock).await;
                let Some(owner) = existing(locked)? else { return Ok(()) };
                task::spawn_blocking(move || replacement::place([Placement { path: owner.path().to_owned(), content: Content::Absent }])).await.map_err(io::Error::from)??;
            }
            Machine::Ssh(_) => machine.remove(&self.folder, self.scope.into()).await?,
        }
        Ok(())
    }

    async fn lock(&self) -> io::Result<fs_err::File> {
        let path = self.folder.clone();
        task::spawn_blocking(move || {
            let folder = fs_err::File::open(path)?;
            folder.try_lock()?;
            Ok(folder)
        })
        .await?
    }
}

// --- [SUPERVISION]

#[derive(Serialize, Deserialize)]
pub(crate) struct Command {
    attempt: Attempt,
    id: String,
    socket: PathBuf,
    within: Option<Duration>,
}

impl Command {
    pub(crate) async fn run(self) -> Result<(), DeploymentError> {
        let owner = match existing(self.attempt.lock().await) {
            Ok(Some(owner)) if !fs_err::tokio::try_exists(owner.path().join(OUTCOME)).await? => Arc::new(owner),
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let docker = Docker::connect(Host::socket(&self.socket))?.with_request_timeout(Ready::within().into());
        let retry = || ExponentialBuilder::default().with_jitter();
        let supervise = || self.supervise(&docker, &owner);
        let transient = |failure: &DockerError| failure.status() == Some(409) || matches!(FailureClass::from(failure), FailureClass::Retry | FailureClass::Unavailable);
        let Some(status) = supervise.retry(retry()).when(transient).await? else { return Ok(()) };
        let bytes = Arc::new(serde_json::to_vec(&Receipt { id: self.id, status })?);
        let persist = || {
            let (owner, bytes) = (Arc::clone(&owner), Arc::clone(&bytes));
            async move { task::spawn_blocking(move || replace(&owner.path().join(OUTCOME), 0o600, bytes.as_slice())).await? }
        };
        Ok(persist.retry(retry()).await?)
    }

    async fn supervise(&self, docker: &Docker, owner: &Arc<fs_err::File>) -> Result<Option<Status>, DockerError> {
        let folder = &self.attempt.folder;
        let [ready, started] = [READY, STARTED].map(|name| folder.join(name));
        let (ticket, action) = match existing(fs_err::tokio::read(&started).await)? {
            Some(ticket) => (ticket, Dispatch::Retire),
            None => {
                let Some(ticket) = existing(fs_err::tokio::read(&ready).await)? else { return Ok(None) };
                let None = existing(fs_err::tokio::metadata(folder.join(WITHDRAWN)).await)? else { return Ok(None) };
                (ticket, Dispatch::Start)
            }
        };
        self.attempt.require_owner(&ticket, &self.id)?;
        let dispatch = async move || match action {
            Dispatch::Retire => Ok(Dispatch::Retire),
            Dispatch::Start => {
                let owner = Arc::clone(owner);
                task::spawn_blocking(move || {
                    existing(fs_err::rename(ready, started))?.ok_or(ErrorKind::Interrupted)?;
                    owner.sync_all()?;
                    match existing(fs_err::metadata(owner.path().join(WITHDRAWN)))? {
                        Some(_) => Ok(Dispatch::Retire),
                        None => Ok(Dispatch::Start),
                    }
                })
                .await?
            }
        };
        let outcome = docker.supervise(&self.id, self.within, OUTPUT_BYTES, dispatch).await?;
        Ok(Some(outcome.map_or_else(|| Status::Unknown { reason: "Docker no longer holds the command's exit status".to_owned(), output: None }, Status::from)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl From<Outcome> for Status {
    fn from(Outcome { ended, exit, timed_out, output }: Outcome) -> Self {
        let (code, reason) = match exit {
            Ok(Exit { status, cause }) => (Some(status), cause.map(|cause| cause.to_string())),
            Err(reason) => (None, Some(reason)),
        };
        let (output, reason) = captured_output(output.map_err(DeploymentError::from), reason);
        Self::Exited { ended, code, signal: None, timed_out, output, reason }
    }
}
