use core::fmt::Display;
use core::num::NonZero;
use std::ffi::OsString;
use std::fs::TryLockError;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::thread;

use futures::future::OptionFuture;
use jiff::{SignedDuration, Timestamp};
use secrecy::{ExposeSecret, SecretString};
use tokio::signal::unix::{self, SignalKind, signal};
use tokio::task;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;
use zirbana_document::measure::Duration;
use zirbana_document::names::Name;
use zirbana_document::process::{Ready, Signal};
use zirbana_document::storage::Bucket;
use zirbana_state::unit::Holder;
use zirbana_state::bucket::Store;
use zirbana_state::error::StateFailure;

use crate::{Cancel, DeploymentError, Operation};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const STARTED: &str = "ZIRBANA_STARTED";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Host {
    pub root: PathBuf,
    pub home: PathBuf,
    pub path: OsString,
    pub engine: PathBuf,
    pub auth_config: Option<SecretString>,
    pub doppler_token: Option<SecretString>,
    pub started: Timestamp,
}

impl Host {
    pub(crate) fn claimant(&self, command: impl Display) -> Result<Holder, io::Error> {
        Ok(Holder {
            user: rustix::process::getuid().as_raw().to_string(),
            host: rustix::system::uname().nodename().to_string_lossy().into_owned(),
            engine: semver::Version::parse(env!("CARGO_PKG_VERSION")).map_err(io::Error::other)?,
            command: command.to_string(),
            started: self.started,
        })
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
    signals: Option<Signals>,
    cancellation: Option<CancellationToken>,
    began: Instant,
    before: core::time::Duration,
    timeout: Option<Duration>,
}

impl Run {
    #[must_use]
    pub fn new(command: &'static str, started: Timestamp) -> Self {
        let before = Timestamp::now().duration_since(started).max(SignedDuration::ZERO).unsigned_abs();
        Self { command, signals: None, cancellation: None, began: Instant::now(), before, timeout: None }
    }

    #[must_use]
    pub fn with_cancellation(self, token: CancellationToken) -> Self { Self { cancellation: Some(token), ..self } }

    pub fn with_signals(self) -> Result<Self, DeploymentError> {
        let listen = |kind| signal(kind).map_err(|source| DeploymentError::Io { operation: Operation::Signal, source });
        let signals = Signals { interrupted: listen(SignalKind::interrupt())?, terminated: listen(SignalKind::terminate())? };
        Ok(Self { signals: Some(signals), ..self })
    }

    pub const fn bound(&mut self, timeout: Option<Duration>) { self.timeout = timeout; }

    pub(crate) fn deadline(&self) -> Option<std::time::Instant> {
        let (_, end) = self.budget()?;
        Some(end.into_std())
    }

    pub(crate) fn readiness_deadline(&self, declared: Option<Duration>) -> Instant {
        let now = Instant::now();
        let within = declared.or(self.timeout).unwrap_or_else(Ready::within);
        let readiness = now.checked_add(within.into()).unwrap_or_else(|| now + core::time::Duration::from(Ready::within()));
        self.budget().map_or(readiness, |(_, end)| end.min(readiness))
    }

    pub async fn bounded<T, E>(&mut self, work: impl AsyncFnOnce() -> Result<T, E>) -> Result<T, E>
    where E: From<DeploymentError> {
        let command = self.command;
        let budget = self.budget();
        self.drive(budget, |cancel| Err(E::from(DeploymentError::Ended { command, cancel })), work).await
    }

    pub(crate) async fn interruptible<T>(&mut self, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let command = self.command;
        self.drive(None, |cancel| Err(DeploymentError::Ended { command, cancel }), work).await
    }

    pub async fn held(&mut self, work: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> { self.drive(None, |_| Ok(()), work).await }

    async fn drive<T, E>(&mut self, deadline: Option<(Duration, Instant)>, stopped: impl FnOnce(Cancel) -> Result<T, E>, work: impl AsyncFnOnce() -> Result<T, E>) -> Result<T, E> {
        tokio::select! {
            biased;
            cancel = self.stop(deadline) => stopped(cancel),
            done = Box::pin(async { work().await }) => done,
        }
    }

    pub(crate) async fn interrupted(&mut self) -> Cancel { self.stop(self.budget()).await }

    async fn stop(&mut self, deadline: Option<(Duration, Instant)>) -> Cancel {
        let expired = OptionFuture::from(deadline.map(async |(stated, end)| {
            sleep_until(end).await;
            stated
        }));
        tokio::select! {
            biased;
            Some(()) = OptionFuture::from(self.cancellation.as_ref().map(CancellationToken::cancelled)) => Cancel::Requested,
            Some(stated) = expired => Cancel::Timeout(stated),
            Some(received) = OptionFuture::from(self.signals.as_mut().map(Signals::received)) => Cancel::Signal(received),
            else => core::future::pending().await,
        }
    }

    fn budget(&self) -> Option<(Duration, Instant)> {
        let stated = self.timeout?;
        let allowance = core::time::Duration::from(stated).saturating_sub(self.before);
        Some((stated, self.began.checked_add(allowance)?))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn store(backend: &Name, bucket: &Bucket, held: &std::collections::BTreeMap<String, SecretString>) -> Result<Store, DeploymentError> {
    if !bucket.supports_conditional_writes() {
        return Err(StateFailure::Unconditional { bucket: bucket.name().to_owned() }.into());
    }

    let credentials = bucket
        .variables()
        .filter_map(|variable| {
            let value = held
                .get(variable.as_ref())
                .filter(|value| !value.expose_secret().is_empty())
                .cloned()
                .or_else(|| std::env::var(variable.as_ref()).ok().filter(|value| !value.is_empty()).map(SecretString::from))?;
            Some((variable.into_owned(), value))
        })
        .collect();
    let accounts = zirbana_vendors::account::Accounts::new(&credentials, true);
    let client = zirbana_vendors::objects::store(bucket, &accounts).await?.connect();
    let name = bucket.name();
    client.config().region().filter(|region| !region.as_ref().is_empty()).ok_or_else(|| StateFailure::Setting { bucket: name.to_owned(), variable: "AWS_REGION".into() })?;
    Ok(Store::from_client(backend.clone(), name.to_owned(), &client))
}

pub fn processors() -> Result<NonZero<usize>, DeploymentError> { thread::available_parallelism().map_err(|source| DeploymentError::Io { operation: Operation::Count, source }) }

pub fn ignore_broken_pipe(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)) }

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
    lock.parent().filter(|parent| !parent.as_os_str().is_empty()).map(fs_err::create_dir_all).transpose()?;
    fs_err::OpenOptions::new().create(true).truncate(false).write(true).open(lock)
}

pub(crate) async fn released<T>(claim: zirbana_state::environment::Claim<'_>, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    claim.release_after(result, DeploymentError::cleanup).await
}
