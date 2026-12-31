use core::ffi::{CStr, c_int};
use core::{fmt, iter, ptr, time::Duration};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::{process, thread};

use nix::sys::select::{FdSet, pselect};
use nix::sys::signal::{SIGCHLD, SigSet, SigmaskHow};
use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, fcntl_dupfd_cloexec, retry_on_intr};
use rustix::net::{RecvFlags, SendFlags, recv, send};
use rustix::path::DecInt;
use rustix::process::{Pid, Signal, WaitOptions, WaitStatus, chdir, getpgrp, getpid, getppid, getsid, kill_process, wait, waitpid};
use rustix::stdio::{dup2_stderr, dup2_stdin, dup2_stdout, stdin};
use rustix::termios::tcgetpgrp;
use tokio::process::{Child, Command};
use tokio::signal::unix::SignalKind;

use super::ExitStatus;
use crate::signals::disposition;

// --- [MODULES] -------------------------------------------------------------------------

cfg_select! {
    target_os = "linux" => {
        mod linux;
        use self::linux::{close_from, count, join, observe};
    }
    _ => {
        mod macos;
        use self::macos::{close_from, count, join, observe};
    }
}

// --- [VALUES] --------------------------------------------------------------------------

const STOP: u8 = 0;

const KILL: u8 = Signal::KILL.as_raw().to_le_bytes()[0];

const FLAGS: SendFlags = cfg_select! {
    target_os = "linux" => SendFlags::DONTWAIT.union(SendFlags::NOSIGNAL),
    _ => SendFlags::DONTWAIT,
};

const TICK: Duration = Duration::from_millis(20);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub(super) enum Reach {
    Group,
    Descendants { grace: Duration },
}

#[derive(Debug)]
pub(super) struct Supervisor {
    requests: UnixStream,
}

impl Supervisor {
    pub(super) fn spawn(mut command: Command, reach: Reach) -> io::Result<(Child, Self)> {
        const LOWEST_DESCRIPTOR: c_int = 10;
        let (requests, incoming) = UnixStream::pair()?;
        #[cfg(target_os = "macos")]
        rustix::net::sockopt::set_socket_nosigpipe(&requests, true)?;
        let supervision = Supervision { requests: fcntl_dupfd_cloexec(incoming, LOWEST_DESCRIPTOR)?, reach };
        #[expect(unsafe_code, reason = "Both sides of the fork make system calls alone until one runs the program and the other exits")]
        unsafe {
            command.kill_on_drop(false).pre_exec(move || supervision.begin())
        };
        let started = command.spawn().map_err(|source| {
            let (program, folder) = (command.as_std().get_program().display(), command.as_std().get_current_dir());
            let within = fmt::from_fn(|out| folder.map_or(Ok(()), |folder| write!(out, " in `{}`", folder.display())));
            io::Error::new(source.kind(), format!("could not start `{program}`{within}: {source}"))
        });
        Ok((started?, Self { requests }))
    }

    pub(super) async fn wait(&self, supervisor: &mut Child) -> io::Result<ExitStatus> {
        let ended = supervisor.wait().await?;
        let mut status = [0; size_of::<c_int>()];
        let status = match recv(&self.requests, &mut status, RecvFlags::DONTWAIT) {
            Ok((_, length)) if length == status.len() => process::ExitStatus::from_raw(c_int::from_le_bytes(status)),
            Ok(_) | Err(_) => ended,
        };
        Ok(status.into())
    }

    pub(super) fn forward(&self, signal: Signal) { self.request(signal.as_raw().to_le_bytes()[0]); }

    pub(super) fn stop(&self) { self.request(STOP); }

    pub(super) fn kill(&self) { self.request(KILL); }

    fn request(&self, request: u8) { _ = retry_on_intr(|| send(&self.requests, &[request], FLAGS)); }
}

impl Drop for Supervisor {
    fn drop(&mut self) { self.kill(); }
}

// --- [SUPERVISION]

#[derive(Debug)]
struct Supervision {
    requests: OwnedFd,
    reach: Reach,
}

struct Observed {
    parent: Option<Pid>,
    group: Option<Pid>,
    is_ended: bool,
}

impl Supervision {
    fn begin(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        linux::adopt_orphans()?;
        let supervisor = getpid();
        let inherited = SigSet::all().thread_swap_mask(SigmaskHow::SIG_SETMASK)?;
        match fork()? {
            Some(program) => self.supervise(program),
            None => {
                join(&self.requests, supervisor)?;
                Ok(inherited.thread_set_mask()?)
            }
        }
    }

    fn supervise(&self, program: Pid) -> ! {
        _ = chdir("/");
        _ = dup2_stdin(&self.requests);
        _ = null_device().and_then(|null| dup2_stdout(&null).and_then(|()| dup2_stderr(&null)));
        _ = close_from(libc::STDERR_FILENO + 1);
        let controlling = open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY, Mode::empty()).ok();
        let mut waking = SigSet::all();
        waking.remove(SIGCHLD);
        let request = loop {
            drop(disposition(SignalKind::child(), Some(wake)));
            if let Some(status) = reap(program) {
                _ = send(stdin(), &status.as_raw().to_le_bytes(), FLAGS);
                exit(0)
            }
            match receive() {
                Some(request @ (STOP | KILL)) => break request,
                Some(request) => {
                    let has_reached = |signal: &Signal| self.observe(program).is_some_and(|observed| observed.group == Some(getpgrp())) && is_typed(*signal, controlling.as_ref());
                    let signal = Signal::from_named_raw(request.into()).filter(|signal| !has_reached(signal));
                    signal.into_iter().for_each(|signal| _ = deliver(program, signal));
                }
                None => {
                    let mut requests = FdSet::new();
                    requests.insert(stdin());
                    _ = pselect(None, &mut requests, None, None, None, &waking);
                }
            }
        };
        let ticks = match self.reach {
            Reach::Descendants { grace } if request == STOP => {
                self.signal(&[Signal::TERM, Signal::CONT]);
                grace.as_millis() / TICK.as_millis()
            }
            Reach::Descendants { .. } | Reach::Group => 0,
        };
        (0..ticks).take_while(|_| receive() != Some(KILL) && self.signal(&[]) > 0).for_each(|_| thread::sleep(TICK));
        while self.signal(&[Signal::KILL]) > 0 {
            thread::sleep(TICK);
        }
        exit(0)
    }

    fn signal(&self, signals: &[Signal]) -> usize { count(|process| self.reaches(process) && signals.iter().all(|&signal| deliver(process, signal))) }

    fn observe(&self, process: Pid) -> Option<Observed> { observe(process, self.requests.as_raw_fd()) }

    fn reaches(&self, process: Pid) -> bool {
        let Some(Observed { parent, group, is_ended: false }) = self.observe(process) else { return false };
        match self.reach {
            Reach::Group => process != getpid() && group == Some(getpgrp()),
            Reach::Descendants { .. } => iter::successors(parent, |&ancestor| self.observe(ancestor)?.parent).any(|ancestor| ancestor == getpid()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

fn receive() -> Option<u8> {
    let mut request = [STOP];
    match retry_on_intr(|| recv(stdin(), &mut request, RecvFlags::DONTWAIT)) {
        Err(Errno::AGAIN) => None,
        Ok(_) | Err(_) => Some(request[0]),
    }
}

// --- [SIGNALS]

fn is_typed(signal: Signal, controlling: Option<&OwnedFd>) -> bool {
    match controlling.map(tcgetpgrp) {
        Some(Ok(foreground)) => foreground == getpgrp() && [Signal::INT, Signal::QUIT].contains(&signal),
        Some(Err(Errno::IO)) => signal == Signal::HUP && getsid(None).ok() != getppid(),
        Some(Err(_)) | None => false,
    }
}

const extern "C" fn wake(_: c_int) {}

fn deliver(process: Pid, signal: Signal) -> bool {
    match kill_process(process, signal) {
        Ok(()) => true,
        Err(Errno::PERM) => match fork() {
            Ok(Some(helper)) => waitpid(Some(helper), WaitOptions::empty()).is_ok_and(|ended| ended.is_some_and(|(_, status)| status.exit_status() == Some(0))),
            Ok(None) => kill_elevated(process, signal),
            Err(_) => false,
        },
        Err(_) => false,
    }
}

fn kill_elevated(process: Pid, signal: Signal) -> ! {
    let (signal, process) = (DecInt::new(signal.as_raw()), DecInt::new(process.as_raw_pid()));
    let words = [Some(c"sudo"), Some(c"-n"), Some(c"kill"), Some(c"-s"), Some(signal.as_c_str()), Some(c"--"), Some(process.as_c_str()), None];
    let words = words.map(|word| word.map_or(ptr::null(), CStr::as_ptr));
    _ = null_device().and_then(dup2_stdin);
    _ = SigSet::empty().thread_set_mask();
    #[expect(unsafe_code, reason = "The array ends in a null pointer, and its words live until the program replaces this process")]
    unsafe {
        libc::execvp(c"sudo".as_ptr(), words.as_ptr())
    };
    exit(1)
}

// --- [PROCESSES]

fn null_device() -> rustix::io::Result<OwnedFd> { open("/dev/null", OFlags::RDWR, Mode::empty()) }

fn reap(program: Pid) -> Option<WaitStatus> { iter::from_fn(|| wait(WaitOptions::NOHANG).ok().flatten()).find_map(|(process, status)| (process == program).then_some(status)) }

fn fork() -> io::Result<Option<Pid>> {
    #[expect(unsafe_code, reason = "The caller has one thread, as it is the child of a fork itself")]
    match unsafe { libc::fork() } {
        -1 => Err(io::Error::last_os_error()),
        process => Ok(Pid::from_raw(process)),
    }
}

fn exit(code: c_int) -> ! {
    #[expect(unsafe_code, reason = "Destructors and exit handlers belong to the caller, whose memory this process copied")]
    unsafe {
        libc::_exit(code)
    }
}
