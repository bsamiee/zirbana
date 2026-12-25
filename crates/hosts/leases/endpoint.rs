use core::mem::DropGuard;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use futures::future::Either;
use rustix::process::{Resource, getrlimit};
use tokio::net::unix::pipe;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Child;
use tokio::sync::OnceCell;
use tokio::time::{Instant, sleep, timeout};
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
        let address = SocketAddr::from_pathname(&self.socket).map_err(at(&self.socket))?;
        let session = try_lock(&self.session_lock)?.ok_or_else(|| LeaseError::Locked { path: self.session_lock.clone() })?;
        Ok(Claim { endpoint: self.clone(), address, session })
    }

    pub fn try_reclaim(&self) -> Result<Option<[Lock; 2]>, LeaseError> {
        let Some(socket) = try_lock(&self.socket_lock)? else { return Ok(None) };
        let Some(session) = try_lock(&self.session_lock)? else { return Ok(None) };
        unlink(&self.socket)?;
        Ok(Some([socket, session]))
    }

    pub async fn connect(&self) -> Result<Option<Client<UnixStream>>, LeaseError> { self.admitted(None).await }

    pub async fn hold_or_start(&self, key: &LeaseKey, startup: Duration, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<Client<UnixStream>, LeaseError> {
        let begun = Instant::now();
        match within(startup, "waiting for the running lease server", self.held_or_vacant(key)).await? {
            Either::Left(client) => Ok(client),
            Either::Right(_vacant) => within(startup.saturating_sub(begun.elapsed()), "starting the lease server", self.start(key, start)).await,
        }
    }

    async fn held_or_vacant(&self, key: &LeaseKey) -> Result<Either<Client<UnixStream>, Lock>, LeaseError> {
        loop {
            match self.admitted(Some(key)).await? {
                Some(client) => break Ok(Either::Left(client)),
                None if let Some([vacant, _]) = self.try_reclaim()? => break Ok(Either::Right(vacant)),
                None => sleep(Duration::from_millis(100)).await,
            }
        }
    }

    async fn admitted(&self, key: Option<&LeaseKey>) -> Result<Option<Client<UnixStream>>, LeaseError> {
        let _shared = lock(&self.socket_lock, Access::Shared).await?;
        let admitted = async {
            let mut client = Client::new(UnixStream::connect(&self.socket).await?);
            match key {
                Some(key) => client.hold(key, None).await?,
                None => client.ping().await?,
            }
            Ok::<_, LeaseError>(client)
        };
        match admitted.await {
            Ok(client) => Ok(Some(client)),
            Err(LeaseError::Closed) => Ok(None),
            Err(LeaseError::Io(source)) => match source.kind() {
                ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::WouldBlock | ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::NotConnected => Ok(None),
                _ => Err(at(&self.socket)(source)),
            },
            Err(refused) => Err(LeaseError::Admission(Box::new(refused))),
        }
    }

    async fn start(&self, key: &LeaseKey, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<Client<UnixStream>, LeaseError> {
        let spawned = async {
            let (writer, reader) = pipe::pipe()?;
            Ok::<_, io::Error>((start(writer.into_blocking_fd()?).await?, reader))
        };
        let (child, reader) = spawned.await.map_err(LeaseError::Start)?;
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
                    (failure, Ok(_)) => failure,
                    (failure, Err(source)) => {
                        tracing::warn!(%source, "could not stop the failed lease server");
                        failure
                    }
                })
            }
        }
    }
}

#[derive(Debug)]
pub struct Claim {
    endpoint: Endpoint,
    address: SocketAddr,
    session: Lock,
}

impl Claim {
    pub fn bind(self) -> Result<Listener, LeaseError> {
        unlink(&self.endpoint.socket)?;
        let socket = UnixListener::bind_addr(&self.address.clone().into()).map_err(at(&self.endpoint.socket))?;
        let removed = |claim: Self| unlink(&claim.endpoint.socket).unwrap_or_else(|error| tracing::warn!(%error, "could not remove the lease socket"));
        Ok(Listener { socket, bound: DropGuard::new(self, removed as fn(Self)) })
    }
}

#[derive(Debug)]
pub struct Listener {
    socket: UnixListener,
    bound: DropGuard<Claim, fn(Claim)>,
}

impl Listener {
    pub async fn serve<C: core::error::Error>(
        self,
        policy: Policy,
        clean: impl AsyncFn(&LeaseKey) -> Result<(), C>,
        shutdown: impl Future<Output = ()>,
    ) -> (Outcome<C>, Result<[Lock; 2], LeaseError>) {
        let Self { socket, bound } = self;
        let policy = Policy { max_connections: policy.max_connections.or_else(connections), connection_timeout: policy.connection_timeout.or(policy.idle), ..policy };
        let leaving = OnceCell::new();
        let exclusive = || lock(&bound.endpoint.socket_lock, Access::Exclusive);
        let idle = async || leaving.get_or_try_init(exclusive).await.map(drop);
        let outcome = server::serve(UnixListenerStream::new(socket), policy, clean, idle, shutdown).await;
        let left = match leaving.into_inner() {
            Some(held) => Ok(held),
            None => exclusive().await,
        };
        let released = left.and_then(|held| {
            let Claim { endpoint, session, .. } = DropGuard::dismiss(bound);
            unlink(&endpoint.socket)?;
            Ok([held, session])
        });
        (outcome, released)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn at(path: &Path) -> impl FnOnce(io::Error) -> LeaseError + '_ { |source| LeaseError::Endpoint { path: path.to_owned(), source } }

async fn within<T>(limit: Duration, operation: &'static str, work: impl Future<Output = Result<T, LeaseError>>) -> Result<T, LeaseError> {
    timeout(limit, work).await.unwrap_or(Err(LeaseError::Timeout { operation, limit }))
}

fn try_lock(path: &Path) -> Result<Option<Lock>, LeaseError> { Lock::try_acquire(path, Access::Exclusive).map_err(at(path)) }

async fn lock(path: &Path, access: Access) -> Result<Lock, LeaseError> { Lock::acquire_async(path, access).await.map_err(at(path)) }

fn unlink(path: &Path) -> Result<(), LeaseError> {
    match existing(fs_err::symlink_metadata(path)).map_err(at(path))? {
        None => Ok(()),
        Some(held) if held.file_type().is_socket() => fs_err::remove_file(path).map_err(at(path)),
        Some(_) => Err(at(path)(io::Error::new(ErrorKind::AlreadyExists, "the path holds a file that is not a socket"))),
    }
}

fn connections() -> Option<NonZero<usize>> { getrlimit(Resource::Nofile).current.and_then(|limit| NonZero::new(usize::try_from(limit / 4).ok()?)) }
