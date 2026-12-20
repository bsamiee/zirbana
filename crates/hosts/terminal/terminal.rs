use core::num::NonZeroI32;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use rustix::fs::fstat;
use rustix::io::{Errno, retry_on_intr};
use rustix::termios::{OptionalActions, Termios, Winsize, isatty, tcgetattr, tcgetsid, tcgetwinsize, tcsetattr};
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::streams::{FileIdentity, duplicate};

#[derive(Debug)]
pub struct Terminal {
    input: Arc<OwnedFd>,
    output: OwnedFd,
    device: TerminalIdentity,
    settings: Termios,
    events: Signal,
    raw: Option<RawMode>,
}

impl Terminal {
    pub fn open() -> io::Result<Option<Self>> { Self::open_on(io::stdin().as_fd(), io::stdout().as_fd()) }

    pub fn open_on(input: BorrowedFd<'_>, output: BorrowedFd<'_>) -> io::Result<Option<Self>> {
        (isatty(input) && isatty(output))
            .then(|| {
                let (input, output) = (duplicate(input)?, duplicate(output)?);
                let device = TerminalIdentity::of(&input)?;
                let settings = RAW.lock().get(&device).map_or_else(|| retry_on_intr(|| tcgetattr(&input)), |active| Ok(active.original.clone()))?;
                let events = signal(SignalKind::window_change())?;
                Ok(Self { input: Arc::new(input), output, device, settings, events, raw: None })
            })
            .transpose()
    }

    pub fn size(&self) -> io::Result<Winsize> { Ok(retry_on_intr(|| tcgetwinsize(&self.output))?) }

    #[must_use]
    pub const fn settings(&self) -> &Termios { &self.settings }

    pub fn raw(&mut self) -> io::Result<()> {
        match &self.raw {
            Some(_) => Ok(()),
            None => {
                let (raw, original) = RawMode::acquire(self.input.clone(), self.device)?;
                self.settings = original;
                self.raw = Some(raw);
                Ok(())
            }
        }
    }

    pub async fn resized(&mut self) -> io::Result<Winsize> {
        self.events.recv().await.ok_or(io::ErrorKind::BrokenPipe)?;
        self.size()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TerminalIdentity {
    Controlling(NonZeroI32),
    Descriptor(FileIdentity),
}

impl TerminalIdentity {
    fn of(fd: &OwnedFd) -> rustix::io::Result<Self> {
        match retry_on_intr(|| tcgetsid(fd)) {
            Ok(session) => Ok(Self::Controlling(session.as_raw_nonzero())),
            Err(Errno::NOTTY | Errno::INVAL | Errno::NXIO | Errno::OPNOTSUPP) => fstat(fd).map(|status| Self::Descriptor(status.into())),
            Err(source) => Err(source),
        }
    }
}

#[derive(Debug)]
struct RawMode {
    input: Arc<OwnedFd>,
    device: TerminalIdentity,
}

impl RawMode {
    fn acquire(input: Arc<OwnedFd>, device: TerminalIdentity) -> io::Result<(Self, Termios)> {
        let original = match RAW.lock().entry(device) {
            Entry::Occupied(mut active) => {
                active.get_mut().users += 1;
                active.get().original.clone()
            }
            Entry::Vacant(slot) => {
                let original = retry_on_intr(|| tcgetattr(&*input))?;
                let mut raw = original.clone();
                raw.make_raw();
                retry_on_intr(|| tcsetattr(&*input, OptionalActions::Now, &raw))?;
                slot.insert(ActiveMode { users: 1, original: original.clone() });
                original
            }
        };
        Ok((Self { input, device }, original))
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        match RAW.lock().entry(self.device) {
            Entry::Occupied(active) if active.get().users == 1 => {
                let settings = active.remove().original;
                retry_on_intr(|| tcsetattr(&*self.input, OptionalActions::Now, &settings)).unwrap_or_else(|error| tracing::warn!(%error, "could not restore terminal settings"));
            }
            Entry::Occupied(mut active) => active.get_mut().users -= 1,
            Entry::Vacant(_) => (),
        }
    }
}

struct ActiveMode {
    users: usize,
    original: Termios,
}

static RAW: Mutex<BTreeMap<TerminalIdentity, ActiveMode>> = Mutex::new(BTreeMap::new());
