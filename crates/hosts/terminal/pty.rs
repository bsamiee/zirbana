use core::future::{poll_fn, ready};
use core::iter::successors;
use core::mem::DropGuard;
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
use tokio::process::Command;
use tokio::signal::unix::SignalKind;
use tokio_util::sync::CancellationToken;

use crate::console::write;
use crate::errors::{Operation, TerminalError};
use crate::process::{ExitStatus, is_closed, listen, start};
use crate::raw_mode::{Terminal, attributes, resized, set, size, unrestored};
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
        let mut copying = pin!(async {
            let mut bytes = Vec::with_capacity(page_size());
            let mut delivered = Ok(());
            loop {
                let is_open = tokio::select! {
                    biased;
                    () = &mut exited => self.queued(&mut bytes).map(|()| false),
                    read = self.receive(&mut bytes) => read,
                };
                let is_open = is_open.map_err(draining)?;
                delivered = match delivered {
                    Ok(()) => write(&mut destination, &bytes).await,
                    lost => lost,
                };
                if !is_open {
                    break delivered.or_else(|error| is_closed(&error).ok_or_else(|| draining(error)));
                }
                bytes.clear();
            }
        });
        tokio::select! {
            copied = &mut copying => copied,
            Some(Err(failure)) = async { Some(self.follow(self.terminal.as_ref()?).await) } => copying.await.and(Err(failure)),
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

    async fn receive(&self, bytes: &mut Vec<u8>) -> io::Result<bool> {
        loop {
            self.controller.readable().await?;
            match self.controller.try_read_buf(bytes) {
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => (),
                Err(error) if Errno::from_io_error(&error) == Some(Errno::IO) => return Ok(false),
                read => return read.map(|length| length > 0),
            }
        }
    }

    fn queued(&self, bytes: &mut Vec<u8>) -> io::Result<()> {
        let mut drain = |limit: u64| match File::from(duplicate(self.as_fd())?).take(limit).read_to_end(bytes) {
            Err(error) if error.kind() != ErrorKind::WouldBlock && Errno::from_io_error(&error) != Some(Errno::IO) => Err(error),
            Ok(_) | Err(_) => Ok(()),
        };
        cfg_select! {
            target_os = "linux" => {
                let peer = retry_on_intr(|| peer(self))?;
                let flow = |action| retry_on_intr(|| rustix::termios::tcflow(&peer, action));
                flow(rustix::termios::Action::OOff)?;
                let drained = drain(u64::MAX);
                flow(rustix::termios::Action::OOn)?;
                drained
            }
            _ => drain(u64::try_from(page_size()).map_err(io::Error::other)?),
        }
    }
}

impl AsFd for Pty {
    fn as_fd(&self) -> BorrowedFd<'_> { self.controller.as_fd() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EXECUTION]

pub async fn run<Stop>(mut command: Command, stopped: impl Future<Output = Stop>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    let failed = |source: io::Error| Operation::Control("run the command").failure(source);
    let listening = |signal: Signal| listen(SignalKind::from_raw(signal.as_raw())).map(|listener| (signal, listener));
    let route = |stream: BorrowedFd<'_>| {
        let opened = isatty(stream).then(|| Ok::<_, TerminalError>((Pty::open(Some(stream))?, Writer::from_fd(stream)?))).transpose()?;
        Ok::<_, TerminalError>(opened.map_or_else(|| (None, Stdio::inherit()), |((pty, peer), destination)| (Some((pty, destination)), Stdio::from(peer))))
    };
    let outlives_hangup = Command::new("sh").args(["-c", "kill -HUP $$"]).status().await.is_ok_and(|ended| ended.success());
    let caught = (!outlives_hangup).then_some(Signal::HUP).into_iter().chain([Signal::TERM, Signal::INT, Signal::QUIT]);
    let mut signals = caught.map(listening).collect::<Result<Vec<_>, _>>()?;
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    let is_shown = isatty(&stdout);
    let terminal = [stdout.as_fd(), stderr.as_fd(), stdin.as_fd()].into_iter().find_map(|fd| Terminal::open(fd, fd).transpose()).transpose()?;
    let ((output, out), (diagnostics, err)) = (route(stdout.as_fd())?, route(stderr.as_fd())?);
    let mut child = start(command.stdout(out).stderr(err)).map_err(failed)?;
    let recovering = DropGuard::new(terminal, |held| held.iter().for_each(|device| device.recover(is_shown).unwrap_or_else(unrestored)));
    let tree = DropGuard::new(child.id(), |process| process.into_iter().for_each(end));
    let mut received = async || poll_fn(|cx| signals.iter_mut().find_map(|(signal, listener)| listener.poll_recv(cx).is_ready().then_some(*signal)).map_or(Poll::Pending, Poll::Ready)).await;
    let exited = CancellationToken::new();
    let relayed = async |stream: Option<(Pty, Writer)>| {
        if let Some((pty, destination)) = stream {
            pty.relay(destination, exited.cancelled()).await.unwrap_or_else(|error| tracing::error!(error = %Report::new(error), "could not relay the command's output"));
        }
    };
    let mut relaying = pin!(async {
        tokio::join!(relayed(output), relayed(diagnostics));
        exited.cancelled().await;
    });
    let mut stopped = pin!(stopped);
    let running = loop {
        tokio::select! {
            biased;
            ended = child.wait() => break Ok(ExitStatus::from(ended.map_err(failed)?)),
            reason = &mut stopped => break Err(reason),
            signal = received() => child.id().into_iter().for_each(|process| {
                forward(signal, process).unwrap_or_else(|error| tracing::error!(error = %Report::new(error), "could not reach the command"));
            }),
            () = &mut relaying => (),
        }
    };
    match &running {
        Ok(status) => {
            _ = DropGuard::dismiss(tree);
            if matches!(status, ExitStatus::Exited(_)) {
                drop(DropGuard::dismiss(recovering));
            }
            exited.cancel();
            tokio::select! {
                biased;
                () = &mut relaying => (),
                _ = &mut stopped => (),
                _ = received() => (),
            }
        }
        Err(_) => {
            drop(tree);
            drop(child.kill().await);
            exited.cancel();
            tokio::select! {
                biased;
                () = &mut relaying => (),
                () = ready(()) => (),
            }
        }
    }
    drop(command);
    Ok(running)
}

fn forward(signal: Signal, command: u32) -> Result<(), TerminalError> {
    let foreground = || retry_on_intr(|| open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())).and_then(tcgetpgrp);
    let typed = matches!(signal, Signal::INT | Signal::QUIT) && getpgid(Pid::from_raw(command.cast_signed())).is_ok_and(|group| foreground() == Ok(group));
    if typed { Ok(()) } else { send(command, signal).map_err(|source| Operation::Control("forward a signal to the command").failure(source)) }
}

fn end(command: u32) {
    let suspend = |process: &u32| send(*process, Signal::STOP).is_ok();
    suspend(&command);
    let mut tree = vec![command];
    match System::new() {
        Err(error) => tracing::error!(%error, "could not list the processes the command started"),
        Ok(mut system) => loop {
            system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
            let listed = system.processes();
            let lineage = |process| successors(Some(process), |below| Some(listed.get(&sysinfo::Pid::from_u32(*below))?.parent()?.as_u32())).take(listed.len());
            let started = listed.keys().map(|process| process.as_u32()).filter(|process| !tree.contains(process) && lineage(*process).any(|above| tree.contains(&above))).collect::<Vec<_>>();
            let suspended = started.iter().filter(|process| suspend(process)).count();
            tree.extend(started);
            if suspended == 0 {
                break;
            }
        },
    }
    tree.retain(|process| send(*process, Signal::KILL) == Err(Errno::PERM));
    if !tree.is_empty() {
        tracing::error!(processes = ?tree, "could not stop processes the command started as another user");
    }
}

fn send(process: u32, signal: Signal) -> rustix::io::Result<()> { Pid::from_raw(process.cast_signed()).ok_or(Errno::SRCH).and_then(|pid| kill_process(pid, signal)) }

// --- [DEVICES]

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

fn draining(source: io::Error) -> TerminalError { Operation::Control("drain pseudoterminal output").failure(source) }

fn opening(source: impl Into<io::Error>) -> TerminalError { Operation::Control("open a pseudoterminal").failure(source) }
