use core::{cell::Cell, future::ready, time::Duration};
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{FutureExt, StreamExt, future::OptionFuture, stream::FuturesUnordered};
use jiff::Timestamp;
use object_store::{UpdateVersion, path};
use tokio::sync::Mutex;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval, sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::project::Document;
use zirbana::reference::Address;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_state::store::{Stored, write_confirmed};
use zirbana_state::{Claim, Environment, Scope, StateFailure, Store};

use super::installation::{Configuration, Installation};
use super::{Enrollment, Fleet, Heartbeat, Member};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::host::{Host, Run};
use crate::state::Snapshot;
use crate::{runs, upkeep};

// --- [VALUES] --------------------------------------------------------------------------

const POLL: Duration = Duration::from_secs(1);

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

#[derive(Default)]
struct Review(Cell<Option<(Uuid, Instant)>>);

impl Review {
    fn record(&self, revision: Uuid, result: Result<bool, DeploymentError>) -> Result<(), DeploymentError> {
        self.0.set(result.as_ref().is_ok_and(|healthy| *healthy).then(|| (revision, Instant::now())));
        result.map(drop)
    }

    fn fresh(&self, revision: Uuid, period: Duration) -> bool {
        let horizon = period.saturating_mul(2);
        self.0.get().is_some_and(|(release, at)| release == revision && at.elapsed() <= horizon)
    }
}

enum Cadence<'review> {
    Every(Duration),
    Review(&'review Review),
}

struct Controller {
    connection: Arc<Connection>,
    leadership: Environment,
    credentials: Option<SystemTime>,
    installed: Installation,
    configuration: Configuration,
    revision: PathBuf,
    document: Document,
    host: Host,
}

impl Controller {
    fn heartbeat_period(&self) -> Duration { self.leadership.lease / 6 }

    // --- [MEMBERSHIP]

    fn member<'roster>(&self, enrollment: &'roster Enrollment) -> Option<&'roster Member> {
        enrollment.machines.get(&self.configuration.machine).filter(|member| member.id == self.configuration.member && self.connection.current().installed(member))
    }

    async fn heartbeat(&self, run: &Run, lease: Option<&Claim<String, ()>>) -> Result<Option<Enrollment>, DeploymentError> {
        let within = self.heartbeat_period();
        let poll = async || {
            OptionFuture::from(lease.map(Claim::require_current)).await.transpose()?;
            self.announce().await
        };
        match timeout(within, poll()).await {
            Err(_) | Ok(Err(DeploymentError::Store(StateFailure::Store(_) | StateFailure::Key(_)))) => {
                let reconnect = async {
                    let next = Secrets::fresh(Fleet::open(run, &self.document, &self.configuration.environment, &self.host)).await?;
                    (next.location == self.connection.current().location).ok_or_else(|| StateFailure::conflict(&next.main, "changed stores during controller leadership"))?;
                    *self.connection.0.lock() = Arc::new(next);
                    poll().await
                };
                timeout(within, reconnect).await.map_err(io::Error::from)?
            }
            Ok(answer) => answer,
        }
    }

    async fn announce(&self) -> Result<Option<Enrollment>, DeploymentError> {
        let fleet = self.connection.current();
        let (location, enrollment) = tokio::join!(fleet.main.location(), fleet.read());
        let (location, enrollment) = (location?, enrollment?);
        let enrolled = self.member(&enrollment).filter(|member| Some(member.location) == location);
        let reporting = enrolled.map(async |member| {
            let store = &*fleet.enrollment.store;
            let key = member.heartbeat(&fleet.enrollment);
            let previous = store.read(&key).await.map_err(StateFailure::from)?;
            let release = self.configuration.releases.get(&member.asset).ok_or_else(|| StateFailure::conflict(&key, "has no installed controller engine for this machine"))?;
            let beat = Heartbeat { version: release.version.clone(), at: Timestamp::now(), started: self.host.started };
            let written = write_confirmed(store, &key, previous.as_ref().map(|last| &last.version), &serde_json::to_vec(&beat)?.into()).await.map_err(StateFailure::from)?;
            written.ok_or_else(|| DeploymentError::from(StateFailure::conflict(&key, "another controller reported this installation")))
        });
        Ok(OptionFuture::from(reporting).await.transpose()?.map(|_| enrollment))
    }

    async fn watch(&self, run: &Run, lease: &Claim<String, ()>, pending: &Cell<Option<Enrollment>>, report: &Cell<Option<(Uuid, Timestamp)>>) -> Result<Exit, DeploymentError> {
        let mut cadence = cadence(self.heartbeat_period());
        cadence.reset();
        loop {
            cadence.tick().await;
            let through = Timestamp::now();
            let Some(roster) = self.heartbeat(run, Some(lease)).await? else { break Ok(Exit::Stop) };
            report.set(Some((roster.id, through)));
            pending.set(Some(roster));
        }
    }

    // --- [UPGRADES]

    async fn upgrade(&self, enrollment: &Enrollment) -> Result<Option<Exit>, DeploymentError> {
        let configuration = &self.configuration;
        if fs_err::tokio::canonicalize(self.installed.document()).await? != self.revision || credentials(configuration).await? != self.credentials {
            return Ok(Some(Exit::Restart));
        }
        let candidate = enrollment
            .desired
            .as_ref()
            .zip(self.member(enrollment))
            .filter(|(pending, member)| pending.releases.contains_key(&member.asset) && (pending.releases != configuration.releases || pending.document != configuration.document));
        let upgrade = candidate.map(async |(update, member)| {
            let machine = Machine::Local;
            let installing = async {
                let next = Configuration { releases: update.releases.clone(), document: update.document.clone(), ..configuration.clone() };
                let placing = async |file: &str, path: &Path| {
                    let fleet = self.connection.current();
                    let artifact = update.releases.get(file).ok_or_else(|| StateFailure::conflict(&fleet.enrollment, format_args!("has no engine asset `{file}`")))?;
                    artifact.place(&fleet.enrollment, path).await
                };
                let staged = self.installed.stage(&machine, &next, &member.asset, placing).await?;
                let now = self.connection.current().read().await?;
                let current = fs_err::tokio::canonicalize(self.installed.document()).await?;
                match (self.member(&now), now.desired.as_ref()) {
                    (None, _) => Ok(Some(Exit::Stop)),
                    _ if current != self.revision => Ok(Some(Exit::Restart)),
                    (Some(_), Some(desired)) if desired == update => {
                        self.installed.activate(&machine, &staged).await?;
                        tracing::info!(machine = %configuration.machine, version = %update.version, "activated controller engine");
                        Ok(Some(Exit::Restart))
                    }
                    (Some(_), _) => Ok(None),
                }
            };
            machine.while_locked(&self.installed.lock, Privilege::Root, installing, DeploymentError::from).await
        });
        Ok(OptionFuture::from(upgrade).await.transpose()?.flatten())
    }

    // --- [DUTIES]

    async fn available(&self, run: &Run, main: &Environment) -> Result<bool, DeploymentError> {
        let scope = Scope::default().reading([crate::state::environment()]);
        let holder = self.host.claimant("resume controller work");
        let claim = match run.bounded(async || main.claim::<Address, Snapshot>(scope, &holder).await.map_err(DeploymentError::from)).await {
            Err(DeploymentError::Store(StateFailure::Held { .. })) => return Ok(false),
            acquired => acquired?,
        };
        let available = upkeep::unavailable(&Snapshot::from(claim.found())).is_none();
        claim.release().await?;
        Ok(available)
    }

    async fn dispatch(&self, lifetime: &Run, pending: &Cell<Option<Enrollment>>, changes: &Mutex<()>) -> Result<Exit, DeploymentError> {
        let environment = &self.configuration.environment;
        loop {
            let current = lifetime.renewed();
            if let Some(roster) = pending.take()
                && let Some(exit) = self.advance(&current, &roster).await
            {
                break Ok(exit);
            }
            let invoking = Host { started: Timestamp::now(), ..self.host.clone() };
            let handled = current
                .connected(async |run| {
                    let _change = tokio::select! {
                        biased;
                        _ = run.interrupted() => return Ok(None),
                        held = changes.lock() => held,
                    };
                    let fleet = self.connection.current();
                    Box::pin(runs::drive_pending(run, &self.document, environment, &fleet.main, &invoking, async || self.available(run, &fleet.main).await)).await
                })
                .await;
            match self.report("dispatch a deployment run", handled).flatten() {
                Some(_) => (),
                None => tokio::select! {
                    _ = lifetime.interrupted() => break Ok(Exit::Stop),
                    () = sleep(POLL) => (),
                },
            }
        }
    }

    async fn periodic(
        &self,
        lifetime: &Run,
        cache: &Mutex<Option<Arc<runs::Deployed>>>,
        changes: Option<&Mutex<()>>,
        schedule: Cadence<'_>,
        description: &'static str,
        duty: impl AsyncFn(&Run, &runs::Deployed, &Host) -> Result<(), DeploymentError>,
    ) -> Result<Exit, DeploymentError> {
        let (period, review) = match schedule {
            Cadence::Every(period) => (period, None),
            Cadence::Review(review) => (self.leadership.lease, Some(review)),
        };
        let mut cadence = cadence(period);
        loop {
            let _change = tokio::select! {
                biased;
                _ = lifetime.interrupted() => break Ok(Exit::Stop),
                held = async {
                    cadence.tick().await;
                    OptionFuture::from(changes.map(Mutex::lock)).await
                } => held,
            };
            let current = lifetime.renewed();
            let performed = current
                .connected(async |run| {
                    let environment = &self.configuration.environment;
                    let selected = run
                        .bounded(async || {
                            let mut cache = cache.lock().await;
                            runs::deployment(&self.document, environment, &self.connection.current().main, &self.host, &mut cache).await
                        })
                        .await;
                    let Ok(Some(deployed)) = selected else {
                        review.into_iter().for_each(|review| review.0.set(None));
                        return selected.map(drop);
                    };
                    let host = Host { started: Timestamp::now(), ..deployed.host.clone() };
                    duty(&run.within(deployed.document.timeout), &deployed, &host).await
                })
                .await;
            self.report(description, performed);
        }
    }

    // --- [LEADERSHIP]

    async fn active(&self, lifetime: &Run, lease: Claim<String, ()>) -> Result<Exit, DeploymentError> {
        let result = self.lead(lifetime, &lease).await;
        match timeout(self.heartbeat_period(), lease.release()).await {
            Ok(Err(StateFailure::Ended { .. })) => result,
            Ok(other) => DeploymentError::cleaned(result, other.map_err(Into::into)),
            Err(elapsed) => DeploymentError::cleaned(result, Err(io::Error::from(elapsed).into())),
        }
    }

    async fn lead(&self, lifetime: &Run, lease: &Claim<String, ()>) -> Result<Exit, DeploymentError> {
        let acquired = Timestamp::now();
        let membership = tokio::select! {
            biased;
            _ = lifetime.interrupted() => return Ok(Exit::Stop),
            roster = self.heartbeat(lifetime, Some(lease)) => roster?,
        };
        let Some(roster) = membership else { return Ok(Exit::Stop) };
        tracing::info!(environment = %self.configuration.environment, machine = %self.configuration.machine, "controller acquired leadership");
        let cancellation = CancellationToken::new();
        let worker = lifetime.clone().with_cancellation(cancellation.clone());
        let cache = Mutex::new(None);
        let report = Cell::new(Some((roster.id, acquired)));
        let pending = Cell::new(Some(roster));
        let changes = Mutex::new(());
        let (queues, backups, drift) = (Review::default(), Review::default(), Review::default());
        let environment = &self.configuration.environment;
        let period = self.leadership.lease;
        let commands = async |run: &Run, deployed: &runs::Deployed, host: &Host| crate::workloads::tick(run, &deployed.document, environment, host).await;
        let maintain = async |run: &Run, deployed: &runs::Deployed, host: &Host| upkeep::tick(run, &deployed.document, environment, host).await;
        let dead_letters = async |run: &Run, deployed: &runs::Deployed, host: &Host| {
            queues.record(deployed.revision, crate::monitoring::dead_letters(run, &deployed.document, environment, host).await.map(|()| true))
        };
        let archives =
            async |run: &Run, deployed: &runs::Deployed, host: &Host| backups.record(deployed.revision, crate::monitoring::archives(run, &deployed.document, environment, host).await.map(|()| true));
        let reconcile = async |run: &Run, deployed: &runs::Deployed, host: &Host| {
            let available = self.available(run, &self.connection.current().main).await;
            let Ok(true) = available else { return drift.record(deployed.revision, available) };
            let observed = crate::drift::tick(run, &deployed.document, environment, host).await;
            drift.record(deployed.revision, observed).map_err(|error| error.during("observe drift"))?;
            crate::rollback::reconcile(run, &deployed.document, environment, host, deployed.revision).await
        };
        let health = async |run: &Run, deployed: &runs::Deployed, host: &Host| {
            let Some((enrollment, through)) = report.take() else { return Ok(()) };
            let healthy = [&queues, &backups, &drift].into_iter().all(|review| review.fresh(deployed.revision, period));
            crate::monitoring::controller(run, &deployed.document, environment, host, enrollment, through, healthy).await
        };
        let mut duties = FuturesUnordered::from_iter([
            self.dispatch(&worker, &pending, &changes).boxed_local(),
            self.periodic(&worker, &cache, None, Cadence::Every(POLL), "run due commands", commands).boxed_local(),
            self.periodic(&worker, &cache, None, Cadence::Every(self.heartbeat_period()), "report monitoring health", health).boxed_local(),
            self.periodic(&worker, &cache, None, Cadence::Review(&queues), "evaluate queue alerts", dead_letters).boxed_local(),
            self.periodic(&worker, &cache, None, Cadence::Review(&backups), "evaluate backup alerts", archives).boxed_local(),
            self.periodic(&worker, &cache, Some(&changes), Cadence::Every(period), "maintain machines", maintain).boxed_local(),
            self.periodic(&worker, &cache, Some(&changes), Cadence::Review(&drift), "repair the last release", reconcile).boxed_local(),
        ]);
        let stop = cancellation.drop_guard();
        let result = tokio::select! {
            biased;
            _ = lifetime.interrupted() => Ok(Exit::Stop),
            stopped = self.watch(lifetime, lease, &pending, &report) => stopped,
            Some(stopped) = duties.next() => stopped,
        };
        drop(stop);
        let draining = duties.for_each(|outcome| {
            self.report("finish controller work", outcome);
            ready(())
        });
        self.report("drain controller work", timeout(period / 3, draining).await.map_err(io::Error::from).map_err(DeploymentError::from));
        result
    }

    async fn serve(&self, run: &Run) -> Result<Exit, DeploymentError> {
        let leader = self.host.claimant(&self.configuration.machine);
        let mut cadence = cadence(self.heartbeat_period());
        loop {
            let waiting = run
                .bounded(async || {
                    cadence.tick().await;
                    self.heartbeat(run, None).await
                })
                .await;
            let enrollment = match waiting {
                Err(DeploymentError::Ended { .. }) | Ok(None) => break Ok(Exit::Stop),
                Ok(Some(roster)) => roster,
                Err(error) => break Err(error),
            };
            if let Some(exit) = self.advance(&run.renewed(), &enrollment).await {
                break Ok(exit);
            }
            match self.leadership.claim::<String, ()>(Scope::everything(), &leader).await {
                Ok(lease) => match self.active(run, lease).await {
                    Err(DeploymentError::Store(StateFailure::Ended { .. })) => (),
                    stopped => break stopped,
                },
                Err(StateFailure::Held { .. }) => (),
                Err(failure) => break Err(failure.into()),
            }
        }
    }

    async fn advance(&self, run: &Run, roster: &Enrollment) -> Option<Exit> {
        let upgrade = run.within(self.document.timeout).bounded(async || self.upgrade(roster).await).await;
        self.report("advance the controller engine", upgrade).flatten()
    }

    fn report<T>(&self, operation: &'static str, result: Result<T, DeploymentError>) -> Option<T> {
        match result {
            Err(DeploymentError::Ended { .. }) => None,
            result => result.inspect_err(|error| tracing::warn!(environment = %self.configuration.environment, operation, error = %Report::new(error), "controller operation failed")).ok(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn cadence(period: Duration) -> Interval {
    let mut ticks = interval(period);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticks
}

async fn credentials(configuration: &Configuration) -> io::Result<Option<SystemTime>> {
    OptionFuture::from(configuration.credentials.as_ref().map(async |file| fs_err::tokio::metadata(file).await?.modified())).await.transpose()
}

pub async fn serve(run: &Run, host: &Host, path: &Path) -> Result<Exit, DeploymentError> {
    let run = run.unlimited();
    let revision = fs_err::tokio::canonicalize(path).await?;
    let configuration = zirbana::decoding::read::<Configuration>(&fs_err::tokio::read(&revision).await?)?;
    let document = Document::decode(&serde_json::to_vec(&configuration.document)?)?;
    let installed = Installation::new(&document, &configuration.environment);
    let root = configuration.workspace.clone().unwrap_or_else(|| installed.root.clone());
    let host = Host { root: root.clone(), secret_root: Some(root), ..host.clone() };
    let served = async {
        let fleet = Fleet::open(&run, &document, &configuration.environment, &host).await?;
        let credentials = credentials(&configuration).await?;
        let connection = Arc::new(Connection(std::sync::nonpoison::Mutex::new(Arc::new(fleet))));
        let leadership = Environment { store: connection.clone(), ..connection.current().leadership.clone() };
        let controller = Controller { connection, leadership, credentials, installed, configuration, revision, document, host };
        controller.report("remove superseded controller engines", controller.installed.prune().await);
        controller.serve(&run).await
    };
    match Box::pin(served).await {
        Err(DeploymentError::Store(error @ StateFailure::Moved { .. })) => {
            tracing::warn!(%error, "controller state moved, install the controller for its new store");
            Ok(Exit::Stop)
        }
        result => result,
    }
}
