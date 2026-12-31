use core::future::pending;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;

use futures::future::{BoxFuture, OptionFuture, join_all};
use futures::{FutureExt, StreamExt};
use itertools::Itertools;
use tokio::sync::watch;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use zirbana::declaration::Lookup;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::Docker;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending, StepError};
use zirbana_provisioning::execution::{self, Event, Execution, Finding, Ledger, Step, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::supervision::Stop;
use zirbana_state::StateFailure;

use crate::host::progress::{Phase, Progress};
use crate::host::{Run, boxed};
use crate::operator::{Claimed, Context};
use crate::state::availability::{Availability, guards_itself};
use crate::state::work::{Infrastructure, Work};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, Failure};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Executor<'run> {
    pub claimed: Claimed<'run, Context<'run>>,
    pub machines: &'run [Machine] = &[],
    pub admitted: Option<&'run Id<{ Kind::Machine }>> = None,
    pub limits: BTreeMap<Option<Address>, NonZero<usize>> = BTreeMap::new(),
    pub settles: Option<Finding> = None,
    pub patience: Option<Duration> = None,
    pub reports: bool = true,
    pub drain: Option<CancellationToken> = None,
    pub lost: Option<BoxFuture<'run, DeploymentError>> = None,
    pub engines: &'run (dyn Fn() -> Vec<Docker> + Sync) = &Vec::new,
}

pub(crate) struct Executed {
    pub execution: Execution<Infrastructure, DeploymentError>,
    pub ended: Option<DeploymentError>,
}

impl Executor<'_> {
    pub(crate) async fn execute(
        self,
        graph: Graph<Infrastructure>,
        perform: impl AsyncFn(&mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError>,
    ) -> Executed {
        let Self { claimed, machines, admitted, limits, settles, patience, reports, drain, lost, engines } = self;
        let (run, claim) = (claimed.run, claimed.claim);
        let machines = Machines { declared: machines, admitted, claim, state: watch::Sender::new(claim.state()) };
        let (superseded, stop) = (drain.unwrap_or_default(), CancellationToken::new());
        let drain = superseded.child_token();
        let events = |address: &Address, event: Event<'_, Address, DeploymentError>| {
            matches!(event, Event::Ended(Err(Unfinished::Failed(failure))) if failure.causes().any(|cause| matches!(cause.find(), Some(StateFailure::Ended { .. })))).then(|| stop.cancel());
            let nothing = Unfinished::Withheld(BTreeMap::new());
            let event = match event {
                Event::Ended(Err(Unfinished::Withheld(_))) if superseded.is_cancelled() => Event::Ended(Err(&nothing)),
                event => event,
            };
            reports.then(|| run.progressed(Progress::Change { address: address.clone(), phase: Phase::of(run, address, event) }));
        };
        let scheduling =
            execution::Run { limit: run.parallel, stop: stop.clone(), drain: Some(drain.clone()), limits, records: Some(claim), release: claim.begun(), events: Some(&events), settles, patience };
        let mut executing = Box::pin(async {
            let performing = boxed(|| {
                graph.execute(&scheduling, async |step| {
                    let change = step.change;
                    machines.require(change)?;
                    let performed = tokio::select! {
                        biased;
                        () = stop.cancelled() => None,
                        failure = machines.lost(change) => Some(Err(failure)),
                        ended = claim.ended() => Some(Err(ended.into())),
                        performed = boxed(|| perform(step)) => Some(performed),
                    };
                    match performed {
                        Some(Err(failure)) => {
                            claim.admit().await?;
                            Err(failure)
                        }
                        Some(performed) => performed,
                        None => step.bounded(pending()).await?,
                    }
                })
            });
            let execution = tokio::select! {
                biased;
                never = machines.follow() => never,
                execution = performing => execution,
            };
            let reached = engines();
            drop(stop.run_until_cancelled(timeout(<Stop>::GRACE, join_all(reached.iter().map(Docker::finished)))).await);
            join_all(reached.iter().map(Docker::shutdown)).await;
            execution
        });
        let mut lost = OptionFuture::from(lost).fuse();
        let ended = tokio::select! {
            biased;
            () = stop.cancelled() => None,
            Some(failure) = &mut lost => {
                stop.cancel();
                Some(failure)
            }
            cancel = run.interrupted() => {
                drain.cancel();
                Some(run.ended(cancel))
            }
            execution = &mut executing => return Executed { execution, ended: None },
        };
        let hurried = async {
            tokio::select! {
                _ = timeout(<Stop>::GRACE, run.signalled()) => (),
                Some(_) = &mut lost => (),
            }
        };
        let execution = tokio::select! {
            biased;
            execution = &mut executing => execution,
            () = hurried => {
                stop.cancel();
                executing.await
            }
        };
        let is_complete = execution.unfinished.is_empty();
        Executed { execution, ended: ended.filter(|_| !is_complete) }
    }

    pub(crate) async fn perform(
        self,
        change: Change<Infrastructure>,
        command: impl AsyncFn(&mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (address, state) = (change.address.clone(), self.claimed.state());
        let graph = Graph::new([change], state.record(&address).map(|record| (&address, record)))?;
        let completed = self.execute(graph, command).await.completed()?;
        completed.into_values().next().ok_or_else(|| ChangeError { address, request: None, fault: Fault::Unfinished(Pending::Stopped) }.into())
    }
}

impl Executed {
    pub(crate) fn uninterrupted(self) -> Result<Execution<Infrastructure, DeploymentError>, DeploymentError> { self.ended.map_or(Ok(self.execution), Err) }

    pub(crate) fn completed(self) -> Result<BTreeMap<Address, Outputs<Infrastructure>>, DeploymentError> {
        let Execution { completed, unfinished } = self.uninterrupted()?;
        DeploymentError::all(unfinished.into_iter().filter_map(|(address, unfinished)| Some(unfinished.try_as_failed()?.at(address)))).map(|()| completed)
    }
}

// --- [MACHINES]

struct Machines<'run> {
    declared: &'run [Machine],
    admitted: Option<&'run Id<{ Kind::Machine }>>,
    claim: &'run Claim,
    state: watch::Sender<Arc<Snapshot>>,
}

impl<'run> Machines<'run> {
    fn of(&self, change: &Change<Infrastructure>) -> Option<&'run Machine> {
        let name = match (change.address.on_machine().0, &change.work) {
            (_, Work::Membership(_)) if change.action == Action::Remove => None,
            (None, Work::Attachment(_)) => None,
            (None, work) => work.machines().exactly_one().ok().map(Id::name),
            (name, _) => name,
        };
        self.declared.find(name?)
    }

    fn availability(&self, machine: &Machine, state: &Snapshot) -> Availability { if self.admitted == Some(&machine.id) { Availability::Active } else { state.target(machine).availability } }

    fn require(&self, change: &Change<Infrastructure>) -> Result<(), DeploymentError> {
        let Some(machine) = self.of(change) else { return Ok(()) };
        let (state, (_, subject)) = (self.state.borrow(), change.address.on_machine());
        let is_fenced = |writer: &&Address| !guards_itself(writer) && !writer.on_machine().1.is_empty() && subject.starts_with(writer.on_machine().1);
        let mut fences = state.condition(machine.id.name()).fences.keys().filter(|_| change.action != Action::Remove);
        if let Some(writer) = fences.find(is_fenced) {
            return Err(awaiting(change, format!("{writer} is fenced on {}, as it went on elsewhere", machine.id)));
        }
        let availability = self.availability(machine, &state);
        let is_available = if change.action == Action::Create { availability.accepts_work() } else { availability.retains_work() };
        is_available.ok_or_else(|| awaiting(change, format!("{} is {availability}", machine.id)))
    }

    async fn lost(&self, change: &Change<Infrastructure>) -> DeploymentError {
        let Some(machine) = self.of(change) else { return pending().await };
        let mut states = self.state.subscribe();
        let lost = states.wait_for(|state| matches!(self.availability(machine, state), Availability::Lost { .. })).await;
        match lost.ok().map(|state| self.availability(machine, &state)) {
            Some(availability) => awaiting(change, format!("{} is {availability}", machine.id)),
            None => pending().await,
        }
    }

    async fn follow(&self) -> ! {
        let mut operations = pin!(self.claim.operations());
        while let Some(read) = operations.next().await {
            match read {
                Ok(state) => drop(self.state.send_replace(state)),
                Err(error) => tracing::warn!(error = %Report::new(error), "could not read whether the machines of this deployment are lost"),
            }
        }
        pending().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn awaiting(change: &Change<Infrastructure>, reason: String) -> DeploymentError { change.refused(None, Fault::Unfinished(Pending::Awaiting(reason))).into() }

impl Phase {
    fn of(run: &Run, address: &Address, event: Event<'_, Address, DeploymentError>) -> Self {
        match event {
            Event::Started { request, resumed } => Self::Started { request, resumed },
            Event::Waiting { needs, reason, retry_in } =>
                Self::Waiting { needs: needs.into_iter().map(|(address, wait)| (address.clone().into(), wait)).collect(), reason: reason.map(str::to_owned), retry_in },
            Event::Submitted { object } => Self::Submitted { object: object.map(str::to_owned) },
            Event::Ended(Ok(())) => Self::Completed,
            Event::Ended(Err(Unfinished::Failed(failure))) if failure.awaited().is_some() => Self::Pending { reason: failure.reason_at(address).to_string() },
            Event::Ended(Err(Unfinished::Failed(failure))) => Self::Failed { failure: Failure { message: failure.reason_at(address).to_string(), ..run.failure::<()>(failure, None) } },
            Event::Ended(Err(Unfinished::Withheld(needs))) => Self::Withheld { needs: needs.iter().map(|(address, wait)| (address.clone().into(), wait.clone())).collect() },
        }
    }
}
