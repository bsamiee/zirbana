use core::cell::RefCell;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::sync::Arc;

use futures::StreamExt;
use futures::future::{join, join_all};
use jiff::Timestamp;
use tokio::sync::{Mutex, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::reference::Address;
use zirbana_state::{Claim, Scope, StateFailure};

use super::membership::{Controller, changes, every};
use super::upkeep;
use crate::DeploymentError;
use crate::application::workloads;
use crate::host::{Host, Run};
use crate::observation::monitoring;
use crate::plan::drift;
use crate::releases::rollback;
use crate::releases::runs::{self, Deployed, RunHandle};
use crate::state::{Snapshot, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SCHEDULE]

#[derive(Clone, Copy, derive_more::Display)]
#[display(rename_all = "lowercase")]
enum Duty {
    Dispatch,
    Operate(Operation),
}

impl Duty {
    const SCHEDULE: [&[Self]; 4] = [
        &[Self::Dispatch, Self::Operate(Operation::Machines), Self::Operate(Operation::Drift), Self::Operate(Operation::Repair)],
        &[Self::Operate(Operation::Commands)],
        &[Self::Operate(Operation::Queues)],
        &[Self::Operate(Operation::Backups)],
    ];

    const fn period(self, lease: Duration) -> Duration {
        match self {
            Self::Dispatch | Self::Operate(Operation::Commands) => Duration::from_secs(1),
            Self::Operate(Operation::Machines | Operation::Drift | Operation::Repair | Operation::Queues | Operation::Backups) => lease,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "lowercase")]
enum Operation {
    Commands,
    Machines,
    Drift,
    Repair,
    Queues,
    Backups,
}

impl Operation {
    const REVIEWS: [Self; 3] = [Self::Queues, Self::Backups, Self::Drift];
}

// --- [LEADERSHIP]

pub(super) struct Leader<'controller> {
    controller: &'controller Controller,
    lease: &'controller Claim<String, ()>,
    enrollment: Uuid,
    release: Mutex<Option<Arc<Deployed>>>,
    unfinished: RefCell<BTreeSet<Operation>>,
}

impl<'controller> Leader<'controller> {
    pub(super) fn new(controller: &'controller Controller, lease: &'controller Claim<String, ()>, enrollment: Uuid) -> Self {
        Self { controller, lease, enrollment, release: Mutex::default(), unfinished: RefCell::default() }
    }

    pub(super) async fn work(&self, run: &Run) {
        let (confirmed, cancellation) = (watch::Sender::new(None), CancellationToken::new());
        let worker = run.clone().with_cancellation(cancellation.clone());
        let duties = join_all(Duty::SCHEDULE.map(|duties| self.take_turns(&worker, duties)));
        let reports = changes(&confirmed).take_until(worker.interrupted()).for_each(async |at| {
            let reported = worker.renewed().connected(async |run| self.report(run, at).await).await;
            self.controller.report("report to the monitor", reported);
        });
        let holding = async {
            tokio::select! {
                biased;
                _ = run.interrupted() => (),
                ended = self.hold(&confirmed) => {
                    self.controller.report::<()>("hold leadership", Err(ended.into()));
                }
            }
            cancellation.cancel();
            sleep(self.controller.leadership.lease / 3).await;
        };
        tokio::select! {
            biased;
            _ = join(duties, reports) => (),
            () = holding => {
                self.controller.report::<()>("stop the duties of the leader", Err(io::Error::from(ErrorKind::TimedOut).into()));
            }
        }
    }

    async fn hold(&self, confirmed: &watch::Sender<Option<Timestamp>>) -> StateFailure {
        let period = self.controller.heartbeat_period();
        let mut clock = every(period);
        loop {
            clock.tick().await;
            let at = Timestamp::now();
            let checked = timeout(period, self.lease.require_current()).await.map_err(io::Error::from).map_err(DeploymentError::from).and_then(|current| Ok(current?));
            match checked {
                Ok(()) => {
                    confirmed.send_replace(Some(at));
                }
                Err(DeploymentError::Store(ended @ StateFailure::Ended { .. })) => break ended,
                missed => {
                    self.controller.report("confirm leadership", missed);
                }
            }
        }
    }

    async fn take_turns(&self, lifetime: &Run, duties: &[Duty]) {
        let started = Instant::now();
        let mut turns = duties.iter().enumerate().map(|(place, duty)| ((started, place), *duty)).collect::<BTreeMap<_, _>>();
        while let Some(((due, place), duty)) = turns.pop_first() {
            tokio::select! {
                biased;
                _ = lifetime.interrupted() => break,
                () = sleep_until(due) => (),
            }
            let performed = lifetime.renewed().connected(async |run| self.perform(duty, run).await).await;
            let pause = match self.controller.report(duty, performed).flatten() {
                Some(_) => Duration::ZERO,
                None => duty.period(self.controller.leadership.lease),
            };
            turns.insert((Instant::now() + pause, place), duty);
        }
    }

    // --- [DUTIES]

    async fn perform(&self, duty: Duty, run: &Run) -> Result<Option<RunHandle>, DeploymentError> {
        match duty {
            Duty::Dispatch => self.dispatch(run).await,
            Duty::Operate(operation) => {
                let performed = self.operate(operation, run).await;
                let mut unfinished = self.unfinished.borrow_mut();
                match &performed {
                    Ok(true) => {
                        unfinished.remove(&operation);
                    }
                    Ok(false) => (),
                    Err(_) => {
                        unfinished.insert(operation);
                    }
                }
                performed.map(|_| None)
            }
        }
    }

    async fn dispatch(&self, run: &Run) -> Result<Option<RunHandle>, DeploymentError> {
        let Controller { configuration, document, host, .. } = self.controller;
        let fleet = self.controller.fleet();
        let host = Host { started: Timestamp::now(), ..host.clone() };
        Box::pin(runs::drive_pending(run, document, &configuration.environment, &fleet.main, &host, async || self.is_free(run).await)).await
    }

    async fn operate(&self, operation: Operation, run: &Run) -> Result<bool, DeploymentError> {
        let Some(deployed) = self.deployed(run).await? else { return Ok(false) };
        let Deployed { document, revision, .. } = &*deployed;
        let environment = &self.controller.configuration.environment;
        let host = &Host { started: Timestamp::now(), ..deployed.host.clone() };
        let run = &run.within(document.timeout);
        match operation {
            Operation::Drift | Operation::Repair if !self.is_free(run).await? => return Ok(false),
            Operation::Commands => workloads::tick(run, document, environment, host).await?,
            Operation::Machines => upkeep::tick(run, document, environment, host).await?,
            Operation::Drift => drift::tick(run, document, environment, host).await?.ok_or(DeploymentError::Unresolved("resources the drift review could not read"))?,
            Operation::Repair => rollback::reconcile(run, document, environment, host, *revision).await?,
            Operation::Queues => monitoring::dead_letters(run, document, environment, host).await?,
            Operation::Backups => monitoring::archives(run, document, environment, host).await?,
        }
        Ok(true)
    }

    async fn report(&self, run: &Run, at: Timestamp) -> Result<(), DeploymentError> {
        let Some(deployed) = self.deployed(run).await? else { return Ok(()) };
        let Deployed { document, host, .. } = &*deployed;
        let is_healthy = self.unfinished.borrow().is_disjoint(&Operation::REVIEWS.into());
        monitoring::controller(run, document, &self.controller.configuration.environment, host, self.enrollment, at, is_healthy).await
    }

    // --- [CONDITIONS]

    async fn deployed(&self, run: &Run) -> Result<Option<Arc<Deployed>>, DeploymentError> {
        let Controller { configuration, document, host, .. } = self.controller;
        run.bounded(async || {
            let mut release = self.release.lock().await;
            runs::deployment(document, &configuration.environment, &self.controller.fleet().main, host, &mut release).await
        })
        .await
    }

    async fn is_free(&self, run: &Run) -> Result<bool, DeploymentError> {
        let scope = Scope::default().reading([environment_address()]);
        let holder = self.controller.host.claimant("resume controller work");
        let fleet = self.controller.fleet();
        let claim = match run.bounded(async || fleet.main.claim::<Address, Snapshot>(scope, &holder).await.map_err(DeploymentError::from)).await {
            Err(DeploymentError::Store(StateFailure::Held { .. })) => return Ok(false),
            claim => claim?,
        };
        let is_free = upkeep::unavailable(&Snapshot::from(claim.found())).is_none();
        claim.release().await?;
        Ok(is_free)
    }
}
