use core::pin::pin;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::Stdio;

use rustix::buffer::spare_capacity;
use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, read, retry_on_intr};
use rustix::param::page_size;
use rustix::process::{Pid, Signal, getpgid, kill_current_process_group, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Action, Winsize, isatty, tcflow, tcgetpgrp, tcsetwinsize};
use tokio::io::AsyncWrite;
use tokio::net::unix::pipe::Receiver;
use tokio::process::Command;
use tokio::signal::unix::SignalKind;
use tokio_util::sync::CancellationToken;

use crate::console::write;
use crate::errors::{Operation, TerminalError};
use crate::process::{ExitStatus, listen};
use crate::raw_mode::{attributes, resized, set, size};
use crate::standard_streams::{Writer, duplicate};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Pty {
    controller: Receiver,
    terminal: Option<OwnedFd>,
}

impl Pty {
    pub fn open(terminal: Option<BorrowedFd<'_>>) -> Result<(Self, OwnedFd), TerminalError> {
        let terminal = terminal.filter(|fd| isatty(fd)).map(duplicate).transpose().map_err(opening)?;
        let (controller, peer) = retry_on_intr(pair).map_err(opening)?;
        let mut settings = attributes(&peer)?;
        settings.make_raw();
        set(&peer, &settings)?;
        let pty = Self { controller: Receiver::from_owned_fd_unchecked(controller).map_err(opening)?, terminal };
        pty.terminal.as_ref().map(|fd| pty.resize(size(fd)?)).transpose()?;
        Ok((pty, peer))
    }

    pub fn input(&self) -> Result<Writer, TerminalError> { duplicate(self.as_fd()).map_err(io::Error::from).and_then(Writer::from_nonblocking).map_err(opening) }

    pub fn resize(&self, window: Winsize) -> Result<(), TerminalError> {
        retry_on_intr(|| tcsetwinsize(self, window)).map_err(|source| Operation::Control("resize the pseudoterminal").failure(source))
    }

    pub async fn relay(self, mut destination: impl AsyncWrite + Unpin, exited: impl Future<Output = ()>) -> Result<(), TerminalError> {
        let mut exited = pin!(exited);
        let mut relaying = pin!(async {
            let mut failure = None;
            loop {
                let (bytes, last) = tokio::select! {
                    biased;
                    () = &mut exited => (self.queued(), true),
                    read = self.read() => {
                        let bytes = read.map_err(draining)?;
                        let last = bytes.is_empty();
                        (bytes, last)
                    }
                };
                if failure.is_none() {
                    failure = write(&mut destination, &bytes).await.err();
                }
                if last {
                    break failure.filter(|error| error.kind() != ErrorKind::BrokenPipe).map_or(Ok(()), |error| Err(draining(error)));
                }
            }
        });
        tokio::select! {
            relayed = &mut relaying => relayed,
            Some(Err(failure)) = async { Some(self.follow(self.terminal.as_ref()?).await) } => relaying.await.and(Err(failure)),
        }
    }

    async fn follow(&self, terminal: &OwnedFd) -> Result<!, TerminalError> {
        let mut known = None;
        loop {
            let window = resized(terminal, &mut known, || Ok(())).await?;
            let current = size(self).and_then(|current| {
                if current == window {
                    return Ok(());
                }
                self.resize(window)?;
                kill_current_process_group(Signal::WINCH).map_err(|source| Operation::Control("report the new terminal size").failure(source))
            });
            current.or_else(|failure| hung_up(&failure.source).ok_or(failure))?;
        }
    }

    async fn read(&self) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(page_size());
        loop {
            self.controller.readable().await?;
            match self.controller.try_read_buf(&mut bytes) {
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => (),
                Err(error) if !hung_up(&error) => return Err(error),
                Ok(_) | Err(_) => return Ok(bytes),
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn run<Stop>(mut command: Command, stopped: impl Future<Output = Stop>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    let failed = |source: io::Error| Operation::Control("run the command").failure(source);
    let (mut interrupted, mut terminated) = (listen(SignalKind::interrupt())?, listen(SignalKind::terminate())?);
    let (output, diagnostics) = (Writer::stdout()?, Writer::stderr()?);
    let (out, out_terminal) = Pty::open(Some(io::stdout().as_fd()))?;
    let (err, err_terminal) = Pty::open(Some(io::stderr().as_fd()))?;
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

fn forward_signal(child: Option<Pid>, signal: Signal) -> Result<(), TerminalError> {
    let foreground = || retry_on_intr(|| open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())).and_then(tcgetpgrp);
    let typed = |pid| matches!(signal, Signal::INT | Signal::QUIT | Signal::TSTP) && getpgid(Some(pid)).is_ok_and(|group| foreground() == Ok(group));
    child.filter(|&pid| !typed(pid)).map_or(Ok(()), |pid| match kill_process(pid, signal) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(source) => Err(Operation::Control("forward a signal to the command").failure(source)),
    })
}

fn draining(source: io::Error) -> TerminalError { Operation::Control("drain pseudoterminal output").failure(source) }

fn opening(source: impl Into<io::Error>) -> TerminalError { Operation::Control("open a pseudoterminal").failure(source) }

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
