use core::mem::DropGuard;
use std::collections::BTreeMap;
use std::error::Report;
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Once, Weak};
use std::{panic::update_hook, sync::nonpoison::Mutex};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::{Errno, retry_on_intr};
use rustix::process::{Signal, getpgrp};
use rustix::termios::{OptionalActions, SpecialCodeIndex, Termios, Winsize, isatty, tcgetattr, tcgetpgrp, tcgetwinsize, tcsetattr};
use tokio::signal::unix::SignalKind;

use crate::errors::{TerminalError, during};
use crate::signals::Signals;

// --- [VALUES] --------------------------------------------------------------------------

static RAW_TERMINALS: Mutex<BTreeMap<u64, Weak<Terminal>>> = Mutex::new(BTreeMap::new());

const RESET_SEQUENCES: &str = concat!(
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
    fd: Arc<File>,
    settings: Termios,
}

impl Terminal {
    pub fn open(input: BorrowedFd<'_>, output: BorrowedFd<'_>) -> Result<Option<Self>, TerminalError> {
        (isatty(input) && isatty(output)).then(|| output.try_clone_to_owned().map_err(during("open a stream for terminal I/O")).and_then(|fd| Self::snapshot(Arc::new(fd.into())))).transpose()
    }

    fn snapshot(fd: Arc<File>) -> Result<Self, TerminalError> { tcgetattr(&fd).map(|settings| Self { fd, settings }).map_err(during("read terminal settings")) }

    pub fn size(&self) -> Result<Winsize, TerminalError> { tcgetwinsize(&self.fd).map_err(during("read terminal size")) }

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
                drop(RAW_TERMINALS.try_lock().map(|terminals| terminals.values().filter_map(Weak::upgrade).for_each(|terminal| drop(terminal.reset()))));
                print(panic);
            });
        };
        cfg!(panic = "abort").then(|| INSTALLED.call_once(install));
        let entering = during("set terminal mode");
        let refused = || io::Error::new(ErrorKind::PermissionDenied, "the terminal belongs to a different foreground process group");
        self.foreground().ok_or_else(refused).map_err(entering)?;
        let shared = self.share(self.fd.metadata().map_err(entering)?.rdev())?;
        let guard = RawGuard { terminal: DropGuard::new(shared, |shared| Self::leave(shared, Self::reset).unwrap_or_else(log_restore_failure)), size: None };
        guard.terminal.make_raw()?;
        Ok(guard)
    }

    fn share(&self, device: u64) -> Result<Arc<Self>, TerminalError> {
        let mut terminals = RAW_TERMINALS.lock();
        match terminals.get(&device).and_then(Weak::upgrade) {
            Some(shared) => Ok(shared),
            None => Self::snapshot(self.fd.clone()).map(Arc::new).inspect(|shared| drop(terminals.insert(device, Arc::downgrade(shared)))),
        }
    }

    fn leave(shared: Arc<Self>, last: impl FnOnce(&Self) -> Result<(), TerminalError>) -> Result<(), TerminalError> {
        let _exclusive = RAW_TERMINALS.lock();
        Arc::into_inner(shared).map_or(Ok(()), |terminal| last(&terminal))
    }

    fn restore(&self) -> Result<(), TerminalError> { self.set(&self.settings) }

    pub(crate) fn reset(&self) -> Result<(), TerminalError> {
        let restored = self.restore();
        let patience = Timespec { tv_sec: 1, tv_nsec: 0 };
        let Some(mut fd) = self.foreground() else { return restored };
        let Ok(1) = retry_on_intr(|| poll(&mut [PollFd::new(fd, PollFlags::OUT)], Some(&patience))) else { return restored };
        drop(fd.write_all(RESET_SEQUENCES.as_bytes()));
        restored
    }

    fn make_raw(&self) -> Result<(), TerminalError> {
        let mut settings = self.settings.clone();
        settings.make_raw();
        self.set(&settings)
    }

    fn set(&self, settings: &Termios) -> Result<(), TerminalError> {
        let set = || self.foreground().map_or(Ok(()), |fd| tcsetattr(fd, OptionalActions::Now, settings));
        retry_on_intr(set).map_err(during("set terminal mode"))
    }

    pub(crate) fn foreground(&self) -> Option<&File> {
        let active = tcgetpgrp(&self.fd).map_or_else(|error| matches!(error, Errno::NOTTY | Errno::OPNOTSUPP), |group| group == getpgrp());
        active.then_some(&self.fd)
    }
}

impl AsFd for Terminal {
    fn as_fd(&self) -> BorrowedFd<'_> { self.fd.as_fd() }
}

#[derive(Debug)]
#[must_use = "the guard holds the terminal in raw mode"]
pub struct RawGuard {
    terminal: DropGuard<Arc<Terminal>, fn(Arc<Terminal>)>,
    size: Option<Winsize>,
}

impl RawGuard {
    pub async fn resized(&mut self) -> Result<Winsize, TerminalError> {
        let continued = SignalKind::from_raw(Signal::CONT.as_raw());
        let mut signals = Signals::listen([SignalKind::window_change(), continued])?;
        loop {
            self.terminal.make_raw()?;
            let current = self.terminal.size()?;
            if self.size.replace(current) != Some(current) {
                break Ok(current);
            }
            let kind = signals.recv().await;
            self.size = self.size.filter(|_| kind != continued);
        }
    }

    pub fn restore(self) -> Result<(), TerminalError> { Terminal::leave(DropGuard::dismiss(self.terminal), Terminal::restore) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn log_restore_failure(error: TerminalError) {
    tracing::warn!(error = %Report::new(error), "could not restore terminal settings");
}
