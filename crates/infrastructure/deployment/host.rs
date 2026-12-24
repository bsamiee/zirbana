use core::fmt::Display;
use core::num::NonZero;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::{io, thread};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::OptionFuture;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use tokio::signal::unix::{self, SignalKind, signal};
use tokio::sync::OnceCell;
use tokio::task;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;
use zirbana::app::process::{Ready, Signal};
use zirbana::errors::{Site, Subject};
use zirbana::names::Name;
use zirbana::project::Version;
use zirbana::provider::ExistingBucket;
use zirbana::quantities::Duration;
use zirbana_docker::Project;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_placement::resources::Os;
use zirbana_state::bucket::Store;
use zirbana_state::environment::Holder;
use zirbana_state::errors::StateFailure;

use crate::accounts::credentials::Secret;
use crate::host::paths::{EngineHome, Location};
use crate::record::Deployed;
use crate::{Cancel, DeploymentError, Operation};

// --- [MODULES] -------------------------------------------------------------------------

pub mod paths;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const STARTED: &str = "ZIRBANA_STARTED";

pub const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    target_os = "linux" => Os::Linux,
};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Engine {
    pub path: PathBuf,
    pub version: String,
    digest: OnceCell<[u8; 32]>,
}

impl Engine {
    pub fn read(path: PathBuf) -> io::Result<Self> {
        let file = fs_err::metadata(&path)?;
        let version = match Version::VERSION {
            source @ "0.0.0" => format!("{source}+{:x}.{:x}.{:x}", file.ino(), file.mtime(), file.mtime_nsec()),
            released => released.to_owned(),
        };
        Ok(Self { path, version, digest: OnceCell::new() })
    }

    pub(crate) async fn digest(&self) -> io::Result<&[u8; 32]> {
        self.digest
            .get_or_try_init(async || {
                let path = self.path.clone();
                task::spawn_blocking(move || zirbana_filesystem::downloads::digest(&path)).await??.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, self.path.display().to_string()))
            })
            .await
    }
}

#[derive(Debug, Clone)]
pub struct Host {
    pub root: PathBuf,
    pub home: PathBuf,
    pub path: OsString,
    pub engine: Engine,
    pub auth_config: Option<SecretString>,
    pub doppler_token: Option<SecretString>,
    pub started: Timestamp,
}

impl Host {
    pub(crate) async fn register(&self, project: &Project) -> Result<Lock, DeploymentError> {
        let home = EngineHome::User(&self.home);
        let guard = lock(home.path(Location::CheckoutLock { project: &project.name }), Access::Exclusive).await?;
        let folder = home.path(Location::CheckoutFolder { project: &project.name });
        let root = self.root.clone();
        Ok(task::spawn_blocking(move || {
            fs_err::metadata(&root)?.is_dir().ok_or_else(|| io::Error::new(io::ErrorKind::NotADirectory, root.display().to_string()))?;
            zirbana_filesystem::replace(&folder, 0o644, root.as_os_str().as_encoded_bytes())?;
            Ok::<_, io::Error>(guard)
        })
        .await
        .map_err(io::Error::from)??)
    }

    pub(crate) fn records(&self, project: &Project) -> PathBuf { EngineHome::User(&self.home).path(Location::Checkout { project: &project.name }) }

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

    pub(crate) const fn limit(&self) -> Option<Duration> { self.timeout }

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
            cancel = stop(self.cancellation.as_ref(), self.signals.as_mut(), deadline) => stopped(cancel),
            done = Box::pin(async { work().await }) => done,
        }
    }

    pub(crate) async fn interrupted(&mut self) -> Cancel {
        let deadline = self.budget();
        stop(self.cancellation.as_ref(), self.signals.as_mut(), deadline).await
    }

    pub(crate) async fn cancelled(&self) -> DeploymentError {
        let cancel = stop(self.cancellation.as_ref(), None, self.budget()).await;
        DeploymentError::Ended { command: self.command, cancel }
    }

    fn budget(&self) -> Option<(Duration, Instant)> {
        let stated = self.timeout?;
        let allowance = core::time::Duration::from(stated).saturating_sub(self.before);
        Some((stated, self.began.checked_add(allowance)?))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn stop(token: Option<&CancellationToken>, signals: Option<&mut Signals>, deadline: Option<(Duration, Instant)>) -> Cancel {
    let expired = OptionFuture::from(deadline.map(async |(stated, end)| {
        sleep_until(end).await;
        stated
    }));
    tokio::select! {
        biased;
        Some(()) = OptionFuture::from(token.map(CancellationToken::cancelled)) => Cancel::Requested,
        Some(stated) = expired => Cancel::Timeout(stated),
        Some(received) = OptionFuture::from(signals.map(Signals::received)) => Cancel::Signal(received),
        else => core::future::pending().await,
    }
}

pub(crate) async fn store(backend: &Name, bucket: &ExistingBucket, held: &std::collections::BTreeMap<String, SecretString>) -> Result<Store, DeploymentError> {
    if !bucket.supports_conditional_writes() {
        return Err(StateFailure::Unconditional { bucket: bucket.name().to_owned() }.into());
    }

    let secret = Secret::from(bucket);
    let credentials = secret
        .variables()
        .chain(secret.ancillary_variables())
        .filter_map(|variable| {
            let value = held
                .get(variable.as_ref())
                .filter(|value| !value.expose_secret().is_empty())
                .cloned()
                .or_else(|| std::env::var(variable.as_ref()).ok().filter(|value| !value.is_empty()).map(SecretString::from))?;
            Some((variable.into_owned(), value))
        })
        .collect();
    let accounts = crate::accounts::Accounts::new(&credentials, true);
    let client = accounts.bucket_storage(bucket).await?.s3().clone();
    let name = bucket.name();
    client
        .config()
        .region()
        .filter(|region| !region.as_ref().is_empty())
        .ok_or_else(|| DeploymentError::Unset(NEVec::new(Site::from(Subject::Backend).key("state").refuse(format!("needs `AWS_REGION` for bucket `{name}`, which is not set")))))?;
    Ok(Store::from_client(backend.clone(), name.to_owned(), &client))
}

pub fn processors() -> Result<NonZero<usize>, DeploymentError> { thread::available_parallelism().map_err(|source| DeploymentError::Io { operation: Operation::Count, source }) }

pub(crate) async fn lock(path: PathBuf, access: Access) -> Result<Lock, DeploymentError> {
    let mut delays = ExponentialBuilder::default().without_max_times().build();
    loop {
        let target = path.clone();
        match task::spawn_blocking(move || Lock::try_acquire(&target, access)).await.map_err(io::Error::from)?? {
            Some(held) => return Ok(held),
            None => tokio::time::sleep(delays.next().unwrap_or_default()).await,
        }
    }
}

pub(crate) async fn released<T>(claim: zirbana_state::environment::Claim<'_, Deployed>, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    claim.release_after(result, DeploymentError::cleanup).await
}
