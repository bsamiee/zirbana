use core::mem::DropGuard;
use core::pin::Pin;
use core::time::Duration;
use std::io;
use std::os::fd::{AsFd, OwnedFd};

use rustix::fs::{Mode, OFlags, open};
use rustix::io::Errno;
use rustix::process::{Signal, getpgrp, getpid, getsid};
use rustix::termios::tcgetpgrp;
use tokio::process::{Child, Command};
use tokio::signal::unix::SignalKind;

use super::{ExitStatus, Sender, Supervisor, supervise};
use crate::errors::{TerminalError, during};
use crate::raw_mode::{Terminal, log_restore_failure};
use crate::signals::{Signals, is_ignored};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn run<Stop>(command: Command, grace: Duration, stopped: Pin<&mut impl Future<Output = Stop>>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    let is_detachable = is_ignored(SignalKind::hangup()).map_err(during("read the hangup signal disposition"))?;
    let mut signals = Signals::listen([SignalKind::terminate(), SignalKind::interrupt(), SignalKind::quit()].into_iter().chain((!is_detachable).then(SignalKind::hangup)))?;
    let controlling = open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty()).ok();
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    let terminal = [stdout.as_fd(), stderr.as_fd(), stdin.as_fd()].into_iter().find_map(|fd| Terminal::open(fd, fd).transpose()).transpose()?;
    let recovering = DropGuard::new(terminal, |terminal| terminal.iter().for_each(|terminal| terminal.reset().unwrap_or_else(log_restore_failure)));
    let attend = async |program: &mut Child, supervisor: &Supervisor| loop {
        tokio::select! {
            biased;
            status = program.wait() => break status.map(ExitStatus::from),
            kind = signals.recv() => {
                let sender = sender(kind, controlling.as_ref());
                Signal::from_named_raw(kind.as_raw_value()).into_iter().for_each(|signal| supervisor.forward(signal, sender));
            }
        }
    };
    let ended = supervise(command, grace, stopped, attend).await.map_err(during("run the command"))?;
    match ended {
        Ok(ExitStatus::Exited(_)) => drop(DropGuard::dismiss(recovering)),
        Ok(ExitStatus::Signalled(_)) | Err(_) => drop(recovering),
    }
    Ok(ended)
}

fn sender(kind: SignalKind, controlling: Option<&OwnedFd>) -> Sender {
    match controlling.map(tcgetpgrp) {
        Some(Ok(foreground)) if foreground == getpgrp() && [SignalKind::interrupt(), SignalKind::quit()].contains(&kind) => Sender::Terminal,
        Some(Err(Errno::IO)) if kind == SignalKind::hangup() && getsid(None) != Ok(getpid()) => Sender::Terminal,
        Some(_) | None => Sender::Process,
    }
}
