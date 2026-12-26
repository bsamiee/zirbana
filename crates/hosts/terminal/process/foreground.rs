use core::{mem::DropGuard, pin::pin, time::Duration};
use std::io;
use std::os::fd::{AsFd, OwnedFd};

use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, write};
use rustix::process::{Pid, Signal, getpgid, getpgrp, getpid, getsid, kill_process};
use rustix::termios::{isatty, tcgetpgrp};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::{process::Command, signal::unix::SignalKind};

use super::{ExitStatus, spawn_child, spawn_watchdog, wait_for_signal};
use crate::raw_mode::{Terminal, TerminalError, during, log_restore_failure};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn run<Stop>(mut command: Command, grace: Duration, stopped: impl Future<Output = Stop>) -> Result<Result<ExitStatus, Stop>, TerminalError> {
    const PROCESSES: &str = cfg_select! {
        target_os = "linux" =>
            r#"
            processes() {
                for process in /proc/[0-9]*/stat; do
                    read -r process <"$process" || continue
                    parent=${process##*\) ? }
                    echo "${process%% *} ${parent%% *}"
                done
            }"#,
        _ => "processes() { ps -A -o pid= -o ppid=; }",
    };
    const TREE: &str = r#"
        freeze() {
            kill -s STOP -- "$1" || return
            echo "$1"
            processes | while read -r process parent; do test "$parent" != "$1" || freeze "$process"; done
        }
        is_alive() {
            for process in $tree; do kill -s 0 -- "$process" && return; done
            false
        }
        read -r root || exit
        read -r end
        tree=$(freeze "$root") tenths=$1
        kill -s TERM -- $tree
        kill -s CONT -- $tree
        while test "$tenths" -gt 0 && is_alive; do sleep 0.1; tenths=$((tenths - 1)); done
        kill -s KILL -- $(for process in $tree; do freeze "$process"; done)"#;
    let running = during("run the command");
    let is_hangup_ignored = Command::new("sh").args(["-c", "kill -HUP $$"]).status().await.is_ok_and(|ended| ended.success());
    let caught = (!is_hangup_ignored).then_some(SignalKind::hangup()).into_iter().chain([SignalKind::terminate(), SignalKind::interrupt(), SignalKind::quit()]);
    let (mut received, mut stopped) = (pin!(wait_for_signal(caught)?), pin!(stopped));
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    let terminal = [stdout.as_fd(), stderr.as_fd(), stdin.as_fd()].into_iter().find_map(|fd| Terminal::open(fd, fd).transpose()).transpose()?;
    let restore = if isatty(&stdout) { Terminal::reset } else { Terminal::restore };
    let controlling = open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty()).ok();
    let watchdog = spawn_watchdog(&[PROCESSES, TREE].concat(), grace, "").map_err(running)?;
    let mut child = spawn_child(&mut command).map_err(running)?;
    let recovering = DropGuard::new(terminal, |held| held.iter().for_each(|held| restore(held).unwrap_or_else(log_restore_failure)));
    let tree = DropGuard::new(child.id(), |process| process.into_iter().for_each(kill_tree));
    let told = child.id().zip(watchdog.stdin.as_ref()).map_or(Err(Errno::PIPE), |(process, input)| write(input, format!("{process}\n").as_bytes()));
    told.map_err(|refused| running(refused.into()))?;
    let status = loop {
        tokio::select! {
            biased;
            ended = child.wait() => break ExitStatus::from(ended.map_err(running)?),
            reason = &mut stopped => {
                drop(tree);
                drop(child.kill().await);
                return Ok(Err(reason));
            }
            kind = &mut received => child.id().into_iter().for_each(|process| forward_signal(kind, process, controlling.as_ref())),
        }
    };
    drop(watchdog);
    _ = DropGuard::dismiss(tree);
    if matches!(status, ExitStatus::Exited(_)) {
        drop(DropGuard::dismiss(recovering));
    }
    Ok(Ok(status))
}

fn forward_signal(kind: SignalKind, command: u32, controlling: Option<&OwnedFd>) {
    let is_from_terminal = match controlling.map(tcgetpgrp) {
        Some(Ok(foreground)) => [SignalKind::interrupt(), SignalKind::quit()].contains(&kind) && foreground == getpgrp(),
        Some(Err(Errno::IO)) => kind == SignalKind::hangup() && getsid(None) != Ok(getpid()),
        _ => false,
    };
    let is_shared = is_from_terminal && getpgid(Pid::from_raw(command.cast_signed())) == Ok(getpgrp());
    let sent = Signal::from_named_raw(kind.as_raw_value()).filter(|_| !is_shared).map_or(Ok(()), |signal| signal_pid(command, signal));
    sent.unwrap_or_else(|error| tracing::error!(%error, "could not forward a signal to the command"));
}

fn kill_tree(command: u32) {
    let Ok(mut system) = System::new() else { return };
    let (mut tree, mut started) = (Vec::new(), vec![command]);
    while !started.is_empty() {
        started.iter().for_each(|process| _ = signal_pid(*process, Signal::STOP));
        tree.append(&mut started);
        system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
        let children = system.processes().values().filter(|process| process.parent().is_some_and(|above| tree.contains(&above.as_u32())));
        started = children.map(|process| process.pid().as_u32()).filter(|process| !tree.contains(process)).collect();
    }
    tree.retain(|process| signal_pid(*process, Signal::KILL) == Err(Errno::PERM));
    if !tree.is_empty() {
        tracing::error!(processes = ?tree, "could not stop processes the command started as another user");
    }
}

fn signal_pid(process: u32, signal: Signal) -> rustix::io::Result<()> { Pid::from_raw(process.cast_signed()).ok_or(Errno::SRCH).and_then(|pid| kill_process(pid, signal)) }
