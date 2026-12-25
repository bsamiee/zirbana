use core::iter;
use core::mem::DropGuard;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::panic::update_hook;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, Once};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Dev, OFlags, fcntl_getfl, fcntl_setfl, fstat};
use rustix::io::{Errno, retry_on_intr, write};
use rustix::process::{Signal, getpgrp};
use rustix::termios::{OptionalActions, SpecialCodeIndex, Termios, Winsize, isatty, tcgetattr, tcgetpgrp, tcgetsid, tcgetwinsize, tcsetattr};
use tokio::signal::unix::SignalKind;

use crate::errors::{Operation, TerminalError};
use crate::process::listen;
use crate::standard_streams::{descriptor_error, duplicate};

// --- [VALUES] --------------------------------------------------------------------------

static HELD: Mutex<BTreeMap<Identity, (Device, usize)>> = Mutex::new(BTreeMap::new());

const MODES_ENDED: &str = concat!(
    "\x1b\\",
    "\x1b[?1049h\x1b[=0u\x1b[?1049l",
    "\x1b[>4m\x1b[?1l\x1b>",
    "\x1b[?9;1000;1001;1002;1003;1005;1006;1015;1016l",
    "\x1b[?1004;2031;2048l\x1b[?2004l",
    "\x1b[4l\x1b[?7;25h",
    "\x0f\x1b(B\x1b[m",
    "\x1b7\x1b[=0u\x1b[r\x1b8",
    "\x1b[?2026l",
);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Terminal {
    input: Device,
    output: Device,
}

impl Terminal {
    pub fn open(input: BorrowedFd<'_>, output: BorrowedFd<'_>) -> Result<Option<Self>, TerminalError> {
        (isatty(input) && isatty(output)).then(|| Ok(Self { input: Device::open(input)?, output: Device::open(output)? })).transpose()
    }

    pub fn size(&self) -> Result<Winsize, TerminalError> { size(&self.output.fd) }

    #[must_use]
    pub const fn settings(&self) -> &Termios { &self.input.settings }

    #[must_use]
    pub fn special_code(&self, index: SpecialCodeIndex) -> Option<u8> {
        let disabled = cfg_select! {
            target_os = "linux" => 0,
            _ => u8::MAX,
        };
        Some(self.settings().special_codes[index]).filter(|code| *code != disabled)
    }

    pub fn raw(&self) -> Result<RawGuard<'_>, TerminalError> {
        recover_before_abort();
        self.hold()?;
        let guard = RawGuard { held: DropGuard::new(self, |terminal| terminal.release(Device::recover).unwrap_or_else(unrestored)), size: None };
        self.make_raw()?;
        Ok(guard)
    }

    pub(crate) fn recover(&self, is_shown: bool) -> Result<(), TerminalError> { self.devices().map(if is_shown { Device::recover } else { Device::restore }).reduce(Result::and).unwrap_or(Ok(())) }

    fn devices(&self) -> impl Iterator<Item = &Device> { iter::chain([&self.output], Some(&self.input).filter(|input| input.identity != self.output.identity)) }

    fn make_raw(&self) -> Result<(), TerminalError> {
        self.devices().try_for_each(|device| {
            device.in_foreground(|| {
                let mut settings = attributes(&device.fd)?;
                settings.make_raw();
                set(&device.fd, &settings)
            })
        })
    }

    fn hold(&self) -> Result<(), TerminalError> {
        let mut table = HELD.lock();
        let held = self.devices().map(|device| {
            let settings = original(&device.fd, device.identity, &table)?;
            device.is_foreground().ok_or_else(|| {
                let source = io::Error::new(ErrorKind::PermissionDenied, "the terminal belongs to a different foreground process group");
                Operation::Control("set terminal mode").failure(source)
            })?;
            Ok(Device { fd: device.fd.clone(), identity: device.identity, settings })
        });
        let held = held.collect::<Result<Vec<_>, TerminalError>>()?;
        held.into_iter().for_each(|device| table.entry(device.identity).or_insert((device, 0)).1 += 1);
        drop(table);
        Ok(())
    }

    fn release(&self, give_back: fn(&Device) -> Result<(), TerminalError>) -> Result<(), TerminalError> {
        let mut table = HELD.lock();
        self.devices().for_each(|device| _ = table.entry(device.identity).and_modify(|(_, holders)| *holders -= 1));
        table.extract_if(.., |_, (_, holders)| *holders == 0).map(|(_, (device, _))| give_back(&device)).reduce(Result::and).unwrap_or(Ok(()))
    }
}

#[derive(Debug)]
#[must_use = "the guard holds the terminal in raw mode"]
pub struct RawGuard<'terminal> {
    held: DropGuard<&'terminal Terminal, fn(&'terminal Terminal)>,
    size: Option<Winsize>,
}

impl RawGuard<'_> {
    pub async fn resized(&mut self) -> Result<Winsize, TerminalError> {
        let terminal = *self.held;
        resized(&terminal.output.fd, &mut self.size, || terminal.make_raw()).await
    }

    pub fn restore(self) -> Result<(), TerminalError> { DropGuard::dismiss(self.held).release(Device::restore) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Identity {
    Controlling(NonZero<i32>),
    Device(Dev, u64),
}

#[derive(Debug)]
struct Device {
    fd: Arc<OwnedFd>,
    identity: Identity,
    settings: Termios,
}

impl Device {
    fn open(fd: BorrowedFd<'_>) -> Result<Self, TerminalError> {
        let opened = duplicate(fd).and_then(|fd| {
            let session = tcgetsid(&fd).map(|session| Identity::Controlling(session.as_raw_nonzero()));
            let identity = session.or_else(|_| fstat(&fd).map(|status| Identity::Device(status.st_dev, status.st_ino)))?;
            Ok((Arc::new(fd), identity))
        });
        let (held, identity) = opened.map_err(descriptor_error)?;
        let settings = original(&held, identity, &HELD.lock())?;
        Ok(Self { fd: held, identity, settings })
    }

    fn restore(&self) -> Result<(), TerminalError> { self.in_foreground(|| set(&self.fd, &self.settings)) }

    fn recover(&self) -> Result<(), TerminalError> {
        self.in_foreground(|| {
            let restored = set(&self.fd, &self.settings);
            end_modes(&self.fd);
            restored
        })
    }

    fn in_foreground(&self, act: impl FnOnce() -> Result<(), TerminalError>) -> Result<(), TerminalError> { if self.is_foreground() { act() } else { Ok(()) } }

    fn is_foreground(&self) -> bool { tcgetpgrp(&self.fd).map_or_else(|error| matches!(error, Errno::NOTTY | Errno::OPNOTSUPP), |group| group == getpgrp()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECOVERY]

fn original(fd: impl AsFd, identity: Identity, held: &BTreeMap<Identity, (Device, usize)>) -> Result<Termios, TerminalError> {
    held.get(&identity).map_or_else(|| attributes(fd), |(device, _)| Ok(device.settings.clone()))
}

fn recover_before_abort() {
    static INSTALLED: Once = Once::new();
    let install = || {
        update_hook(|print, panic| {
            drop(HELD.try_lock().map(|held| held.values().for_each(|(device, _)| drop(device.recover()))));
            print(panic);
        });
    };
    cfg!(panic = "abort").then(|| INSTALLED.call_once(install));
}

fn end_modes(fd: impl AsFd) {
    let patience = Timespec { tv_sec: 1, tv_nsec: 0 };
    _ = retry_on_intr(|| poll(&mut [PollFd::new(&fd, PollFlags::OUT)], Some(&patience)));
    _ = fcntl_getfl(&fd).and_then(|flags| {
        fcntl_setfl(&fd, flags | OFlags::NONBLOCK)?;
        _ = retry_on_intr(|| write(&fd, MODES_ENDED.as_bytes()));
        fcntl_setfl(&fd, flags)
    });
}

pub(crate) fn unrestored(error: TerminalError) {
    tracing::warn!(error = %Report::new(error), "could not restore terminal settings");
}

// --- [CONTROL]

pub(crate) fn attributes(fd: impl AsFd) -> Result<Termios, TerminalError> { tcgetattr(fd).map_err(|source| Operation::Control("read terminal settings").failure(source)) }

pub(crate) fn set(fd: impl AsFd, settings: &Termios) -> Result<(), TerminalError> {
    retry_on_intr(|| tcsetattr(&fd, OptionalActions::Now, settings)).map_err(|source| Operation::Control("set terminal mode").failure(source))
}

pub(crate) fn size(fd: impl AsFd) -> Result<Winsize, TerminalError> { tcgetwinsize(fd).map_err(|source| Operation::Control("read terminal size").failure(source)) }

pub(crate) async fn resized(terminal: impl AsFd, known: &mut Option<Winsize>, resuming: impl Fn() -> Result<(), TerminalError>) -> Result<Winsize, TerminalError> {
    let (mut changed, mut resumed) = (listen(SignalKind::window_change())?, listen(SignalKind::from_raw(Signal::CONT.as_raw()))?);
    loop {
        resuming()?;
        let current = size(&terminal)?;
        if known.replace(current) != Some(current) {
            return Ok(current);
        }
        tokio::select! {
            _ = changed.recv() => (),
            _ = resumed.recv() => *known = None,
        }
    }
}
