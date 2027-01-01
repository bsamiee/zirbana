use core::{mem::DropGuard, pin::pin, time::Duration};
use std::error::Report;
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::net::unix::pipe;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use tokio_stream::wrappers::UnixListenerStream;
use tokio_util::sync::CancellationToken;
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Lock, LockFile};

use crate::server::{self, Broker};
use crate::{Client, LeaseError, Refusal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub socket: PathBuf,
}

impl Endpoint {
    pub fn claim(&self) -> Result<Claim, LeaseError> {
        let path = self.server_lock();
        let server = try_lock(&path)?.ok_or(LeaseError::Locked { path })?;
        Ok(Claim { endpoint: self.clone(), _server: server })
    }

    pub fn try_reclaim(&self) -> Result<Option<Claim>, LeaseError> {
        let Some(_start) = try_lock(&self.start_lock())? else { return Ok(None) };
        Ok(try_lock(&self.server_lock())?.map(|server| Claim { endpoint: self.clone(), _server: server }))
    }

    pub async fn connect(&self) -> Result<Option<Client<UnixStream>>, LeaseError> {
        match UnixStream::connect(&self.socket).await {
            Ok(stream) => Ok(Some(Client::new(stream))),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
            Err(error) => Err(at(&self.socket)(error)),
        }
    }

    pub async fn status<S: DeserializeOwned>(&self) -> Result<Option<S>, LeaseError> {
        let Some(mut client) = self.connect().await? else { return Ok(None) };
        client.status().await.map(Some)
    }

    pub async fn connect_or_start(&self, limit: Duration, server: impl AsyncFnOnce() -> io::Result<Command>) -> Result<Client<UnixStream>, LeaseError> {
        let connecting = async {
            loop {
                match self.admitted().await? {
                    Some(client) => break Ok(client),
                    None if let Some(_starting) = try_lock(&self.start_lock())?
                        && !self.is_served()? =>
                        break self.start(server).await,
                    None => sleep(Duration::from_millis(20)).await,
                }
            }
        };
        timeout(limit, connecting).await.unwrap_or(Err(LeaseError::Timeout { limit }))
    }

    fn start_lock(&self) -> PathBuf { self.socket.with_added_extension("start.lock") }
    fn server_lock(&self) -> PathBuf { self.socket.with_added_extension("server.lock") }
    fn is_served(&self) -> Result<bool, LeaseError> { LockFile::new(self.server_lock()).is_locked().map_err(at(&self.socket)) }

    async fn admitted(&self) -> Result<Option<Client<UnixStream>>, LeaseError> {
        let connected = match self.connect().await {
            Err(busy) if busy.kind() == ErrorKind::WouldBlock => None,
            connected => connected?,
        };
        match connected {
            Some(mut client) if self.is_served()? => match client.status::<IgnoredAny>().await {
                Ok(_) => Ok(Some(client)),
                Err(LeaseError::Closed | LeaseError::Io(_)) => Ok(None),
                Err(refused) => Err(refused),
            },
            _ => Ok(None),
        }
    }

    async fn start(&self, server: impl AsyncFnOnce() -> io::Result<Command>) -> Result<Client<UnixStream>, LeaseError> {
        let (writer, reader) = pipe::pipe()?;
        let report = writer.into_blocking_fd()?;
        let child = server().await.and_then(|mut command| command.stdout(report).spawn()).map_err(LeaseError::Start)?;
        let mut child = DropGuard::new(child, |mut child| drop(child.start_kill()));
        let started = async {
            server::wait_ready(reader).await?;
            self.admitted().await?.ok_or(LeaseError::Closed)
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
                    (LeaseError::Closed, Ok(status)) => LeaseError::Exited { status },
                    (failure, _) => failure,
                })
            }
        }
    }
}

#[derive(Debug)]
#[must_use = "another server can start once this is dropped"]
pub struct Claim {
    endpoint: Endpoint,
    _server: Lock,
}

impl Claim {
    pub async fn serve<B: Broker>(self, report: impl Write, broker: &B, idle: Duration, shutdown: impl Future<Output = ()>) -> Result<Self, LeaseError> {
        let path = &self.endpoint.socket;
        let socket = unlink_socket(path).and_then(|()| UnixListener::bind(path).map_err(at(path)));
        server::report(report, socket.as_ref().map(|_| ()).map_err(Refusal::internal))?;
        let accepted = UnixListenerStream::new(socket?).filter_map(async |accepted| match accepted {
            Ok(stream) => Some(stream),
            Err(error) if error.kind() == ErrorKind::ConnectionAborted => None,
            Err(error) => {
                tracing::warn!(%error, "could not accept a lease connection");
                sleep(Duration::from_secs(1)).await;
                None
            }
        });
        let mut accepted = pin!(accepted);
        let mut shutdown = pin!(shutdown);
        let closing = CancellationToken::new();
        let pools = broker.pools();
        let mut expiring = pools.iter().map(|pool| pool.expire()).collect::<FuturesUnordered<_>>();
        let serving = async {
            let mut connections = FuturesUnordered::new();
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
                    () = sleep(idle) => if connections.is_empty() && pools.iter().all(|pool| pool.is_settled()) { break },
                }
            }
            closing.cancel();
            connections.collect::<()>().await;
        };
        tokio::select! {
            () = serving => (),
            Some(never) = expiring.next() => never,
        }
        Ok(self)
    }
}

impl Drop for Claim {
    fn drop(&mut self) { unlink_socket(&self.endpoint.socket).unwrap_or_else(|error| tracing::warn!(%error, "could not remove the lease socket")); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn at(path: &Path) -> impl FnOnce(io::Error) -> LeaseError + '_ { |source| LeaseError::Endpoint { path: path.to_owned(), source } }
fn try_lock(path: &Path) -> Result<Option<Lock>, LeaseError> { LockFile::new(path).try_lock(Access::Exclusive).map_err(at(path)) }

fn unlink_socket(path: &Path) -> Result<(), LeaseError> {
    match existing(fs_err::symlink_metadata(path)).map_err(at(path))? {
        None => Ok(()),
        Some(held) if held.file_type().is_socket() => fs_err::remove_file(path).map_err(at(path)),
        Some(_) => Err(at(path)(io::Error::new(ErrorKind::AlreadyExists, "the path holds a file that is not a socket"))),
    }
}
