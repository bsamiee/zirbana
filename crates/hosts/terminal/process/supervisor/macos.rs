use core::ffi::{c_int, c_void};
use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

use rustix::io::{FdFlags, fcntl_setfd};
use rustix::process::{Pid, getpid};

use super::Observed;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DESCENDANTS]

pub(super) fn join(requests: &OwnedFd, _: Pid) -> io::Result<()> { Ok(fcntl_setfd(requests, FdFlags::empty())?) }

// --- [DESCRIPTORS]

pub(super) fn close_from(first: RawFd) {
    #[expect(unsafe_code, reason = "The kernel writes whole records of a descriptor and its kind")]
    let open = || read::<[c_int; 2], { 1 << 13 }>(|buffer, size| unsafe { libc::proc_pidinfo(getpid().as_raw_pid(), libc::PROC_PIDLISTFDS, 0, buffer, size) });
    #[expect(unsafe_code, reason = "The supervisor never returns to code that uses the descriptors it closes")]
    let close = |[descriptor, _]: [c_int; 2]| drop(unsafe { OwnedFd::from_raw_fd(descriptor) });
    while open().filter(|&[descriptor, _]| descriptor >= first).map(close).count() > 0 {}
}

// --- [PROCESSES]

pub(super) fn count(mut is_counted: impl FnMut(Pid) -> bool) -> usize {
    const PROC_ALL_PIDS: u32 = 1;
    #[expect(unsafe_code, reason = "The kernel writes whole process IDs")]
    let processes = read::<c_int, { 1 << 14 }>(|buffer, size| unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, buffer, size) });
    processes.filter_map(Pid::from_raw).filter(|&process| is_counted(process)).count()
}

pub(super) fn observe(process: Pid, requests: RawFd) -> Option<Observed> {
    #[expect(unsafe_code, reason = "The kernel writes one `proc_bsdshortinfo` of 64 bytes, which starts with the process, its parent and its group")]
    let information = read::<c_int, 16>(|buffer, size| unsafe { libc::proc_pidinfo(process.as_raw_pid(), libc::PROC_PIDT_SHORTBSDINFO, 0, buffer, size) });
    let [parent, group] = information.skip(1).next_chunk().ok()?.map(Pid::from_raw);
    let is_marked = || socket(process, requests).is_some_and(|inherited| socket(getpid(), libc::STDIN_FILENO) == Some(inherited));
    let parent = if parent == Some(Pid::INIT) && is_marked() { Some(getpid()) } else { parent };
    Some(Observed { parent, group, is_ended: false })
}

fn socket(process: Pid, descriptor: RawFd) -> Option<u64> {
    const PROC_PIDFDSOCKETINFO: c_int = 3;
    #[expect(unsafe_code, reason = "The kernel writes one `socket_fdinfo` of 792 bytes, whose bytes 160 to 168 identify the socket")]
    let mut information = read::<u64, 99>(|buffer, size| unsafe { libc::proc_pidfdinfo(process.as_raw_pid(), descriptor, PROC_PIDFDSOCKETINFO, buffer, size) });
    information.nth(20)
}

fn read<Item: Copy + Default, const COUNT: usize>(call: impl FnOnce(*mut c_void, c_int) -> c_int) -> impl Iterator<Item = Item> {
    let mut items = [Item::default(); COUNT];
    let written = call(items.as_mut_ptr().cast(), size_of_val(&items).try_into().unwrap_or(c_int::MAX));
    items.into_iter().take(usize::try_from(written).unwrap_or_default() / size_of::<Item>())
}
