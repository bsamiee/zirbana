use core::mem::DropGuard;
use core::num::NonZero;
use core::time::Duration;
use std::fs::{File, TryLockError};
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
        let session = take(&self.session_lock, File::try_lock)?.ok_or_else(|| LeaseError::Locked { path: self.session_lock.clone() })?;
        Ok(Claim { endpoint: self.clone(), session })
    }

    pub fn is_active(&self) -> Result<bool, LeaseError> { Ok(taken(&self.socket_lock)? || taken(&self.session_lock)?) }

    pub fn try_reclaim(&self) -> Result<Option<Locks>, LeaseError> {
        match take(&self.socket_lock, File::try_lock)? {
            Some(socket) => take(&self.session_lock, File::try_lock)?
                .map(|session| {
                    unlink(&self.socket, None)?;
                    Ok(Locks { _socket: socket, _session: session })
                })
                .transpose(),
            None => Ok(None),
        }
    }

    pub async fn connect(&self) -> Result<Option<Client<UnixStream>>, LeaseError> {
        let _shared = lock(&self.socket_lock, File::try_lock_shared).await?;
        Ok(self.connected().await?.map(Client::new))
    }

    pub async fn hold_or_start(&self, key: &LeaseKey, startup: Duration, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<Client<UnixStream>, LeaseError> {
        timeout(startup, async {
            let shared = lock(&self.socket_lock, File::try_lock_shared).await?;
            let (stream, _guard) = match self.connected().await? {
                Some(stream) => (stream, shared),
                None => {
                    drop(shared);
                    let exclusive = lock(&self.socket_lock, File::try_lock).await?;
                    let stream = match self.connected().await? {
                        Some(stream) => stream,
                        None if taken(&self.session_lock)? => self.connected().await?.ok_or_else(|| LeaseError::Locked { path: self.session_lock.clone() })?,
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
        .map_err(|_| LeaseError::StartupTimeout { timeout: startup })?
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
    session: File,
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
        let Self { socket: listener, file: socket, claim: Claim { endpoint, session } } = self;
        let policy = Policy { max_connections: policy.max_connections.or_else(connections), connection_timeout: policy.connection_timeout.or(policy.idle), ..policy };
        let (outcome, idle) = server::drive(UnixListenerStream::new(listener), policy, clean, || take(&endpoint.socket_lock, File::try_lock), shutdown).await;
        let guard = async {
            let held = match idle {
                Some(file) => file,
                None => lock(&endpoint.socket_lock, File::try_lock).await?,
            };
            let (path, device, inode) = DropGuard::dismiss(socket);
            unlink(&path, Some((device, inode)))?;
            Ok(Locks { _socket: held, _session: session })
        }
        .await;
        (outcome, guard)
    }
}

#[derive(Debug)]
pub struct Locks {
    _socket: File,
    _session: File,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn take(path: &Path, try_lock: fn(&File) -> Result<(), TryLockError>) -> Result<Option<File>, LeaseError> {
    path.parent().filter(|parent| !parent.as_os_str().is_empty()).map(fs_err::create_dir_all).transpose().map_err(at(path))?;
    let file = fs_err::File::options().read(true).write(true).create(true).truncate(false).open(path).map(File::from).map_err(at(path))?;
    Ok(acquired(try_lock, &file).map_err(at(path))?.then_some(file))
}

fn acquired(try_lock: fn(&File) -> Result<(), TryLockError>, file: &File) -> io::Result<bool> {
    match try_lock(file) {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(source)) => Err(source),
    }
}

fn taken(path: &Path) -> Result<bool, LeaseError> {
    match fs_err::File::open(path).map(File::from) {
        Ok(file) => Ok(!acquired(File::try_lock, &file).map_err(at(path))?),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(at(path)(error)),
    }
}

fn rendezvous_backoff() -> impl Iterator<Item = Duration> { ExponentialBuilder::new().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_millis(250)).without_max_times().build() }

async fn lock(path: &Path, try_lock: fn(&File) -> Result<(), TryLockError>) -> Result<File, LeaseError> {
    let mut backoff = rendezvous_backoff();
    loop {
        match take(path, try_lock)? {
            Some(file) => break Ok(file),
            None => sleep(backoff.next().unwrap_or_default()).await,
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
        Ok(_) => Err(LeaseError::NotSocket { path: path.to_owned() }),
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
