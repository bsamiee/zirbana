use core::num::NonZero;
use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::io::{self, ErrorKind, Write as _};
use std::os::fd::AsFd as _;
use std::path::{Path, PathBuf};
use std::thread;

use futures::future::OptionFuture;
use hmac_sha256::Hash;
use jiff::{SignedDuration, Timestamp};
use secrecy::{ExposeSecret as _, SecretString};
use tokio::signal::unix::{self, SignalKind, signal};
use tokio::task;
use tokio::time::{self, Instant};
use zirbana_document::{Duration, Name, Signal};
use zirbana_state::{Store, bucket};
use zirbana_vendors::cloudflare;

use crate::{Cancel, DeploymentError, Operation, Printed, Unbucketed};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const STARTED: &str = "ZIRBANA_STARTED";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Host {
    pub home: PathBuf,
    pub path: OsString,
    pub auth_config: Option<SecretString>,
    pub doppler_token: Option<SecretString>,
    pub cloudflare_token: Option<SecretString>,
    pub started: Timestamp,
}

impl Host {
    pub(crate) fn cloudflare(&self, backend: &Name) -> Result<&SecretString, DeploymentError> {
        self.cloudflare_token.as_ref().ok_or_else(|| DeploymentError::Bucket { backend: backend.clone(), fault: Unbucketed::Tokenless })
    }
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
struct Signals {
    interrupted: unix::Signal,
    terminated: unix::Signal,
}

impl Signals {
    async fn received(&mut self) -> Signal {
        tokio::select! {
            Some(()) = self.interrupted.recv() => Signal::Int,
            Some(()) = self.terminated.recv() => Signal::Term,
            else => core::future::pending().await,
        }
    }
}

#[derive(Debug)]
pub struct Run {
    command: &'static str,
    signals: Signals,
    began: Instant,
    before: core::time::Duration,
    timeout: Option<Duration>,
}

impl Run {
    pub fn new(command: &'static str, started: Timestamp) -> Result<Self, DeploymentError> {
        let listened = |kind| signal(kind).map_err(|source| DeploymentError::Io { operation: Operation::Signal, source });
        let signals = Signals { interrupted: listened(SignalKind::interrupt())?, terminated: listened(SignalKind::terminate())? };
        let before = Timestamp::now().duration_since(started).max(SignedDuration::ZERO).unsigned_abs();
        Ok(Self { command, signals, began: Instant::now(), before, timeout: None })
    }

    pub const fn bound(&mut self, timeout: Option<Duration>) { self.timeout = timeout; }

    pub async fn bounded<T, E>(&mut self, work: impl AsyncFnOnce() -> Result<T, E>) -> Result<T, E>
    where E: From<DeploymentError> {
        let Self { command, signals, began, before, timeout } = self;
        let ended = |cancel| E::from(DeploymentError::Ended { command, cancel });
        let left = timeout
            .map(|stated| {
                let rest = core::time::Duration::from(stated).checked_sub(before.saturating_add(began.elapsed()));
                rest.map(|remaining| (stated, remaining)).ok_or_else(|| ended(Cancel::Timeout(stated)))
            })
            .transpose()?;
        let passed = OptionFuture::from(left.map(async move |(stated, rest)| {
            time::sleep(rest).await;
            stated
        }));
        tokio::select! {
            biased;
            Some(stated) = passed => Err(ended(Cancel::Timeout(stated))),
            signal = signals.received() => Err(ended(Cancel::Signal(signal))),
            done = Box::pin(work()) => done,
        }
    }

    pub async fn held(&mut self, work: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        tokio::select! {
            biased;
            _ = self.signals.received() => Ok(()),
            done = Box::pin(work()) => done,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn store(backend: &Name, token: &SecretString) -> Result<Store, DeploymentError> {
    let verified = cloudflare::verify_token(token).await?;
    let secret = SecretString::from(hex::encode(Hash::hash(token.expose_secret().as_bytes())));
    Ok(Store::new(backend.clone(), bucket(backend), cloudflare::endpoint(&verified.account), cloudflare::REGION.to_owned(), verified.id, &secret))
}

pub fn processors() -> Result<NonZero<usize>, DeploymentError> { thread::available_parallelism().map_err(|source| DeploymentError::Io { operation: Operation::Count, source }) }

pub fn unread(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)) }

pub fn printed(what: Printed, bytes: &[u8]) -> Result<(), DeploymentError> {
    let mut stdout = io::stdout().lock();
    unread(try {
        stdout.flush()?;
        File::from(stdout.as_fd().try_clone_to_owned()?).write_all(bytes)?
    })
    .map_err(|source| DeploymentError::Io { operation: Operation::Print(what), source })
}

pub async fn locked(lock: PathBuf, take: fn(&fs_err::File) -> io::Result<()>) -> Result<fs_err::File, DeploymentError> {
    let held = task::spawn_blocking(move || -> io::Result<fs_err::File> {
        let file = opened(&lock)?;
        take(&file)?;
        Ok(file)
    });
    Ok(held.await.map_err(io::Error::from)??)
}

pub fn tried(lock: &Path, take: fn(&fs_err::File) -> Result<(), TryLockError>) -> Result<Option<fs_err::File>, DeploymentError> {
    let file = opened(lock)?;
    match take(&file) {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(source)) => Err(source.into()),
    }
}

fn opened(lock: &Path) -> io::Result<fs_err::File> {
    lock.parent().map(fs_err::create_dir_all).transpose()?;
    fs_err::OpenOptions::new().create(true).truncate(false).write(true).open(lock)
}
