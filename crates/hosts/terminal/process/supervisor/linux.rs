use core::ffi::c_uint;
use core::iter;
use core::mem::MaybeUninit;
use std::io::{self, Write};
use std::os::fd::{OwnedFd, RawFd};

use rustix::fs::{Mode, OFlags, RawDir, open};
use rustix::io::{Errno, read};
use rustix::process::{Pid, Signal, getpid, getppid, set_child_subreaper, set_parent_process_death_signal};

use super::Observed;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DESCENDANTS]

pub(super) fn adopt_orphans() -> io::Result<()> {
    close_from(RawFd::MAX)?;
    Ok(set_child_subreaper(Some(getpid()))?)
}

pub(super) fn join(_: &OwnedFd, supervisor: Pid) -> io::Result<()> {
    set_parent_process_death_signal(Some(Signal::KILL))?;
    Ok((getppid() == Some(supervisor)).ok_or(Errno::SRCH)?)
}

// --- [DESCRIPTORS]

pub(super) fn close_from(first: RawFd) -> nix::Result<()> {
    #[expect(unsafe_code, reason = "Nobody has the highest descriptor, and the supervisor never returns to code that uses the others")]
    let closed = unsafe { libc::syscall(libc::SYS_close_range, first, c_uint::MAX, 0) };
    nix::errno::Errno::result(closed).map(drop)
}

// --- [PROCESSES]

pub(super) fn count(mut is_counted: impl FnMut(Pid) -> bool) -> usize {
    let Ok(processes) = open("/proc", OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()) else { return 0 };
    let mut buffer = [MaybeUninit::uninit(); 1 << 13];
    let mut entries = RawDir::new(processes, &mut buffer);
    iter::from_fn(|| entries.next()?.ok().map(|entry| entry.file_name().to_str().ok()?.parse().ok().and_then(Pid::from_raw))).flatten().filter(|&process| is_counted(process)).count()
}

pub(super) fn observe(process: Pid, _: RawFd) -> Option<Observed> {
    let (mut path, mut stat) = ([0; 1 << 5], [0; 1 << 7]);
    write!(path.as_mut_slice(), "/proc/{process}/stat").ok()?;
    let path = path.split(|&byte| byte == 0).next()?;
    let length = read(open(path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).ok()?, &mut stat).ok()?;
    let [state, parent, group] = str::from_utf8(stat.get(..length)?.rsplit(|&byte| byte == b')').next()?).ok()?.split_ascii_whitespace().next_chunk().ok()?;
    let id = |field: &str| field.parse::<u32>().ok().map(|id| Pid::from_raw(id.cast_signed()));
    Some(Observed { parent: id(parent)?, group: id(group)?, is_ended: state == "Z" })
}
