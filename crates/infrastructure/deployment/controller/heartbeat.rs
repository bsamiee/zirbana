use core::ops::ControlFlow;
use std::io;

use tokio::sync::watch;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::reference::{Id, Kind};
use zirbana_monitoring::contact::{Observations, StoreTime};
use zirbana_state::{Document, StateFailure, StateKey};

use super::{Controller, Exit, every, tell_systemd};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::host::Run;
use crate::state::controllers::{Enrollment, Fleet, Heartbeat, Member, Role};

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
                (Ok(ControlFlow::Break(Exit::Stop)), _) => {
                    tell_systemd("this machine is no longer enrolled");
                    break Ok(Exit::Stop);
                }
                (Ok(ControlFlow::Break(Exit::Restart)), _) | (Ok(ControlFlow::Continue(_)), true) => break Ok(Exit::Restart),
                (Ok(ControlFlow::Continue(enrollment)), false) => {
                    let role = if self.leading.borrow().is_some() { "leads" } else { "stands by for" };
                    tell_systemd(&format!("{role} {}", self.configuration.environment));
                    enrollments.send_replace(Some(enrollment));
                }
                (Err(error), true) | (Err(error @ DeploymentError::Store(StateFailure::Moved { .. })), false) => break Err(error),
                (missed, false) => drop(self.report("announce this controller", missed)),
            }
        }
    }

    pub(super) async fn heartbeat(&self, run: &Run, record: fn(&Fleet, Uuid) -> Document<Heartbeat>) -> Result<ControlFlow<Exit, Enrollment>, DeploymentError> {
        let within = self.period();
        match timeout(within, self.record_heartbeat(record)).await {
            Err(_) | Ok(Err(DeploymentError::Store(StateFailure::Store(_) | StateFailure::Key(_)))) => {
                let reconnecting = async {
                    let Fleet { main, location, .. } = Secrets::fresh(self.operator(run)?.controller_fleet()).await?;
                    (location == self.fleet.location).ok_or_else(|| StateFailure::conflict(&main, "is another store than the one this controller is enrolled at"))?;
                    let [own, next] = [&self.fleet.main, &main].map(|partition| partition.key.as_deref().map(StateKey::readers));
                    if next.is_some() && next != own {
                        tracing::info!(environment = %self.configuration.environment, "the state key changed, so this controller starts again with the new one");
                        return Ok(ControlFlow::Break(Exit::Restart));
                    }
                    self.store.replace(main.store);
                    self.record_heartbeat(record).await
                };
                timeout(within, reconnecting).await.map_err(io::Error::from)?
            }
            Ok(recorded) => recorded,
        }
    }

    async fn record_heartbeat(&self, record: fn(&Fleet, Uuid) -> Document<Heartbeat>) -> Result<ControlFlow<Exit, Enrollment>, DeploymentError> {
        let fleet = &self.fleet;
        let (location, enrollment) = tokio::join!(fleet.main.location(), fleet.read());
        let (location, enrollment) = (location?, enrollment?);
        let Some((_, member)) = self.member(&enrollment).filter(|(_, member)| Some(member.location) == location) else { return Ok(ControlFlow::Break(Exit::Stop)) };
        let version = self.configuration.bundle.version(&member.asset);
        let version = version.ok_or_else(|| StateFailure::conflict(&self.revision.display(), "has no controller engine for this machine"))?.to_owned();
        let record = record(fleet, member.id);
        let previous = match record.read_dated().await {
            Err(StateFailure::Unread { .. }) => {
                record.remove().await?;
                None
            }
            previous => previous?,
        };
        let sequence = previous.as_ref().map_or(0, |(_, heartbeat)| heartbeat.sequence.wrapping_add(1));
        let observations = Observations::following(previous.map(|(at, heartbeat)| (StoreTime(at), heartbeat.observations)), self.observer.round(fleet.main.lease / 2));
        let role = self.leading.borrow().as_ref().map_or(Role::Standby, |schedule| Role::Leader { failures: schedule.failures(), unmet: self.unmet.borrow().clone() });
        let heartbeat = Heartbeat { sequence, version, bundle: self.bundle, role, trial: self.trial.borrow().clone(), observations };
        record.revise(|_| Ok::<_, StateFailure>((heartbeat.clone(), ()))).await?;
        Ok(ControlFlow::Continue(enrollment))
    }

    pub(super) fn member<'fleet>(&self, enrollment: &'fleet Enrollment) -> Option<(&'fleet Id<{ Kind::Machine }>, &'fleet Member)> {
        self.fleet.members(enrollment).find(|(_, member)| member.id == self.configuration.member)
    }
}
