use core::ffi::{CStr, c_int, c_uint};
use core::mem::MaybeUninit;
use core::{iter, ptr, time::Duration};
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Mode, OFlags, RawDir, open, openat};
use rustix::io::{Errno, fcntl_dupfd_cloexec, read, retry_on_intr};
use rustix::net::{AddressFamily, SendFlags, SocketFlags, SocketType, send, socketpair};
use rustix::path::DecInt;
use rustix::process::{DumpableBehavior, Pid, PidfdFlags, Signal, WaitOptions, WaitStatus, chdir, getpid, getppid};
use rustix::process::{kill_process, pidfd_open, pidfd_send_signal, set_child_subreaper, set_dumpable_behavior, set_parent_process_death_signal, wait, waitpid};
use rustix::stdio::{dup2_stderr, dup2_stdin, dup2_stdout};
use rustix::time::{ClockId, clock_gettime};
use tokio::process::{Child, Command};

use super::{Sender, spawn};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
enum Request {
    Terminate,
    Kill,
    Forward { signal: Signal, sender: Sender },
}

impl Request {
    const fn encode(self) -> [u8; 2] {
        match self {
            Self::Terminate => [0, 0],
            Self::Kill => [0, 1],
            Self::Forward { signal, sender } => [signal.as_raw().to_le_bytes()[0], sender as u8],
        }
    }

    fn decode(request: [u8; 2]) -> Option<Self> {
        match request {
            [0, 0] => Some(Self::Terminate),
            [0, _] => Some(Self::Kill),
            [signal, sender] => {
                let sender = [Sender::Terminal, Sender::Process].into_iter().find(|&known| known as u8 == sender)?;
                Signal::from_named_raw(signal.into()).map(|signal| Self::Forward { signal, sender })
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct Supervisor {
    requests: OwnedFd,
}

impl Supervisor {
    pub(super) fn spawn(mut command: Command, grace: Duration) -> io::Result<(Child, Self)> {
        let (requests, incoming) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None)?;
        let supervision = Supervision { requests: above_standard_streams(incoming)?, children: child_signals()?, grace };
        #[expect(unsafe_code, reason = "Both sides of the fork make system calls alone until one runs the program and the other exits")]
        unsafe {
            command.kill_on_drop(false).pre_exec(move || supervision.begin())
        };
        spawn(&mut command).map(|supervisor| (supervisor, Self { requests }))
    }

    fn request(&self, request: Request) { _ = retry_on_intr(|| send(&self.requests, &request.encode(), SendFlags::NOSIGNAL | SendFlags::DONTWAIT)); }

    pub(super) fn forward(&self, signal: Signal, sender: Sender) { self.request(Request::Forward { signal, sender }); }

    pub(super) fn terminate(&self) { self.request(Request::Terminate); }

    pub(super) fn kill(&self) { self.request(Request::Kill); }

    pub(super) async fn finish(self, mut supervisor: Child) -> io::Result<()> { supervisor.wait().await.map(drop) }
}

impl Drop for Supervisor {
    fn drop(&mut self) { self.kill(); }
}

// --- [SUPERVISION]

#[derive(Debug, Clone, Copy)]
enum Stage<'socket> {
    Running(&'socket OwnedFd),
    Ending { deadline: Duration, requests: Option<&'socket OwnedFd> },
}

#[derive(Debug)]
enum Event {
    ChildEnded,
    Requested(Request),
    Abandoned,
    Elapsed,
}

#[derive(Debug)]
struct Supervision {
    requests: OwnedFd,
    children: OwnedFd,
    grace: Duration,
}

impl Supervision {
    fn begin(&self) -> io::Result<()> {
        close_range(c_uint::MAX, c_uint::MAX)?;
        let supervisor = getpid();
        set_child_subreaper(Some(supervisor))?;
        let inherited = change_signal_mask(libc::SIG_SETMASK, &all_signals())?;
        match fork()? {
            None => {
                set_parent_process_death_signal(Some(Signal::KILL))?;
                (getppid() == Some(supervisor)).ok_or(Errno::SRCH)?;
                change_signal_mask(libc::SIG_SETMASK, &inherited).map(drop)
            }
            Some(program) => self.supervise(program),
        }
    }

    fn supervise(&self, program: Pid) -> ! {
        self.detach();
        let mut stage = Stage::Running(&self.requests);
        loop {
            let event = match stage {
                Stage::Running(requests) => self.next(Some(requests), None),
                Stage::Ending { deadline, requests } => self.next(requests, Some(deadline)),
            };
            stage = match (event, stage) {
                (Event::ChildEnded, Stage::Running(_)) => match reap(program) {
                    Some(status) => exit_as(status),
                    None => stage,
                },
                (Event::Requested(Request::Forward { signal, sender }), Stage::Running(_)) if !sender.has_reached(program) => {
                    _ = has_arrived(kill_process(program, signal), program, signal);
                    stage
                }
                (Event::Requested(Request::Terminate), Stage::Running(requests)) => self.terminate(Some(requests)),
                (Event::Abandoned, Stage::Running(_)) => self.terminate(None),
                (Event::Abandoned, Stage::Ending { deadline, .. }) => Stage::Ending { deadline, requests: None },
                (Event::ChildEnded, Stage::Ending { .. }) if has_children() => stage,
                (Event::Requested(Request::Forward { .. } | Request::Terminate), _) | (Event::Elapsed, Stage::Running(_)) => stage,
                (Event::Requested(Request::Kill), _) | (Event::ChildEnded | Event::Elapsed, Stage::Ending { .. }) => {
                    self.kill();
                    exit(0)
                }
            };
        }
    }

    fn detach(&self) {
        _ = chdir("/");
        let lowest = discard_standard_streams().map_or(0, |()| libc::STDERR_FILENO.cast_unsigned() + 1);
        let [one, other] = [&self.requests, &self.children].map(|descriptor| descriptor.as_raw_fd().cast_unsigned());
        let (low, high) = (one.min(other), one.max(other));
        [(lowest, low - 1), (low + 1, high - 1), (high + 1, c_uint::MAX)].into_iter().for_each(|(first, last)| drop(close_range(first, last)));
    }

    fn next(&self, requests: Option<&OwnedFd>, deadline: Option<Duration>) -> Event {
        let mut watched = [&self.children, requests.unwrap_or(&self.children)].map(|descriptor| PollFd::new(descriptor, PollFlags::IN));
        let timeout = deadline.and_then(|deadline| Timespec::try_from(deadline.saturating_sub(now())).ok());
        let count = retry_on_intr(|| poll(&mut watched, timeout.as_ref()));
        match watched.map(|descriptor| descriptor.revents().is_empty()) {
            _ if count == Ok(0) => Event::Elapsed,
            [true, false] => {
                let mut request = [0; 2];
                read(&self.requests, &mut request).ok().filter(|&length| length == request.len()).and_then(|_| Request::decode(request)).map_or(Event::Abandoned, Event::Requested)
            }
            _ => {
                _ = read(&self.children, &mut [0_u8; size_of::<libc::signalfd_siginfo>()]);
                Event::ChildEnded
            }
        }
    }

    fn terminate<'socket>(&self, requests: Option<&'socket OwnedFd>) -> Stage<'socket> {
        signal_descendants(&[Signal::TERM, Signal::CONT]);
        Stage::Ending { deadline: now().saturating_add(self.grace), requests }
    }

    fn kill(&self) {
        const INTERVAL: Duration = Duration::from_millis(10);
        while signal_descendants(&[Signal::KILL]) > 0 && has_children() {
            self.next(None, Some(now().saturating_add(INTERVAL)));
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DESCRIPTORS]

fn above_standard_streams(descriptor: impl AsFd) -> io::Result<OwnedFd> { Ok(fcntl_dupfd_cloexec(descriptor, libc::STDERR_FILENO + 1)?) }

fn discard_standard_streams() -> io::Result<()> {
    let null = above_standard_streams(open("/dev/null", OFlags::RDWR | OFlags::CLOEXEC, Mode::empty())?)?;
    dup2_stdin(&null)?;
    dup2_stdout(&null)?;
    Ok(dup2_stderr(&null)?)
}

fn close_range(first: c_uint, last: c_uint) -> io::Result<()> {
    #[expect(unsafe_code, reason = "Nothing in this process uses the descriptors it closes, or ever returns to code that does")]
    match unsafe { libc::syscall(libc::SYS_close_range, first, last, 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn child_signals() -> io::Result<OwnedFd> {
    let set = signal_set([libc::SIGCHLD]);
    #[expect(unsafe_code, reason = "The set is initialized, and the descriptor belongs to nobody else once the call has succeeded")]
    let descriptor = unsafe {
        match libc::signalfd(-1, &raw const set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK) {
            -1 => Err(io::Error::last_os_error()),
            descriptor => Ok(OwnedFd::from_raw_fd(descriptor)),
        }
    };
    descriptor.and_then(above_standard_streams)
}

// --- [DESCENDANTS]

fn reap(program: Pid) -> Option<WaitStatus> { iter::from_fn(|| wait(WaitOptions::NOHANG).ok().flatten()).find_map(|(process, status)| (process == program).then_some(status)) }

fn has_children() -> bool {
    let reaping = iter::repeat_with(|| wait(WaitOptions::NOHANG));
    reaping.map(|waited| waited.map(|ended| ended.is_some())).find(|waited| *waited != Ok(true)) == Some(Ok(false))
}

fn signal_descendants(signals: &[Signal]) -> usize {
    let Ok(processes) = open("/proc", OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()) else { return 0 };
    let (supervisor, mut buffer) = (getpid(), [MaybeUninit::uninit(); 1 << 13]);
    let mut entries = RawDir::new(&processes, &mut buffer);
    iter::from_fn(|| entries.next()?.ok().map(|entry| entry.file_name().to_str().ok()?.parse().ok().and_then(Pid::from_raw)))
        .flatten()
        .filter_map(|process| Some((process, pidfd_open(process, PidfdFlags::empty()).ok()?)))
        .filter(|&(process, _)| iter::successors(parent(&processes, process), |&ancestor| parent(&processes, ancestor)).any(|ancestor| ancestor == supervisor))
        .filter(|(process, descriptor)| signals.iter().all(|&signal| has_arrived(pidfd_send_signal(descriptor, signal), *process, signal)))
        .count()
}

fn parent(processes: impl AsFd, process: Pid) -> Option<Pid> {
    let folder = openat(processes, DecInt::new(process.as_raw_pid()), OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()).ok()?;
    let mut stat = [0; 1 << 7];
    let length = read(openat(folder, "stat", OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).ok()?, &mut stat).ok()?;
    let fields = stat.get(..length)?.rsplit(|&byte| byte == b')').next()?;
    str::from_utf8(fields).ok()?.split_ascii_whitespace().nth(1)?.parse().ok().and_then(Pid::from_raw)
}

fn has_arrived(sent: rustix::io::Result<()>, process: Pid, signal: Signal) -> bool { sent == Ok(()) || sent == Err(Errno::PERM) && has_arrived_elevated(process, signal) }

fn has_arrived_elevated(process: Pid, signal: Signal) -> bool {
    match fork() {
        Err(_) => false,
        Ok(Some(helper)) => waitpid(Some(helper), WaitOptions::empty()).is_ok_and(|ended| ended.is_some_and(|(_, status)| status.exit_status() == Some(0))),
        Ok(None) => {
            let (signal, process) = (DecInt::new(signal.as_raw()), DecInt::new(process.as_raw_pid()));
            let words =
                [Some(c"sudo"), Some(c"-n"), Some(c"kill"), Some(c"-s"), Some(signal.as_c_str()), Some(c"--"), Some(process.as_c_str()), None].map(|word| word.map_or(ptr::null(), CStr::as_ptr));
            drop(change_signal_mask(libc::SIG_SETMASK, &signal_set([])));
            #[expect(unsafe_code, reason = "The array ends in a null pointer, and its words live until the program replaces this process")]
            unsafe {
                libc::execvp(c"sudo".as_ptr(), words.as_ptr())
            };
            exit(1)
        }
    }
}

// --- [PROCESS_STATE]

fn now() -> Duration { Duration::try_from(clock_gettime(ClockId::Monotonic)).unwrap_or_default() }

fn fork() -> io::Result<Option<Pid>> {
    #[expect(unsafe_code, reason = "The caller has one thread, as it is the child of a fork itself")]
    match unsafe { libc::fork() } {
        -1 => Err(io::Error::last_os_error()),
        process => Ok(Pid::from_raw(process)),
    }
}

fn all_signals() -> libc::sigset_t {
    let mut set = MaybeUninit::uninit();
    #[expect(unsafe_code, reason = "The call initializes the set")]
    unsafe {
        libc::sigfillset(set.as_mut_ptr());
        set.assume_init()
    }
}

fn signal_set(signals: impl IntoIterator<Item = c_int>) -> libc::sigset_t {
    let mut set = MaybeUninit::uninit();
    #[expect(unsafe_code, reason = "The first call initializes the set, and the others add signals the system defines")]
    unsafe {
        libc::sigemptyset(set.as_mut_ptr());
        signals.into_iter().for_each(|signal| _ = libc::sigaddset(set.as_mut_ptr(), signal));
        set.assume_init()
    }
}

fn change_signal_mask(how: c_int, set: &libc::sigset_t) -> io::Result<libc::sigset_t> {
    let mut previous = MaybeUninit::uninit();
    #[expect(unsafe_code, reason = "Both sets are valid for the call, which initializes the previous one on success")]
    unsafe {
        match libc::sigprocmask(how, set, previous.as_mut_ptr()) {
            0 => Ok(previous.assume_init()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

fn exit_as(status: WaitStatus) -> ! {
    let Some(signal) = status.terminating_signal() else { exit(status.exit_status().unwrap_or(1)) };
    _ = set_dumpable_behavior(DumpableBehavior::NotDumpable);
    #[expect(unsafe_code, reason = "The default action replaces a handler of the caller before this process receives the signal")]
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal)
    };
    drop(change_signal_mask(libc::SIG_UNBLOCK, &signal_set([signal])));
    exit(128 + signal)
}

fn exit(code: c_int) -> ! {
    #[expect(unsafe_code, reason = "Destructors and exit handlers belong to the caller, whose memory this process copied")]
    unsafe {
        libc::_exit(code)
    }
}
