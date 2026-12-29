use core::{mem::DropGuard, pin::pin, time::Duration};
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::{os::fd::OwnedFd, os::unix::fs::FileTypeExt};

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use serde::de::IgnoredAny;
use tokio::net::unix::pipe;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Child;
use tokio::time::{sleep, timeout};
use tokio_stream::wrappers::UnixListenerStream;
use tokio_util::sync::CancellationToken;
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Condition, Lock};

use crate::server::{self, Broker};
use crate::{Client, LeaseError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub socket: PathBuf,
}

impl Endpoint {
    fn start_lock(&self) -> PathBuf { self.socket.with_added_extension("start.lock") }

    fn server_lock(&self) -> PathBuf { self.socket.with_added_extension("server.lock") }

    pub fn claim(&self) -> Result<Claim, LeaseError> {
        let path = self.server_lock();
        let server = try_lock(&path)?.ok_or(LeaseError::Locked { path })?;
        Ok(Claim { endpoint: self.clone(), _server: server })
    }

    pub fn try_reclaim(&self) -> Result<Option<[Lock; 2]>, LeaseError> {
        let Some(start) = try_lock(&self.start_lock())? else { return Ok(None) };
        let Some(server) = try_lock(&self.server_lock())? else { return Ok(None) };
        unlink_socket(&self.socket).map(|()| Some([start, server]))
    }

    pub async fn connect(&self) -> Result<Option<Client<UnixStream>>, LeaseError> {
        match UnixStream::connect(&self.socket).await {
            Ok(stream) => Ok(Some(Client::new(stream))),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::WouldBlock) => Ok(None),
            Err(error) => Err(at(&self.socket)(error)),
        }
    }

    pub async fn connect_or_start(&self, limit: Duration, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<Client<UnixStream>, LeaseError> {
        let connecting = async {
            loop {
                match self.admitted().await? {
                    Some(client) => break Ok(client),
                    None if let Some(_starting) = self.try_reclaim()?.map(|[starting, _server]| starting) => break self.start(start).await,
                    None => sleep(Duration::from_millis(20)).await,
                }
            }
        };
        timeout(limit, connecting).await.unwrap_or(Err(LeaseError::Timeout { limit }))
    }

    async fn admitted(&self) -> Result<Option<Client<UnixStream>>, LeaseError> {
        let (start, server) = (self.start_lock(), self.server_lock());
        let _coming = Lock::acquire_async(&start, Access::Shared).await.map_err(at(&start))?;
        match self.connect().await? {
            Some(mut client) if Lock::is_held(&server).map_err(at(&server))? => match client.status::<IgnoredAny>().await {
                Ok(_) => Ok(Some(client)),
                Err(LeaseError::Closed | LeaseError::Io(_)) => Ok(None),
                Err(refused) => Err(refused),
            },
            _ => Ok(None),
        }
    }

    async fn start(&self, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<Client<UnixStream>, LeaseError> {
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
            client.status::<IgnoredAny>().await?;
            Ok::<_, LeaseError>(client)
        }
        .await;
        match started {
            Ok(client) => {
                drop(DropGuard::dismiss(child));
                Ok(client)
            }
            Err(failure) => {
                drop(child.start_kill());
                Err(match (failure, child.wait().await) {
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
    _server: Lock,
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
    pub async fn serve(self, broker: &impl Broker, idle: Duration, shutdown: impl Future<Output = ()>) -> Claim {
        let Self { socket, claim } = self;
        let accepted = UnixListenerStream::new(socket).filter_map(async |accepted| match accepted {
            Ok(stream) => Some(stream),
            Err(error) => {
                tracing::warn!(%error, "could not accept a lease connection");
                sleep(Duration::from_secs(1)).await;
                None
            }
        });
        let mut accepted = pin!(accepted);
        let mut shutdown = pin!(shutdown);
        let closing = CancellationToken::new();
        let mut connections = FuturesUnordered::new();
        let is_awaited = || matches!(try_lock(&claim.endpoint.start_lock()), Ok(None));
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => break,
                Some(stream) = accepted.next() => connections.push(async {
                    let (served, unreleased) = server::answer(stream, broker, closing.cancelled()).await;
                    served.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "a lease connection failed"));
                    unreleased.into_iter().for_each(|error| tracing::warn!(error = %Report::new(error), "could not release a lease of a closed connection"));
                }),
                Some(()) = connections.next() => (),
                () = sleep(idle) => if connections.is_empty() && broker.is_settled() && !is_awaited() { break },
            }
        }
        closing.cancel();
        connections.collect::<()>().await;
        claim
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn at(path: &Path) -> impl FnOnce(io::Error) -> LeaseError + '_ { |source| LeaseError::Endpoint { path: path.to_owned(), source } }

fn try_lock(path: &Path) -> Result<Option<Lock>, LeaseError> { Lock::acquire_if(path, Access::Exclusive, Condition::Free).map_err(at(path)) }

fn unlink_socket(path: &Path) -> Result<(), LeaseError> {
    match existing(fs_err::symlink_metadata(path)).map_err(at(path))? {
        None => Ok(()),
        Some(held) if held.file_type().is_socket() => fs_err::remove_file(path).map_err(at(path)),
        Some(_) => Err(at(path)(io::Error::new(ErrorKind::AlreadyExists, "the path holds a file that is not a socket"))),
    }
}
