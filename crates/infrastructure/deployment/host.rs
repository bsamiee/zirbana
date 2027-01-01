use core::fmt::{self, Display};
use core::future::pending;
use core::num::NonZero;
use core::pin::{Pin, pin};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use futures::future::{BoxFuture, OptionFuture, Shared};
use futures::stream::FuturesUnordered;
use futures::{FutureExt, Stream, StreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use tokio::signal::unix::SignalKind;
use tokio::task;
use tokio::time::{Instant, sleep, sleep_until};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::resource::Request;
use zirbana::resource::postgres::Postgres;
use zirbana_accounts::{Cache, Identity};
use zirbana_postgres::{PostgresError, schema};
use zirbana_service_manager::supervision::Signal;
use zirbana_ssh::Pool;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Blob, Holder};
use zirbana_terminal::signals::Signals;

use self::engine::Engine;
use self::progress::Progress;
use crate::{Cancel, DeploymentError, Ended};

// --- [MODULES] -------------------------------------------------------------------------

pub mod docker;
pub(crate) mod duty;
pub mod engine;
pub mod ownership;
pub mod paths;
pub mod progress;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug, Serialize, Deserialize)]
pub struct Sql(#[debug(skip)] BTreeMap<PathBuf, Result<Arc<BTreeMap<PathBuf, Vec<u8>>>, String>>);

impl Sql {
    pub(crate) async fn capture<'app>(host: &Host, apps: impl IntoIterator<Item = &'app App>, include: impl Fn(&Postgres) -> bool) -> Self {
        let folders = apps
            .into_iter()
            .flat_map(|app| app.resources.values().filter_map(Request::try_as_postgres_ref).map(move |database| (app, database)))
            .filter(|(_, database)| include(database))
            .flat_map(|(app, database)| {
                let schema = app.structure(database).map(|source| source.folder);
                let queries = database.queries.as_ref().and_then(|folder| app.source.folder().map(|base| base.join(folder)));
                schema.into_iter().chain(queries).chain(app.sanitizer(database)).map(|folder| folder.to_path_buf())
            })
            .collect::<BTreeSet<_>>();
        let reading = stream::iter(folders).map(async |folder| {
            let files = host.read_sql(&folder).await.map_err(|error| Report::new(error).to_string());
            (folder, files)
        });
        Self(reading.buffer_unordered(processors().get()).collect().await)
    }
}

#[derive(derive_more::Debug, Clone, Default)]
pub enum DefinitionSource {
    #[default]
    Project,
    #[debug("Document")]
    Document(Arc<[u8]>),
}

#[derive(Debug, Clone)]
pub struct Host {
    pub root: PathBuf,
    pub definition: DefinitionSource = DefinitionSource::Project,
    pub home: PathBuf,
    pub path: OsString,
    pub engine: Engine,
    pub workspace: Option<PathBuf> = None,
    pub sql: Option<Arc<Sql>> = None,
    pub retained: Option<Blob> = None,
}

impl Host {
    pub fn new(root: PathBuf, home: PathBuf, engine: Engine) -> Self { Self { root, home, path: engine.search_path(), engine, .. } }

    pub(crate) fn workspace(&self) -> &Path { self.workspace.as_deref().unwrap_or(&self.root) }

    pub(crate) fn staged(&self, root: PathBuf) -> Self { Self { root, workspace: Some(self.workspace().to_owned()), sql: None, retained: None, ..self.clone() } }

    pub(crate) async fn read_sql(&self, folder: &Path) -> Result<Arc<BTreeMap<PathBuf, Vec<u8>>>, PostgresError> {
        let Some(sql) = &self.sql else { return schema::read(&self.root.join(folder)).await.map(Arc::new) };
        let files = sql.0.get(folder).cloned().unwrap_or_else(|| Err("the run did not capture this SQL folder".to_owned()));
        files.map_err(|reason| PostgresError::Refused { subject: folder.display().to_string(), reason })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Server {
    pub(crate) project: String,
    pub(crate) machine: Name,
    pub(crate) supplied: Option<Identity>,
    pub(crate) login: Fingerprint,
}

#[derive(Debug, Clone)]
pub(crate) struct Attempt {
    pub release: Uuid,
    pub lost: Vec<Uuid>,
}

#[derive(Clone)]
pub struct Run {
    pub parallel: NonZero<usize>,
    pub mut(self) started: Timestamp,
    pub mut(self) timeout: Option<Duration>,
    pub mut(self) cancellation: CancellationToken,
    pub mut(self) directory: Option<PathBuf>,
    pub(crate) mut(self) attempt: Option<Attempt>,
    pub(crate) mut(self) waits: bool,
    command: &'static str,
    began: Instant,
    signals: Shared<BoxFuture<'static, Signal>>,
    progress: Arc<dyn Fn(Progress) + Send + Sync>,
    terminal: Option<Arc<dyn Fn() -> Box<dyn Send> + Send + Sync>>,
    pub(crate) reads: Cache,
    pub(crate) connections: Pool<Server>,
    pub(crate) cleanups: TaskTracker,
}

impl Run {
    const STOPPING: [SignalKind; 2] = [SignalKind::interrupt(), SignalKind::terminate()];

    pub fn new(command: &'static str) -> Self {
        Self {
            parallel: processors(),
            started: Timestamp::now(),
            timeout: None,
            cancellation: CancellationToken::new(),
            directory: None,
            attempt: None,
            waits: true,
            command,
            began: Instant::now(),
            signals: pending().boxed().shared(),
            progress: Arc::new(|event| event.trace()),
            terminal: None,
            reads: Cache::default(),
            connections: Pool::default(),
            cleanups: TaskTracker::new(),
        }
    }

    pub fn since(self, started: Timestamp) -> Self {
        let (now, elapsed) = (Instant::now(), Timestamp::now().duration_since(started).max(SignedDuration::ZERO).unsigned_abs());
        Self { started, began: now.checked_sub(elapsed).unwrap_or(now), ..self }
    }

    pub fn with_cancellation(self, cancellation: CancellationToken) -> Self { Self { cancellation, ..self } }
    pub fn with_directory(self, directory: Option<PathBuf>) -> Self { Self { directory, ..self } }
    pub fn with_progress(self, progress: impl Fn(Progress) + Send + Sync + 'static) -> Self { Self { progress: Arc::new(progress), ..self } }
    pub fn within(&self, timeout: Option<Duration>) -> Self { Self { timeout: self.timeout.into_iter().chain(timeout).min(), ..self.clone() } }

    pub fn with_signals(self) -> Result<Self, DeploymentError> {
        let received = Signals::listen(Self::STOPPING)?.map(|kind| match kind {
            kind if kind == SignalKind::interrupt() => Signal::Int,
            _ => Signal::Term,
        });
        Ok(Self { signals: received.boxed().shared(), ..self })
    }

    pub(crate) fn with_attempt(self, attempt: Option<Attempt>) -> Self { Self { attempt, ..self } }
    pub(crate) fn with_parallel(&self, limit: Option<NonZero<usize>>) -> Self { Self { parallel: limit.unwrap_or(self.parallel), ..self.clone() } }
    pub(crate) fn over(&self, connections: &Pool<Server>) -> Self { Self { connections: connections.clone(), ..self.clone() } }
    pub(crate) fn extended(&self, by: core::time::Duration) -> Self { Self { began: self.began + by, ..self.clone() } }
    pub(crate) fn renewed(&self) -> Self { Self { began: Instant::now(), reads: Cache::default(), ..self.clone() } }
    pub(crate) fn unlimited(&self) -> Self { Self { timeout: None, ..self.clone() } }
    pub(crate) fn without_waiting(self) -> Self { Self { waits: false, ..self } }

    pub(crate) fn watched(&self, watch: impl Fn(&Progress) + Send + Sync + 'static) -> Self {
        let earlier = self.progress.clone();
        self.clone().with_progress(move |event| {
            watch(&event);
            earlier(event);
        })
    }

    pub(crate) fn claimant(&self, command: impl Display) -> Holder {
        Holder {
            user: rustix::process::getuid().as_raw().to_string(),
            host: rustix::system::uname().nodename().to_string_lossy().into_owned(),
            program: concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION")).to_owned(),
            command: command.to_string(),
            started: self.started,
        }
    }

    pub(crate) fn deadline(&self) -> Option<Instant> { self.began.checked_add(self.timeout?.into()) }
    pub(crate) fn cancelled(&self) -> impl Future<Output = Cancel> { self.cancellation.cancelled().map(|()| Cancel::Requested) }
    pub(crate) fn is_interrupted(&self) -> bool { self.interrupted().now_or_never().is_some() }

    pub fn progressed(&self, event: Progress) { (self.progress)(event); }
    pub fn ended(&self, cancel: Cancel) -> DeploymentError { Ended { command: self.command, cancel }.into() }

    pub async fn bounded<T, E>(&self, work: impl AsyncFnOnce() -> Result<T, E>) -> Result<T, E>
    where E: From<DeploymentError> {
        tokio::select! {
            biased;
            cancel = self.interrupted() => Err(self.ended(cancel).into()),
            done = boxed(move || work()) => done,
        }
    }

    pub async fn connected<T>(&self, work: impl AsyncFnOnce(&Self) -> T) -> T {
        let run = Self { reads: Cache::default(), connections: Pool::default(), cleanups: TaskTracker::new(), ..self.clone() };
        let leaving = async {
            run.cleanups.close();
            run.cleanups.wait().await;
            run.connections.disconnect().await;
        };
        run.settling(boxed(|| work(&run)), leaving).await
    }

    pub async fn serve(&self, work: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> { DeploymentError::interrupted(self.unlimited().bounded(work).await).map(drop) }

    pub(crate) async fn pause(&self, time: core::time::Duration) -> Result<(), DeploymentError> {
        let sleeping = async || {
            sleep(time).await;
            Ok(())
        };
        self.bounded(sleeping).await
    }

    pub(crate) async fn settling<T>(&self, work: impl Future<Output = T>, cleanup: impl Future<Output = ()>) -> T {
        let done = work.await;
        tokio::select! {
            () = cleanup => (),
            () = self.signalled() => (),
        }
        done
    }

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

    pub(crate) async fn signalled(&self) {
        match self.signals.peek().map(|_| Signals::listen(Self::STOPPING)) {
            None => drop(self.signals.clone().await),
            Some(Ok(again)) => drop(again.await),
            Some(Err(_)) => pending().await,
        }
    }
}

impl fmt::Debug for Run {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Run").field("command", &self.command).finish_non_exhaustive() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn processors() -> NonZero<usize> { thread::available_parallelism().unwrap_or(NonZero::<usize>::MIN) }

pub(crate) fn boxed<F: Future>(making: impl FnOnce() -> F) -> Pin<Box<F>> { Box::pin(making()) }

pub(crate) async fn each<Subject, Answer>(subjects: impl IntoIterator<Item = Subject>, bound: NonZero<usize>, read: impl AsyncFn(Subject) -> Answer) -> Vec<Answer> {
    stream::iter(subjects).map(|subject| read(subject)).buffered(bound.get()).collect().await
}

pub(crate) async fn first_success<Subject, Answer>(
    subjects: impl IntoIterator<Item = Subject>,
    attempt: impl AsyncFn(Subject) -> Result<Answer, DeploymentError>,
) -> Result<Option<Answer>, DeploymentError> {
    let mut failures = Vec::new();
    for subject in subjects {
        match attempt(subject).await {
            Ok(answer) => return Ok(Some(answer)),
            Err(failure) => failures.push(failure),
        }
    }
    DeploymentError::all(failures).map(|()| None)
}

pub(crate) async fn take_turns<Subject: Clone + Ord, Turn: Future<Output = Result<(), DeploymentError>>>(
    looks: impl Stream<Item = Result<Vec<(Subject, Turn)>, DeploymentError>>,
) -> Result<(), DeploymentError> {
    let (mut looks, mut working) = (pin!(looks), FuturesUnordered::new());
    let (mut underway, mut failures) = (BTreeSet::new(), BTreeMap::<Option<Subject>, DeploymentError>::new());
    loop {
        let (subject, ended) = tokio::select! {
            Some(looked) = looks.next() => (None, looked.map(|due| {
                let has_failed = |subject: &Subject| failures.get(&Some(subject.clone())).is_some_and(|failure| !failure.is_postponed());
                let goes_on = underway.iter().any(|subject| !has_failed(subject));
                let beginning = due.into_iter().filter(|(subject, _)| (goes_on || !has_failed(subject)) && underway.insert(subject.clone()));
                working.extend(beginning.map(async |(subject, turn)| (subject, turn.await)));
            })),
            Some((subject, ended)) = working.next() => {
                underway.remove(&subject);
                (Some(subject), ended)
            }
            else => return DeploymentError::all(failures.into_values()),
        };
        failures.remove(&subject);
        failures.extend(ended.err().map(|failure| (subject, failure)));
        if working.is_empty() {
            return DeploymentError::all(failures.into_values());
        }
    }
}
