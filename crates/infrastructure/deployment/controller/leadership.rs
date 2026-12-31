use core::time::Duration;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use futures::future::{join, join_all};
use futures::{Stream, StreamExt};
use jiff::Timestamp;
use tokio::sync::{Mutex, watch};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;
use zirbana::reference::{Address, Segment};
use zirbana_state::{Claim, Scope, StateFailure};

use super::duties::Schedule;
use super::scaling::Scaler;
use super::{Controller, changes, every};
use crate::DeploymentError;
use crate::host::Run;
use crate::observation::monitoring::ControllerHealth;
use crate::operator::Context;
use crate::releases::runs::source::Deployed;
use crate::state::Snapshot;
use crate::state::controllers::{Duty, Enrollment, Fleet, Session};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Leader<'controller> {
    pub(super) controller: &'controller Controller,
    claim: &'controller Claim<String, ()>,
    session: Session,
    release: Mutex<Option<Arc<Deployed>>>,
    pub(super) scaler: Mutex<Scaler>,
}

impl Leader<'_> {
    async fn work(&self, run: &Run) {
        let lease = self.controller.fleet.main.lease;
        let (confirmed, cancellation) = (watch::Sender::new(None), CancellationToken::new());
        let worker = run.clone().with_cancellation(cancellation.clone());
        let duties = join_all(Duty::lanes().map(|lane| self.take_turns(&worker, lane)));
        let reports = changes(&confirmed).take_until(worker.interrupted()).for_each(async |at| {
            let reported = worker.renewed().connected(async |run| self.report(run, at).await).await;
            self.controller.report("report to the monitor", reported);
        });
        let ending = async {
            let left = tokio::select! {
                biased;
                _ = run.interrupted() => lease / 3,
                left = self.claim.expiring(lease / 6) => {
                    tracing::warn!(environment = %self.controller.configuration.environment, ?left, "the store no longer renews the leadership, so its duties end");
                    left
                }
                never = self.confirm(&confirmed) => never,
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

    async fn confirm(&self, confirmed: &watch::Sender<Option<Timestamp>>) -> ! {
        let period = self.controller.period();
        let mut clock = every(period);
        loop {
            clock.tick().await;
            let at = Timestamp::now();
            let current = timeout(period, self.claim.require_current()).await.map_err(io::Error::from).map_err(DeploymentError::from).and_then(|current| Ok(current?));
            if self.controller.report("confirm leadership", current).is_some() {
                confirmed.send_replace(Some(at));
            }
        }
    }

    async fn report(&self, run: &Run, at: Timestamp) -> Result<(), DeploymentError> {
        let Some((deployed, state)) = self.deployed(run).await? else { return Ok(()) };
        let Deployed { document, host, .. } = &*deployed;
        let failures = self.controller.leading.borrow().as_ref().map_or_default(|schedule| schedule.overdue(at));
        let waiting = state.operations.iter().filter_map(|(subject, record)| match subject.segments() {
            [Segment::Machine(machine)] => Some((machine.clone(), record.open()?.waiting()?)),
            _ => None,
        });
        let is_lasting = |since: Timestamp| Duration::try_from(at.duration_since(since)).is_ok_and(|age| age >= self.controller.period());
        let unmet = self.controller.unmet.borrow().iter().filter(|(_, unmet)| is_lasting(unmet.since)).map(|(process, unmet)| (process.clone(), unmet.clone())).collect();
        let health = ControllerHealth { session: self.session, through: at, failures, unmet, waiting: waiting.collect() };
        Context::new(run, host, document).operator(&self.controller.configuration.environment)?.review_controllers(health).await
    }

    // --- [CONDITIONS]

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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Fleet {
    pub(super) async fn state(&self) -> Result<Snapshot, StateFailure> { Ok(Snapshot::from(&self.main.read::<Address, Snapshot>(&Scope::everything()).await?)) }
}

impl Controller {
    pub(super) async fn stand_by(&self, run: Run, enrollments: impl Stream<Item = Enrollment>) {
        let electing = enrollments.take_until(run.interrupted()).for_each(async |enrollment| {
            let Some((machine, _)) = self.member(&enrollment) else { return };
            let claim = match self.fleet.leadership().claim(Scope::everything(), &self.host.claimant(machine.name())).await {
                Err(StateFailure::Held { .. }) => return,
                claimed => claimed.map_err(DeploymentError::from),
            };
            let Some((claim, session)) = self.report("claim leadership", claim).zip(self.fleet.session(&enrollment)) else { return };
            tracing::info!(environment = %self.configuration.environment, %machine, "controller acquired leadership");
            self.leading.send_replace(Some(Schedule::new(self.fleet.main.lease, Instant::now())));
            Leader { controller: self, claim: &claim, session, release: Mutex::default(), scaler: Mutex::default() }.work(&run).await;
            self.leading.send_replace(None);
            self.unmet.send_replace(BTreeMap::new());
            match timeout(self.period(), claim.release()).await {
                Ok(Err(StateFailure::Ended { .. })) => (),
                released => {
                    self.report("release leadership", released.map_err(io::Error::from).map_err(DeploymentError::from).and_then(|released| Ok(released?)));
                }
            }
        });
        electing.await;
    }
}
