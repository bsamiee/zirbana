use core::mem::DropGuard;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use rustix::process::{Resource, getrlimit};
use tokio::net::unix::pipe;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Child;
use tokio::sync::OnceCell;
use tokio::time::timeout;
use tokio_stream::wrappers::UnixListenerStream;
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
        Ok(Claim { endpoint: self.clone(), session })
    }

    pub fn try_reclaim(&self) -> Result<Option<[Lock; 2]>, LeaseError> {
        let Some(socket) = try_lock(&self.socket_lock)? else { return Ok(None) };
        let Some(session) = try_lock(&self.session_lock)? else { return Ok(None) };
        unlink(&self.socket)?;
        Ok(Some([socket, session]))
    }

    pub async fn connect(&self) -> Result<Option<Client<UnixStream>>, LeaseError> {
        let _shared = lock(&self.socket_lock, Access::Shared).await?;
        Ok(self.connected().await?.map(Client::new))
    }

    pub async fn hold_or_start(&self, key: &LeaseKey, startup: Duration, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<Client<UnixStream>, LeaseError> {
        timeout(startup, async {
            let mut guard = lock(&self.socket_lock, Access::Shared).await?;
            let mut stream = self.connected().await?;
            if stream.is_none() {
                drop(guard);
                guard = lock(&self.socket_lock, Access::Exclusive).await?;
                let running = Lock::is_held(&self.session_lock).map_err(at(&self.session_lock))?;
                stream = match self.connected().await? {
                    None if !running => Some(self.start(start).await?),
                    connected => connected,
                };
            }
            let mut client = Client::new(stream.ok_or_else(|| LeaseError::Locked { path: self.session_lock.clone() })?);
            client.hold(key, None).await.map_err(|source| LeaseError::Admission(Box::new(source)))?;
            drop(guard);
            Ok(client)
        })
        .await
        .map_err(|_| LeaseError::Timeout { operation: "starting the lease server", limit: startup })?
    }

    async fn connected(&self) -> Result<Option<UnixStream>, LeaseError> {
        match UnixStream::connect(&self.socket).await {
            Ok(stream) => Ok(Some(stream)),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
            Err(error) => Err(at(&self.socket)(error)),
        }
    }

    async fn start(&self, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<UnixStream, LeaseError> {
        let (writer, reader) = pipe::pipe()?;
        let mut child = DropGuard::new(start(writer.into_blocking_fd()?).await?, |mut child| drop(child.start_kill()));
        let started = async {
            server::wait_ready(reader).await?;
            let stream = self.connected().await?.ok_or(LeaseError::Closed)?;
            let started = child.id().ok_or(LeaseError::Closed)?;
            let actual = stream.peer_cred().map_err(at(&self.socket))?.pid().and_then(|pid| u32::try_from(pid).ok());
            (actual == Some(started)).then_some(stream).ok_or(LeaseError::Peer { started, actual })
        }
        .await;
        match started {
            Ok(_) => drop(DropGuard::dismiss(child)),
            Err(_) => child.kill().await.unwrap_or_else(|source| tracing::warn!(%source, "could not stop the failed lease server")),
        }
        started
    }
}

#[derive(Debug)]
pub struct Claim {
    endpoint: Endpoint,
    session: Lock,
}

impl Claim {
    pub fn bind(self) -> Result<Listener, LeaseError> {
        let path = self.endpoint.socket.clone();
        let address = SocketAddr::from_pathname(&path).map_err(at(&path))?;
        unlink(&path)?;
        let listener = std::os::unix::net::UnixListener::bind_addr(&address).map_err(at(&path))?;
        let removed = |claim: Self| unlink(&claim.endpoint.socket).unwrap_or_else(|error| tracing::warn!(%error, "could not remove the lease socket"));
        let bound = DropGuard::new(self, removed as fn(Self));
        listener.set_nonblocking(true).map_err(at(&path))?;
        Ok(Listener { socket: UnixListener::from_std(listener).map_err(at(&path))?, bound })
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
        let stopping = OnceCell::new();
        let stop = async || stopping.get_or_try_init(async || lock(&bound.endpoint.socket_lock, Access::Exclusive).await).await.map(drop);
        let outcome = server::serve(UnixListenerStream::new(socket), policy, clean, &stop, shutdown).await;
        let released = stop().await.and_then(|()| {
            let Claim { endpoint, session } = DropGuard::dismiss(bound);
            unlink(&endpoint.socket)?;
            Ok([stopping.into_inner().ok_or(LeaseError::Closed)?, session])
        });
        (outcome, released)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn at(path: &Path) -> impl FnOnce(io::Error) -> LeaseError + '_ { |source| LeaseError::Endpoint { path: path.to_owned(), source } }

fn try_lock(path: &Path) -> Result<Option<Lock>, LeaseError> { Lock::try_acquire(path, Access::Exclusive).map_err(at(path)) }

async fn lock(path: &Path, access: Access) -> Result<Lock, LeaseError> { Lock::acquire_async(path, access).await.map_err(at(path)) }

fn unlink(path: &Path) -> Result<(), LeaseError> {
    match fs_err::symlink_metadata(path) {
        Ok(held) if held.file_type().is_socket() => fs_err::remove_file(path),
        Ok(_) => Err(io::Error::new(ErrorKind::AlreadyExists, "the path holds a file that is not a socket")),
        Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
    .map_err(at(path))
}

fn connections() -> Option<NonZero<usize>> {
    getrlimit(Resource::Nofile).current.map(|limit| limit / 4).map(|limit| NonZero::new(usize::try_from(limit).unwrap_or(usize::MAX)).unwrap_or(NonZero::<usize>::MIN))
}
