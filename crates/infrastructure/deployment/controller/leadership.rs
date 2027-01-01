use core::ops::ControlFlow;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use futures::future::join;
use futures::{Stream, StreamExt};
use jiff::Timestamp;
use tokio::sync::{Mutex, watch};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;
use zirbana::reference::{Id, Kind, Segment};
use zirbana_monitoring::contact::{Observations, StoreTime};
use zirbana_state::{Claim, Document, Scope, StateFailure, StateKey};

use super::duties::Schedule;
use super::scaling::Scaler;
use super::{Controller, Exit, tell_systemd};
use crate::DeploymentError;
use crate::host::Run;
use crate::observation::ticks;
use crate::operator::Context;
use crate::releases::runs::source::Deployed;
use crate::state::Snapshot;
use crate::state::controllers::{Enrollment, Fleet, Heartbeat, Member, RunningEngine, Session, leadership};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Leader<'controller> {
    pub(super) controller: &'controller Controller,
    claim: &'controller Claim<String, ()>,
    session: Session,
    release: Mutex<Option<Arc<Deployed>>>,
    pub(super) scaler: Mutex<Scaler>,
}

impl Leader<'_> {
    pub(super) async fn deployed(&self, run: &Run) -> Result<Option<(Arc<Deployed>, Snapshot)>, DeploymentError> {
        let operator = self.controller.operator(run)?;
        run.bounded(async || {
            let fleet = &self.controller.fleet;
            let state = fleet.state().await?;
            let deployed = operator.deployment(&fleet.main, &state, &mut *self.release.lock().await).await?;
            Ok(deployed.map(|deployed| (deployed, state)))
        })
        .await
    }

    async fn work(&self, run: &Run) {
        let lease = self.controller.fleet.main.lease;
        let cancellation = CancellationToken::new();
        let worker = run.clone().with_cancellation(cancellation.clone());
        let duties = self.perform_duties(&worker);
        let reports = ticks(self.controller.period()).take_until(worker.interrupted()).for_each(async |_| {
            let at = Timestamp::now();
            let reporting = async {
                self.controller.within_period(self.claim.require_current()).await?;
                worker.renewed().connected(async |run| self.report(run, at).await).await
            };
            self.controller.report("report to the monitor who leads", reporting.await);
        });
        let ending = async {
            let left = tokio::select! {
                biased;
                _ = run.interrupted() => lease / 3,
                left = self.claim.expiring(lease / 6) => {
                    tracing::warn!(environment = %self.controller.configuration.environment, ?left, "the store no longer renews the leadership, so its duties end");
                    left
                }
            };
            cancellation.cancel();
            sleep(left).await;
        };
        tokio::select! {
            biased;
            _ = join(duties, reports) => (),
            () = ending => {
                self.controller.report::<()>("stop the duties of the leader", Err(io::Error::from(ErrorKind::TimedOut).into()));
            }
        }
    }

    async fn report(&self, run: &Run, at: Timestamp) -> Result<(), DeploymentError> {
        let Some((deployed, state)) = self.deployed(run).await? else { return Ok(()) };
        let Deployed { document, host, .. } = &*deployed;
        let leadership = self.controller.leading.borrow().as_ref().map_or_default(|schedule| schedule.overdue(at));
        let waiting = state.operations.iter().filter_map(|(subject, record)| match subject.segments() {
            [Segment::Machine(machine)] => Some((machine.clone(), record.open()?.waiting()?)),
            _ => None,
        });
        Context::new(run, host, document).operator(&self.controller.configuration.environment)?.review_controllers(self.session, at, &leadership, waiting.collect()).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [HEARTBEATS]

impl Controller {
    pub(super) async fn announce(&self, run: &Run, enrollments: &watch::Sender<Enrollment>) -> Result<Exit, DeploymentError> {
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
                    enrollments.send_replace(enrollment);
                }
                (Err(error), is_superseded) if is_superseded || matches!(error.only(), Some(StateFailure::Moved { .. })) => break Err(error),
                (missed, _) => drop(self.report("announce this controller", missed)),
            }
        }
    }

    pub(super) async fn heartbeat(&self, run: &Run, record: &Document<Heartbeat>) -> Result<ControlFlow<Exit, Enrollment>, DeploymentError> {
        let is_cut_off = |error: &DeploymentError| matches!(error.only(), Some(StateFailure::Store(_) | StateFailure::Key(_)));
        if let Ok(recorded) = timeout(self.period(), self.record_heartbeat(record)).await
            && !recorded.as_ref().is_err_and(is_cut_off)
        {
            return recorded;
        }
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

// --- [LEADERSHIP]

impl Controller {
    pub(super) async fn stand_by(&self, run: Run, enrollments: impl Stream<Item = Enrollment>) {
        let electing = enrollments.take_until(run.interrupted()).for_each(async |enrollment| {
            let Some((machine, _)) = self.member(&enrollment) else { return };
            let claimed = leadership(&self.fleet.main).claim(Scope::everything(), &run.claimant(machine.name())).await;
            let Some((claim, session)) = self.report("claim leadership", claimed.map_err(DeploymentError::from)).zip(self.fleet.session(&enrollment)) else { return };
            tracing::info!(environment = %self.configuration.environment, %machine, "controller acquired leadership");
            self.leading.send_replace(Some(Schedule::new(self.fleet.main.lease, Instant::now())));
            Leader { controller: self, claim: &claim, session, release: Mutex::default(), scaler: Mutex::default() }.work(&run).await;
            self.leading.send_replace(None);
            let released = self.within_period(async { claim.release().await.or_else(|failure| if let StateFailure::Ended { .. } = failure { Ok(()) } else { Err(failure) }) });
            self.report("release leadership", released.await);
        });
        electing.await;
    }

    async fn within_period<T, E>(&self, work: impl Future<Output = Result<T, E>>) -> Result<T, DeploymentError>
    where DeploymentError: From<E> {
        Ok(timeout(self.period(), work).await.map_err(io::Error::from)??)
    }
}
