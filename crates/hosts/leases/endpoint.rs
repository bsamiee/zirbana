use core::{mem::DropGuard, time::Duration};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::{os::fd::OwnedFd, os::unix::fs::FileTypeExt};

use tokio::net::unix::pipe;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Child;
use tokio::time::{sleep, timeout};
use tokio_stream::wrappers::UnixListenerStream;
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Lock};

use crate::server::{self, Outcome, Policy};
use crate::{Client, LeaseError, LeaseKey};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub socket: PathBuf,
    pub socket_lock: PathBuf,
    pub session_lock: PathBuf,
}

impl Endpoint {
    pub fn claim(&self) -> Result<Claim, LeaseError> {
        let session = try_lock(&self.session_lock)?.ok_or_else(|| LeaseError::Locked { path: self.session_lock.clone() })?;
        Ok(Claim { endpoint: self.clone(), _session: session })
    }

    pub fn try_reclaim(&self) -> Result<Option<[Lock; 2]>, LeaseError> {
        let Some(socket) = try_lock(&self.socket_lock)? else { return Ok(None) };
        let Some(session) = try_lock(&self.session_lock)? else { return Ok(None) };
        unlink_socket(&self.socket)?;
        Ok(Some([socket, session]))
    }

    pub async fn connect(&self) -> Result<Option<Client<UnixStream>>, LeaseError> {
        match UnixStream::connect(&self.socket).await {
            Ok(stream) => Ok(Some(Client::new(stream))),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::WouldBlock) => Ok(None),
            Err(error) => Err(at(&self.socket)(error)),
        }
    }

    pub async fn hold_or_start(&self, key: &LeaseKey, startup: Duration, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<Client<UnixStream>, LeaseError> {
        let held = async {
            loop {
                match self.try_hold(key).await? {
                    Some(client) => break Ok(client),
                    None if let Some(_vacant) = self.try_reclaim()?.map(|[socket, _session]| socket) => break self.start(key, start).await,
                    None => sleep(Duration::from_millis(20)).await,
                }
            }
        };
        timeout(startup, held).await.unwrap_or(Err(LeaseError::Timeout { operation: "waiting for a lease server to start or stop", limit: startup }))
    }

    async fn try_hold(&self, key: &LeaseKey) -> Result<Option<Client<UnixStream>>, LeaseError> {
        let _shared = Lock::acquire_async(&self.socket_lock, Access::Shared).await.map_err(at(&self.socket_lock))?;
        let Some(mut client) = self.connect().await? else { return Ok(None) };
        match client.hold(key, None).await {
            Ok(()) => Ok(Some(client)),
            Err(LeaseError::Closed | LeaseError::Io(_)) => Ok(None),
            Err(refused) => Err(LeaseError::Admission(Box::new(refused))),
        }
    }

    async fn start(&self, key: &LeaseKey, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<Client<UnixStream>, LeaseError> {
        let (writer, reader) = pipe::pipe()?;
        let child = start(writer.into_blocking_fd()?).await.map_err(LeaseError::Start)?;
        let mut child = DropGuard::new(child, |mut child| drop(child.start_kill()));
        let started = async {
            server::wait_ready(reader).await?;
            let stream = UnixStream::connect(&self.socket).await.map_err(at(&self.socket))?;
            let started = child.id().ok_or(LeaseError::Closed)?;
            let actual = stream.peer_cred().map_err(at(&self.socket))?.pid().and_then(|pid| u32::try_from(pid).ok());
            (actual == Some(started)).ok_or(LeaseError::Peer { started, actual })?;
            let mut client = Client::new(stream);
            client.hold(key, None).await.map_err(|refused| LeaseError::Admission(Box::new(refused)))?;
            Ok::<_, LeaseError>(client)
        }
        .await;
        match started {
            Ok(client) => {
                drop(DropGuard::dismiss(child));
                Ok(client)
            }
            Err(failure) => {
                let ended = async {
                    child.start_kill()?;
                    child.wait().await
                };
                Err(match (failure, ended.await) {
                    (LeaseError::Closed, Ok(status)) => LeaseError::Start(io::Error::other(format!("it reported nothing and ended with {status}"))),
                    (failure, _) => failure,
                })
            }
        }
    }
}

#[derive(Debug)]
pub struct Claim {
    endpoint: Endpoint,
    _session: Lock,
}

impl Claim {
    pub fn bind(self) -> Result<Listener, LeaseError> {
        unlink_socket(&self.endpoint.socket)?;
        let socket = UnixListener::bind(&self.endpoint.socket).map_err(at(&self.endpoint.socket))?;
        Ok(Listener { socket, claim: self })
    }
}

impl Drop for Claim {
    fn drop(&mut self) { unlink_socket(&self.endpoint.socket).unwrap_or_else(|error| tracing::warn!(%error, "could not remove the lease socket")); }
}

#[derive(Debug)]
pub struct Listener {
    socket: UnixListener,
    claim: Claim,
}

impl Listener {
    pub async fn serve<C: core::error::Error>(self, policy: Policy, clean: impl AsyncFn(&LeaseKey) -> Result<(), C>, shutdown: impl Future<Output = ()>) -> (Outcome<C>, Claim) {
        let Self { socket, claim } = self;
        let is_awaited = || matches!(try_lock(&claim.endpoint.socket_lock), Ok(None));
        let outcome = server::serve(UnixListenerStream::new(socket), policy, clean, is_awaited, shutdown).await;
        (outcome, claim)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn at(path: &Path) -> impl FnOnce(io::Error) -> LeaseError + '_ { |source| LeaseError::Endpoint { path: path.to_owned(), source } }

fn try_lock(path: &Path) -> Result<Option<Lock>, LeaseError> { Lock::try_acquire(path, Access::Exclusive).map_err(at(path)) }

fn unlink_socket(path: &Path) -> Result<(), LeaseError> {
    match existing(fs_err::symlink_metadata(path)).map_err(at(path))? {
        None => Ok(()),
        Some(held) if held.file_type().is_socket() => fs_err::remove_file(path).map_err(at(path)),
        Some(_) => Err(at(path)(io::Error::new(ErrorKind::AlreadyExists, "the path holds a file that is not a socket"))),
    }
}
