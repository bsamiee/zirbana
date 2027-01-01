use core::ops::ControlFlow;

use futures::StreamExt;
use tokio::sync::watch;
use tokio::time::timeout;
use zirbana::reference::{Id, Kind};
use zirbana_monitoring::contact::{Observations, StoreTime};
use zirbana_state::{Document, StateFailure, StateKey};

use super::{Controller, Exit, tell_systemd};
use crate::DeploymentError;
use crate::host::Run;
use crate::observation::ticks;
use crate::state::controllers::{Enrollment, Fleet, Heartbeat, Member, RunningEngine};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Controller {
    pub(super) async fn announce(&self, run: &Run, enrollments: &watch::Sender<Option<Enrollment>>) -> Result<Exit, DeploymentError> {
        let (mut clock, mut leading, mut trial) = (ticks(self.period()), self.leading.subscribe(), self.trial.subscribe());
        let record = self.fleet.heartbeat(self.configuration.member);
        loop {
            tokio::select! {
                Some(_) = clock.next() => (),
                Ok(()) = leading.changed() => (),
                Ok(()) = trial.changed() => (),
            }
            match (self.heartbeat(run, &record).await, self.is_superseded().await?) {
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
                (Err(error), is_superseded) if is_superseded || matches!(error.only(), Some(StateFailure::Moved { .. })) => break Err(error),
                (missed, _) => drop(self.report("announce this controller", missed)),
            }
        }
    }

    pub(super) async fn heartbeat(&self, run: &Run, record: &Document<Heartbeat>) -> Result<ControlFlow<Exit, Enrollment>, DeploymentError> {
        let is_cut_off = |error: &DeploymentError| matches!(error.only(), Some(StateFailure::Store(_) | StateFailure::Key(_)));
        match timeout(self.period(), self.record_heartbeat(record)).await {
            Ok(recorded) if !recorded.as_ref().is_err_and(is_cut_off) => recorded,
            Ok(_) | Err(_) => {
                let reconnecting = async {
                    let Fleet { main, location, .. } = self.operator(&run.renewed())?.controller_fleet().await?;
                    (location == self.fleet.location).ok_or_else(|| StateFailure::conflict(&main, "is another store than the one this controller is enrolled at"))?;
                    let [own, next] = [&self.fleet.main, &main].map(|partition| partition.key.as_deref().map(StateKey::readers));
                    if next.is_some() && next != own {
                        tracing::info!(environment = %self.configuration.environment, "the state key changed, so this controller starts again with the new one");
                        return Ok(ControlFlow::Break(Exit::Restart));
                    }
                    self.store.replace(main.store);
                    self.record_heartbeat(record).await
                };
                self.within_period(reconnecting).await
            }
        }
    }

    pub(super) fn engine(&self, member: &Member) -> Result<RunningEngine, StateFailure> {
        let version = self.configuration.bundle.version(&member.asset);
        let version = version.ok_or_else(|| StateFailure::conflict(&self.revision.display(), "has no controller engine for this machine"))?.to_owned();
        Ok(RunningEngine { version, bundle: self.bundle, trial: self.trial.borrow().clone() })
    }

    pub(super) fn member<'fleet>(&self, enrollment: &'fleet Enrollment) -> Option<(&'fleet Id<{ Kind::Machine }>, &'fleet Member)> {
        self.fleet.members(enrollment).find(|(_, member)| member.id == self.configuration.member)
    }

    async fn record_heartbeat(&self, record: &Document<Heartbeat>) -> Result<ControlFlow<Exit, Enrollment>, DeploymentError> {
        let fleet = &self.fleet;
        let (location, enrollment) = tokio::join!(fleet.main.location(), fleet.read());
        let (location, enrollment) = (location?, enrollment?);
        let Some((_, member)) = self.member(&enrollment).filter(|(_, member)| Some(member.location) == location) else { return Ok(ControlFlow::Break(Exit::Stop)) };
        let engine = self.engine(member)?;
        let previous = match record.read_dated().await {
            Err(StateFailure::Unread { .. }) => {
                record.remove().await?;
                None
            }
            previous => previous?,
        };
        let sequence = previous.as_ref().map_or(0, |(_, heartbeat)| heartbeat.sequence.wrapping_add(1));
        let observations = Observations::following(previous.map(|(at, heartbeat)| (StoreTime(at), heartbeat.observations)), self.observer.round(fleet.main.lease / 2));
        let leadership = self.leading.borrow().as_ref().map(|schedule| schedule.leadership.clone());
        record.write(&Heartbeat { sequence, engine, leadership, observations }).await?;
        Ok(ControlFlow::Continue(enrollment))
    }
}
