use core::mem::DropGuard;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use futures::StreamExt;
use itertools::Itertools;
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::{Deserialize, Serialize};
use tokio::net::UnixStream;
use tokio::net::unix::pipe;
use tokio::process::Command;
use tokio::runtime::{Builder, Runtime};
use tokio_util::codec::FramedRead;
use zirbana_document::session::Label;
use zirbana_plan::folder::{EngineHome, Own, SESSION, Subfolder, kept};
use zirbana_session::protocol::{answered, codec};
use zirbana_session::client::Lease;
use zirbana_session::error::LeaseError;

use crate::host::locked;
use crate::error::{DeploymentError, Exchange, Operation};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn held(home: &Path, engine: &Path, label: &Label) -> Result<Lease<UnixStream>, DeploymentError> {
    async fn connected(socket: &Path) -> Result<Option<UnixStream>, DeploymentError> {
        match UnixStream::connect(socket).await {
            Ok(connection) => Ok(Some(connection)),
            Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
            Err(source) => Err(DeploymentError::Io { operation: Operation::Connect(socket.to_owned()), source }),
        }
    }
    async fn started(home: &Path, engine: &Path, socket: &Path) -> Result<UnixStream, DeploymentError> {
        let starting = |source| DeploymentError::Io { operation: Operation::Start, source };
        let refusal = |source| DeploymentError::Session { exchange: Exchange::Start, source };
        fs_err::tokio::create_dir_all(kept(EngineHome::User(home), Own::In(Subfolder::Logs))).await?;
        let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(kept(EngineHome::User(home), Own::Log { name: SESSION })).await?.into_std().await.into_file();
        let (writer, reader) = pipe::pipe().map_err(starting)?;
        let child =
            Command::new(engine).args(["session", "serve", "--home"]).arg(home).stdin(Stdio::null()).stdout(writer.into_blocking_fd().map_err(starting)?).stderr(log).spawn().map_err(starting)?;
        let starting_child = DropGuard::new(child, |mut child| drop(child.start_kill()));
        let line = FramedRead::new(reader, codec()).next().await.transpose().map_err(LeaseError::from).map_err(refusal)?.ok_or_else(|| refusal(LeaseError::Closed))?;
        let Started::Listening = answered(&line, &Id::Null).map_err(refusal)?;
        let failed = |source| DeploymentError::Io { operation: Operation::Connect(socket.to_owned()), source };
        let connection = UnixStream::connect(socket).await.map_err(failed)?;
        let actual = connection.peer_cred().map_err(failed)?.pid().and_then(|pid| pid.try_into().ok());
        match starting_child.id() {
            Some(started) if Some(started) == actual => Ok(()),
            Some(started) => Err(refusal(LeaseError::Peer { started, actual })),
            None => Err(refusal(LeaseError::Closed)),
        }?;
        drop(DropGuard::dismiss(starting_child));
        Ok(connection)
    }
    let (socket, guard) = (kept(EngineHome::User(home), Own::Socket { version: VERSION }), kept(EngineHome::User(home), Own::SocketLock { version: VERSION }));
    let shared = locked(guard.clone(), fs_err::File::lock_shared).await?;
    let (connection, _holding) = if let Some(connection) = connected(&socket).await? {
        (connection, shared)
    } else {
        drop(shared);
        let exclusive = locked(guard, fs_err::File::lock).await?;
        let found = connected(&socket).await?;
        let connection = match found {
            Some(connection) => connection,
            None => started(home, engine, &socket).await?,
        };
        (connection, exclusive)
    };
    Lease::hold(connection, label).await.map_err(|source| DeploymentError::Session { exchange: Exchange::Hold, source })
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Started {
    Listening,
}

#[derive(Debug, derive_more::Display)]
pub enum SessionOperation {
    #[display("start a runtime")]
    Runtime,
    #[display("start a session of its own")]
    Detach,
    #[display("read the engine executable path")]
    Engine,
    #[display("read its PID namespace")]
    Namespace,
    #[display("raise its limit of open files")]
    Files,
    #[display("listen on `{}`", _0.display())]
    Listen(PathBuf),
    #[display("accept a connection")]
    Accept,
    #[display("relay between the caller and the session process")]
    Relay,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("could not {operation}")]
    Io { operation: SessionOperation, source: io::Error },
    #[error("another session process holds `{}`", lock.display())]
    Locked { lock: PathBuf },
    #[error("could not read the process table for process {pid}, its parent, and its start")]
    Process { pid: u32, source: Option<sysinfo::Error> },
    #[error("{}", cleanup_report(preceding.as_deref(), failures))]
    Cleanup { preceding: Option<Box<Self>>, failures: NEVec<DeploymentError> },
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
}

impl From<io::Error> for SessionError {
    fn from(source: io::Error) -> Self { Self::Io { operation: SessionOperation::Accept, source } }
}

impl From<SessionError> for sysexits::ExitCode {
    fn from(value: SessionError) -> Self {
        match value {
            SessionError::Io { source, .. } => source.into(),
            SessionError::Locked { .. } => Self::TempFail,
            SessionError::Process { .. } => Self::OsErr,
            SessionError::Cleanup { preceding: Some(error), .. } => (*error).into(),
            SessionError::Cleanup { preceding: None, failures } => failures.into_nonempty_iter().next().0.into(),
            SessionError::Deployment(error) => error.into(),
        }
    }
}

fn cleanup_report<'a>(prior: Option<&'a SessionError>, failures: &'a NEVec<DeploymentError>) -> impl core::fmt::Display + 'a {
    core::fmt::from_fn(move |writer| {
        let errors = prior.into_iter().map(|error| Report::new(error).to_string()).chain(failures.iter().map(|error| Report::new(error).to_string()));
        write!(writer, "{}", errors.format("\n"))
    })
}

fn settled(outcome: Result<(), SessionError>, failures: impl IntoIterator<Item = DeploymentError>) -> Result<(), SessionError> {
    match NEVec::try_from_vec(failures.into_iter().collect()) {
        Some(failures) => Err(SessionError::Cleanup { preceding: outcome.err().map(Box::new), failures }),
        None => outcome,
    }
}

// --- [PROCESS] -------------------------------------------------------------------------

fn runtime() -> Result<Runtime, SessionError> { Builder::new_current_thread().enable_all().build().map_err(|source| SessionError::Io { operation: SessionOperation::Runtime, source }) }

fn internal(error: &(impl core::error::Error + ?Sized)) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InternalError.code(), Report::new(error).to_string(), None::<()>) }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod attach;
mod serve;

pub use attach::attach;
pub use serve::serve;
