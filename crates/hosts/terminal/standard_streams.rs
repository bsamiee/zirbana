use core::pin::Pin;
use core::task::{Context, Poll, ready};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{FileType, Mode, OFlags, fcntl_getfl, fstat, open};
use rustix::io::{Errno, read, retry_on_intr, write};
use rustix::pipe::PIPE_BUF;
use rustix::pty::ptsname;
use rustix::termios::isatty;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio::task::coop::poll_proceed;

use crate::errors::{Operation, TerminalError};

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
}

impl AsyncRead for Reader {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match &mut self.0 {
            Transport::File(file) => Pin::new(file).poll_read(cx, output),
            Transport::Evented(stream) => loop {
                ready!(stream.poll_read_ready(cx))?;
                match stream.try_io(|| without_blocking(&*stream, PollFlags::IN, || read(&*stream, output.initialize_unfilled()))) {
                    Err(source) if source.kind() == ErrorKind::WouldBlock => (),
                    received => return Poll::Ready(received.map(|length| output.advance(length))),
                }
            },
        }
    }
}

impl AsyncWrite for Writer {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        match &mut self.0 {
            Transport::File(file) => {
                ready!(poll_proceed(cx)).made_progress();
                Poll::Ready(retry_on_intr(|| write(&*file, bytes)).map_err(Into::into))
            }
            Transport::Evented(stream) => loop {
                ready!(stream.poll_write_ready(cx))?;
                match stream.try_io(|| without_blocking(&*stream, PollFlags::OUT, || write(&*stream, bytes.get(..PIPE_BUF).unwrap_or(bytes)))) {
                    Err(source) if source.kind() == ErrorKind::WouldBlock => (),
                    sent => return Poll::Ready(sent),
                }
            },
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> { Poll::Ready(Ok(())) }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { self.poll_flush(cx) }
}

// --- [DESCRIPTORS]

#[derive(Debug)]
enum Transport<Stream> {
    Evented(Stream),
    File(File),
}

impl<Stream> Transport<Stream> {
    fn open(fd: BorrowedFd<'_>, access: OFlags, register: fn(OwnedFd) -> io::Result<Stream>) -> io::Result<Self> {
        let kind = FileType::from_raw_mode(fstat(fd)?.st_mode);
        let granted = fcntl_getfl(fd)? & OFlags::ACCMODE;
        let end_unreported = cfg_select! {
            target_os = "macos" => kind == FileType::Fifo && access == OFlags::RDONLY && rustix::fs::getpath(fd).is_ok(),
            _ => false,
        };
        let file = || fd.try_clone_to_owned().map(|owned| Self::File(File::from_std(owned.into())));
        match kind {
            _ if granted != access && granted != OFlags::RDWR => Err(Errno::BADF.into()),
            FileType::RegularFile | FileType::BlockDevice => file(),
            FileType::Fifo if end_unreported => file(),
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

fn without_blocking(fd: impl AsFd, ready: PollFlags, act: impl FnOnce() -> rustix::io::Result<usize>) -> io::Result<usize> {
    let count = retry_on_intr(|| poll(&mut [PollFd::new(&fd, ready)], Some(&Timespec::default())))?;
    (count > 0).ok_or(Errno::AGAIN).and_then(|()| act()).map_err(Into::into)
}

pub(crate) fn descriptor_error(source: impl Into<io::Error>) -> TerminalError { Operation::Control("open a stream for terminal I/O").failure(source) }
