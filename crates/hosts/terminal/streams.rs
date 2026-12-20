use core::pin::Pin;
use core::task::{Context, Poll, ready};
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io::{self, ErrorKind, IoSlice};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::nonpoison::Mutex;

use rustix::fs::{Dev, FileType, Mode, OFlags, Stat, fcntl_getfl, fcntl_setfl, fstat, open};
use rustix::io::{Errno, fcntl_dupfd_cloexec, retry_on_intr};
use rustix::pty::ptsname;
use rustix::termios::isatty;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::unix::pipe::{Receiver, Sender};

use crate::TerminalError;

// --- [STREAMS] -------------------------------------------------------------------------

#[derive(Debug)]
pub struct Reader(Transport<Receiver>);

#[derive(Debug)]
pub struct Writer(Transport<Sender>);

impl Reader {
    pub fn stdin() -> Result<Self, TerminalError> { Self::from_fd(io::stdin().as_fd()) }

    pub fn from_fd(fd: BorrowedFd<'_>) -> Result<Self, TerminalError> {
        Transport::open(fd, OFlags::RDONLY, Receiver::from_owned_fd_unchecked).map(Self).map_err(|source| descriptor_error(fd, source))
    }
}

impl Writer {
    pub fn stdout() -> Result<Self, TerminalError> { Self::from_fd(io::stdout().as_fd()) }

    pub fn stderr() -> Result<Self, TerminalError> { Self::from_fd(io::stderr().as_fd()) }

    pub fn from_fd(fd: BorrowedFd<'_>) -> Result<Self, TerminalError> { Transport::open(fd, OFlags::WRONLY, Sender::from_owned_fd_unchecked).map(Self).map_err(|source| descriptor_error(fd, source)) }

    pub(crate) fn from_nonblocking(fd: OwnedFd) -> io::Result<Self> { Sender::from_owned_fd_unchecked(fd).map(|stream| Self(Transport::Evented { stream, _flags: None })) }
}

impl AsFd for Reader {
    fn as_fd(&self) -> BorrowedFd<'_> { self.0.as_fd() }
}

impl AsFd for Writer {
    fn as_fd(&self) -> BorrowedFd<'_> { self.0.as_fd() }
}

impl AsyncRead for Reader {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match &mut self.0 {
            Transport::File(file) => Pin::new(file).poll_read(cx, output),
            Transport::Evented { stream, .. } => poll_read(stream, cx, output),
        }
    }
}

pub(crate) fn poll_read(stream: &Receiver, cx: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
    match output.remaining() {
        0 => Poll::Ready(Ok(())),
        _ => loop {
            ready!(stream.poll_read_ready(cx))?;
            match stream.try_read(output.initialize_unfilled()) {
                Ok(read) => {
                    output.advance(read);
                    return Poll::Ready(Ok(()));
                }
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => (),
                Err(error) => return Poll::Ready(Err(error)),
            }
        },
    }
}

impl AsyncWrite for Writer {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        match &mut self.0 {
            Transport::Evented { stream, .. } => poll_write(stream, cx, |stream| stream.try_write(bytes)),
            Transport::File(file) => Pin::new(file).poll_write(cx, bytes),
        }
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffers: &[IoSlice<'_>]) -> Poll<io::Result<usize>> {
        match &mut self.0 {
            Transport::Evented { stream, .. } => poll_write(stream, cx, |stream| stream.try_write_vectored(buffers)),
            Transport::File(file) => Pin::new(file).poll_write_vectored(cx, buffers),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match &self.0 {
            Transport::Evented { .. } => true,
            Transport::File(file) => file.is_write_vectored(),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.0 {
            Transport::Evented { .. } => Poll::Ready(Ok(())),
            Transport::File(file) => Pin::new(file).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.poll_flush(cx) }
}

fn poll_write(stream: &Sender, cx: &mut Context<'_>, write: impl Fn(&Sender) -> io::Result<usize>) -> Poll<io::Result<usize>> {
    loop {
        ready!(stream.poll_write_ready(cx))?;
        match write(stream) {
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => (),
            outcome => return Poll::Ready(outcome),
        }
    }
}

// --- [DESCRIPTORS] ---------------------------------------------------------------------

#[derive(Debug)]
enum Transport<Stream> {
    Evented { stream: Stream, _flags: Option<Nonblocking> },
    File(File),
}

impl<Stream: AsFd> AsFd for Transport<Stream> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Evented { stream, .. } => stream.as_fd(),
            Self::File(file) => file.as_fd(),
        }
    }
}

impl<Stream> Transport<Stream> {
    fn open(fd: BorrowedFd<'_>, access: OFlags, register: fn(OwnedFd) -> io::Result<Stream>) -> io::Result<Self> {
        let status = retry_on_intr(|| fstat(fd))?;
        let flags = retry_on_intr(|| fcntl_getfl(fd))?;
        let actual = flags & OFlags::ACCMODE;
        let path_only = cfg_select! {
            target_os = "linux" => flags.contains(OFlags::PATH),
            _ => false,
        };
        let fallback = || duplicate(fd).map(|owned| Self::File(File::from_std(owned.into()))).map_err(io::Error::from);
        match FileType::from_raw_mode(status.st_mode) {
            _ if path_only || (actual != access && actual != OFlags::RDWR) => Err(Errno::BADF.into()),
            FileType::Directory => Err(Errno::ISDIR.into()),
            FileType::RegularFile | FileType::BlockDevice => fallback(),
            kind => {
                let (registered, lease) = match reopen(fd, kind, access) {
                    Some(owned) => (register(owned), None),
                    None => {
                        let owned = duplicate(fd)?;
                        let lease = Nonblocking::acquire(owned.as_fd(), status)?;
                        (register(owned), lease)
                    }
                };
                match registered {
                    Ok(stream) => Ok(Self::Evented { stream, _flags: lease }),
                    Err(error) if kind == FileType::CharacterDevice && matches!(Errno::from_io_error(&error), Some(Errno::PERM | Errno::INVAL | Errno::NODEV | Errno::OPNOTSUPP)) => {
                        drop(lease);
                        fallback()
                    }
                    Err(error) => Err(error),
                }
            }
        }
    }
}

fn reopen(fd: BorrowedFd<'_>, kind: FileType, access: OFlags) -> Option<OwnedFd> {
    let terminal = || kind == FileType::CharacterDevice && isatty(fd) && ptsname(fd, Vec::new()).is_err();
    let path = cfg_select! {
        target_os = "linux" => (kind == FileType::Fifo || terminal()).then(|| format!("/proc/self/fd/{}", fd.as_raw_fd())),
        target_os = "macos" => terminal().then(|| rustix::fs::getpath(fd)).and_then(Result::ok),
        _ => return None,
    }?;
    retry_on_intr(|| open(&path, access | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())).ok()
}

pub(crate) fn duplicate(fd: BorrowedFd<'_>) -> rustix::io::Result<OwnedFd> { retry_on_intr(|| fcntl_dupfd_cloexec(fd, io::stderr().as_raw_fd() + 1)) }

pub(crate) fn descriptor_error(fd: BorrowedFd<'_>, source: impl Into<io::Error>) -> TerminalError { TerminalError::Descriptor { descriptor: fd.as_raw_fd(), source: source.into() } }

// --- [NONBLOCKING] ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FileIdentity(Dev, u64);

impl From<Stat> for FileIdentity {
    fn from(status: Stat) -> Self { Self(status.st_dev, status.st_ino) }
}

#[derive(Default)]
struct ActiveFlags {
    users: usize,
    changed: Vec<OwnedFd>,
}

#[derive(Debug)]
struct Nonblocking(FileIdentity, u32);

static ACTIVE: Mutex<BTreeMap<(FileIdentity, u32), ActiveFlags>> = Mutex::new(BTreeMap::new());

impl Nonblocking {
    fn acquire(fd: BorrowedFd<'_>, status: Stat) -> rustix::io::Result<Option<Self>> {
        let mut active = ACTIVE.lock();
        let old = retry_on_intr(|| fcntl_getfl(fd))?;
        let key = (status.into(), (old & OFlags::ACCMODE).bits());
        if old.contains(OFlags::NONBLOCK) {
            Ok(active.get_mut(&key).map(|entry| {
                entry.users += 1;
                Self(key.0, key.1)
            }))
        } else {
            let restore = duplicate(fd)?;
            retry_on_intr(|| fcntl_setfl(fd, old | OFlags::NONBLOCK))?;
            let entry = active.entry(key).or_default();
            entry.users += 1;
            entry.changed.push(restore);
            Ok(Some(Self(key.0, key.1)))
        }
    }
}

impl Drop for Nonblocking {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock();
        match active.entry((self.0, self.1)) {
            Entry::Occupied(held) if held.get().users == 1 => held.remove().changed.into_iter().for_each(|fd| {
                let restored = retry_on_intr(|| fcntl_getfl(&fd)).and_then(|flags| retry_on_intr(|| fcntl_setfl(&fd, flags - OFlags::NONBLOCK)));
                restored.unwrap_or_else(|error| tracing::warn!(%error, "could not restore blocking file status"));
            }),
            Entry::Occupied(mut held) => held.get_mut().users -= 1,
            Entry::Vacant(_) => (),
        }
    }
}

// --- [OUTPUT] --------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Sink<Writer>(Option<Writer>);

impl<Writer> Sink<Writer> {
    pub(crate) const fn new(writer: Writer) -> Self { Self(Some(writer)) }

    pub(crate) const fn is_closed(&self) -> bool { self.0.is_none() }
}

impl<Writer: AsyncWrite + Unpin> Sink<Writer> {
    pub(crate) async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        match &mut self.0 {
            Some(writer) => write(writer, bytes).await.inspect_err(|_| self.0 = None).or_else(|error| (error.kind() == ErrorKind::BrokenPipe).then_some(()).ok_or(error)),
            None => Ok(()),
        }
    }
}

pub(crate) async fn write(output: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> io::Result<()> {
    output.write_all(bytes).await?;
    output.flush().await
}
