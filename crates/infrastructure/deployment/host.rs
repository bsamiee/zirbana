use core::fmt::Display;
use core::future::pending;
use core::num::NonZero;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::{io, thread};

use futures::future::OptionFuture;
use jiff::{SignedDuration, Timestamp};
use object_store::aws::AmazonS3;
use secrecy::{ExposeSecret, SecretString};
use tokio::signal::unix::{self, SignalKind, signal};
use tokio::sync::{Mutex, OnceCell};
use tokio::task;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;
use zirbana::app::process::{Ready, Signal};
use zirbana::project::Version;
use zirbana::quantities::Duration;
use zirbana_docker::Project;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_placement::resources::Os;
use zirbana_registry::AuthConfig;
use zirbana_state::Holder;

use crate::accounts::credentials::Secret;
use crate::host::paths::{EngineHome, Location};
use crate::state::Claim;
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
    pub(crate) fn registries(&self, stated: Option<&SecretString>) -> AuthConfig { AuthConfig { document: stated.or(self.auth_config.as_ref()).cloned(), ..AuthConfig::user(&self.home) } }

    pub(crate) async fn register(&self, project: &Project) -> Result<Lock, DeploymentError> {
        let home = EngineHome::User(&self.home);
        let guard = Lock::acquire_async(home.path(Location::CheckoutLock { project: &project.name }), Access::Exclusive).await?;
        let folder = home.path(Location::CheckoutFolder { project: &project.name });
        let root = self.root.clone();
        Ok(task::spawn_blocking(move || {
            fs_err::metadata(&root)?.is_dir().ok_or_else(|| io::Error::new(io::ErrorKind::NotADirectory, root.display().to_string()))?;
            crate::ownership::CheckoutDocker::initialize(&folder)?;
            zirbana_filesystem::replace(&folder, 0o644, root.as_os_str().as_encoded_bytes())?;
            Ok::<_, io::Error>(guard)
        })
        .await
        .map_err(io::Error::from)??)
    }

    pub(crate) fn records(&self, project: &Project) -> PathBuf { EngineHome::User(&self.home).path(Location::Checkout { project: &project.name }) }

    pub(crate) fn claimant(&self, command: impl Display) -> Holder {
        Holder {
            user: rustix::process::getuid().as_raw().to_string(),
            host: rustix::system::uname().nodename().to_string_lossy().into_owned(),
            program: concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION")).to_owned(),
            command: command.to_string(),
            started: self.started,
        }
    }
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Run {
    pub parallel: NonZero<usize>,
    command: &'static str,
    cancellation: CancellationToken,
    signals: Option<Arc<Mutex<[unix::Signal; 2]>>>,
    received: Arc<OnceLock<Signal>>,
    began: Instant,
    before: core::time::Duration,
    timeout: Option<Duration>,
}

impl Run {
    #[must_use]
    pub fn new(command: &'static str, started: Timestamp) -> Self {
        let before = Timestamp::now().duration_since(started).max(SignedDuration::ZERO).unsigned_abs();
        Self { parallel: processors(), command, cancellation: CancellationToken::new(), signals: None, received: Arc::default(), began: Instant::now(), before, timeout: None }
    }

    #[must_use]
    pub fn with_cancellation(self, cancellation: CancellationToken) -> Self { Self { cancellation, ..self } }

    #[must_use]
    pub fn with_parallel(&self, limit: Option<NonZero<usize>>) -> Self { Self { parallel: limit.unwrap_or(self.parallel), ..self.clone() } }

    pub fn with_signals(self) -> Result<Self, DeploymentError> {
        let signals = [SignalKind::interrupt(), SignalKind::terminate()].try_map(signal).map_err(|source| DeploymentError::Io { operation: Operation::Signal, source })?;
        Ok(Self { signals: Some(Arc::new(Mutex::new(signals))), ..self })
    }

    #[must_use]
    pub fn within(&self, timeout: Option<Duration>) -> Self { Self { timeout: self.timeout.into_iter().chain(timeout).min(), ..self.clone() } }

    pub(crate) fn deadline(&self) -> Option<Instant> { self.budget().map(|(_, end)| end) }

    pub(crate) fn readiness_deadline(&self, declared: Option<Duration>) -> Instant {
        let now = Instant::now();
        let within = declared.or(self.timeout).unwrap_or_else(Ready::within);
        let readiness = now.checked_add(within.into()).unwrap_or_else(|| now + core::time::Duration::from(Ready::within()));
        self.deadline().map_or(readiness, |end| end.min(readiness))
    }

    pub async fn bounded<T, E>(&self, work: impl AsyncFnOnce() -> Result<T, E>) -> Result<T, E>
    where E: From<DeploymentError> {
        tokio::select! {
            biased;
            cancel = self.interrupted() => Err(self.ended(cancel).into()),
            done = Box::pin(async { work().await }) => done,
        }
    }

    #[must_use]
    pub(crate) fn unlimited(&self) -> Self { Self { timeout: None, ..self.clone() } }

    pub async fn held(&self, work: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        match self.unlimited().bounded(work).await {
            Err(DeploymentError::Ended { .. }) => Ok(()),
            done => done,
        }
    }

    pub(crate) async fn interrupted(&self) -> Cancel {
        tokio::select! {
            biased;
            cancel = self.cancelled() => cancel,
            received = self.signalled() => {
                let received = *self.received.get_or_init(|| received);
                self.cancellation.cancel();
                Cancel::Signal(received)
            }
        }
    }

    pub(crate) async fn cancelled(&self) -> Cancel {
        let expired = OptionFuture::from(self.budget().map(async |(stated, end)| {
            sleep_until(end).await;
            stated
        }));
        tokio::select! {
            biased;
            () = self.cancellation.cancelled() => self.received.get().map_or(Cancel::Requested, |&received| Cancel::Signal(received)),
            Some(stated) = expired => Cancel::Timeout(stated),
        }
    }

    pub(crate) const fn ended(&self, cancel: Cancel) -> DeploymentError { DeploymentError::Ended { command: self.command, cancel } }

    async fn signalled(&self) -> Signal {
        let Some(signals) = &self.signals else { return pending().await };
        let mut signals = signals.lock().await;
        let [interrupted, terminated] = &mut *signals;
        tokio::select! {
            Some(()) = interrupted.recv() => Signal::Int,
            Some(()) = terminated.recv() => Signal::Term,
            else => pending().await,
        }
    }

    fn budget(&self) -> Option<(Duration, Instant)> {
        let stated = self.timeout?;
        let allowance = core::time::Duration::from(stated).saturating_sub(self.before);
        Some((stated, self.began.checked_add(allowance)?))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn store(bucket: &zirbana::provider::Store, held: &std::collections::BTreeMap<String, SecretString>) -> Result<AmazonS3, DeploymentError> {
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
    crate::accounts::Accounts::new(&credentials, true).state_bucket(bucket).await
}

#[must_use]
pub fn processors() -> NonZero<usize> { thread::available_parallelism().unwrap_or(NonZero::<usize>::MIN) }

pub(crate) async fn released<T>(claim: Claim, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> { claim.release_after(result, DeploymentError::cleanup).await }
