use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, Weak};

use rustix::fs::{Dev, fstat};
use rustix::io::retry_on_intr;
use rustix::process::{Signal, getpgrp};
use rustix::termios::{OptionalActions, SpecialCodeIndex, Termios, Winsize, isatty, tcgetattr, tcgetpgrp, tcgetsid, tcgetwinsize, tcsetattr};
use tokio::signal::unix::SignalKind;

use crate::errors::{Operation, TerminalError};
use crate::process::listen;
use crate::standard_streams::{descriptor_error, duplicate};

// --- [VALUES] --------------------------------------------------------------------------

static SAVED_SETTINGS: Mutex<BTreeMap<Identity, Weak<Termios>>> = Mutex::new(BTreeMap::new());

// --- [TYPES] ---------------------------------------------------------------------------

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
                let settings = input.original(&SAVED_SETTINGS.lock()).map(Arc::unwrap_or_clone)?;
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
        let mut guard = RawGuard { held: [&self.input, &self.output].map(|device| (device, None)), size: None };
        for (device, original) in &mut guard.held {
            if !device.is_foreground() {
                let source = io::Error::new(ErrorKind::PermissionDenied, "the terminal belongs to a different foreground process group");
                return Err(Operation::Control("set terminal mode").failure(source));
            }
            let mut originals = SAVED_SETTINGS.lock();
            let saved = device.original(&originals)?;
            originals.insert(device.identity, Arc::downgrade(&saved));
            *original = Some(saved);
        }
        guard.apply()?;
        Ok(guard)
    }
}

#[derive(Debug)]
#[must_use = "the guard holds the terminal in raw mode"]
pub struct RawGuard<'terminal> {
    held: [(&'terminal Device, Option<Arc<Termios>>); 2],
    size: Option<Winsize>,
}

impl Drop for RawGuard<'_> {
    fn drop(&mut self) { self.release().unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not restore terminal settings")); }
}

impl RawGuard<'_> {
    pub async fn resized(&mut self) -> Result<Winsize, TerminalError> {
        let mut known = self.size.take();
        let [_, (output, _)] = &self.held;
        let size = resized(&output.fd, &mut known, || self.apply()).await?;
        self.size = known;
        Ok(size)
    }

    pub fn restore(mut self) -> Result<(), TerminalError> { self.release() }

    fn apply(&self) -> Result<(), TerminalError> {
        self.held.iter().filter_map(|(device, original)| Some((device, original.as_deref()?))).try_for_each(|(device, original)| {
            let mut raw = original.clone();
            raw.make_raw();
            device.set(&raw)
        })
    }

    fn release(&mut self) -> Result<(), TerminalError> {
        let mut originals = SAVED_SETTINGS.lock();
        self.held.iter_mut().filter_map(|(device, original)| Some((device, Arc::into_inner(original.take()?)?))).try_for_each(|(device, original)| {
            originals.remove(&device.identity);
            device.set(&original)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Identity {
    Controlling(NonZero<i32>),
    Device(Dev, u64),
}

#[derive(Debug)]
struct Device {
    fd: OwnedFd,
    identity: Identity,
}

impl Device {
    fn open(fd: BorrowedFd<'_>) -> Result<Self, TerminalError> {
        let opened = duplicate(fd).and_then(|fd| {
            let session = tcgetsid(&fd).map(|session| Identity::Controlling(session.as_raw_nonzero()));
            let identity = session.or_else(|_| fstat(&fd).map(|status| Identity::Device(status.st_dev, status.st_ino)))?;
            Ok(Self { fd, identity })
        });
        opened.map_err(descriptor_error)
    }

    fn is_foreground(&self) -> bool { tcgetpgrp(&self.fd).map_or(true, |group| group == getpgrp()) }

    fn original(&self, originals: &BTreeMap<Identity, Weak<Termios>>) -> Result<Arc<Termios>, TerminalError> {
        originals.get(&self.identity).and_then(Weak::upgrade).map_or_else(|| attributes(&self.fd).map(Arc::new), Ok)
    }

    fn set(&self, settings: &Termios) -> Result<(), TerminalError> { if self.is_foreground() { set(&self.fd, settings) } else { Ok(()) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn attributes(fd: impl AsFd) -> Result<Termios, TerminalError> { tcgetattr(fd).map_err(|source| Operation::Control("read terminal settings").failure(source)) }

pub(crate) fn set(fd: impl AsFd, settings: &Termios) -> Result<(), TerminalError> {
    retry_on_intr(|| tcsetattr(&fd, OptionalActions::Now, settings)).map_err(|source| Operation::Control("set terminal mode").failure(source))
}

pub(crate) fn size(fd: impl AsFd) -> Result<Winsize, TerminalError> { tcgetwinsize(fd).map_err(|source| Operation::ReadSize.failure(source)) }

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
