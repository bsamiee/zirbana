use core::fmt::Display;
use core::future::pending;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsString;
use std::io::Seek;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::{io, thread};

use futures::future::{BoxFuture, OptionFuture, Shared};
use futures::{FutureExt, StreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use tokio::signal::unix::SignalKind;
use tokio::task;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::project::Version;
use zirbana::quantities::Duration;
use zirbana::resource::Request;
use zirbana::resource::postgres::Postgres;
use zirbana_accounts::look_once;
use zirbana_placement::resources::Os;
use zirbana_postgres::{PostgresError, schema};
use zirbana_service_manager::supervision::Signal;
use zirbana_ssh::ConnectionGroup;
use zirbana_state::Holder;
use zirbana_terminal::process::wait_for_signal;

use crate::accounts::Secrets;
use crate::requests::{Phase, Progress};
use crate::runs::source::Source;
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
    executable: Arc<fs_err::File>,
    digest: Arc<OnceLock<[u8; 32]>>,
}

impl Engine {
    pub fn read(path: PathBuf) -> io::Result<Self> {
        let executable = Arc::new(fs_err::File::open(&path)?);
        let file = executable.metadata()?;
        let version = match Version::VERSION {
            source @ "0.0.0" => format!("{source}+{:x}.{:x}.{:x}", file.ino(), file.mtime(), file.mtime_nsec()),
            released => released.to_owned(),
        };
        Ok(Self { path, version, executable, digest: Arc::default() })
    }

    pub(crate) async fn digest(&self) -> io::Result<[u8; 32]> {
        if let Some(&digest) = self.digest.get() {
            return Ok(digest);
        }
        let (file, digest) = (Arc::clone(&self.executable), Arc::clone(&self.digest));
        task::spawn_blocking(move || {
            digest
                .get_or_try_init(|| {
                    let mut source = &*file;
                    source.rewind()?;
                    zirbana_filesystem::digest(source)
                })
                .copied()
        })
        .await?
    }

    pub(crate) async fn release_identity(&self) -> io::Result<String> {
        let version = Version::VERSION;
        let separator = if version.contains('+') { '.' } else { '+' };
        match option_env!("ENGINE_BUILD_REVISION") {
            Some(revision) => Ok(format!("{version}{separator}rev.{revision}")),
            None => Ok(format!("{version}{separator}{}", hex::encode(self.digest().await?))),
        }
    }
}

#[derive(derive_more::Debug, Serialize, Deserialize)]
pub struct Sql(#[debug(skip)] BTreeMap<PathBuf, Result<Arc<BTreeMap<PathBuf, Vec<u8>>>, String>>);

impl Sql {
    pub(crate) async fn capture<'app>(host: &Host, apps: impl IntoIterator<Item = &'app App>, include: impl Fn(&Postgres) -> bool) -> Self {
        let databases = apps.into_iter().flat_map(|app| {
            app.resources.values().filter_map(move |request| match request {
                Request::Postgres(database) => Some((app, database)),
                _ => None,
            })
        });
        let folders = databases
            .filter(|(_, database)| include(database))
            .flat_map(|(app, database)| {
                let schema = app.structure(database).map(|source| source.folder);
                let queries = database.queries.as_ref().and_then(|folder| app.source.folder().map(|base| base.join(folder)));
                schema.into_iter().chain(queries).map(|folder| folder.to_path_buf())
            })
            .collect::<BTreeSet<_>>();
        let reading = stream::iter(folders).map(async |folder| {
            let files = host.read_sql(&folder).await.map_err(|error| Report::new(error).to_string());
            (folder, files)
        });
        Self(reading.buffered(processors().get()).collect().await)
    }
}

#[derive(Debug, Clone)]
pub struct Host {
    pub root: PathBuf,
    pub secret_root: Option<PathBuf>,
    pub sql: Option<Arc<Sql>>,
    pub home: PathBuf,
    pub path: OsString,
    pub engine: Engine,
    pub started: Timestamp,
}

impl Host {
    pub(crate) fn staged(&self, root: PathBuf) -> Self { Self { root, secret_root: Some(self.secret_root.as_ref().unwrap_or(&self.root).clone()), sql: None, ..self.clone() } }

    pub(crate) async fn read_sql(&self, folder: &Path) -> Result<Arc<BTreeMap<PathBuf, Vec<u8>>>, PostgresError> {
        let Some(sql) = &self.sql else { return schema::read(&self.root.join(folder)).await.map(Arc::new) };
        let files = sql.0.get(folder).cloned().unwrap_or_else(|| Err("the run did not capture this SQL folder".to_owned()));
        files.map_err(|reason| PostgresError::Refused { subject: folder.display().to_string(), reason })
    }

    pub(crate) fn claimant(&self, command: impl Display) -> Holder { claimant(command, self.started) }
}

#[derive(derive_more::Debug, Clone)]
pub struct Run {
    pub parallel: NonZero<usize>,
    command: &'static str,
    began: Instant,
    timeout: Option<Duration>,
    cancellation: CancellationToken,
    pub(crate) retained_source: Option<Source>,
    signals: Shared<BoxFuture<'static, Signal>>,
    #[debug(skip)]
    progress: Option<Arc<dyn Fn(Progress) + Send + Sync>>,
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
            retained_source: None,
            signals: pending().boxed().shared(),
            progress: None,
            connections: ConnectionGroup::default(),
        }
    }

    #[must_use]
    pub fn with_cancellation(self, cancellation: CancellationToken) -> Self { Self { cancellation, ..self } }

    #[must_use]
    pub fn with_progress(self, progress: impl Fn(Progress) + Send + Sync + 'static) -> Self { Self { progress: Some(Arc::new(progress)), ..self } }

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

    pub(crate) const fn time_limit(&self) -> Option<Duration> { self.timeout }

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
        let done = Secrets::fresh(Box::pin(work(&run))).await;
        tokio::select! {
            () = run.connections.disconnect() => (),
            () = run.signalled() => (),
        }
        done
    }

    pub(crate) async fn observing<T>(&self, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.bounded(async || Secrets::during(look_once(work())).await).await
    }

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

    pub(crate) fn cancelled(&self) -> impl Future<Output = Cancel> { self.cancellation.cancelled().map(|()| Cancel::Requested) }

    pub(crate) async fn interrupted(&self) -> Cancel {
        let expired = OptionFuture::from(self.timeout.zip(self.deadline()).map(async |(stated, end)| {
            sleep_until(end).await;
            stated
        }));
        tokio::select! {
            biased;
            received = task::unconstrained(self.signals.clone()) => Cancel::Signal(received),
            cancel = self.cancelled() => cancel,
            Some(stated) = expired => Cancel::Timeout(stated),
        }
    }

    pub fn progressed(&self, event: Progress) {
        match (&self.progress, &event) {
            (Some(progress), _) => progress(event),
            (None, Progress::Change { phase: Phase::Failed { .. }, .. }) => tracing::warn!(%event),
            (None, _) => tracing::info!(%event),
        }
    }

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
