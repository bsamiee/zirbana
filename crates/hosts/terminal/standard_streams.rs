use core::pin::Pin;
use core::task::{Context, Poll};
use std::io::{self, IoSlice};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::nonpoison::Mutex;

use rustix::fs::{FileType, Mode, OFlags, fcntl_getfl, fcntl_setfl, fstat, open};
use rustix::io::{Errno, fcntl_dupfd_cloexec, retry_on_intr};
use rustix::pty::ptsname;
use rustix::termios::isatty;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio_util::either::Either;

use crate::errors::{Operation, TerminalError};

// --- [VALUES] --------------------------------------------------------------------------

static CHANGED: Mutex<Changed> = Mutex::new(Changed { users: 0, descriptors: Vec::new() });

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STREAMS]

#[derive(Debug)]
pub struct Reader {
    stream: Either<Receiver, File>,
    _changed: Option<Nonblocking>,
}

#[derive(Debug)]
pub struct Writer {
    stream: Either<Sender, File>,
    _changed: Option<Nonblocking>,
}

impl Reader {
    pub fn stdin() -> Result<Self, TerminalError> { Self::from_fd(io::stdin().as_fd()) }

    pub fn from_fd(fd: BorrowedFd<'_>) -> Result<Self, TerminalError> {
        open_stream(fd, OFlags::RDONLY, Receiver::from_owned_fd_unchecked).map(|(stream, changed)| Self { stream, _changed: changed }).map_err(descriptor_error)
    }
}

impl Writer {
    pub fn stdout() -> Result<Self, TerminalError> { Self::from_fd(io::stdout().as_fd()) }

    pub fn stderr() -> Result<Self, TerminalError> { Self::from_fd(io::stderr().as_fd()) }

    pub fn from_fd(fd: BorrowedFd<'_>) -> Result<Self, TerminalError> {
        open_stream(fd, OFlags::WRONLY, Sender::from_owned_fd_unchecked).map(|(stream, changed)| Self { stream, _changed: changed }).map_err(descriptor_error)
    }

    pub(crate) fn from_nonblocking(fd: OwnedFd) -> io::Result<Self> { Sender::from_owned_fd_unchecked(fd).map(|stream| Self { stream: Either::Left(stream), _changed: None }) }
}

impl AsyncRead for Reader {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.stream).poll_read(cx, output) }
}

impl AsyncWrite for Writer {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> { Pin::new(&mut self.stream).poll_write(cx, bytes) }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffers: &[IoSlice<'_>]) -> Poll<io::Result<usize>> { Pin::new(&mut self.stream).poll_write_vectored(cx, buffers) }

    fn is_write_vectored(&self) -> bool { self.stream.is_write_vectored() }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.stream).poll_flush(cx) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.stream).poll_shutdown(cx) }
}

// --- [DESCRIPTORS]

#[derive(Debug)]
struct Nonblocking;

impl Nonblocking {
    fn acquire(fd: BorrowedFd<'_>) -> rustix::io::Result<Self> {
        let mut changed = CHANGED.lock();
        let flags = fcntl_getfl(fd)?;
        if !flags.contains(OFlags::NONBLOCK) {
            let restored = duplicate(fd)?;
            fcntl_setfl(fd, flags | OFlags::NONBLOCK)?;
            changed.descriptors.push(restored);
        }
        changed.users += 1;
        Ok(Self)
    }
}

impl Drop for Nonblocking {
    fn drop(&mut self) {
        let mut changed = CHANGED.lock();
        changed.users -= 1;
        if changed.users == 0 {
            changed.descriptors.drain(..).for_each(|fd| {
                let restored = fcntl_getfl(&fd).and_then(|flags| fcntl_setfl(&fd, flags - OFlags::NONBLOCK));
                restored.unwrap_or_else(|error| tracing::warn!(%error, "could not restore blocking file status"));
            });
        }
    }
}

struct Changed {
    users: usize,
    descriptors: Vec<OwnedFd>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn open_stream<Stream>(fd: BorrowedFd<'_>, access: OFlags, register: fn(OwnedFd) -> io::Result<Stream>) -> io::Result<(Either<Stream, File>, Option<Nonblocking>)> {
    let flags = fcntl_getfl(fd)?;
    let actual = flags & OFlags::ACCMODE;
    let path_only = cfg_select! {
        target_os = "linux" => flags.contains(OFlags::PATH),
        _ => false,
    };
    let blocking = || Ok((Either::Right(File::from_std(duplicate(fd)?.into())), None));
    match FileType::from_raw_mode(fstat(fd)?.st_mode) {
        _ if path_only || (actual != access && actual != OFlags::RDWR) => Err(Errno::BADF.into()),
        FileType::Directory => Err(Errno::ISDIR.into()),
        FileType::RegularFile | FileType::BlockDevice => blocking(),
        kind => {
            let (owned, changed) = match reopen(fd, kind, access) {
                Some(owned) => (owned, None),
                None => (duplicate(fd)?, Some(Nonblocking::acquire(fd)?)),
            };
            match register(owned) {
                Err(error) if kind == FileType::CharacterDevice && matches!(Errno::from_io_error(&error), Some(Errno::PERM | Errno::INVAL | Errno::NODEV | Errno::OPNOTSUPP)) => blocking(),
                registered => registered.map(|stream| (Either::Left(stream), changed)),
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

pub(crate) fn descriptor_error(source: impl Into<io::Error>) -> TerminalError { Operation::Control("open a stream for terminal I/O").failure(source) }
