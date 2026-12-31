use core::future::ready;
use core::iter;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::stream::{self, FuturesUnordered, Stream, StreamExt};
use jiff::Timestamp;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::machine::Machine;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_placement::services::reverse_proxy;
use zirbana_provisioning::errors::{ChangeError, Fault};
use zirbana_provisioning::graph::{Action, Change, Reason};
use zirbana_provisioning::procedure::Cause;
use zirbana_provisioning::record::{Awaited, Record, Request};
use zirbana_state::{Partition, Scope, StateFailure};

use self::stages::Lifecycle;
use crate::DeploymentError;
use crate::changes::execution::Executor;
use crate::continuity::refused;
use crate::host::boxed;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::availability::Vacancy;
use crate::state::volumes::VolumeEntry;
use crate::state::work::Infrastructure;
use crate::state::work::lifecycle::{Downtime, MachineAddition, MachineChange, MachineLoss, MachineOperation, MachineStage, OpenOperation};
use crate::state::work::steps::operation_timeout;

// --- [MODULES] -------------------------------------------------------------------------

mod losses;
mod replacements;
pub(crate) mod resizes;
mod stages;
pub mod updates;

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_secs(10);

const PROGRESS: Duration = Duration::from_secs(1);

const TURN: Duration = Duration::from_secs(9);

const ORDERED: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wanted {
    Member,
    Gone,
}

struct Turn<'run> {
    machine: &'run Machine,
    task: Task,
    is_disturbing: bool,
}

enum Task {
    Change(Option<MachineOperation>),
    Return,
}

impl<'run> Turn<'run> {
    const fn updates(&self) -> bool { matches!(self.task, Task::Change(Some(MachineOperation::Change(MachineChange::Update)))) }

    async fn take(self, operator: &Operator<'_>) -> (&'run Machine, Result<(), DeploymentError>) {
        let Self { machine, task, .. } = self;
        let run = operator.run.renewed().within(limit(machine).try_into().ok());
        let operator = operator.with_run(&run);
        let taken = match task {
            Task::Change(requested) => operator.change_machine(machine, requested, Some(Duration::ZERO)).await,
            Task::Return => operator.return_machine(machine, "the build that ordered it is gone", Some(Duration::ZERO)).await,
        };
        (machine, taken)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [TURNS]

impl<'run> Operator<'run> {
    pub(crate) async fn advance_machines(&self) -> Result<(), DeploymentError> {
        let pauses = stream::unfold(Duration::ZERO, async |pause| {
            sleep(pause).await;
            Some(((), PAUSE))
        });
        let requested = requests(&self.partition().await?, &self.environment.machines);
        let mut looks = pin!(stream::select(pauses, requested).then(async |()| self.run.bounded(async || self.due_turns().await).await));
        let (mut turns, mut underway) = (FuturesUnordered::new(), BTreeMap::new());
        let (mut failures, mut unread) = (BTreeMap::new(), None);
        loop {
            tokio::select! {
                Some(due) = looks.next() => match due {
                    Ok(mut due) => {
                        let is_disturbed = underway.values().any(|&is_disturbing| is_disturbing);
                        due.retain(|turn| !(underway.contains_key(&turn.machine.id) || is_disturbed && turn.updates()));
                        underway.extend(due.iter().map(|turn| (&turn.machine.id, turn.is_disturbing)));
                        turns.extend(due.into_iter().map(|turn| turn.take(self)));
                        unread = None;
                    }
                    Err(failure) => unread = Some(failure),
                },
                Some((machine, turn)) = turns.next() => {
                    underway.remove(&machine.id);
                    failures.remove(&machine.id);
                    failures.extend(turn.err().map(|error| (&machine.id, error.at(&machine.id))));
                }
            }
            if turns.is_empty() {
                return DeploymentError::all(failures.into_values().chain(unread));
            }
        }
    }

    async fn due_turns(&self) -> Result<Vec<Turn<'run>>, DeploymentError> {
        let state = self.state().await?;
        let mut losses = self.losses(&state).await?;
        let turns = self.environment.machines.iter().filter_map(|machine| {
            let open = state.machine_operation(machine.id.name());
            let beginning = losses.remove(&machine.id).map(MachineOperation::from).or_else(|| state.resumed(&machine.id).map(MachineOperation::from));
            let is_disturbing = beginning.as_ref().or(open.map(|open| open.operation))?.is_disturbing();
            let task = match open.filter(|open| beginning.is_none() && is_ordered_for_a_build(*open)) {
                Some(open) => (open.request.at + ORDERED < Timestamp::now()).then_some(Task::Return)?,
                None => Task::Change(beginning),
            };
            Some(Turn { machine, task, is_disturbing })
        });
        let turns = turns.collect::<Vec<_>>();
        let updating = if turns.iter().any(|turn| turn.is_disturbing) { None } else { self.next_update(&state).await? };
        Ok(turns.into_iter().chain(updating.map(|machine| Turn { machine, task: Task::Change(Some(MachineChange::Update.into())), is_disturbing: true })).collect())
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
    open.filter(|request| request.withdrawal.is_some() || request.receipt.is_none()).map(|request| (request.id, request.withdrawal.is_some())).collect()
}

// --- [CHANGES]

impl Operator<'_> {
    pub(crate) async fn change_machine(&self, machine: &Machine, mut requested: Option<MachineOperation>, patience: Option<Duration>) -> Result<(), DeploymentError> {
        let is_requested = requested.is_some();
        let is_withdrawn = |failure: &DeploymentError| matches!(failure.find::<ChangeError<Address>>(), Some(ChangeError { fault: Fault::Rejected { .. }, .. }));
        let within = if requested == Some(MachineOperation::Addition(MachineAddition::Build)) { patience } else { Some(patience.unwrap_or(TURN)) };
        let mut own = None;
        loop {
            let failure = match self.turn_machine(machine, &mut requested, within).await {
                Err(failure) if is_requested || !is_withdrawn(&failure) => failure,
                Err(_) | Ok(()) => break Ok(()),
            };
            let state = self.state().await?;
            let open = state.machine_operation(machine.id.name());
            own = own.or_else(|| open.filter(|_| is_requested && requested.is_none()).map(|open| open.request.id));
            let Some(pause) = open.filter(|_| patience.is_none()).and_then(|open| pause(open, &failure)) else { break Err(failure) };
            tracing::info!(machine = %machine.id, reason = %Report::new(failure), "looks again soon");
            let restored = self.continue_restores().await;
            restored.unwrap_or_else(|failure| tracing::warn!(machine = %machine.id, error = %Report::new(failure), "an open restore does not go on"));
            let followed = Box::pin(self.advance_failovers()).await;
            followed.unwrap_or_else(|failure| tracing::warn!(machine = %machine.id, error = %Report::new(failure), "a failover does not go on"));
            self.run.pause(pause).await?;
            let Some(own) = own else { continue };
            let state = self.state().await?;
            match state.record(&operation(machine)).and_then(|record| record.current.iter().chain(&record.latest).find(|request| request.id == own)) {
                None => break Err(refused(&machine.id, "went over to another change meanwhile. `zirbana machine status` shows it")),
                Some(Request { outcome: Some(ended), .. }) => break ended.result.as_ref().map(drop).map_err(|reason| refused(&machine.id, format_args!("does not change: {reason}"))),
                Some(Request { outcome: None, .. }) => (),
            }
        }
    }

    async fn turn_machine(&self, machine: &Machine, requested: &mut Option<MachineOperation>, patience: Option<Duration>) -> Result<(), DeploymentError> {
        loop {
            let granted = self.change_scope(&self.state().await?, machine, requested.as_ref());
            let turn = async |claimed: &Claimed<'_>| claimed.advance_change(machine, requested.take(), patience).await;
            let Err(failure) = self.claimed_as_planned(granted.clone(), format_args!("change {}", machine.id), turn).await else { break Ok(()) };
            let needed = self.change_scope(&self.state().await?, machine, requested.as_ref());
            if !failure.is_awaited() || needed.excess(&granted).is_none() {
                break Err(failure);
            }
        }
    }

    pub(crate) async fn return_machine(&self, machine: &Machine, reason: &str, patience: Option<Duration>) -> Result<(), DeploymentError> {
        let address = operation(machine);
        let withdrawing = async |claimed: &Claimed<'_>| {
            let withdrawn = claimed.claim.record(&address, |record| match OpenOperation::of(record).map(|open| open.operation) {
                Some(MachineOperation::Addition(_) | MachineOperation::Change(_)) => withdraw(record, reason),
                Some(MachineOperation::Loss(_)) | None => {
                    resume_nothing(record);
                    Ok(())
                }
            });
            withdrawn.await?.map_err(|fault| refused(&machine.id, format_args!("cannot return now, as {fault}")))
        };
        self.claimed(Scope::write([&address]), format_args!("return {}", machine.id), withdrawing).await?;
        self.change_machine(machine, None, patience).await
    }

    pub(crate) async fn request_machine(&self, machine: &Machine, wanted: Wanted) -> Result<Vacancy, DeploymentError> {
        let (address, holder) = (operation(machine), self.host.claimant(format_args!("say whether {} is needed", machine.id)));
        let claim = match self.store().await?.open(self.name(), Scope::write([&address]), &holder).await {
            Err(held @ StateFailure::Held { .. }) => return Ok(Vacancy::Waiting { reason: held.to_string() }),
            opened => opened?,
        };
        let is_there = claim.state().server(&machine.id).is_some();
        let requested = claim.record(&address, |record| request(record, machine, is_there, wanted)).await;
        claim.finish(requested.map_err(DeploymentError::from).flatten()).await
    }

    fn change_scope(&self, state: &Snapshot, machine: &Machine, requested: Option<&MachineOperation>) -> Scope {
        let open = state.machine_operation(machine.id.name());
        let first = requested.or(open.map(|open| open.operation)).map(|operation| operation.first(false));
        let own = operation(machine);
        if !open.and_then(|open| open.stage).into_iter().chain(&first).any(|stage| stage.properties().claims_workloads) {
            return Scope::write([own]);
        }
        let mounted = state.volumes.on(machine.id.name()).map(VolumeEntry::owner);
        self.scope_of(state, &machine.id).writing(iter::once(own).chain(mounted))
    }
}

impl Claimed<'_> {
    async fn advance_change(&self, machine: &Machine, requested: Option<MachineOperation>, patience: Option<Duration>) -> Result<(), DeploymentError> {
        let (address, state) = (operation(machine), self.state());
        let change = match (state.machine_operation(machine.id.name()), requested) {
            (None, None) => return Ok(()),
            (Some(open), None) => open.request.resumed(address),
            (Some(open), Some(requested)) if let Some((work, stage)) = open.joined(&requested) => {
                let joining = self.claim.record(&address, |record| {
                    stage.map_or(Ok(()), |stage| record.revise(|_: MachineStage| Ok::<_, Fault>(stage)))?;
                    record.amend(work).map(|open| open.resumed(address.clone()))
                });
                joining.await?.map_err(|fault| refused(&machine.id, format_args!("cannot begin again, as {fault}")))?
            }
            (open, Some(requested)) => {
                let work = match requested {
                    MachineOperation::Loss(loss) => MachineLoss { resumes: open.map_or_else(|| state.resumed(&machine.id), |open| open.resumable()), ..loss }.into(),
                    requested => requested,
                };
                let basis = state.record(&address).and_then(Record::basis);
                Change { address, action: Action::Run, reason: Reason::Requested, work: work.into(), basis, supersedes: true, .. }
            }
        };
        let lifecycle = Lifecycle { claimed: *self, machine, is_requested: patience.is_none_or(|patience| !patience.is_zero()) };
        Executor { claimed: self.context(), patience, .. }.perform(change, async |step| boxed(|| lifecycle.advance(step)).await).await.map(drop)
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
            || self.machine_operation(machine.id.name()).is_some()
    }
}

fn request(record: &mut Record<Infrastructure>, machine: &Machine, is_there: bool, wanted: Wanted) -> Result<Vacancy, DeploymentError> {
    let waiting = |reason: &str| Ok(Vacancy::Waiting { reason: reason.to_owned() });
    let (requested, reason, obstacle) = match wanted {
        Wanted::Member => (MachineOperation::from(MachineAddition::Capacity), "the machine is needed again", "its server is being given back"),
        Wanted::Gone => (MachineChange::Retirement.into(), "nothing needs the machine any more", "it is on its way back"),
    };
    let Some(OpenOperation { request, operation, stage }) = OpenOperation::of(record) else {
        match (wanted, is_there) {
            (Wanted::Member, true) => resume_nothing(record),
            (Wanted::Gone, false) => (),
            (Wanted::Member, false) | (Wanted::Gone, true) => record.intend(&operation(machine), Request::new(Action::Run, requested)).map(drop).map_err(|open| refused(&machine.id, open))?,
        }
        return Ok(Vacancy::Ready);
    };
    let (is_withdrawn, is_back) = (request.withdrawal.is_some(), matches!(stage, Some(MachineStage::Returning { .. } | MachineStage::Serving { .. })));
    let stays = match operation {
        MachineOperation::Addition(_) => !is_withdrawn && !matches!(stage, Some(MachineStage::Removing { .. })),
        MachineOperation::Change(MachineChange::Retirement) => is_withdrawn || is_back,
        MachineOperation::Loss(_) | MachineOperation::Change(_) => return waiting("another change of it is open"),
    };
    let is_met = stays == (wanted == Wanted::Member) || !is_withdrawn && !is_back && withdraw(record, reason).is_ok();
    if is_met { Ok(Vacancy::Ready) } else { waiting(obstacle) }
}

fn withdraw(record: &mut Record<Infrastructure>, reason: &str) -> Result<(), Fault> {
    let operation = record.open().and_then(Request::work_of::<MachineOperation>).cloned().ok_or(Fault::Stale)?;
    record.withdraw(reason.to_owned(), |stage, cause: Cause<'_, DeploymentError>| operation.undo(stage, cause))
}

fn resume_nothing(record: &mut Record<Infrastructure>) {
    let requests = record.current.iter_mut().chain(&mut record.latest);
    requests.for_each(|request| {
        if let Some(MachineOperation::Loss(loss)) = request.work_of::<MachineOperation>() {
            request.work = MachineOperation::from(MachineLoss { resumes: None, ..loss.clone() }).into();
        }
    });
}

fn is_ordered_for_a_build(open: OpenOperation<'_>) -> bool {
    let is_kept = open.request.withdrawal.is_none() && matches!(open.stage, None | Some(MachineStage::Installing));
    is_kept && *open.operation == MachineOperation::Addition(MachineAddition::Build)
}

fn pause(open: OpenOperation<'_>, failure: &DeploymentError) -> Option<Duration> {
    let is_timed = failure.is_awaited() && open.request.waiting().is_some_and(|waiting| waiting.awaited == Awaited::Time);
    match failure {
        DeploymentError::Store(StateFailure::Held { .. }) => Some(PAUSE),
        _ if is_timed && open.stage.is_some_and(|stage| stage.properties().downtime == Downtime::Limited) => Some(Duration::ZERO),
        _ => is_timed.then_some(PAUSE),
    }
}

fn operation(machine: &Machine) -> Address { Address::from(&machine.id).operation() }

fn limit(machine: &Machine) -> Duration { operation_timeout(&(&machine.id).into()) }

fn is_overdue(machine: &Machine, since: Timestamp, now: Timestamp) -> bool { Duration::try_from(now.duration_since(since)).is_ok_and(|elapsed| elapsed > limit(machine)) }

fn disturbed<'run>(state: &Snapshot, machines: &'run [Machine], except: &Id<{ Kind::Machine }>) -> Option<&'run Machine> {
    machines.iter().find(|machine| machine.id != *except && state.machine_operation(machine.id.name()).is_some_and(|open| open.operation.is_disturbing()))
}
