use core::mem::DropGuard;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::panic::update_hook;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, Once, Weak};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::{Errno, retry_on_intr, write};
use rustix::process::{Signal, getpgrp};
use rustix::termios::{OptionalActions, SpecialCodeIndex, Termios, Winsize, isatty, tcgetattr, tcgetpgrp, tcgetwinsize, tcsetattr};
use tokio::signal::unix::SignalKind;

use crate::errors::{Operation, TerminalError};
use crate::process::listen;
use crate::standard_streams::descriptor_error;

// --- [VALUES] --------------------------------------------------------------------------

static HELD: Mutex<Vec<Weak<Terminal>>> = Mutex::new(Vec::new());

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
    fd: Arc<OwnedFd>,
    settings: Termios,
}

impl Terminal {
    pub fn open(input: BorrowedFd<'_>, output: BorrowedFd<'_>) -> Result<Option<Self>, TerminalError> {
        (isatty(input) && isatty(output)).then(|| output.try_clone_to_owned().map_err(descriptor_error).and_then(|fd| Self::read(Arc::new(fd)))).transpose()
    }

    fn read(fd: Arc<OwnedFd>) -> Result<Self, TerminalError> { attributes(&fd).map(|settings| Self { fd, settings }) }

    pub fn size(&self) -> Result<Winsize, TerminalError> { tcgetwinsize(&self.fd).map_err(|source| Operation::Control("read terminal size").failure(source)) }

    #[must_use]
    pub const fn settings(&self) -> &Termios { &self.settings }

    #[must_use]
    pub fn special_code(&self, index: SpecialCodeIndex) -> Option<u8> {
        let disabled = cfg_select! {
            target_os = "linux" => 0,
            _ => u8::MAX,
        };
        Some(self.settings.special_codes[index]).filter(|code| *code != disabled)
    }

    pub fn raw(&self) -> Result<RawGuard, TerminalError> {
        static INSTALLED: Once = Once::new();
        let install = || {
            update_hook(|print, panic| {
                drop(HELD.try_lock().map(|held| held.iter().rev().filter_map(Weak::upgrade).for_each(|terminal| drop(terminal.recover()))));
                print(panic);
            });
        };
        cfg!(panic = "abort").then(|| INSTALLED.call_once(install));
        self.is_foreground().ok_or_else(|| {
            let source = io::Error::new(ErrorKind::PermissionDenied, "the terminal belongs to a different foreground process group");
            Operation::Control("set terminal mode").failure(source)
        })?;
        let held = Arc::new(Self::read(self.fd.clone())?);
        let mut table = HELD.lock();
        table.retain(|earlier| earlier.strong_count() > 0);
        table.push(Arc::downgrade(&held));
        drop(table);
        let guard = RawGuard { held: DropGuard::new(held, |terminal| terminal.recover().unwrap_or_else(unrestored)), size: None };
        guard.held.make_raw()?;
        Ok(guard)
    }

    pub(crate) fn restore(&self) -> Result<(), TerminalError> { self.set(&self.settings) }

    pub(crate) fn recover(&self) -> Result<(), TerminalError> {
        let restored = self.restore();
        let patience = Timespec { tv_sec: 1, tv_nsec: 0 };
        if self.is_foreground() && retry_on_intr(|| poll(&mut [PollFd::new(&self.fd, PollFlags::OUT)], Some(&patience))).is_ok_and(|ready| ready > 0) {
            _ = write(&self.fd, MODES_ENDED.as_bytes());
        }
        restored
    }

    fn make_raw(&self) -> Result<(), TerminalError> {
        let mut settings = self.settings.clone();
        settings.make_raw();
        self.set(&settings)
    }

    fn set(&self, settings: &Termios) -> Result<(), TerminalError> { if self.is_foreground() { set(&self.fd, settings) } else { Ok(()) } }

    fn is_foreground(&self) -> bool { tcgetpgrp(&self.fd).map_or_else(|error| matches!(error, Errno::NOTTY | Errno::OPNOTSUPP), |group| group == getpgrp()) }
}

#[derive(Debug)]
#[must_use = "the guard holds the terminal in raw mode"]
pub struct RawGuard {
    held: DropGuard<Arc<Terminal>, fn(Arc<Terminal>)>,
    size: Option<Winsize>,
}

impl RawGuard {
    pub async fn resized(&mut self) -> Result<Winsize, TerminalError> {
        let (mut changed, mut resumed) = (listen(SignalKind::window_change())?, listen(SignalKind::from_raw(Signal::CONT.as_raw()))?);
        loop {
            self.held.make_raw()?;
            let current = self.held.size()?;
            if self.size.replace(current) != Some(current) {
                return Ok(current);
            }
            tokio::select! {
                _ = changed.recv() => (),
                _ = resumed.recv() => self.size = None,
            }
        }
    }

    pub fn restore(self) -> Result<(), TerminalError> { DropGuard::dismiss(self.held).restore() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unrestored(error: TerminalError) {
    tracing::warn!(error = %Report::new(error), "could not restore terminal settings");
}

pub(crate) fn attributes(fd: impl AsFd) -> Result<Termios, TerminalError> { tcgetattr(fd).map_err(|source| Operation::Control("read terminal settings").failure(source)) }

pub(crate) fn set(fd: impl AsFd, settings: &Termios) -> Result<(), TerminalError> {
    retry_on_intr(|| tcsetattr(&fd, OptionalActions::Now, settings)).map_err(|source| Operation::Control("set terminal mode").failure(source))
}
