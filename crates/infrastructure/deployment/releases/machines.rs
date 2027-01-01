use core::future::ready;
use core::iter;
use core::mem::take;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::stream::{self, Stream, StreamExt};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::machine::Machine;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_placement::services::reverse_proxy;
use zirbana_provisioning::errors::{ChangeError, Fault, StepError};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::procedure::{Awaited, Cause, Withdrawal};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::{Partition, Scope};

use self::stages::Lifecycle;
use crate::DeploymentError;
use crate::changes::execution::Executor;
use crate::host::{boxed, take_turns};
use crate::observation::ticks;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::volumes::VolumeEntry;
use crate::state::work::lifecycle::{Downtime, MachineAddition, MachineChange, MachineLoss, MachineOperation, MachineStage, OpenOperation};
use crate::state::work::steps::operation_timeout;
use crate::state::work::{Infrastructure, Work};

// --- [MODULES] -------------------------------------------------------------------------

mod losses;
mod replacements;
pub(crate) mod resizes;
mod stages;
pub mod updates;

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_secs(10);
const PROGRESS: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, derive_more::From)]
pub(crate) enum MachineRequest {
    #[default]
    Continuation,
    Begun(Uuid),
    #[from(MachineOperation, MachineAddition, MachineLoss, MachineChange)]
    Operation(MachineOperation),
    Withdrawal(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [TURNS]

impl<'run> Operator<'run> {
    pub(crate) async fn advance_machines(&self) -> Result<(), DeploymentError> {
        let requested = requests(&self.partition().await?, &self.environment.machines);
        take_turns(stream::select(ticks(PAUSE).map(drop), requested).then(async |()| self.run.bounded(async || self.due_turns().await).await)).await
    }

    async fn due_turns(&self) -> Result<Vec<(&'run Id<{ Kind::Machine }>, impl Future<Output = Result<(), DeploymentError>>)>, DeploymentError> {
        const ORDERED: Duration = Duration::from_mins(1);
        let state = self.state().await?;
        let mut losses = self.losses(&state).await?;
        let due = self.environment.machines.iter().filter_map(|machine| {
            let beginning = losses.remove(&machine.id).map(MachineOperation::from).or_else(|| state.target(machine).resumed().map(MachineOperation::from));
            let request = match (beginning, state.machine_operation(machine.id.name())) {
                (None, None) => return None,
                (Some(operation), _) => operation.into(),
                (None, Some(OpenOperation { request, operation: MachineOperation::Addition(MachineAddition::Build), stage: MachineStage::Installing })) if request.withdrawal().is_none() =>
                    (request.at + ORDERED < Timestamp::now()).then(|| MachineRequest::Withdrawal("the build that ordered it is gone".to_owned()))?,
                (None, Some(_)) => MachineRequest::Continuation,
            };
            Some((machine, request))
        });
        let due = due.collect::<Vec<_>>();
        let is_beginning = due.iter().any(|(_, request)| matches!(request, MachineRequest::Operation(operation) if operation.is_disturbing()));
        let updating = if is_beginning || disturbed(&state, &self.environment.machines, None).is_some() { None } else { self.next_update(&state).await? };
        let turns = updating.map(|machine| (machine, MachineChange::Update.into())).into_iter().chain(due).map(|(machine, mut request)| {
            let turn = async move || {
                let run = self.run.renewed().within(limit(machine).try_into().ok());
                self.with_run(&run).turn_machine(machine, &mut request, Duration::ZERO).await.map_err(|error| error.at(&machine.id))
            };
            (&machine.id, boxed(turn))
        });
        Ok(turns.collect())
    }
}

pub(crate) fn requests(partition: &Partition, machines: &[Machine]) -> impl Stream<Item = ()> + use<> {
    const POLL: Duration = Duration::from_secs(1);
    let (partition, scope) = (partition.clone(), Scope::default().reading(machines.iter().map(operation)));
    let reading = partition.changes(&scope, POLL).then(move |_| {
        let (partition, scope) = (partition.clone(), scope.clone());
        async move { partition.read::<Address, Snapshot>(&scope).await.map_or_default(|read| requested(&Snapshot::from(&read))) }
    });
    let beginning = reading.scan(BTreeSet::new(), |known, requested| {
        let is_new = !requested.is_subset(known);
        *known = requested;
        ready(Some(is_new))
    });
    beginning.filter(|is_new| ready(*is_new)).map(drop)
}

fn requested(state: &Snapshot) -> BTreeSet<(Uuid, bool)> {
    let open = state.operations.values().filter_map(Record::open);
    open.filter(|request| request.withdrawal().is_some() || request.receipt.is_none()).map(|request| (request.id, request.withdrawal().is_some())).collect()
}

// --- [CHANGES]

impl Operator<'_> {
    pub(crate) async fn request_machine(&self, seen: &Snapshot, machine: &Machine, request: MachineRequest) -> Result<(), DeploymentError> {
        let address = operation(machine);
        let last = |state: &Snapshot| state.record(&address).and_then(Record::last).map(|request| request.id);
        let requesting = async |claimed: &Claimed<'_>| if last(&claimed.state()) == last(seen) { claimed.enter(machine, request).await.map(drop) } else { Ok(()) };
        self.claimed(Scope::write([&address]), format_args!("say whether {} is needed", machine.id), requesting).await
    }

    pub(crate) async fn change_machine(&self, machine: &Machine, mut request: MachineRequest) -> Result<(), DeploymentError> {
        const TURN: Duration = Duration::from_secs(9);
        loop {
            let Err(failure) = self.turn_machine(machine, &mut request, TURN).await else { return Ok(()) };
            let Some(pause) = self.state().await?.machine_operation(machine.id.name()).and_then(|open| pause(open, &failure)) else { return Err(failure) };
            tracing::info!(machine = %machine.id, reason = %failure, "looks again soon");
            for (part, advanced) in [("an open restore", self.continue_restores().await), ("a failover", Box::pin(self.advance_failovers()).await)] {
                advanced.unwrap_or_else(|failure| tracing::warn!(machine = %machine.id, error = %failure, "{part} does not go on"));
            }
            self.run.pause(pause).await?;
        }
    }

    pub(crate) async fn turn_machine(&self, machine: &Machine, request: &mut MachineRequest, patience: Duration) -> Result<(), DeploymentError> {
        let own = operation(machine);
        let is_rejected = |failure: &DeploymentError| {
            failure.causes().any(|cause| matches!(cause.exact::<ChangeError<Address>>(), Some(ChangeError { address, fault: Fault::Rejected { .. }, .. }) if *address == own))
        };
        loop {
            let state = self.state().await?;
            if let MachineRequest::Begun(begun) = request {
                let begun = state.record(&own).and_then(|record| record.requests().find(|request| request.id == *begun));
                match begun.ok_or_else(|| DeploymentError::refused(&machine.id, "went over to another change meanwhile. `zirbana machine status` shows it"))? {
                    open if open.is_open() => (),
                    ended => return ended.rejection().map_or(Ok(()), |reason| Err(DeploymentError::refused(&machine.id, format_args!("does not change: {reason}")))),
                }
            }
            let scope = self.change_scope(&state, machine, request);
            let turned = self.claimed_as_planned(scope.clone(), format_args!("change {}", machine.id), async |claimed| claimed.advance_change(machine, request, patience).await).await;
            let is_over = match &turned {
                Ok(()) => !matches!(request, MachineRequest::Operation(_)),
                Err(failure) if is_rejected(failure) => false,
                Err(failure) => failure.awaited().is_none() || self.change_scope(&self.state().await?, machine, request).excess(&scope).is_none(),
            };
            if is_over {
                return turned;
            }
        }
    }

    fn change_scope(&self, state: &Snapshot, machine: &Machine, request: &MachineRequest) -> Scope {
        let (own, open) = (operation(machine), state.machine_operation(machine.id.name()));
        if matches!(request, MachineRequest::Withdrawal(_)) || !open.is_some_and(|open| open.stage.claims_workloads()) {
            return Scope::write([own]);
        }
        let mounted = state.volumes.on(machine.id.name()).map(VolumeEntry::owner);
        self.scope_of(state, &machine.id).writing(iter::once(own).chain(mounted))
    }
}

impl Claimed<'_> {
    async fn enter(&self, machine: &Machine, request: MachineRequest) -> Result<MachineRequest, DeploymentError> {
        let (address, resumed) = (operation(machine), self.state().target(machine).resumed());
        match request {
            MachineRequest::Operation(requested) => self.claim.record(&address, |record| begin(record, machine, requested, resumed)).await?,
            MachineRequest::Withdrawal(reason) => self.claim.record(&address, |record| withdraw(record, machine, reason)).await?,
            entered @ (MachineRequest::Begun(_) | MachineRequest::Continuation) => Ok(entered),
        }
    }

    async fn advance_change(&self, machine: &Machine, request: &mut MachineRequest, patience: Duration) -> Result<(), DeploymentError> {
        *request = self.enter(machine, take(request)).await?;
        let state = self.state();
        let Some(open) = state.machine_operation(machine.id.name()) else { return Ok(()) };
        let keeps_claim = *open.operation == MachineOperation::Addition(MachineAddition::Build);
        let patience = (patience.is_zero() || !keeps_claim).then_some(patience);
        let lifecycle = Lifecycle { claimed: *self, machine };
        Executor { claimed: self.context(), patience, .. }.perform(open.request.resumed(operation(machine)), async |step| boxed(|| lifecycle.advance(step)).await).await.map(drop)
    }
}

// --- [RECORDS]

impl Snapshot {
    pub(crate) fn needs(&self, machine: &Machine) -> bool {
        let on = ComputeTarget::from(machine.id.clone());
        let own_proxy = reverse_proxy(Some(machine.id.name()), |engine| engine).address();
        self.replicas.values().any(|replicas| replicas.stands_on(&on))
            || self.programs_on(&machine.id).any(|workload| workload != own_proxy)
            || self.volumes.local_to(machine.id.name()).next().is_some()
            || self.entrance(&machine.id).is_some()
            || self.backends().contains_key(&on)
            || self.machine_operation(machine.id.name()).is_some_and(|open| !matches!(open.stage, MachineStage::Serving { .. }))
    }
}

fn begin(record: &mut Record<Infrastructure>, machine: &Machine, requested: MachineOperation, resumed: Option<MachineChange>) -> Result<MachineRequest, DeploymentError> {
    let open = OpenOperation::of(record);
    if let Some((work, stage)) = open.and_then(|open| open.joined(&requested)) {
        let revised = stage.map_or(Ok(()), |stage| record.revise(|_: MachineStage| Ok::<_, Fault>(stage)));
        revised.map_err(|fault| DeploymentError::refused(&machine.id, format_args!("cannot begin again, as {fault}")))?;
        let joined = record.open_mut().map(|open| {
            open.work = work.into();
            open.id
        });
        return Ok(joined.map_or_default(MachineRequest::Begun));
    }
    let requested = requested.resuming(open.map_or(resumed, |open| open.resumable()));
    if open.is_none_or(|open| open.gives_way()) {
        record.reject(Withdrawal::Superseded.to_string());
        return Ok(MachineRequest::Begun(record.intend(&operation(machine), Request::new(Action::Run, requested))?));
    }
    let former = record.open_mut().and_then(|open| open.state.try_as_open_mut());
    former.into_iter().for_each(|open| _ = open.withdrawal.get_or_insert(Withdrawal::Superseded));
    Ok(MachineRequest::Operation(requested))
}

fn withdraw(record: &mut Record<Infrastructure>, machine: &Machine, reason: String) -> Result<MachineRequest, DeploymentError> {
    let open = OpenOperation::of(record).map(|open| open.operation).filter(|operation| !matches!(operation, MachineOperation::Loss(_))).cloned();
    let withdrawn = open.map_or(Ok(()), |operation| record.withdraw(reason, |stage: MachineStage, cause: Cause<'_, DeploymentError>| stage.undo(&operation, cause)));
    record.current.iter_mut().chain(&mut record.latest).for_each(|request| {
        if let Work::MachineOperation(MachineOperation::Loss(loss)) = &mut request.work {
            loss.resumes = None;
        }
    });
    withdrawn.map(|()| MachineRequest::Continuation).map_err(|fault| DeploymentError::refused(&machine.id, format_args!("cannot return now, as {fault}")))
}

fn pause(open: OpenOperation<'_>, failure: &DeploymentError) -> Option<Duration> {
    let is_timed = failure.awaited().is_some() && open.request.waiting().is_some_and(|waiting| waiting.awaited == Awaited::After);
    match failure.holder() {
        Some(_) => Some(PAUSE),
        None if is_timed && open.stage.downtime() == Downtime::Limited => Some(Duration::ZERO),
        None => is_timed.then_some(PAUSE),
    }
}

fn operation(machine: &Machine) -> Address { Address::from(&machine.id).operation() }
fn limit(machine: &Machine) -> Duration { operation_timeout(&(&machine.id).into()) }
fn is_overdue(machine: &Machine, since: Timestamp, now: Timestamp) -> bool { Duration::try_from(now.duration_since(since)).is_ok_and(|elapsed| elapsed > limit(machine)) }

fn disturbed<'run>(state: &Snapshot, machines: &'run [Machine], except: Option<&Id<{ Kind::Machine }>>) -> Option<&'run Machine> {
    machines.iter().find(|machine| except != Some(&machine.id) && state.machine_operation(machine.id.name()).is_some_and(|open| open.operation.is_disturbing()))
}
