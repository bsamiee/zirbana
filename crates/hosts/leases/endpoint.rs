use core::mem::DropGuard;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use backon::{BackoffBuilder, ExponentialBuilder};
use rustix::process::{Resource, getrlimit};
use tokio::net::unix::pipe;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Child;
use tokio::time::{sleep, timeout};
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
        let session = try_lock(&self.session_lock, Access::Exclusive)?.ok_or_else(|| LeaseError::Locked { path: self.session_lock.clone() })?;
        Ok(Claim { endpoint: self.clone(), session })
    }

    pub fn try_reclaim(&self) -> Result<Option<Locks>, LeaseError> {
        match try_lock(&self.socket_lock, Access::Exclusive)? {
            Some(socket) => try_lock(&self.session_lock, Access::Exclusive)?
                .map(|session| {
                    unlink(&self.socket, None)?;
                    Ok(Locks { _socket: socket, _session: session })
                })
                .transpose(),
            None => Ok(None),
        }
    }

    pub async fn connect(&self) -> Result<Option<Client<UnixStream>>, LeaseError> {
        let _shared = lock(&self.socket_lock, Access::Shared).await?;
        Ok(self.connected().await?.map(Client::new))
    }

    pub async fn hold_or_start(&self, key: &LeaseKey, startup: Duration, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<Client<UnixStream>, LeaseError> {
        timeout(startup, async {
            let shared = lock(&self.socket_lock, Access::Shared).await?;
            let (stream, _guard) = match self.connected().await? {
                Some(stream) => (stream, shared),
                None => {
                    drop(shared);
                    let exclusive = lock(&self.socket_lock, Access::Exclusive).await?;
                    let stream = match self.connected().await? {
                        Some(stream) => stream,
                        None if Lock::is_held(&self.session_lock).map_err(at(&self.session_lock))? => self.connected().await?.ok_or_else(|| LeaseError::Locked { path: self.session_lock.clone() })?,
                        None => self.start(start).await?,
                    };
                    (stream, exclusive)
                }
            };
            let mut client = Client::new(stream);
            client.hold(key).await.map_err(|source| LeaseError::Admission(Box::new(source)))?;
            Ok(client)
        })
        .await
        .map_err(|_| LeaseError::Timeout { operation: "starting the lease server", limit: startup })?
    }

    async fn connected(&self) -> Result<Option<UnixStream>, LeaseError> {
        SocketAddr::from_pathname(&self.socket).map_err(at(&self.socket))?;
        match UnixStream::connect(&self.socket).await {
            Ok(stream) => Ok(Some(stream)),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
            Err(error) => Err(at(&self.socket)(error)),
        }
    }

    async fn start(&self, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<UnixStream, LeaseError> {
        let (writer, reader) = pipe::pipe()?;
        let mut child = DropGuard::new(start(writer.into_blocking_fd()?).await?, |mut child| drop(child.start_kill()));
        let outcome = async {
            server::wait_ready(reader).await?;
            let stream = self.connected().await?.ok_or(LeaseError::Closed)?;
            let started = child.id().ok_or(LeaseError::Closed)?;
            let actual = stream.peer_cred().map_err(at(&self.socket))?.pid().and_then(|pid| u32::try_from(pid).ok());
            (actual == Some(started)).ok_or(LeaseError::Peer { started, actual })?;
            Ok(stream)
        }
        .await;
        match outcome {
            Ok(stream) => {
                drop(DropGuard::dismiss(child));
                Ok(stream)
            }
            Err(error) => {
                if let Err(source) = child.kill().await {
                    tracing::warn!(%source, "could not stop the failed lease server");
                }
                Err(error)
            }
        }
    }
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> LeaseError + '_ { |source| LeaseError::Endpoint { path: path.to_owned(), source } }

#[derive(Debug)]
pub struct Claim {
    endpoint: Endpoint,
    session: Lock,
}

impl Claim {
    pub fn bind(self) -> Result<Listener, LeaseError> {
        let path = &self.endpoint.socket;
        let address = SocketAddr::from_pathname(path).map_err(at(path))?;
        unlink(path, None)?;
        let listener = std::os::unix::net::UnixListener::bind_addr(&address).map_err(at(path))?;
        let metadata = fs_err::symlink_metadata(path).map_err(at(path))?;
        let socket = DropGuard::new((path.clone(), metadata.dev(), metadata.ino()), remove_bound as fn(_));
        listener.set_nonblocking(true).map_err(at(path))?;
        Ok(Listener { socket: UnixListener::from_std(listener).map_err(at(path))?, file: socket, claim: self })
    }
}

#[derive(Debug)]
pub struct Listener {
    socket: UnixListener,
    file: DropGuard<(PathBuf, u64, u64), fn((PathBuf, u64, u64))>,
    claim: Claim,
}

impl Listener {
    pub async fn serve<C: core::error::Error>(self, policy: Policy, clean: impl AsyncFn(&LeaseKey) -> Result<(), C>, shutdown: impl Future<Output = ()>) -> (Outcome<C>, Result<Locks, LeaseError>) {
        let Self { socket: listener, file, claim } = self;
        let claim = (file, claim);
        let socket_lock = &claim.1.endpoint.socket_lock;
        let policy = Policy { max_connections: policy.max_connections.or_else(connections), connection_timeout: policy.connection_timeout.or(policy.idle), ..policy };
        let (outcome, idle) = server::drive(UnixListenerStream::new(listener), policy, clean, async || lock(socket_lock, Access::Exclusive).await, shutdown).await;
        let stopping = match idle {
            Some(held) => Ok(held),
            None => lock(socket_lock, Access::Exclusive).await,
        };
        let guard = match stopping {
            Ok(held) => {
                let (bound, Claim { session, .. }) = claim;
                let (path, device, inode) = DropGuard::dismiss(bound);
                unlink(&path, Some((device, inode))).map(|()| Locks { _socket: held, _session: session })
            }
            Err(error) => Err(error),
        };
        (outcome, guard)
    }
}

#[derive(Debug)]
pub struct Locks {
    _socket: Lock,
    _session: Lock,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn try_lock(path: &Path, access: Access) -> Result<Option<Lock>, LeaseError> { Lock::try_acquire(path, access).map_err(at(path)) }

async fn lock(path: &Path, access: Access) -> Result<Lock, LeaseError> {
    let mut delay = ExponentialBuilder::new().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_millis(250)).without_max_times().build();
    loop {
        match try_lock(path, access)? {
            Some(held) => return Ok(held),
            None => sleep(delay.next().unwrap_or_default()).await,
        }
    }
}

fn unlink(path: &Path, identity: Option<(u64, u64)>) -> Result<(), LeaseError> {
    match fs_err::symlink_metadata(path) {
        Ok(metadata) if identity.is_some_and(|expected| expected != (metadata.dev(), metadata.ino())) => Ok(()),
        Ok(metadata) if metadata.file_type().is_socket() => match fs_err::remove_file(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            result => result.map_err(at(path)),
        },
        Ok(_) => Err(at(path)(io::Error::new(ErrorKind::AlreadyExists, "the path holds a file that is not a socket"))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(at(path)(error)),
    }
}

fn remove_bound((path, device, inode): (PathBuf, u64, u64)) {
    if let Err(error) = unlink(&path, Some((device, inode))) {
        tracing::warn!(%error, "could not remove the lease socket");
    }
}

fn connections() -> Option<NonZero<usize>> {
    getrlimit(Resource::Nofile).current.map(|limit| limit / 4).map(|limit| NonZero::new(usize::try_from(limit).unwrap_or(usize::MAX)).unwrap_or(NonZero::<usize>::MIN))
}
