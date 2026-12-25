use core::future::poll_fn;
use core::iter::successors;
use core::pin::pin;
use core::task::Poll;
use std::error::Report;
use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::Stdio;

use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, retry_on_intr};
use rustix::param::page_size;
use rustix::process::{Pid, Signal, getpgid, kill_current_process_group, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, isatty, tcgetpgrp, tcsetwinsize};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::io::AsyncWrite;
use tokio::net::unix::pipe::Receiver;
use tokio::process::{Child, Command};
use tokio::signal::unix::SignalKind;
use tokio_util::sync::CancellationToken;

use crate::console::write;
use crate::errors::{Operation, TerminalError};
use crate::process::{ExitStatus, listen, start};
use crate::raw_mode::{Terminal, attributes, resized, set, size, unrestored};
use crate::standard_streams::{Writer, duplicate};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PSEUDOTERMINALS]

#[derive(Debug)]
pub struct Pty {
    controller: Receiver,
    peer: OwnedFd,
    terminal: Option<OwnedFd>,
}

impl Pty {
    pub fn open(terminal: Option<BorrowedFd<'_>>) -> Result<(Self, OwnedFd), TerminalError> {
        let terminal = terminal.filter(|fd| isatty(fd)).map(duplicate).transpose().map_err(opening)?;
        let (controller, peer) = retry_on_intr(pair).map_err(opening)?;
        let mut settings = attributes(&peer)?;
        settings.make_raw();
        set(&peer, &settings)?;
        let pty = Self { controller: Receiver::from_owned_fd_unchecked(controller).map_err(opening)?, peer: duplicate(peer.as_fd()).map_err(opening)?, terminal };
        pty.terminal.as_ref().map(|fd| pty.resize(size(fd)?)).transpose()?;
        Ok((pty, peer))
    }

    pub fn input(&self) -> Result<Writer, TerminalError> { duplicate(self.as_fd()).map_err(io::Error::from).and_then(Writer::from_nonblocking).map_err(opening) }

    pub fn resize(&self, window: Winsize) -> Result<(), TerminalError> {
        retry_on_intr(|| tcsetwinsize(self, window)).map_err(|source| Operation::Control("resize the pseudoterminal").failure(source))
    }

    pub async fn relay(self, destination: impl AsyncWrite + Unpin, exited: impl Future<Output = ()>) -> Result<(), TerminalError> {
        let mut exited = pin!(exited);
        let mut relaying = pin!(async {
            let mut destination = Ok(destination);
            let mut deliver = async |bytes: Vec<u8>| {
                if let Ok(open) = &mut destination
                    && let Err(error) = write(open, &bytes).await
                {
                    destination = Err(error);
                }
            };
            while let Some(read) = tokio::select! {
                biased;
                () = &mut exited => None,
                read = self.read() => Some(read),
            } {
                deliver(read.map_err(draining)?).await;
            }
            deliver(self.queued().map_err(draining)?).await;
            destination.map(drop).or_else(|error| (error.kind() == ErrorKind::BrokenPipe).ok_or_else(|| draining(error)))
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
            if size(self)? != window {
                self.resize(window)?;
                kill_current_process_group(Signal::WINCH).map_err(|source| Operation::Control("report the new terminal size").failure(source))?;
            }
        }
    }

    async fn read(&self) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(page_size());
        loop {
            poll_fn(|cx| self.controller.poll_read_ready(cx)).await?;
            match self.controller.try_read_buf(&mut bytes) {
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => (),
                read => return read.map(|_| bytes),
            }
        }
    }

    fn queued(&self) -> io::Result<Vec<u8>> {
        let limit = cfg_select! {
            target_os = "linux" => retry_on_intr(|| rustix::termios::tcflow(&self.peer, rustix::termios::Action::OOff)).map(|()| u64::MAX)?,
            _ => u64::try_from(page_size()).map_err(io::Error::other)?,
        };
        let mut bytes = Vec::new();
        match File::from(duplicate(self.as_fd())?).take(limit).read_to_end(&mut bytes) {
            Err(error) if error.kind() != ErrorKind::WouldBlock => Err(error),
            Ok(_) | Err(_) => Ok(bytes),
        }
    }
}

impl AsFd for Pty {
    fn as_fd(&self) -> BorrowedFd<'_> { self.controller.as_fd() }
}

// --- [COMMANDS]

struct Running {
    child: Child,
    terminal: Option<Terminal>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.child.id().into_iter().for_each(|command| {
            end(command);
            self.recover();
        });
    }
}

impl Running {
    fn recover(&self) { self.terminal.as_ref().map_or(Ok(()), Terminal::recover).unwrap_or_else(unrestored); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EXECUTION]

pub async fn run<Stop>(mut command: Command, stopped: impl Future<Output = Stop>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    let failed = |source: io::Error| Operation::Control("run the command").failure(source);
    let listening = |signal: Signal| listen(SignalKind::from_raw(signal.as_raw())).map(|listener| (signal, listener));
    let terminated = listening(Signal::TERM)?;
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    let terminal = [stdout.as_fd(), stderr.as_fd(), stdin.as_fd()].into_iter().find_map(|fd| Terminal::open(fd, fd).transpose()).transpose()?;
    let (output, diagnostics) = (Writer::stdout()?, Writer::stderr()?);
    let (out, out_peer) = Pty::open(Some(stdout.as_fd()))?;
    let (err, err_peer) = Pty::open(Some(stderr.as_fd()))?;
    let mut running = Running { child: start(command.stdout(Stdio::from(out_peer)).stderr(Stdio::from(err_peer))).map_err(failed)?, terminal };
    let (ended, reason) = {
        let mut signals = [terminated, listening(Signal::HUP)?, listening(Signal::INT)?, listening(Signal::QUIT)?];
        let mut received = async || poll_fn(|cx| signals.iter_mut().find_map(|(signal, listener)| listener.poll_recv(cx).is_ready().then_some(*signal)).map_or(Poll::Pending, Poll::Ready)).await;
        let (exited, stopping) = (CancellationToken::new(), CancellationToken::new());
        let child = running.child.id();
        let forwarding = async {
            while let (signal, Some(process)) = (received().await, child.filter(|_| !exited.is_cancelled())) {
                forward(signal, process).unwrap_or_else(|error| tracing::error!(error = %Report::new(error), "could not reach the command"));
            }
        };
        let waiting = async {
            let _exited = exited.drop_guard_ref();
            tokio::select! {
                biased;
                ended = running.child.wait() => ended,
                () = stopping.cancelled() => {
                    child.into_iter().for_each(end);
                    running.child.start_kill()?;
                    running.child.wait().await
                }
            }
        };
        let relayed = async |pty: Pty, destination: Writer| {
            tokio::select! {
                biased;
                relayed = pty.relay(destination, exited.cancelled()) => relayed.unwrap_or_else(|error| tracing::error!(error = %Report::new(error), "could not relay the command's output")),
                () = async { exited.cancelled().await; stopping.cancelled().await } => (),
            }
        };
        let mut ending = pin!(async { tokio::join!(biased; waiting, relayed(out, output), relayed(err, diagnostics)).0 });
        tokio::select! {
            biased;
            ended = &mut ending => (ended, None),
            reason = stopped => {
                let interrupted = (!exited.is_cancelled()).then_some(reason);
                stopping.cancel();
                (ending.await, interrupted)
            }
            () = forwarding => {
                stopping.cancel();
                (ending.await, None)
            }
        }
    };
    let ended = match (ended.map_err(failed), reason) {
        (ended, None) => Ok(ended?.into()),
        (ended, Some(reason)) => {
            ended.map_or_else(|error| tracing::error!(error = %Report::new(error), "could not stop the command"), drop);
            Err(reason)
        }
    };
    matches!(ended, Ok(ExitStatus::Signalled(_)) | Err(_)).then(|| running.recover());
    Ok(ended)
}

fn forward(signal: Signal, command: u32) -> Result<(), TerminalError> {
    let foreground = || retry_on_intr(|| open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())).and_then(tcgetpgrp);
    let typed = matches!(signal, Signal::INT | Signal::QUIT) && getpgid(Pid::from_raw(command.cast_signed())).is_ok_and(|group| foreground() == Ok(group));
    if typed { Ok(()) } else { send(command, signal).map_err(|source| Operation::Control("forward a signal to the command").failure(source)) }
}

fn end(command: u32) {
    let suspend = |process: u32| _ = send(process, Signal::STOP);
    suspend(command);
    let mut tree = vec![command];
    match System::new() {
        Err(error) => tracing::error!(%error, "could not list the processes the command started"),
        Ok(mut system) => loop {
            system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
            let listed = system.processes();
            let lineage = |process| successors(Some(process), |below| Some(listed.get(&sysinfo::Pid::from_u32(*below))?.parent()?.as_u32())).take(listed.len());
            let started = listed.keys().map(|process| process.as_u32()).filter(|process| !tree.contains(process) && lineage(*process).any(|above| tree.contains(&above))).collect::<Vec<_>>();
            if started.is_empty() {
                break;
            }
            started.iter().copied().for_each(suspend);
            tree.extend(started);
        },
    }
    tree.into_iter().for_each(|process| send(process, Signal::KILL).unwrap_or_else(|error| tracing::error!(%error, process, "could not stop a process of the command")));
}

fn send(process: u32, signal: Signal) -> rustix::io::Result<()> {
    match Pid::from_raw(process.cast_signed()).map_or(Ok(()), |pid| kill_process(pid, signal)) {
        Err(Errno::SRCH) => Ok(()),
        sent => sent,
    }
}

// --- [DEVICES]

fn pair() -> rustix::io::Result<(OwnedFd, OwnedFd)> {
    let access = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    let controller = openpt(OpenptFlags::from_bits_retain((access | OFlags::NONBLOCK).bits()))?;
    grantpt(&controller)?;
    unlockpt(&controller)?;
    let named = || open(ptsname(&controller, Vec::new())?, access, Mode::empty());
    let peer = cfg_select! {
        target_os = "linux" => rustix::pty::ioctl_tiocgptpeer(&controller, OpenptFlags::from_bits_retain(access.bits())).or_else(|_| named()),
        _ => named(),
    }?;
    Ok((controller, peer))
}

fn draining(source: io::Error) -> TerminalError { Operation::Control("drain pseudoterminal output").failure(source) }

fn opening(source: impl Into<io::Error>) -> TerminalError { Operation::Control("open a pseudoterminal").failure(source) }
