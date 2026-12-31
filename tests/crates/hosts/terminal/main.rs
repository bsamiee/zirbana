#![feature(default_field_values, exit_status_error, nonpoison_mutex, sync_nonpoison)]

use std::{io, os::fd::OwnedFd};

use rustix::fs::{Mode, OFlags};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};

// --- [MODULES] -------------------------------------------------------------------------

mod host;
mod logs;
mod process;
mod raw_mode;
mod standard_streams;
mod status_lines;

// --- [FIXTURES] ------------------------------------------------------------------------

fn open_terminal() -> io::Result<(OwnedFd, OwnedFd)> {
    let access = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    let controller = openpt(OpenptFlags::from_bits_retain((access | OFlags::NONBLOCK).bits()))?;
    grantpt(&controller)?;
    unlockpt(&controller)?;
    let peer = rustix::fs::open(ptsname(&controller, Vec::new())?, access, Mode::empty())?;
    Ok((controller, peer))
}

fn resize(controller: &OwnedFd, rows: u16, columns: u16) -> io::Result<()> { Ok(tcsetwinsize(controller, Winsize { ws_row: rows, ws_col: columns, ws_xpixel: 0, ws_ypixel: 0 })?) }
