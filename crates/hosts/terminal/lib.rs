#![feature(nonpoison_mutex, sync_nonpoison)]

use core::pin::Pin;
use core::task::{Context, Poll};
use std::collections::BTreeMap;
use std::io::{self, IsTerminal};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::nonpoison::Mutex;

use rustix::fs::{Dev, FileType, OFlags, Stat, fcntl_getfl, fcntl_setfl, fstat};
use rustix::io::{Errno, fcntl_dupfd_cloexec, retry_on_intr};
use rustix::termios::{OptionalActions, Termios, Winsize, isatty, tcgetattr, tcgetwinsize, tcsetattr};
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio_util::either::Either;

// --- [TERMINAL] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct Terminal {
    fd: OwnedFd,
    settings: Termios,
    events: Signal,
    raw: bool,
}

impl Terminal {
    pub fn open() -> io::Result<Option<Self>> {
        let input = io::stdin();
        (input.is_terminal() && io::stdout().is_terminal())
            .then(|| {
                let fd = duplicate(input.as_fd())?;
                let settings = retry_on_intr(|| tcgetattr(&fd))?;
                let events = signal(SignalKind::window_change())?;
                Ok(Self { fd, settings, events, raw: false })
            })
            .transpose()
    }

    pub fn size(&self) -> io::Result<Winsize> { Ok(retry_on_intr(|| tcgetwinsize(&self.fd))?) }

    #[must_use]
    pub const fn settings(&self) -> &Termios { &self.settings }

    pub fn raw(&mut self) -> io::Result<()> {
        let mut raw = self.settings.clone();
        raw.make_raw();
        retry_on_intr(|| tcsetattr(&self.fd, OptionalActions::Now, &raw))?;
        self.raw = true;
        Ok(())
    }

    pub async fn resized(&mut self) -> io::Result<Winsize> {
        self.events.recv().await.ok_or(io::ErrorKind::BrokenPipe)?;
        self.size()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if self.raw {
            retry_on_intr(|| tcsetattr(&self.fd, OptionalActions::Now, &self.settings)).unwrap_or_else(|error| tracing::warn!(%error, "could not restore terminal settings"));
        }
    }
}

// --- [STANDARD IO] ---------------------------------------------------------------------

pub fn stdin() -> io::Result<impl AsyncRead + Unpin> { stdio(io::stdin().as_fd(), Receiver::from_owned_fd_unchecked) }

pub fn stdout() -> io::Result<impl AsyncWrite + Unpin> { stdio(io::stdout().as_fd(), Sender::from_owned_fd_unchecked) }

pub fn stderr() -> io::Result<impl AsyncWrite + Unpin> { stdio(io::stderr().as_fd(), Sender::from_owned_fd_unchecked) }

struct Stream<I> {
    io: Either<I, File>,
    _flags: Option<FileFlags>,
}

impl<I: AsyncRead + Unpin> AsyncRead for Stream<I> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.io).poll_read(cx, buffer) }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for Stream<I> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> { Pin::new(&mut self.io).poll_write(cx, buffer) }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.io).poll_flush(cx) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.io).poll_shutdown(cx) }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FileKey(Dev, u64, u32);

#[derive(Default)]
struct Active {
    users: usize,
    changed: Vec<OwnedFd>,
}

static ACTIVE: Mutex<BTreeMap<FileKey, Active>> = Mutex::new(BTreeMap::new());

struct FileFlags(FileKey);

impl FileFlags {
    fn nonblocking(fd: BorrowedFd<'_>, file: Stat) -> io::Result<Self> {
        let mut active = ACTIVE.lock();
        let old = retry_on_intr(|| fcntl_getfl(fd))?;
        let key = FileKey(file.st_dev, file.st_ino, (old & OFlags::ACCMODE).bits());
        let changed = (!old.contains(OFlags::NONBLOCK))
            .then(|| {
                let restore = duplicate(fd)?;
                retry_on_intr(|| fcntl_setfl(fd, old | OFlags::NONBLOCK))?;
                Ok::<_, Errno>(restore)
            })
            .transpose()?;
        let entry = active.entry(key).or_default();
        entry.users += 1;
        entry.changed.extend(changed);
        Ok(Self(key))
    }
}

impl Drop for FileFlags {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock();
        let finished = active.get_mut(&self.0).is_some_and(|held| {
            held.users -= 1;
            held.users == 0
        });
        if finished && let Some(held) = active.remove(&self.0) {
            held.changed.into_iter().for_each(|fd| {
                let flags = retry_on_intr(|| fcntl_getfl(&fd));
                let restored = flags.and_then(|flags| retry_on_intr(|| fcntl_setfl(&fd, flags - OFlags::NONBLOCK)));
                restored.unwrap_or_else(|error| tracing::warn!(%error, "could not restore standard I/O flags"));
            });
        }
    }
}

fn stdio<I>(fd: BorrowedFd<'_>, poll: fn(OwnedFd) -> io::Result<I>) -> io::Result<Stream<I>> {
    let status = fstat(fd)?;
    let file = || Ok(Stream { io: Either::Right(File::from_std(duplicate(fd)?.into())), _flags: None });
    match FileType::from_raw_mode(status.st_mode) {
        FileType::RegularFile | FileType::BlockDevice | FileType::Directory => file(),
        kind => {
            let stream = duplicate(fd)?;
            let flags = FileFlags::nonblocking(stream.as_fd(), status)?;
            match poll(stream) {
                Ok(stream) => Ok(Stream { io: Either::Left(stream), _flags: Some(flags) }),
                Err(error) if kind == FileType::CharacterDevice && !isatty(fd) && matches!(Errno::from_io_error(&error), Some(Errno::PERM | Errno::INVAL | Errno::NODEV | Errno::OPNOTSUPP)) => {
                    drop(flags);
                    file()
                }
                Err(error) => Err(error),
            }
        }
    }
}

fn duplicate(fd: BorrowedFd<'_>) -> rustix::io::Result<OwnedFd> { retry_on_intr(|| fcntl_dupfd_cloexec(fd, 3)) }
