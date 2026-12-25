use core::fmt::Display;
use core::future::{pending, ready};
use core::num::NonZero;
use std::error::Report;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::{io, thread};

use futures::FutureExt;
use futures::future::{BoxFuture, OptionFuture, Shared};
use jiff::{SignedDuration, Timestamp};
use secrecy::SecretString;
use tokio::signal::unix::SignalKind;
use tokio::sync::OnceCell;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;
use zirbana::app::source::RegistryConnection;
use zirbana::project::{Document, Version};
use zirbana::quantities::Duration;
use zirbana_accounts::look_once;
use zirbana_placement::resources::Os;
use zirbana_registry::credentials::InvalidHost;
use zirbana_registry::{AuthConfig, Client, Connection};
use zirbana_service_manager::supervision::Signal;
use zirbana_ssh::ConnectionGroup;
use zirbana_state::Holder;
use zirbana_terminal::process::wait_for_signal;

use crate::state::Claim;
use crate::{Cancel, DeploymentError};

// --- [MODULES] -------------------------------------------------------------------------

pub mod paths;

// --- [VALUES] --------------------------------------------------------------------------

pub const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    target_os = "linux" => Os::Linux,
};

const STOPPING: [SignalKind; 2] = [SignalKind::interrupt(), SignalKind::terminate()];

// --- [TYPES] ---------------------------------------------------------------------------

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

    pub(crate) async fn digest(&self) -> io::Result<&[u8; 32]> { self.digest.get_or_try_init(|| digest(self.path.clone())).await }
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
    pub(crate) fn registry(&self, document: &Document, stated: Option<&SecretString>) -> Result<Client, InvalidHost> {
        let connections = document.registries.iter().map(|(host, connection)| {
            let connection = match connection {
                RegistryConnection::Http => Connection::Http,
                RegistryConnection::Authority(certificate) => Connection::Authority(certificate.to_string()),
            };
            Ok((host.as_ref().parse()?, connection))
        });
        let credentials = AuthConfig { document: stated.or(self.auth_config.as_ref()).cloned(), ..AuthConfig::user(&self.home) };
        Ok(Client::new(credentials).with_connections(connections.collect::<Result<_, _>>()?))
    }

    pub(crate) fn claimant(&self, command: impl Display) -> Holder { claimant(command, self.started) }
}

#[derive(Debug, Clone)]
pub struct Run {
    pub parallel: NonZero<usize>,
    command: &'static str,
    began: Instant,
    timeout: Option<Duration>,
    cancellation: CancellationToken,
    signals: Shared<BoxFuture<'static, Signal>>,
    progress: Option<UnboundedSender<String>>,
    pub(crate) connections: ConnectionGroup,
}

impl Run {
    #[must_use]
    pub fn new(command: &'static str, started: Timestamp) -> Self {
        let (now, elapsed) = (Instant::now(), Timestamp::now().duration_since(started).max(SignedDuration::ZERO).unsigned_abs());
        Self {
            parallel: processors(),
            command,
            began: now.checked_sub(elapsed).unwrap_or(now),
            timeout: None,
            cancellation: CancellationToken::new(),
            signals: pending().boxed().shared(),
            progress: None,
            connections: ConnectionGroup::default(),
        }
    }

    #[must_use]
    pub fn with_cancellation(self, cancellation: CancellationToken) -> Self { Self { cancellation, ..self } }

    #[must_use]
    pub fn with_progress(self, progress: UnboundedSender<String>) -> Self { Self { progress: Some(progress), ..self } }

    #[must_use]
    pub fn with_parallel(&self, limit: Option<NonZero<usize>>) -> Self { Self { parallel: limit.unwrap_or(self.parallel), ..self.clone() } }

    pub fn with_signals(self) -> Result<Self, DeploymentError> {
        let received = wait_for_signal(STOPPING)?.map(|kind| match kind {
            kind if kind == SignalKind::interrupt() => Signal::Int,
            _ => Signal::Term,
        });
        Ok(Self { signals: received.boxed().shared(), ..self })
    }

    #[must_use]
    pub fn within(&self, timeout: Option<Duration>) -> Self { Self { timeout: self.timeout.into_iter().chain(timeout).min(), ..self.clone() } }

    pub(crate) fn deadline(&self) -> Option<Instant> { self.began.checked_add(self.timeout?.into()) }

    pub async fn bounded<T, E>(&self, work: impl AsyncFnOnce() -> Result<T, E>) -> Result<T, E>
    where E: From<DeploymentError> {
        tokio::select! {
            biased;
            cancel = self.interrupted() => Err(self.ended(cancel).into()),
            done = Box::pin(work()) => done,
        }
    }

    pub async fn connected<T>(&self, work: impl AsyncFnOnce(&Self) -> T) -> T {
        let run = Self { connections: ConnectionGroup::default(), ..self.clone() };
        let done = Box::pin(work(&run)).await;
        tokio::select! {
            () = run.connections.disconnect() => (),
            () = run.signalled() => (),
        }
        done
    }

    pub(crate) async fn observing<T>(&self, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> { self.bounded(async || look_once(work()).await).await }

    #[must_use]
    pub(crate) fn renewed(&self) -> Self { Self { began: Instant::now(), ..self.clone() } }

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
            received = self.signals.clone() => Cancel::Signal(received),
            cancel = self.cancelled() => cancel,
        }
    }

    pub(crate) async fn cancelled(&self) -> Cancel {
        let expired = OptionFuture::from(self.timeout.zip(self.deadline()).map(async |(stated, end)| {
            sleep_until(end).await;
            stated
        }));
        tokio::select! {
            biased;
            Some(received) = ready(task::unconstrained(self.signals.clone()).now_or_never()) => Cancel::Signal(received),
            () = self.cancellation.cancelled() => Cancel::Requested,
            Some(stated) = expired => Cancel::Timeout(stated),
        }
    }

    pub(crate) fn advanced(&self, step: impl Display) { self.progress.as_ref().map(|progress| progress.send(step.to_string())); }

    #[must_use]
    pub const fn ended(&self, cancel: Cancel) -> DeploymentError { DeploymentError::Ended { command: self.command, cancel } }

    pub(crate) async fn signalled(&self) {
        match self.signals.peek().map(|_| wait_for_signal(STOPPING)) {
            None => drop(self.signals.clone().await),
            Some(Ok(again)) => drop(again.await),
            Some(Err(_)) => pending().await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn processors() -> NonZero<usize> { thread::available_parallelism().unwrap_or(NonZero::<usize>::MIN) }

pub(crate) async fn digest(file: PathBuf) -> io::Result<[u8; 32]> { task::spawn_blocking(move || zirbana_filesystem::digest(fs_err::File::open(file)?)).await? }

pub(crate) fn claimant(command: impl Display, started: Timestamp) -> Holder {
    Holder {
        user: rustix::process::getuid().as_raw().to_string(),
        host: rustix::system::uname().nodename().to_string_lossy().into_owned(),
        program: concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION")).to_owned(),
        command: command.to_string(),
        started,
    }
}

pub(crate) async fn released<T>(claim: Claim, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    match (result, claim.release().await) {
        (Err(source), Err(unreleased)) => Err(source.cleanup(unreleased)),
        (result, released) => {
            released.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not release the claim. Its addresses are free once this program ends"));
            result
        }
    }
}
