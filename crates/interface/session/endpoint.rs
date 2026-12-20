use core::mem::DropGuard;
use core::num::NonZero;
use core::time::Duration;
use std::fs::{File, TryLockError};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use backon::{BackoffBuilder, ExponentialBuilder};
use rustix::fs::{FileType, OFlags, fcntl_getfl, fstat};
use rustix::process::{Resource, getrlimit, setrlimit, setsid};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::unix::pipe;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Child;
use tokio::time::{sleep, timeout};
use tokio_stream::wrappers::UnixListenerStream;

use crate::server::{self, Outcome, Policy};
use crate::{Client, Label, SessionError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub socket: PathBuf,
    pub socket_lock: PathBuf,
    pub session_lock: PathBuf,
}

#[derive(Debug)]
pub struct Claim {
    endpoint: Endpoint,
    session: File,
}

#[derive(Debug)]
pub struct Bound {
    listener: UnixListener,
    socket: DropGuard<(PathBuf, u64, u64), fn((PathBuf, u64, u64))>,
    claim: Claim,
}

#[derive(Debug)]
pub struct Guard {
    _socket: File,
    _session: File,
}

impl Endpoint {
    pub fn claim(&self) -> Result<Claim, SessionError> {
        let session = take(&self.session_lock, File::try_lock)?.ok_or_else(|| SessionError::Locked { path: self.session_lock.clone() })?;
        Ok(Claim { endpoint: self.clone(), session })
    }

    pub fn is_active(&self) -> Result<bool, SessionError> { Ok(taken(&self.socket_lock)? || taken(&self.session_lock)?) }

    pub fn try_reclaim(&self) -> Result<Option<Guard>, SessionError> {
        match take(&self.socket_lock, File::try_lock)? {
            Some(socket) => take(&self.session_lock, File::try_lock)?
                .map(|session| {
                    unlink(&self.socket, None)?;
                    Ok(Guard { _socket: socket, _session: session })
                })
                .transpose(),
            None => Ok(None),
        }
    }

    pub async fn connect(&self) -> Result<Option<Client<UnixStream>>, SessionError> {
        let _shared = lock(&self.socket_lock, File::try_lock_shared).await?;
        Ok(self.connected().await?.map(Client::new))
    }

    pub async fn hold_or_start(&self, label: &Label, startup: Duration, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<Client<UnixStream>, SessionError> {
        let mut start = Some(start);
        let mut open = async || {
            timeout(startup, async {
                let mut waits = rendezvous_backoff();
                loop {
                    if let Some(client) = self.connect().await? {
                        break Ok::<_, SessionError>(client);
                    }
                    let found = {
                        let _exclusive = lock(&self.socket_lock, File::try_lock).await?;
                        match self.connected().await? {
                            Some(stream) => Some(stream),
                            None if taken(&self.session_lock)? => None,
                            None => Some(self.start(start.take().ok_or(SessionError::Closed)?).await?),
                        }
                    };
                    match found {
                        Some(stream) => break Ok(Client::new(stream)),
                        None => sleep(waits.next().unwrap_or_default()).await,
                    }
                }
            })
            .await
            .map_err(|_| SessionError::StartupTimeout { timeout: startup })?
        };
        let mut client = open().await?;
        match client.hold(label).await {
            Err(SessionError::Closed | SessionError::Io(_)) => {
                let mut replacement = open().await?;
                replacement.hold(label).await?;
                Ok(replacement)
            }
            result => result.map(|()| client),
        }
    }

    async fn connected(&self) -> Result<Option<UnixStream>, SessionError> {
        SocketAddr::from_pathname(&self.socket).map_err(at(&self.socket))?;
        match UnixStream::connect(&self.socket).await {
            Ok(stream) => Ok(Some(stream)),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
            Err(error) => Err(at(&self.socket)(error)),
        }
    }

    async fn start(&self, start: impl AsyncFnOnce(OwnedFd) -> io::Result<Child>) -> Result<UnixStream, SessionError> {
        let (writer, reader) = pipe::pipe()?;
        let mut child = DropGuard::new(start(writer.into_blocking_fd()?).await?, |mut child| drop(child.start_kill()));
        let outcome = async {
            server::wait_ready(reader).await?;
            let stream = self.connected().await?.ok_or(SessionError::Closed)?;
            let started = child.id().ok_or(SessionError::Closed)?;
            let actual = stream.peer_cred().map_err(at(&self.socket))?.pid().and_then(|pid| u32::try_from(pid).ok());
            (actual == Some(started)).ok_or(SessionError::Peer { started, actual })?;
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
                    tracing::warn!(%source, "could not stop failed session process");
                }
                Err(error)
            }
        }
    }
}

impl Claim {
    pub fn bind(self) -> Result<Bound, SessionError> {
        let path = &self.endpoint.socket;
        let address = SocketAddr::from_pathname(path).map_err(at(path))?;
        unlink(path, None)?;
        let listener = std::os::unix::net::UnixListener::bind_addr(&address).map_err(at(path))?;
        let metadata = fs_err::symlink_metadata(path).map_err(at(path))?;
        let socket = DropGuard::new((path.clone(), metadata.dev(), metadata.ino()), remove_bound as fn(_));
        listener.set_nonblocking(true).map_err(at(path))?;
        Ok(Bound { listener: UnixListener::from_std(listener).map_err(at(path))?, socket, claim: self })
    }
}

impl Bound {
    pub async fn serve<C: core::error::Error>(self, policy: Policy, clean: impl AsyncFn(&Label) -> Result<(), C>, shutdown: impl Future<Output = ()>) -> (Outcome<C>, Result<Guard, SessionError>) {
        let Self { listener, socket, claim: Claim { endpoint, session } } = self;
        let policy = Policy { max_connections: policy.max_connections.or_else(connections), connection_timeout: policy.connection_timeout.or(policy.idle), ..policy };
        let (outcome, idle) = server::drive(UnixListenerStream::new(listener), policy, clean, || take(&endpoint.socket_lock, File::try_lock), shutdown).await;
        let guard = async {
            let held = match idle {
                Some(file) => file,
                None => lock(&endpoint.socket_lock, File::try_lock).await?,
            };
            let (path, device, inode) = DropGuard::dismiss(socket);
            unlink(&path, Some((device, inode)))?;
            Ok(Guard { _socket: held, _session: session })
        }
        .await;
        (outcome, guard)
    }
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> SessionError + '_ { |source| SessionError::Endpoint { path: path.to_owned(), source } }

fn take(path: &Path, try_lock: fn(&File) -> Result<(), TryLockError>) -> Result<Option<File>, SessionError> {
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

fn taken(path: &Path) -> Result<bool, SessionError> {
    match fs_err::File::open(path).map(File::from) {
        Ok(file) => Ok(!acquired(File::try_lock, &file).map_err(at(path))?),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(at(path)(error)),
    }
}

fn rendezvous_backoff() -> impl Iterator<Item = Duration> { ExponentialBuilder::new().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_millis(250)).without_max_times().build() }

async fn lock(path: &Path, try_lock: fn(&File) -> Result<(), TryLockError>) -> Result<File, SessionError> {
    let mut backoff = rendezvous_backoff();
    loop {
        match take(path, try_lock)? {
            Some(file) => break Ok(file),
            None => sleep(backoff.next().unwrap_or_default()).await,
        }
    }
}

fn unlink(path: &Path, identity: Option<(u64, u64)>) -> Result<(), SessionError> {
    match fs_err::symlink_metadata(path) {
        Ok(metadata) if identity.is_some_and(|expected| expected != (metadata.dev(), metadata.ino())) => Ok(()),
        Ok(metadata) if metadata.file_type().is_socket() => fs_err::remove_file(path).map_err(at(path)),
        Ok(_) => Err(SessionError::NotSocket { path: path.to_owned() }),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(at(path)(error)),
    }
}

fn remove_bound((path, device, inode): (PathBuf, u64, u64)) {
    if let Err(error) = unlink(&path, Some((device, inode))) {
        tracing::warn!(%error, "could not remove session socket");
    }
}

// --- [PROCESS] -------------------------------------------------------------------------

pub fn detach() -> Result<(), SessionError> {
    setsid().map_err(|error| SessionError::Detach(error.into()))?;
    let limit = getrlimit(Resource::Nofile);
    let ceiling = cfg_select! {
        target_os = "macos" => {{
            use sysctl::{Ctl, Sysctl};
            let ceiling = Ctl::new("kern.maxfilesperproc").and_then(|value| value.value()).map_err(|error| SessionError::FileLimit(io::Error::other(error)))?;
            let ceiling = ceiling
                .as_int()
                .copied()
                .and_then(|ceiling| u64::try_from(ceiling).ok())
                .ok_or_else(|| SessionError::FileLimit(io::Error::new(ErrorKind::InvalidData, "kern.maxfilesperproc returned an invalid descriptor limit")))?;
            Some(limit.maximum.map_or(ceiling, |maximum| maximum.min(ceiling)))
        }},
        _ => limit.maximum,
    };
    match (limit.current, ceiling) {
        (Some(held), Some(target)) if held < target => setrlimit(Resource::Nofile, rustix::process::Rlimit { current: Some(target), ..limit }).map_err(|error| SessionError::FileLimit(error.into())),
        _ => Ok(()),
    }
}

fn connections() -> Option<NonZero<usize>> {
    getrlimit(Resource::Nofile).current.map(|limit| limit / 4).map(|limit| NonZero::new(usize::try_from(limit).unwrap_or(usize::MAX)).unwrap_or(NonZero::<usize>::MIN))
}

pub fn stdio_pipes() -> io::Result<impl AsyncRead + AsyncWrite + Unpin> {
    let read = nonblocking_pipe(io::stdin().as_fd())?.map(pipe::Receiver::from_owned_fd).transpose()?;
    let write = nonblocking_pipe(io::stdout().as_fd())?.map(pipe::Sender::from_owned_fd).transpose()?;
    let read = read.map_or_else(
        || {
            cfg_select! {
                target_os = "linux" => reopened(Path::new("/proc/self/fd/0"), |path| pipe::OpenOptions::new().open_receiver(path)),
                _ => Ok::<_, io::Error>(None),
            }
        },
        |pipe| Ok(Some(pipe)),
    )?;
    let write = write.map_or_else(
        || {
            cfg_select! {
                target_os = "linux" => reopened(Path::new("/proc/self/fd/1"), |path| pipe::OpenOptions::new().open_sender(path)),
                _ => Ok::<_, io::Error>(None),
            }
        },
        |pipe| Ok(Some(pipe)),
    )?;
    let read: Box<dyn AsyncRead + Unpin + Send> = match read {
        Some(pipe) => Box::new(pipe),
        None => Box::new(tokio::io::stdin()),
    };
    let write: Box<dyn AsyncWrite + Unpin + Send> = match write {
        Some(pipe) => Box::new(pipe),
        None => Box::new(tokio::io::stdout()),
    };
    Ok(tokio::io::join(read, write))
}

fn nonblocking_pipe(fd: BorrowedFd<'_>) -> io::Result<Option<OwnedFd>> {
    let pipe = FileType::from_raw_mode(fstat(fd)?.st_mode) == FileType::Fifo;
    (pipe && fcntl_getfl(fd)?.contains(OFlags::NONBLOCK)).then(|| fd.try_clone_to_owned()).transpose()
}

#[cfg(target_os = "linux")]
fn reopened<T>(path: &Path, open: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<Option<T>> { fs_err::metadata(path)?.file_type().is_fifo().then(|| open(path)).transpose() }
