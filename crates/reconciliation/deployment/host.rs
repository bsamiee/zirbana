use core::num::NonZero;
use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::thread;

use futures::future::OptionFuture;
use jiff::{SignedDuration, Timestamp};
use secrecy::SecretString;
use tokio::signal::unix::{self, SignalKind, signal};
use tokio::task;
use tokio::time::{self, Instant};
use zirbana_document::{Bucket, Duration, Name, Signal, cloudflare};
use zirbana_state::{BucketCredentials, StateError, Store};

use crate::{Cancel, DeploymentError, Operation, Printed};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const STARTED: &str = "ZIRBANA_STARTED";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Host {
    pub home: PathBuf,
    pub path: OsString,
    pub auth_config: Option<SecretString>,
    pub doppler_token: Option<SecretString>,
    pub started: Timestamp,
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

    pub(crate) fn deadline(&self) -> Option<std::time::Instant> {
        let allowance = core::time::Duration::from(self.timeout?).saturating_sub(self.before);
        self.began.into_std().checked_add(allowance)
    }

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

pub(crate) async fn store(backend: &Name, bucket: &Bucket) -> Result<Store, StateError> {
    match bucket {
        Bucket::Aws(bucket) => Store::aws(backend.clone(), bucket.bucket.clone(), bucket.region.clone()).await,
        Bucket::Cloudflare(bucket) => {
            let endpoint = state_setting(&bucket.bucket, cloudflare::ENDPOINT)?;
            let credentials = state_credentials(&bucket.bucket, cloudflare::ACCESS_KEY_ID, cloudflare::SECRET_ACCESS_KEY, cloudflare::SESSION_TOKEN)?;
            Ok(Store::compatible(backend.clone(), bucket.bucket.clone(), endpoint, cloudflare::REGION.to_owned(), &credentials))
        }
        Bucket::Compatible(bucket) => {
            let credentials = state_credentials(&bucket.bucket, "S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY", "S3_SESSION_TOKEN")?;
            Ok(Store::compatible(backend.clone(), bucket.bucket.clone(), bucket.endpoint.clone(), bucket.region.clone(), &credentials))
        }
        Bucket::Backblaze(bucket) => Err(StateError::Unconditional { bucket: bucket.bucket.clone() }),
    }
}

fn state_setting(bucket: &str, variable: &'static str) -> Result<String, StateError> {
    std::env::var(variable).ok().filter(|value| !value.is_empty()).ok_or_else(|| StateError::Setting { bucket: bucket.to_owned(), variable })
}

fn state_credentials(bucket: &str, access_key: &'static str, secret_key: &'static str, token: &'static str) -> Result<BucketCredentials, StateError> {
    let id = state_setting(bucket, access_key)?;
    let secret = SecretString::from(state_setting(bucket, secret_key)?);
    let session = std::env::var(token).ok().filter(|value| !value.is_empty()).map(SecretString::from);
    Ok(BucketCredentials { id, secret, session })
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
