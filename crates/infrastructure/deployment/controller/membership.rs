use core::fmt::Display;
use core::future::ready;
use core::ops::ControlFlow;
use core::pin::pin;
use core::time::Duration;
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use bytes::Bytes;
use futures::future::OptionFuture;
use futures::{Stream, StreamExt, stream};
use jiff::Timestamp;
use object_store::{UpdateVersion, path};
use tokio::sync::watch;
use tokio::time::{Interval, MissedTickBehavior, interval, timeout};
use tokio_util::sync::CancellationToken;
use zirbana::project::Document;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::Content;
use zirbana_state::store::{Stored, write_confirmed};
use zirbana_state::{Environment, Scope, StateFailure, Store};

use super::duties::Leader;
use super::installation::{Configuration, Installation};
use super::{Enrollment, Fleet, Heartbeat, Member, Update};
use crate::accounts::Secrets;
use crate::host::{Host, Run};
use crate::{Cancel, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Stop,
    Restart,
}

#[derive(Debug, derive_more::Display)]
#[display("{}", self.current().main.store)]
struct Connection(std::sync::nonpoison::Mutex<Arc<Fleet>>);

impl Connection {
    fn current(&self) -> Arc<Fleet> { Arc::clone(&self.0.lock()) }
}

#[async_trait]
impl Store for Connection {
    async fn read(&self, key: &path::Path) -> object_store::Result<Option<Stored>> { self.current().main.store.read(key).await }

    async fn write(&self, key: &path::Path, at: Option<&UpdateVersion>, bytes: Bytes) -> object_store::Result<Option<UpdateVersion>> { self.current().main.store.write(key, at, bytes).await }

    async fn list(&self, prefix: &path::Path) -> object_store::Result<Vec<path::Path>> { self.current().main.store.list(prefix).await }

    async fn remove(&self, key: &path::Path) -> object_store::Result<()> { self.current().main.store.remove(key).await }
}

pub(super) struct Controller {
    pub(super) configuration: Configuration,
    pub(super) document: Document,
    pub(super) host: Host,
    pub(super) leadership: Environment,
    connection: Arc<Connection>,
    installation: Installation,
    revision: PathBuf,
    credentials: Option<SystemTime>,
}

impl Controller {
    pub(super) fn fleet(&self) -> Arc<Fleet> { self.connection.current() }

    pub(super) fn heartbeat_period(&self) -> Duration { self.leadership.lease / 6 }

    pub(super) fn report<T>(&self, operation: impl Display, result: Result<T, DeploymentError>) -> Option<T> {
        match result {
            Err(DeploymentError::Ended { cancel: Cancel::Requested | Cancel::Signal(_), .. }) => None,
            result => result.inspect_err(|error| tracing::warn!(environment = %self.configuration.environment, %operation, error = %Report::new(error), "controller operation failed")).ok(),
        }
    }

    // --- [MEMBERSHIP]

    async fn serve(&self, run: &Run) -> Result<Exit, DeploymentError> {
        let (enrollments, cancellation) = (watch::Sender::new(None), CancellationToken::new());
        let leading = self.stand_by(run.clone().with_cancellation(cancellation.clone()), changes(&enrollments));
        let mut updating = pin!(changes(&enrollments).filter_map(async |enrollment| self.report("update the engine", self.upgrade(run, &enrollment).await).flatten()));
        let staying = async {
            let ended = tokio::select! {
                biased;
                _ = run.interrupted() => Ok(Exit::Stop),
                ended = self.announce(run, &enrollments) => ended,
                Some(exit) = updating.next() => Ok(exit),
            };
            cancellation.cancel();
            ended
        };
        tokio::join!(staying, leading).0
    }

    async fn announce(&self, run: &Run, enrollments: &watch::Sender<Option<Enrollment>>) -> Result<Exit, DeploymentError> {
        let mut clock = every(self.heartbeat_period());
        loop {
            clock.tick().await;
            match (self.heartbeat(run).await, self.is_superseded().await?) {
                (Ok(None), _) => break Ok(Exit::Stop),
                (Ok(Some(_)), true) => break Ok(Exit::Restart),
                (Ok(enrollment), false) => drop(enrollments.send_replace(enrollment)),
                (Err(error), true) | (Err(error @ DeploymentError::Store(StateFailure::Moved { .. })), false) => break Err(error),
                (missed, false) => drop(self.report("announce this controller", missed)),
            }
        }
    }

    async fn heartbeat(&self, run: &Run) -> Result<Option<Enrollment>, DeploymentError> {
        let within = self.heartbeat_period();
        match timeout(within, self.record_heartbeat()).await {
            Err(_) | Ok(Err(DeploymentError::Store(StateFailure::Store(_) | StateFailure::Key(_)))) => {
                let reconnecting = async {
                    let next = Secrets::fresh(Fleet::open(run, &self.document, &self.configuration.environment, &self.host)).await?;
                    (next.location == self.fleet().location).ok_or_else(|| StateFailure::conflict(&next.main, "is another store than the one this controller is enrolled at"))?;
                    *self.connection.0.lock() = Arc::new(next);
                    self.record_heartbeat().await
                };
                timeout(within, reconnecting).await.map_err(io::Error::from)?
            }
            Ok(recorded) => recorded,
        }
    }

    async fn record_heartbeat(&self) -> Result<Option<Enrollment>, DeploymentError> {
        let fleet = self.fleet();
        let (location, enrollment) = tokio::join!(fleet.main.location(), fleet.read());
        let (location, enrollment) = (location?, enrollment?);
        let Some(member) = self.member(&enrollment).filter(|member| Some(member.location) == location) else { return Ok(None) };
        let store = &*fleet.enrollment.store;
        let key = member.heartbeat(&fleet.enrollment);
        let engine = self.configuration.bundle.engines.get(&member.asset).ok_or_else(|| StateFailure::conflict(&key, "has no installed controller engine for this machine"))?;
        let heartbeat = serde_json::to_vec(&Heartbeat { version: engine.version.clone(), at: Timestamp::now(), started: self.host.started })?.into();
        loop {
            let previous = store.read(&key).await.map_err(StateFailure::from)?;
            let written = write_confirmed(store, &key, previous.as_ref().map(|last| &last.version), &heartbeat).await.map_err(StateFailure::from)?;
            if written.is_some() {
                break Ok(Some(enrollment));
            }
        }
    }

    fn member<'roster>(&self, enrollment: &'roster Enrollment) -> Option<&'roster Member> {
        self.fleet().member(enrollment, &self.configuration.machine).filter(|member| member.id == self.configuration.member)
    }

    async fn is_superseded(&self) -> io::Result<bool> {
        let revision = fs_err::tokio::canonicalize(self.installation.document()).await?;
        Ok(revision != self.revision || modified(self.configuration.credentials.as_deref()).await? != self.credentials)
    }

    // --- [LEADERSHIP]

    async fn stand_by(&self, run: Run, enrollments: impl Stream<Item = Enrollment>) {
        let holder = self.host.claimant(&self.configuration.machine);
        let electing = enrollments.take_until(run.interrupted()).for_each(async |enrollment| {
            let lease = match self.leadership.claim(Scope::everything(), &holder).await {
                Err(StateFailure::Held { .. }) => return,
                claimed => claimed.map_err(DeploymentError::from),
            };
            let Some(lease) = self.report("claim leadership", lease) else { return };
            tracing::info!(environment = %self.configuration.environment, machine = %self.configuration.machine, "controller acquired leadership");
            Leader::new(self, &lease, enrollment.id).work(&run).await;
            match timeout(self.heartbeat_period(), lease.release()).await {
                Ok(Err(StateFailure::Ended { .. })) => (),
                released => {
                    self.report("release leadership", released.map_err(io::Error::from).map_err(DeploymentError::from).and_then(|released| Ok(released?)));
                }
            }
        });
        electing.await;
    }

    // --- [UPDATES]

    async fn upgrade(&self, run: &Run, enrollment: &Enrollment) -> Result<Option<Exit>, DeploymentError> {
        let upgrading = async || {
            let (update, asset) = match self.next_update(enrollment).await? {
                ControlFlow::Continue(Some(next)) => next,
                current => return Ok(current.break_value()),
            };
            let machine = Machine::Local;
            let installing = async {
                let configuration = Configuration { bundle: update.bundle.clone(), ..self.configuration.clone() };
                let place = async |file: &str, path: &Path| {
                    let fleet = self.fleet();
                    let blob = update.blobs.get(file).ok_or_else(|| StateFailure::conflict(&fleet.enrollment, format_args!("has no engine asset `{file}`")))?;
                    let engine = Content::file(fleet.enrollment.open(blob).await?, 0o755);
                    Ok(machine.place([(path, engine)], Privilege::Root).await.map(drop)?)
                };
                let revision = self.installation.stage(&machine, &configuration, asset, place).await?;
                let latest = self.fleet().read().await?;
                match self.next_update(&latest).await? {
                    ControlFlow::Continue(Some((requested, _))) if requested.bundle == update.bundle => {
                        self.installation.activate(&machine, &revision).await?;
                        tracing::info!(machine = %self.configuration.machine, revision = %revision.display(), "activated controller engine");
                        Ok(Some(Exit::Restart))
                    }
                    current => Ok(current.break_value()),
                }
            };
            machine.while_locked(&self.installation.lock, Privilege::Root, installing, DeploymentError::from).await
        };
        run.renewed().within(self.document.timeout).bounded(upgrading).await
    }

    async fn next_update<'roster>(&self, enrollment: &'roster Enrollment) -> Result<ControlFlow<Exit, Option<(&'roster Update, &'roster str)>>, DeploymentError> {
        let Some(member) = self.member(enrollment) else { return Ok(ControlFlow::Break(Exit::Stop)) };
        if self.is_superseded().await? {
            return Ok(ControlFlow::Break(Exit::Restart));
        }
        let requested = enrollment.desired.as_ref().filter(|Update { bundle, .. }| *bundle != self.configuration.bundle && bundle.engines.contains_key(&member.asset));
        Ok(ControlFlow::Continue(requested.map(|update| (update, member.asset.as_str()))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn every(period: Duration) -> Interval {
    let mut clock = interval(period);
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    clock
}

pub(super) fn changes<T: Clone>(latest: &watch::Sender<Option<T>>) -> impl Stream<Item = T> + use<T> {
    let values = stream::unfold(latest.subscribe(), async |mut latest| {
        latest.changed().await.ok()?;
        let value = latest.borrow_and_update().clone();
        Some((value, latest))
    });
    values.filter_map(ready)
}

async fn modified(credentials: Option<&Path>) -> io::Result<Option<SystemTime>> { OptionFuture::from(credentials.map(async |file| fs_err::tokio::metadata(file).await?.modified())).await.transpose() }

pub async fn serve(run: &Run, host: &Host, path: &Path) -> Result<Exit, DeploymentError> {
    let run = run.unlimited();
    let revision = fs_err::tokio::canonicalize(path).await?;
    let configuration = zirbana::decoding::read::<Configuration>(&fs_err::tokio::read(&revision).await?)?;
    let document = Document::decode(&serde_json::to_vec(&configuration.bundle.document)?)?;
    let installation = Installation::new(&document, &configuration.environment);
    let root = configuration.workspace.clone().unwrap_or_else(|| installation.root.clone());
    let host = Host { root: root.clone(), secret_root: Some(root), ..host.clone() };
    let serving = async {
        let credentials = modified(configuration.credentials.as_deref()).await?;
        let fleet = Fleet::open(&run, &document, &configuration.environment, &host).await?;
        let connection = Arc::new(Connection(std::sync::nonpoison::Mutex::new(Arc::new(fleet))));
        let leadership = Environment { store: connection.clone(), ..connection.current().leadership() };
        let controller = Controller { configuration, document, host, leadership, connection, installation, revision, credentials };
        controller.report("remove superseded controller engines", controller.installation.prune().await);
        controller.serve(&run).await
    };
    match Box::pin(serving).await {
        Err(DeploymentError::Store(error @ StateFailure::Moved { .. })) => {
            tracing::warn!(%error, "controller state moved, install the controller for its new store");
            Ok(Exit::Stop)
        }
        ended => ended,
    }
}
