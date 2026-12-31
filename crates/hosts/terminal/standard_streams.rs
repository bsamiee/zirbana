use core::pin::Pin;
use core::task::{Context, Poll, ready};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{FileType, Mode, OFlags, fcntl_getfl, fstat, open};
use rustix::io::{Errno, read, retry_on_intr, write};
use rustix::{pipe::PIPE_BUF, pty::ptsname, termios::isatty};
use tokio::fs::File;
use tokio::io::unix::{AsyncFd, AsyncFdReadyGuard};
use tokio::io::{AsyncRead, AsyncWrite, Interest, ReadBuf};
use tokio::task::coop::poll_proceed;

use crate::{TerminalError, during};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STREAMS]

#[derive(Debug)]
pub struct Reader(Descriptor);

#[derive(Debug)]
pub struct Writer(Descriptor);

impl Reader {
    pub fn stdin() -> Result<Self, TerminalError> { Self::from_fd(io::stdin().as_fd()).map_err(during("read standard input")) }

    pub fn from_fd(fd: BorrowedFd<'_>) -> io::Result<Self> { Descriptor::open(fd, OFlags::RDONLY, Interest::READABLE).map(Self) }
}

impl Writer {
    pub fn stdout() -> Result<Self, TerminalError> { Self::from_fd(io::stdout().as_fd()).map_err(during("write standard output")) }

    pub fn stderr() -> Result<Self, TerminalError> { Self::from_fd(io::stderr().as_fd()).map_err(during("write standard error")) }

    pub fn from_fd(fd: BorrowedFd<'_>) -> io::Result<Self> { Descriptor::open(fd, OFlags::WRONLY, Interest::WRITABLE).map(Self) }
}

impl AsyncRead for Reader {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match &mut self.0 {
            _ if output.remaining() == 0 => Poll::Ready(Ok(())),
            Descriptor::File(file) => Pin::new(file).poll_read(cx, output),
            Descriptor::Evented(stream) => {
                let length = ready!(poll_io(|| stream.poll_read_ready(cx), PollFlags::IN, |stream| read(stream, output.initialize_unfilled())))?;
                output.advance(length);
                Poll::Ready(Ok(()))
            }
        }
    }
}

impl AsyncWrite for Writer {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        match &self.0 {
            _ if bytes.is_empty() => Poll::Ready(Ok(0)),
            Descriptor::File(file) => {
                ready!(poll_proceed(cx)).made_progress();
                Poll::Ready(retry_on_intr(|| write(file, bytes)).map_err(Into::into))
            }
            Descriptor::Evented(stream) => poll_io(|| stream.poll_write_ready(cx), PollFlags::OUT, |stream| write(stream, bytes.get(..PIPE_BUF).unwrap_or(bytes))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> { Poll::Ready(Ok(())) }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.poll_flush(cx) }
}

// --- [DESCRIPTORS]

#[derive(Debug)]
enum Descriptor {
    Evented(AsyncFd<OwnedFd>),
    File(File),
}

impl Descriptor {
    fn open(fd: BorrowedFd<'_>, access: OFlags, interest: Interest) -> io::Result<Self> {
        let kind = FileType::from_raw_mode(fstat(fd)?.st_mode);
        let granted = fcntl_getfl(fd)? & OFlags::ACCMODE;
        let is_named_fifo_reader = cfg_select! {
            target_os = "macos" => kind == FileType::Fifo && access == OFlags::RDONLY && rustix::fs::getpath(fd).is_ok(),
            _ => false,
        };
        let file = || fd.try_clone_to_owned().map(|owned| Self::File(File::from_std(owned.into())));
        #[expect(unsafe_code, reason = "An owned descriptor stays open and names the same file until it is dropped")]
        let register = |owned: OwnedFd| unsafe { AsyncFd::register_with_interest(owned, interest) }.map_err(io::Error::from);
        match kind {
            _ if granted != access && granted != OFlags::RDWR => Err(Errno::BADF.into()),
            FileType::RegularFile | FileType::BlockDevice => file(),
            FileType::Fifo if is_named_fifo_reader => file(),
            _ => match reopen(fd, access).map_or_else(|| fd.try_clone_to_owned(), Ok).and_then(register) {
                Err(refused) if matches!(Errno::from_io_error(&refused), Some(Errno::PERM | Errno::INVAL)) => file(),
                registered => registered.map(Self::Evented),
            },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn reopen(terminal: BorrowedFd<'_>, access: OFlags) -> Option<OwnedFd> {
    let named = Some(terminal).filter(|fd| isatty(fd) && ptsname(fd, Vec::new()).is_err())?;
    let path = cfg_select! {
        target_os = "macos" => rustix::fs::getpath(named),
        _ => rustix::termios::ttyname(named, Vec::new()),
    };
    open(path.ok()?, access | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty()).ok()
}

fn poll_io<'stream>(
    mut poll_ready: impl FnMut() -> Poll<io::Result<AsyncFdReadyGuard<'stream, OwnedFd>>>,
    flags: PollFlags,
    mut act: impl FnMut(&OwnedFd) -> rustix::io::Result<usize>,
) -> Poll<io::Result<usize>> {
    loop {
        let acted = ready!(poll_ready())?.try_io(|stream| {
            let count = retry_on_intr(|| poll(&mut [PollFd::new(stream, flags)], Some(&Timespec::default())))?;
            (count > 0).ok_or(ErrorKind::WouldBlock)?;
            Ok(act(stream.get_ref())?)
        });
        if let Ok(outcome) = acted {
            break Poll::Ready(outcome);
        }
    }
}
