use core::mem::DropGuard;
use core::pin::{Pin, pin};
use core::time::Duration;
use std::io;
use std::os::fd::{AsFd, OwnedFd};

use rustix::fs::{Mode, OFlags, open};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, getpgid, getpgrp, getpid, getsid, kill_process};
use rustix::termios::{isatty, tcgetpgrp};
use tokio::process::Command;
use tokio::signal::unix::SignalKind;

use super::{ExitStatus, tree::Tree};
use crate::raw_mode::{Terminal, TerminalError, during, log_restore_failure};
use crate::signals::{is_ignored, wait_for_signal};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn run<Stop>(command: Command, grace: Duration, mut stopped: Pin<&mut impl Future<Output = Stop>>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    let running = during("run the command");
    let is_detachable = is_ignored(SignalKind::hangup()).map_err(during("read the hangup signal disposition"))?;
    let signals = [SignalKind::terminate(), SignalKind::interrupt(), SignalKind::quit()].into_iter().chain((!is_detachable).then(SignalKind::hangup));
    let mut received = pin!(wait_for_signal(signals)?);
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    let terminal = [stdout.as_fd(), stderr.as_fd(), stdin.as_fd()].into_iter().find_map(|fd| Terminal::open(fd, fd).transpose()).transpose()?;
    let is_screen = isatty(&stdout);
    let controlling = open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty()).ok();
    let recovering = DropGuard::new(terminal, |terminal| {
        match terminal {
            Some(screen) if is_screen => screen.reset(),
            Some(input) => input.restore(),
            None => Ok(()),
        }
        .unwrap_or_else(log_restore_failure);
    });
    let mut tree = Tree::spawn(command, grace).map_err(running)?;
    let ended = loop {
        tokio::select! {
            biased;
            status = tree.wait() => break Ok(status.map_err(running)?),
            reason = &mut stopped => {
                tree.kill().await;
                break Err(reason);
            }
            kind = &mut received => forward_signal(kind, tree.root(), controlling.as_ref()),
        }
    };
    match ended {
        Ok(ExitStatus::Exited(_)) => drop(DropGuard::dismiss(recovering)),
        Ok(ExitStatus::Signalled(_)) | Err(_) => drop(recovering),
    }
    Ok(ended)
}

fn forward_signal(kind: SignalKind, command: Option<Pid>, controlling: Option<&OwnedFd>) {
    let is_from_terminal = match controlling.map(tcgetpgrp) {
        Some(Ok(foreground)) => [SignalKind::interrupt(), SignalKind::quit()].contains(&kind) && foreground == getpgrp(),
        Some(Err(Errno::IO)) => kind == SignalKind::hangup() && getsid(None) != Ok(getpid()),
        _ => false,
    };
    let is_shared = is_from_terminal && getpgid(command) == Ok(getpgrp());
    let forwarded = command.zip(Signal::from_named_raw(kind.as_raw_value())).filter(|_| !is_shared);
    forwarded.map_or(Ok(()), |(target, signal)| kill_process(target, signal)).unwrap_or_else(|error| tracing::error!(%error, "could not forward a signal to the command"));
}
