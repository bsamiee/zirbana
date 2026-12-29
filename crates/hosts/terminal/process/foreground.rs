use core::future::{pending, ready};
use core::mem::{DropGuard, MaybeUninit};
use core::{pin::pin, ptr, time::Duration};
use std::ffi::OsStr;
use std::io;
use std::os::fd::{AsFd, OwnedFd};

use rustix::fs::{Mode, OFlags, open};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, getpgid, getpgrp, getpid, getsid, kill_process};
use rustix::termios::{isatty, tcgetpgrp};
use tokio::io::{AsyncRead, copy, sink};
use tokio::process::Command;
use tokio::signal::unix::SignalKind;

use super::{ExitStatus, wait_for_signal, watchdog::Scope};
use crate::raw_mode::{Terminal, TerminalError, during, log_restore_failure};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const TREE_SCRIPT: &str = concat!(
    r#"
    export LC_ALL=C
    descriptor=$2 caller=$3
    read -r root && test -n "$root" || exit 0"#,
    cfg_select! {
        target_os = "linux" =>
            r#"
            identify() {
                stat=
                while IFS= read -r line; do stat=$line; done <"/proc/$1/stat" || return
                set -- ${stat##*\) }
                parent=$2 started=${20}
                test -n "$started"
            }
            registered=$(identify "$root" && test "$parent" = "$caller" && echo "$started")
            holders() {
                test -z "$registered" || {
                    identify "$root" && test "$registered" = "$started" && echo "$root"
                }
                for link in /proc/[0-9]*/fd/"$descriptor"; do
                    test "$link" -ef "/proc/$$/fd/2" || continue
                    path=${link#/proc/}
                    echo "${path%%/*}"
                done
            }
            children() {
                for directory in /proc/[0-9]*; do
                    pid=${directory##*/}
                    identify "$pid" && test "$parent" = "$1" && echo "$pid"
                done
            }"#,
        _ =>
            r#"
            device=$4 inode=$5
            holders() {
                /usr/sbin/lsof -nP -d "$descriptor" -FpDi | awk -v dev="D$device" -v ino="i$inode" '
                    /^p/ { pid=substr($0, 2); device=inode=0 }
                    $0 == dev { device=1 }
                    $0 == ino { inode=1 }
                    device && inode { print pid; device=inode=0 }
                '
            }
            children() { pgrep -P "$1"; }"#,
    },
    r#"
    freeze() {
        case "$1" in 0|1|"$$"|"$caller") return ;; esac
        case " $tree " in *" $1 "*) return ;; esac
        kill -s STOP "$1" || return
        tree="$tree $1"
        for child in $(children "$1"); do freeze "$child"; done
    }
    freeze_tree() {
        tree=
        for process in $(holders); do freeze "$process"; done
    }
    signal_tree() {
        for process in $tree; do kill -s "$1" "$process"; done
    }
    read -r end <&1
    lost=$?
    freeze_tree
    test -n "$tree" || exit 0
    test "$lost" = 0 || {
        signal_tree TERM
        signal_tree CONT
        sleep "$1"
        freeze_tree
    }
    signal_tree KILL"#
);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn run<Stop>(program: impl AsRef<OsStr>, configure: impl FnOnce(&mut Command), grace: Duration, stopped: impl Future<Output = Stop>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    let mut stopped = pin!(stopped);
    tokio::select! {
        biased;
        reason = &mut stopped => return Ok(Err(reason)),
        () = ready(()) => (),
    }
    let running = during("run the command");
    let signals = [SignalKind::terminate(), SignalKind::interrupt(), SignalKind::quit()];
    let mut received = pin!(wait_for_signal(signals.into_iter().chain(hangup().map_err(during("read the hangup signal disposition"))?))?);
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    let terminal = [stdout.as_fd(), stderr.as_fd(), stdin.as_fd()].into_iter().find_map(|fd| Terminal::open(fd, fd).transpose()).transpose()?;
    let reset_screen = isatty(&stdout);
    let controlling = open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty()).ok();
    let recovering = DropGuard::new(terminal, |held| {
        match held {
            Some(screen) if reset_screen => screen.reset(),
            Some(screen) => screen.restore(),
            None => Ok(()),
        }
        .unwrap_or_else(log_restore_failure);
    });
    let (watchdog, mut child) = match Scope::Tree.launch(program.as_ref(), configure, grace, stopped.as_mut()).await.map_err(running)? {
        Ok(started) => started,
        Err(reason) => return Ok(Err(reason)),
    };
    let leader = child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or_else(|| running(Errno::PIPE.into()))?;
    let mut output = pin!(discard(child.stdout.take()));
    let mut errors = pin!(discard(child.stderr.take()));
    let status = loop {
        tokio::select! {
            biased;
            ended = child.wait() => {
                let status = ExitStatus::from(ended.map_err(running)?);
                watchdog.close().await.map_err(running)?;
                break Ok(status);
            }
            reason = &mut stopped => {
                drop(watchdog.stop().await);
                drop(child.kill().await);
                break Err(reason);
            }
            kind = &mut received => forward_signal(kind, leader, controlling.as_ref()),
            result = &mut output => result.map_err(running)?,
            result = &mut errors => result.map_err(running)?,
        }
    };
    match status {
        Ok(ExitStatus::Exited(_)) => drop(DropGuard::dismiss(recovering)),
        Ok(ExitStatus::Signalled(_)) | Err(_) => drop(recovering),
    }
    Ok(status)
}

async fn discard(reader: Option<impl AsyncRead + Unpin>) -> io::Result<()> {
    let Some(mut reader) = reader else { return pending().await };
    copy(&mut reader, &mut sink()).await?;
    drop(reader);
    pending().await
}

fn hangup() -> io::Result<Option<SignalKind>> {
    let mut action = MaybeUninit::<libc::sigaction>::uninit();
    #[expect(unsafe_code, reason = "sigaction with no new handler initializes the previous disposition on success")]
    unsafe {
        match libc::sigaction(libc::SIGHUP, ptr::null(), action.as_mut_ptr()) {
            0 => Ok(((*action.as_ptr()).sa_sigaction != libc::SIG_IGN).then_some(SignalKind::hangup())),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

fn forward_signal(kind: SignalKind, command: Pid, controlling: Option<&OwnedFd>) {
    let is_from_terminal = match controlling.map(tcgetpgrp) {
        Some(Ok(foreground)) => [SignalKind::interrupt(), SignalKind::quit()].contains(&kind) && foreground == getpgrp(),
        Some(Err(Errno::IO)) => kind == SignalKind::hangup() && getsid(None) != Ok(getpid()),
        _ => false,
    };
    let is_shared = is_from_terminal && getpgid(Some(command)) == Ok(getpgrp());
    let sent = Signal::from_named_raw(kind.as_raw_value()).filter(|_| !is_shared).map_or(Ok(()), |signal| kill_process(command, signal));
    sent.unwrap_or_else(|error| tracing::error!(%error, "could not forward a signal to the command"));
}
