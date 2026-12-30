use core::future::pending;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{BoxFuture, OptionFuture, join_all};
use futures::{FutureExt, StreamExt};
use itertools::Itertools;
use tokio::sync::watch;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::Docker;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::execution::{self, Event, Execution, Step, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::supervision::Stop;

use crate::changes::machine_address;
use crate::host::progress::{Phase, Progress};
use crate::host::{Run, boxed};
use crate::state::availability::{Availability, guards_itself};
use crate::state::work::filesystems::{DiskExport, FilesystemMount, Unexport, Unmount};
use crate::state::work::machines::Daemon;
use crate::state::work::servers::Server;
use crate::state::work::storage::{Filesystem, Volume};
use crate::state::work::workloads::Container;
use crate::state::work::{Infrastructure, Work};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, Failure};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Executor<'run> {
    pub run: &'run Run,
    pub claim: &'run Claim,
    pub machines: &'run [Machine] = &[],
    pub admitted: Option<&'run Id<{ Kind::Machine }>> = None,
    pub limits: BTreeMap<Option<Address>, NonZero<usize>> = BTreeMap::new(),
    pub settles: bool = false,
    pub patience: Option<Duration> = None,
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
        let Self { run, claim, machines, admitted, limits, settles, patience, drain, lost, engines } = self;
        let machines = Machines::new((machines, admitted), claim);
        let (superseded, stop) = (drain.unwrap_or_default(), CancellationToken::new());
        let (drain, nothing) = (superseded.child_token(), BTreeMap::new());
        let events = |address: &Address, event: Event<'_, Address, DeploymentError>| {
            matches!(event, Event::Failed(failure) if failure.is_superseded()).then(|| stop.cancel());
            let event = match event {
                Event::Withheld { .. } if superseded.is_cancelled() => Event::Withheld { needs: &nothing },
                event => event,
            };
            run.progressed(Progress::Change { address: address.clone(), phase: event.into() });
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
                        performed = boxed(|| perform(step)) => Some(performed),
                    };
                    match performed {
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
        let (address, state) = (change.address.clone(), self.claim.state());
        let graph = Graph::new([change], state.record(&address).map(|record| (&address, record)))?;
        let Execution { mut completed, mut unfinished } = self.execute(graph, command).await.uninterrupted()?;
        match (completed.pop_first(), unfinished.pop_first()) {
            (Some((_, outputs)), _) => Ok(outputs),
            (None, Some((_, Unfinished::Pending(error) | Unfinished::Failed(error)))) => Err(error.at(address)),
            (None, Some((_, Unfinished::Withheld(_))) | None) => Err(ChangeError { address, request: None, fault: Fault::Unfinished(Pending::Stopped) }.into()),
        }
    }
}

impl Executed {
    pub(crate) fn uninterrupted(self) -> Result<Execution<Infrastructure, DeploymentError>, DeploymentError> { self.ended.map_or(Ok(self.execution), Err) }

    pub(crate) fn completed(self) -> Result<BTreeMap<Address, Outputs<Infrastructure>>, DeploymentError> {
        let Execution { completed, unfinished } = self.uninterrupted()?;
        let errors = unfinished.into_iter().filter_map(|(address, unfinished)| match unfinished {
            Unfinished::Pending(error) | Unfinished::Failed(error) => Some(error.at(address)),
            Unfinished::Withheld(_) => None,
        });
        DeploymentError::all(errors).map(|()| completed)
    }
}

// --- [MACHINES]

struct Standing {
    availability: Availability,
    fenced: BTreeSet<Address>,
}

struct Machines<'run> {
    declared: (&'run [Machine], Option<&'run Id<{ Kind::Machine }>>),
    claim: &'run Claim,
    standing: watch::Sender<BTreeMap<&'run Name, Standing>>,
}

impl<'run> Machines<'run> {
    fn new(declared: (&'run [Machine], Option<&'run Id<{ Kind::Machine }>>), claim: &'run Claim) -> Self { Self { declared, claim, standing: watch::Sender::new(standing(declared, &claim.state())) } }

    fn require(&self, change: &Change<Infrastructure>) -> Result<(), DeploymentError> {
        let machines = self.standing.borrow();
        let on = machine_of(change).and_then(|name| Some((name, machines.get(name)?)));
        let subject = change.address.on_machine().1;
        let writer = on.filter(|_| change.action != Action::Remove).and_then(|(name, Standing { fenced, .. })| Some((name, fenced.iter().find(|writer| subject.starts_with(writer.on_machine().1))?)));
        writer.map_or(Ok(()), |(name, writer)| Err(unfinished(change, format!("{writer} is fenced on {}, as it went on elsewhere", machine_address(name, None)))))?;
        let refused = on.map(|(name, Standing { availability, .. })| (name, availability)).filter(|(_, availability)| match change.action {
            Action::Create => !availability.accepts_work(),
            Action::Keep | Action::Check | Action::Read | Action::Adopt | Action::Update | Action::Replace | Action::Remove | Action::Run => !availability.retains_work(),
        });
        refused.map_or(Ok(()), |(name, availability)| Err(waiting(change, name, availability)))
    }

    async fn lost(&self, change: &Change<Infrastructure>) -> DeploymentError {
        let Some(name) = machine_of(change) else { return pending().await };
        let mut machines = self.standing.subscribe();
        let lost = machines.wait_for(|machines| matches!(machines.get(name), Some(Standing { availability: Availability::Lost { .. }, .. }))).await;
        match lost.ok().and_then(|machines| Some(machines.get(name)?.availability.clone())) {
            Some(availability) => waiting(change, name, &availability),
            None => pending().await,
        }
    }

    async fn follow(&self) -> ! {
        let mut operations = pin!(self.claim.operations());
        while let Some(read) = operations.next().await {
            match read {
                Ok(state) => drop(self.standing.send_replace(standing(self.declared, &state))),
                Err(error) => tracing::warn!(error = %Report::new(error), "could not read whether the machines of this deployment are lost"),
            }
        }
        pending().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn standing<'run>((declared, admitted): (&'run [Machine], Option<&Id<{ Kind::Machine }>>), state: &Snapshot) -> BTreeMap<&'run Name, Standing> {
    let standing = declared.iter().map(|machine| {
        let fenced = state.condition(machine.id.name()).into_iter().flat_map(|condition| condition.fences.keys());
        let fenced = fenced.filter(|writer| !guards_itself(writer) && !writer.on_machine().1.is_empty()).cloned().collect();
        let availability = if admitted == Some(&machine.id) { Availability::Active } else { state.availability(machine) };
        (machine.id.name(), Standing { availability, fenced })
    });
    standing.collect()
}

fn machine_of(change: &Change<Infrastructure>) -> Option<&Name> {
    match (change.address.on_machine(), &change.work) {
        (_, Work::Membership(_)) if change.action == Action::Remove => None,
        ((Some(name), _), _) => Some(name),
        (_, Work::Container(Container { on: Some(target), .. }) | Work::Volume(Volume { on: Some(target), .. })) => target.try_as_machine_ref().map(Id::name),
        (_, Work::Server(Server { on, .. })) => on.iter().exactly_one().ok().map(Id::name),
        (_, Work::Daemon(Daemon { on: Some(machine), .. }) | Work::Filesystem(Filesystem { on: machine, .. })) => Some(machine.name()),
        (_, Work::Export(DiskExport { on, .. }) | Work::Unexport(Unexport { from: on, .. }) | Work::Mount(FilesystemMount { on, .. }) | Work::Unmount(Unmount { on })) => Some(on.name()),
        _ => None,
    }
}

fn waiting(change: &Change<Infrastructure>, name: &Name, availability: &Availability) -> DeploymentError { unfinished(change, format!("{} is {availability}", machine_address(name, None))) }

fn unfinished(change: &Change<Infrastructure>, reason: String) -> DeploymentError {
    ChangeError { address: change.address.clone(), request: None, fault: Fault::Unfinished(Pending::Awaiting(reason)) }.into()
}

impl From<Event<'_, Address, DeploymentError>> for Phase {
    fn from(event: Event<'_, Address, DeploymentError>) -> Self {
        match event {
            Event::Started { request, resumed } => Self::Started { request, resumed },
            Event::Waiting { needs, reason, retry_in } =>
                Self::Waiting { needs: needs.into_iter().map(|(address, wait)| (address.clone().into(), wait)).collect(), reason: reason.map(str::to_owned), retry_in },
            Event::Submitted { object } => Self::Submitted { object: object.map(str::to_owned) },
            Event::Completed => Self::Completed,
            Event::Pending(failure) => Self::Pending { reason: Report::new(failure).to_string() },
            Event::Failed(failure) => Self::Failed { failure: Failure::new(failure, None) },
            Event::Withheld { needs } => Self::Withheld { needs: needs.iter().map(|(address, wait)| (address.clone().into(), wait.clone())).collect() },
        }
    }
}
