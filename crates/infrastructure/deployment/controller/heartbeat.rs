use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::BoxStream;
use jiff::Timestamp;
use object_store::{UpdateVersion, path::Path};
use tokio::sync::watch;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::reference::{Id, Kind};
use zirbana_monitoring::contact::{Observations, StoreTime};
use zirbana_state::store::{Locks, Since, Stored};
use zirbana_state::{Document, Partition, StateFailure, Store};

use super::{Controller, Exit, every, open, tell_systemd};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::host::Run;
use crate::state::controllers::{Enrollment, Fleet, Heartbeat, Member, Role};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
#[display("{}", self.current().main.store)]
pub(super) struct Connection(Mutex<Arc<Fleet>>);

impl Connection {
    pub(super) fn new(fleet: Fleet) -> Self { Self(Mutex::new(Arc::new(fleet))) }

    pub(super) fn current(&self) -> Arc<Fleet> { Arc::clone(&self.0.lock()) }

    pub(super) fn partition(self: &Arc<Self>, of: impl FnOnce(&Fleet) -> Partition) -> Partition { Partition { store: self.clone(), ..of(&self.current()) } }

    fn store(&self) -> Arc<dyn Store> { Arc::clone(&self.current().main.store) }
}

#[async_trait]
impl Store for Connection {
    async fn read(&self, key: &Path) -> object_store::Result<Option<Stored>> { self.store().read(key).await }

    async fn read_since(&self, key: &Path, known: Option<&UpdateVersion>) -> object_store::Result<Since> { self.store().read_since(key, known).await }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> object_store::Result<Option<UpdateVersion>> { self.store().write(key, at, bytes).await }

    async fn list(&self, prefix: &Path) -> object_store::Result<Vec<Path>> { self.store().list(prefix).await }

    async fn folders(&self, prefix: &Path) -> object_store::Result<BTreeSet<Path>> { self.store().folders(prefix).await }

    async fn remove(&self, key: &Path) -> object_store::Result<()> { self.store().remove(key).await }

    async fn watch(&self, prefix: &Path) -> object_store::Result<BoxStream<'static, ()>> { self.store().watch(prefix).await }

    async fn time(&self, trial: &Path) -> object_store::Result<Timestamp> { self.store().time(trial).await }

    fn locks(&self) -> Option<&dyn Locks> { None }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Controller {
    pub(super) async fn announce(&self, run: &Run, enrollments: &watch::Sender<Option<Enrollment>>) -> Result<Exit, DeploymentError> {
        let (mut clock, mut leading, mut trial) = (every(self.period()), self.leading.subscribe(), self.trial.subscribe());
        loop {
            tokio::select! {
                _ = clock.tick() => (),
                Ok(()) = leading.changed() => (),
                Ok(()) = trial.changed() => (),
            }
            match (self.heartbeat(run, Fleet::heartbeat).await, self.is_superseded().await?) {
                (Ok(None), _) => {
                    tell_systemd("this machine is no longer enrolled");
                    break Ok(Exit::Stop);
                }
                (Ok(Some(_)), true) => break Ok(Exit::Restart),
                (Ok(enrollment), false) => {
                    let role = if self.leading.borrow().is_some() { "leads" } else { "stands by for" };
                    tell_systemd(&format!("{role} {}", self.configuration.environment));
                    enrollments.send_replace(enrollment);
                }
                (Err(error), true) | (Err(error @ DeploymentError::Store(StateFailure::Moved { .. })), false) => break Err(error),
                (missed, false) => drop(self.report("announce this controller", missed)),
            }
        }
    }

    pub(super) async fn heartbeat(&self, run: &Run, record: fn(&Fleet, Uuid) -> Document<Heartbeat>) -> Result<Option<Enrollment>, DeploymentError> {
        let within = self.period();
        match timeout(within, self.record_heartbeat(record)).await {
            Err(_) | Ok(Err(DeploymentError::Store(StateFailure::Store(_) | StateFailure::Key(_)))) => {
                let reconnecting = async {
                    let next = Secrets::fresh(open(run, &self.document, &self.configuration.environment, &self.host)).await?;
                    (next.location == self.connection.current().location).ok_or_else(|| StateFailure::conflict(&next.main, "is another store than the one this controller is enrolled at"))?;
                    *self.connection.0.lock() = Arc::new(next);
                    self.record_heartbeat(record).await
                };
                timeout(within, reconnecting).await.map_err(io::Error::from)?
            }
            Ok(recorded) => recorded,
        }
    }

    async fn record_heartbeat(&self, record: fn(&Fleet, Uuid) -> Document<Heartbeat>) -> Result<Option<Enrollment>, DeploymentError> {
        let fleet = self.connection.current();
        let (location, enrollment) = tokio::join!(fleet.main.location(), fleet.read());
        let (location, enrollment) = (location?, enrollment?);
        let Some((_, member)) = self.member(&enrollment).filter(|(_, member)| Some(member.location) == location) else { return Ok(None) };
        let version = self.configuration.bundle.version(&member.asset);
        let version = version.ok_or_else(|| StateFailure::conflict(&self.revision.display(), "has no controller engine for this machine"))?.to_owned();
        let record = record(&fleet, member.id);
        let previous = match record.read_dated().await {
            Err(StateFailure::Unread { .. }) => {
                record.remove().await?;
                None
            }
            previous => previous?,
        };
        let sequence = previous.as_ref().map_or(0, |(_, heartbeat)| heartbeat.sequence.wrapping_add(1));
        let observations = Observations::following(previous.map(|(at, heartbeat)| (StoreTime(at), heartbeat.observations)), self.observer.round(self.leadership.lease / 2));
        let role = self.leading.borrow().as_ref().map_or(Role::Standby, |schedule| Role::Leader { failures: schedule.failures(), unmet: self.unmet.borrow().clone() });
        let heartbeat = Heartbeat { sequence, version, bundle: self.bundle, role, trial: self.trial.borrow().clone(), observations };
        record.revise(|_| Ok::<_, StateFailure>((heartbeat.clone(), ()))).await?;
        Ok(Some(enrollment))
    }

    pub(super) fn member<'fleet>(&self, enrollment: &'fleet Enrollment) -> Option<(&'fleet Id<{ Kind::Machine }>, &'fleet Member)> {
        self.connection.current().members(enrollment).find(|(_, member)| member.id == self.configuration.member)
    }
}
