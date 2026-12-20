use core::mem::DropGuard;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, Weak};

use rustix::fs::{Mode, OFlags, fstat, open};
use rustix::io::{Errno, retry_on_intr};
use rustix::process::{Pid, Signal, getpgid, getpgrp, kill_process};
use rustix::termios::{OptionalActions, SpecialCodeIndex, Termios, Winsize, isatty, tcgetattr, tcgetpgrp, tcgetsid, tcgetwinsize, tcsetattr};
use tokio::signal::unix::{self, SignalKind};

use crate::TerminalError;
use crate::streams::{FileIdentity, descriptor_error, duplicate};

// --- [TERMINAL] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct Terminal {
    input: Device,
    output: Device,
    settings: Termios,
}

impl Terminal {
    pub fn open(input: BorrowedFd<'_>, output: BorrowedFd<'_>) -> Result<Option<Self>, TerminalError> {
        (isatty(input) && isatty(output))
            .then(|| {
                let (input, output) = (Device::open(input)?, Device::open(output)?);
                let settings = input.original(&ORIGINALS.lock()).map(Arc::unwrap_or_clone)?;
                Ok(Self { input, output, settings })
            })
            .transpose()
    }

    pub fn size(&self) -> Result<Winsize, TerminalError> { size(&self.output.fd) }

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

    pub fn raw(&self) -> Result<RawGuard<'_>, TerminalError> {
        let guard = RawGuard { terminal: self, leases: [self.input.lease()?, self.output.lease()?], size: None };
        guard.apply()?;
        Ok(guard)
    }
}

#[derive(Debug)]
#[must_use = "the guard holds the terminal in raw mode"]
pub struct RawGuard<'terminal> {
    terminal: &'terminal Terminal,
    leases: [DropGuard<Lease<'terminal>, fn(Lease<'_>)>; 2],
    size: Option<Winsize>,
}

impl RawGuard<'_> {
    pub async fn resized(&mut self) -> Result<Winsize, TerminalError> {
        let listen = |kind| unix::signal(kind).map_err(TerminalError::Events);
        let (mut resized, mut resumed) = (listen(SignalKind::window_change())?, listen(SignalKind::from_raw(Signal::CONT.as_raw()))?);
        loop {
            self.apply()?;
            let size = self.terminal.size()?;
            match self.size.replace(size) {
                Some(known) if known == size => tokio::select! {
                    _ = resized.recv() => (),
                    _ = resumed.recv() => self.size = None,
                },
                _ => return Ok(size),
            }
        }
    }

    pub fn restore(self) -> Result<(), TerminalError> { self.leases.into_iter().try_for_each(|lease| DropGuard::dismiss(lease).release()).map_err(TerminalError::Restore) }

    fn apply(&self) -> Result<(), TerminalError> { self.leases.iter().try_for_each(|lease| lease.apply()).map_err(TerminalError::SetMode) }
}

// --- [MODES] ---------------------------------------------------------------------------

static ORIGINALS: Mutex<BTreeMap<Identity, Weak<Termios>>> = Mutex::new(BTreeMap::new());

#[derive(Debug)]
struct Lease<'terminal> {
    device: &'terminal Device,
    original: Arc<Termios>,
}

impl Lease<'_> {
    fn apply(&self) -> io::Result<()> {
        self.device.foreground().map_or(Ok(()), |fd| {
            let mut raw = Termios::clone(&self.original);
            raw.make_raw();
            set(fd, &raw)
        })
    }

    fn release(self) -> io::Result<()> {
        let mut originals = ORIGINALS.lock();
        Arc::into_inner(self.original).map_or(Ok(()), |original| {
            originals.remove(&self.device.identity);
            self.device.foreground().map_or(Ok(()), |fd| set(fd, &original))
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Identity {
    Controlling(NonZero<i32>),
    Device(FileIdentity),
}

#[derive(Debug)]
struct Device {
    fd: OwnedFd,
    identity: Identity,
}

impl Device {
    fn open(fd: BorrowedFd<'_>) -> Result<Self, TerminalError> {
        duplicate(fd)
            .and_then(|owned| {
                let session = tcgetsid(&owned).map(|session| Identity::Controlling(session.as_raw_nonzero()));
                let identity = session.or_else(|_| fstat(&owned).map(|status| Identity::Device(status.into())))?;
                Ok(Self { fd: owned, identity })
            })
            .map_err(|source| descriptor_error(fd, source))
    }

    fn foreground(&self) -> Option<&OwnedFd> { tcgetpgrp(&self.fd).map_or(true, |group| group == getpgrp()).then_some(&self.fd) }

    fn original(&self, originals: &BTreeMap<Identity, Weak<Termios>>) -> Result<Arc<Termios>, TerminalError> {
        originals.get(&self.identity).and_then(Weak::upgrade).map_or_else(|| attributes(&self.fd).map(Arc::new), Ok)
    }

    fn lease(&self) -> Result<DropGuard<Lease<'_>, fn(Lease<'_>)>, TerminalError> {
        self.foreground().ok_or_else(|| io::Error::new(ErrorKind::PermissionDenied, "the terminal belongs to a different foreground process group")).map_err(TerminalError::SetMode)?;
        let mut originals = ORIGINALS.lock();
        let original = self.original(&originals)?;
        originals.insert(self.identity, Arc::downgrade(&original));
        Ok(DropGuard::new(Lease { device: self, original }, |lease| {
            lease.release().unwrap_or_else(|error| tracing::warn!(%error, "could not restore terminal settings"));
        }))
    }
}

pub(crate) fn attributes(fd: impl AsFd) -> Result<Termios, TerminalError> { tcgetattr(fd).map_err(|source| TerminalError::ReadSettings(source.into())) }

pub(crate) fn set(fd: impl AsFd, settings: &Termios) -> io::Result<()> { retry_on_intr(|| tcsetattr(&fd, OptionalActions::Now, settings)).map_err(io::Error::from) }

pub(crate) fn size(fd: impl AsFd) -> Result<Winsize, TerminalError> { tcgetwinsize(fd).map_err(|source| TerminalError::ReadSize(source.into())) }

// --- [PROCESS_SIGNALS] -----------------------------------------------------------------

pub fn forward_signal(child: Option<Pid>, signal: Signal) -> Result<(), TerminalError> {
    let foreground = || retry_on_intr(|| open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())).and_then(tcgetpgrp);
    let typed = |pid| matches!(signal, Signal::INT | Signal::QUIT | Signal::TSTP) && getpgid(Some(pid)).is_ok_and(|group| foreground() == Ok(group));
    child.filter(|&pid| !typed(pid)).map_or(Ok(()), |pid| match kill_process(pid, signal) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(source) => Err(TerminalError::ForwardSignal { pid, signal, source: source.into() }),
    })
}
