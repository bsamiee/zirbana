use core::pin::{Pin, pin};
use core::task::{Context, Poll};
use std::error::Report;
use std::io::{self, Cursor, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::Stdio;

use rustix::buffer::spare_capacity;
use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, read, retry_on_intr};
use rustix::param::page_size;
use rustix::process::{Pid, Signal, kill_current_process_group};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Action, Termios, Winsize, isatty, tcflow, tcsetwinsize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf, copy, sink};
use tokio::net::unix::pipe::Receiver;
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

use crate::errors::{Operation, TerminalError};
use crate::process::{ExitStatus, forward_signal};
use crate::raw_mode::{attributes, set, size};
use crate::standard_streams::{Writer, duplicate, poll_read};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Pty {
    controller: Receiver,
    terminal: Option<OwnedFd>,
}

impl Pty {
    pub fn open(configure: impl FnOnce(&mut Termios), terminal: Option<BorrowedFd<'_>>) -> Result<(Self, OwnedFd), TerminalError> {
        let failed = |source: Errno| Operation::Control("open a pseudoterminal").failure(source);
        let terminal = terminal.filter(|fd| isatty(fd)).map(duplicate).transpose().map_err(failed)?;
        let (controller, peer) = retry_on_intr(pair).map_err(failed)?;
        let mut settings = attributes(&peer)?;
        configure(&mut settings);
        set(&peer, &settings).map_err(|source| Operation::Control("set terminal mode").failure(source))?;
        let pty = Self { controller: Receiver::from_owned_fd_unchecked(controller).map_err(|source| Operation::Control("open a pseudoterminal").failure(source))?, terminal };
        pty.terminal.as_ref().map(|fd| pty.resize(size(fd)?)).transpose()?;
        Ok((pty, peer))
    }

    pub fn input(&self) -> Result<Writer, TerminalError> {
        duplicate(self.as_fd()).map_err(io::Error::from).and_then(Writer::from_nonblocking).map_err(|source| Operation::Control("open a pseudoterminal").failure(source))
    }

    pub fn output(&self, exited: impl Future<Output = ()> + Unpin) -> impl AsyncRead + Unpin { Output::Live(self, exited) }

    pub fn resize(&self, window: Winsize) -> Result<(), TerminalError> { retry_on_intr(|| tcsetwinsize(self, window)).map_err(|source| Operation::Resize.failure(source)) }

    pub async fn relay(self, mut destination: impl AsyncWrite + Unpin, exited: impl Future<Output = ()>) -> Result<(), TerminalError> {
        let exited = pin!(exited);
        let mut output = self.output(exited);
        let mut relaying = pin!(async {
            match copy(&mut output, &mut destination).await {
                Err(failure) => {
                    let drained = copy(&mut output, &mut sink()).await;
                    (failure.kind() == ErrorKind::BrokenPipe).ok_or(failure).and(drained)
                }
                relayed => relayed,
            }
            .map(drop)
            .map_err(|source| Operation::Control("drain pseudoterminal output").failure(source))
        });
        tokio::select! {
            relayed = &mut relaying => relayed,
            Some(Err(failure)) = async { Some(self.follow(self.terminal.as_ref()?).await) } => relaying.await.and(Err(failure)),
        }
    }

    async fn follow(&self, terminal: &OwnedFd) -> Result<!, TerminalError> {
        let listen = |kind| signal(kind).map_err(|source| Operation::Control("listen for signals").failure(source));
        let notify = |()| kill_current_process_group(Signal::WINCH).map_err(|source| Operation::Resize.failure(source));
        let (mut resized, mut resumed) = (listen(SignalKind::window_change())?, listen(SignalKind::from_raw(Signal::CONT.as_raw()))?);
        loop {
            let window = size(terminal)?;
            match size(self) {
                Ok(current) => (window != current)
                    .then(|| self.resize(window).and_then(notify))
                    .transpose()
                    .map(drop)
                    .or_else(|failure| matches!(&failure, TerminalError { operation: Operation::Resize, source } if hung_up(source)).ok_or(failure))?,
                Err(failure) => matches!(&failure, TerminalError { operation: Operation::ReadSize, source } if hung_up(source)).ok_or(failure)?,
            }
            tokio::select! {
                _ = resized.recv() => (),
                _ = resumed.recv() => (),
            }
        }
    }

    fn queued(&self) -> Vec<u8> {
        let pause = || peer(self).and_then(|peer| tcflow(&peer, Action::OOff).map(|()| peer));
        let paused = cfg!(target_os = "linux").then(|| retry_on_intr(pause)).transpose();
        let mut bytes = Vec::new();
        let mut more = || {
            bytes.reserve(page_size());
            matches!(retry_on_intr(|| read(self, spare_capacity(&mut bytes))), Ok(1..)) && (matches!(paused, Ok(Some(_))) || bytes.len() < page_size())
        };
        while more() {}
        paused
            .and_then(|peer| peer.map(|peer| retry_on_intr(|| tcflow(&peer, Action::OOn))).transpose())
            .map_or_else(|error| tracing::debug!(%error, "could not hold pseudoterminal output while draining it"), drop);
        bytes
    }
}

impl AsFd for Pty {
    fn as_fd(&self) -> BorrowedFd<'_> { self.controller.as_fd() }
}

enum Output<'pty, Exited> {
    Live(&'pty Pty, Exited),
    Queued(Cursor<Vec<u8>>),
}

impl<Exited: Future<Output = ()> + Unpin> AsyncRead for Output<'_, Exited> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Queued(bytes) => Pin::new(bytes).poll_read(cx, buffer),
            Self::Live(pty, exited) => match Pin::new(exited).poll(cx) {
                Poll::Ready(()) => {
                    *self = Self::Queued(Cursor::new(pty.queued()));
                    self.poll_read(cx, buffer)
                }
                Poll::Pending => match poll_read(&pty.controller, cx, buffer) {
                    Poll::Ready(Err(error)) if hung_up(&error) => Poll::Ready(Ok(())),
                    read => read,
                },
            },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn run<Stop>(mut command: Command, stopped: impl Future<Output = Stop>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    let failed = |source: io::Error| Operation::Control("run the command").failure(source);
    let listen = |kind| signal(kind).map_err(|source| Operation::Control("listen for signals").failure(source));
    let (mut interrupted, mut terminated) = (listen(SignalKind::interrupt())?, listen(SignalKind::terminate())?);
    let (output, diagnostics) = (Writer::stdout()?, Writer::stderr()?);
    let (out, out_terminal) = Pty::open(Termios::make_raw, Some(output.as_fd()))?;
    let (err, err_terminal) = Pty::open(Termios::make_raw, Some(diagnostics.as_fd()))?;
    let mut child = command.stdout(Stdio::from(out_terminal)).stderr(Stdio::from(err_terminal)).kill_on_drop(true).spawn().map_err(failed)?;
    drop(command);
    let pid = child.id().and_then(|id| Pid::from_raw(id.cast_signed()));
    let exited = CancellationToken::new();
    let wait = async {
        let _exited = exited.drop_guard_ref();
        let mut stopped = pin!(stopped);
        loop {
            let forwarded = tokio::select! {
                biased;
                ended = child.wait() => break ended.map(|status| Ok(status.into())).map_err(failed),
                reason = &mut stopped => {
                    child.kill().await.unwrap_or_else(|error| tracing::error!(%error, "could not stop the command"));
                    break Ok(Err(reason));
                }
                Some(()) = interrupted.recv() => forward_signal(pid, Signal::INT),
                Some(()) = terminated.recv() => forward_signal(pid, Signal::TERM),
            };
            forwarded.unwrap_or_else(|error| tracing::error!(error = %Report::new(error), "could not reach the command"));
        }
    };
    let (outcome, relayed, ended) = tokio::join!(out.relay(output, exited.cancelled()), err.relay(diagnostics, exited.cancelled()), wait);
    [outcome, relayed].into_iter().for_each(|written| written.unwrap_or_else(|error| tracing::error!(error = %Report::new(error), "could not relay the command's output")));
    ended
}

fn pair() -> rustix::io::Result<(OwnedFd, OwnedFd)> {
    let controller = openpt(OpenptFlags::from_bits_retain((OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC | OFlags::NONBLOCK).bits()))?;
    grantpt(&controller)?;
    unlockpt(&controller)?;
    let peer = peer(&controller)?;
    Ok((controller, peer))
}

fn peer(controller: impl AsFd) -> rustix::io::Result<OwnedFd> {
    let access = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    let named = || open(ptsname(&controller, Vec::new())?, access, Mode::empty());
    cfg_select! {
        target_os = "linux" => rustix::pty::ioctl_tiocgptpeer(&controller, OpenptFlags::from_bits_retain(access.bits())).or_else(|_| named()),
        _ => named(),
    }
}

fn hung_up(error: &io::Error) -> bool { Errno::from_io_error(error) == Some(Errno::IO) }
