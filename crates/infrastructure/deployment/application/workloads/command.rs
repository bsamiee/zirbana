use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::task;
use uuid::Uuid;
use zirbana::app::process::Ready;
use zirbana_docker::containers::exec::Exit;
use zirbana_docker::containers::supervision::{Dispatch, Outcome};
use zirbana_docker::{Docker, DockerError, Host};
use zirbana_filesystem::locks::{Access, Condition, Lock};
use zirbana_filesystem::{existing, replace, replacement::Content};
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Scope;

use super::execution::captured_output;
use super::{OUTPUT_BYTES, Skip, Status};
use crate::host::paths::{EngineHome, Location};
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
    pub(super) fn new(home: EngineHome<'_>, attempt: Uuid) -> Self { Self { folder: home.path(Location::Workloads).join(attempt.simple().to_string()), scope: home.scope() } }

    pub(super) const fn command(self, id: String, socket: PathBuf, within: Option<Duration>) -> Command { Command { attempt: self, id, socket, within } }

    pub(super) async fn is_held(&self) -> io::Result<bool> {
        let folder = self.folder.clone();
        task::spawn_blocking(move || Lock::is_held(&folder)).await?
    }

    pub(super) async fn prepare(&self, machine: &Machine, id: &str) -> Result<(), DeploymentError> {
        match self.ticket(machine, id).await? {
            Ticket::Missing => Ok(machine.place([(self.folder.join(READY), Content::file(id.as_bytes(), 0o600))], self.scope.into()).await.map(drop)?),
            Ticket::Ready | Ticket::Started | Ticket::Completed(_) => Ok(()),
        }
    }

    pub(super) async fn recover(&self, machine: &Machine, id: &str) -> Result<Option<Status>, DeploymentError> {
        match self.ticket(machine, id).await? {
            Ticket::Completed(status) => return Ok(Some(status)),
            Ticket::Ready | Ticket::Started => (),
            Ticket::Missing => machine.place([(self.folder.join(STARTED), Content::file(id.as_bytes(), 0o600))], self.scope.into()).await.map(drop)?,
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
        machine.place([(self.folder.join(REASON), Content::file(serde_json::to_vec(&reason)?, 0o600))], privilege).await?;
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
        let _worker = match machine {
            Machine::Local => Lock::acquire_if_async(self.folder.as_path(), Access::Exclusive, Condition::Exists).await?,
            Machine::Ssh(_) => None,
        };
        Ok(machine.place([(self.folder.as_path(), Content::Absent)], self.scope.into()).await.map(drop)?)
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
        let owner = match Lock::acquire_if_async(self.attempt.folder.as_path(), Access::Exclusive, Condition::ExistsAndFree).await? {
            Some(owner) if !fs_err::tokio::try_exists(owner.path().join(OUTCOME)).await? => Arc::new(owner),
            Some(_) | None => return Ok(()),
        };
        let docker = Docker::connect(Host::socket(&self.socket))?.with_request_timeout(Ready::within().into());
        let retry = || ExponentialBuilder::default().with_jitter();
        let supervise = || self.supervise(&docker, &owner);
        let transient = |failure: &DockerError| failure.status() == Some(409) || matches!(FailureClass::from(failure), FailureClass::Retry | FailureClass::Unavailable);
        let Some(status) = supervise.retry(retry()).when(transient).await? else { return Ok(()) };
        let bytes = Arc::new(serde_json::to_vec(&Receipt { id: self.id, status })?);
        let persist = || {
            let (owner, bytes) = (Arc::clone(&owner), Arc::clone(&bytes));
            async move { task::spawn_blocking(move || replace(&owner.path().join(OUTCOME), Some(0o600), bytes.as_slice())).await? }
        };
        Ok(persist.retry(retry()).await?)
    }

    async fn supervise(&self, docker: &Docker, owner: &Arc<Lock>) -> Result<Option<Status>, DockerError> {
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
                    fs_err::File::open(owner.path())?.sync_all()?;
                    match existing(fs_err::metadata(owner.path().join(WITHDRAWN)))? {
                        Some(_) => Ok(Dispatch::Retire),
                        None => Ok(Dispatch::Start),
                    }
                })
                .await?
            }
        };
        let outcome = docker.supervise(&self.id, self.within, OUTPUT_BYTES, async || dispatch().await.map_err::<DockerError, _>(io::Error::into)).await?;
        let withdrawal = match outcome {
            Outcome::Retired => existing(fs_err::tokio::read(folder.join(REASON)).await)?,
            Outcome::Exited { .. } | Outcome::Refused { .. } | Outcome::Missing => None,
        };
        Ok(Some(match withdrawal {
            Some(reason) => Status::Skipped { reason: zirbana::decoding::read(&reason).map_err(io::Error::other)? },
            None => outcome.into(),
        }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Status {
    fn unstarted(reason: String) -> Self { Self::Exited { ended: Timestamp::now(), code: None, signal: None, timed_out: false, output: Some(String::new()), reason: Some(reason) } }
}

impl From<Outcome> for Status {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Exited { exit: Exit { status, cause }, at, timed_out, output } => {
                let (output, reason) = captured_output(output.map_err(DeploymentError::from), cause.map(|cause| cause.to_string()));
                Self::Exited { ended: at, code: Some(status), signal: None, timed_out, output, reason }
            }
            Outcome::Refused { reason } => Self::unstarted(reason),
            Outcome::Retired => Self::unstarted("it did not start in time, and its container was removed".to_owned()),
            Outcome::Missing => Self::Unknown { reason: "Docker no longer holds the command's exit status".to_owned(), output: None },
        }
    }
}
