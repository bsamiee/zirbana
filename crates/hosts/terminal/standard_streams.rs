use core::pin::Pin;
use core::task::{Context, Poll, ready};
use core::{mem, slice};
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io::{self, IoSlice};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::panic::update_hook;
use std::sync::Once;
use std::sync::nonpoison::Mutex;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Dev, FileType, Mode, OFlags, fcntl_getfl, fstat, open};
use rustix::io::{Errno, fcntl_dupfd_cloexec, ioctl_fionbio, retry_on_intr, writev};
use rustix::pty::ptsname;
use rustix::termios::{isatty, tcgetsid};
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio::task::coop::poll_proceed;

use crate::errors::{Operation, TerminalError};

// --- [VALUES] --------------------------------------------------------------------------

static CHANGED: Mutex<BTreeMap<(Dev, u64), Changed>> = Mutex::new(BTreeMap::new());

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STREAMS]

#[derive(Debug)]
pub struct Reader(Transport<Receiver>);

#[derive(Debug)]
pub struct Writer(Transport<Sender>);

impl Reader {
    pub fn stdin() -> Result<Self, TerminalError> { Self::from_fd(io::stdin().as_fd()).map_err(|error| Operation::ReadInput.failure(error.source)) }

    pub fn from_fd(fd: BorrowedFd<'_>) -> Result<Self, TerminalError> { Transport::open(fd, OFlags::RDONLY, Receiver::from_owned_fd_unchecked).map(Self).map_err(descriptor_error) }
}

impl Writer {
    pub fn stdout() -> Result<Self, TerminalError> { Self::from_fd(io::stdout().as_fd()).map_err(|error| Operation::WriteOutput.failure(error.source)) }

    pub fn stderr() -> Result<Self, TerminalError> { Self::from_fd(io::stderr().as_fd()).map_err(|error| Operation::WriteError.failure(error.source)) }

    pub fn from_fd(fd: BorrowedFd<'_>) -> Result<Self, TerminalError> { Transport::open(fd, OFlags::WRONLY, Sender::from_owned_fd_unchecked).map(Self).map_err(descriptor_error) }

    pub(crate) fn from_nonblocking(fd: OwnedFd) -> io::Result<Self> { Sender::from_owned_fd_unchecked(fd).map(|stream| Self(Transport::Evented { stream, _nonblocking: None })) }
}

impl AsyncRead for Reader {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match &mut self.0 {
            Transport::File(file) => Pin::new(file).poll_read(cx, output),
            Transport::Evented { stream, .. } => Pin::new(stream).poll_read(cx, output),
        }
    }
}

impl AsyncWrite for Writer {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        match &mut self.0 {
            Transport::Evented { stream, .. } => Pin::new(stream).poll_write(cx, bytes),
            Transport::File(file) => poll_now(cx, || rustix::io::write(&*file, bytes)),
        }
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffers: &[IoSlice<'_>]) -> Poll<io::Result<usize>> {
        match &mut self.0 {
            Transport::Evented { stream, .. } => Pin::new(stream).poll_write_vectored(cx, buffers),
            Transport::File(file) => poll_now(cx, || writev(&*file, buffers)),
        }
    }

    fn is_write_vectored(&self) -> bool { true }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> { Poll::Ready(Ok(())) }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.poll_flush(cx) }
}

// --- [DESCRIPTORS]

#[derive(Debug)]
enum Transport<Stream> {
    Evented { stream: Stream, _nonblocking: Option<Nonblocking> },
    File(File),
}

impl<Stream> Transport<Stream> {
    fn open(fd: BorrowedFd<'_>, access: OFlags, register: fn(OwnedFd) -> io::Result<Stream>) -> io::Result<Self> {
        let kind = FileType::from_raw_mode(fstat(fd)?.st_mode);
        let granted = fcntl_getfl(fd)?
            & cfg_select! {
                target_os = "linux" => OFlags::ACCMODE.union(OFlags::PATH),
                _ => OFlags::ACCMODE,
            };
        let end_unreported = cfg_select! {
            target_os = "macos" => kind == FileType::Fifo && access == OFlags::RDONLY && rustix::fs::getpath(fd).is_ok(),
            _ => false,
        };
        let file = || fd.try_clone_to_owned().map(|owned| Self::File(File::from_std(owned.into())));
        match kind {
            _ if granted != access && granted != OFlags::RDWR => Err(Errno::BADF.into()),
            FileType::Directory => Err(Errno::ISDIR.into()),
            FileType::RegularFile | FileType::BlockDevice => file(),
            FileType::Fifo if end_unreported => file(),
            _ => reopen(fd, kind, access).map_or_else(
                || match fd.try_clone_to_owned().and_then(register) {
                    Err(refused) if matches!(Errno::from_io_error(&refused), Some(Errno::PERM | Errno::INVAL)) => file(),
                    registered => registered.and_then(|stream| Ok(Self::Evented { stream, _nonblocking: Some(Nonblocking::acquire(fd)?) })),
                },
                |owned| register(owned).map(|stream| Self::Evented { stream, _nonblocking: None }),
            ),
        }
    }
}

#[derive(Debug)]
struct Nonblocking((Dev, u64));

impl Nonblocking {
    fn acquire(fd: BorrowedFd<'_>) -> io::Result<Self> {
        static INSTALLED: Once = Once::new();
        let install = || {
            update_hook(|print, panic| {
                drop(CHANGED.try_lock().map(|mut changed| mem::take(&mut *changed)));
                print(panic);
            });
        };
        cfg!(panic = "abort").then(|| INSTALLED.call_once(install));
        let status = fstat(fd)?;
        let file = (status.st_dev, status.st_ino);
        let mut changed = CHANGED.lock();
        let blocking = (!fcntl_getfl(fd)?.contains(OFlags::NONBLOCK)).then(|| fd.try_clone_to_owned()).transpose()?;
        blocking.as_ref().map(|shared| ioctl_fionbio(shared, true)).transpose()?;
        let held = changed.entry(file).or_default();
        held.users += 1;
        held.blocking.extend(blocking);
        drop(changed);
        Ok(Self(file))
    }
}

impl Drop for Nonblocking {
    fn drop(&mut self) {
        let mut changed = CHANGED.lock();
        match changed.entry(self.0) {
            Entry::Occupied(last) if last.get().users == 1 => drop(last.remove()),
            entry => drop(entry.and_modify(|held| held.users -= 1)),
        }
    }
}

#[derive(Default)]
struct Changed {
    users: usize,
    blocking: Vec<OwnedFd>,
}

impl Drop for Changed {
    fn drop(&mut self) { self.blocking.iter().for_each(|fd| ioctl_fionbio(fd, false).unwrap_or_else(|error| tracing::warn!(%error, "could not restore blocking file status"))); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn poll_now(cx: &mut Context<'_>, write: impl FnMut() -> rustix::io::Result<usize>) -> Poll<io::Result<usize>> {
    ready!(poll_proceed(cx)).made_progress();
    Poll::Ready(retry_on_intr(write).map_err(Into::into))
}

fn reopen(fd: BorrowedFd<'_>, kind: FileType, access: OFlags) -> Option<OwnedFd> {
    let again = |path: &str| retry_on_intr(|| open(path, access | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())).ok();
    let terminal = kind == FileType::CharacterDevice && isatty(fd) && ptsname(fd, Vec::new()).is_err();
    let controlling = terminal.then(|| tcgetsid(fd).ok()).flatten();
    let opened = cfg_select! {
        target_os = "linux" => (terminal || kind == FileType::Fifo).then(|| again(&format!("/proc/self/fd/{}", fd.as_raw_fd()))).flatten().or_else(|| controlling.and_then(|_| again("/dev/tty"))),
        target_os = "macos" => terminal
            .then_some(fd)
            .into_iter()
            .chain([io::stdin().as_fd(), io::stdout().as_fd(), io::stderr().as_fd()].into_iter().filter(|other| controlling.is_some_and(|session| tcgetsid(other) == Ok(session))))
            .filter_map(|named| rustix::fs::getpath(named).ok()?.into_string().ok())
            .filter(|path| path != "/dev/tty")
            .find_map(|path| again(&path)),
        _ => None,
    }?;
    let mut original = PollFd::from_borrowed_fd(fd, PollFlags::empty());
    let ended = poll(slice::from_mut(&mut original), Some(&Timespec::default())).is_ok() && original.revents().contains(PollFlags::HUP);
    (!ended).then_some(opened)
}

pub(crate) fn duplicate(fd: BorrowedFd<'_>) -> rustix::io::Result<OwnedFd> { retry_on_intr(|| fcntl_dupfd_cloexec(fd, io::stderr().as_raw_fd() + 1)) }

pub(crate) fn descriptor_error(source: impl Into<io::Error>) -> TerminalError { Operation::Control("open a stream for terminal I/O").failure(source) }
