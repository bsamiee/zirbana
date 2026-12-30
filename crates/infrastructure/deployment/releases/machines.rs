use core::future::ready;
use core::pin::pin;
use core::time::Duration;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::stream::{self, FuturesUnordered, Stream, StreamExt};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{Machine, StorageDisposition};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::ObjectReference;
use zirbana_compute::fencing::Ending;
use zirbana_maintenance::Boot;
use zirbana_provisioning::errors::{ChangeError, Fault};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Until};
use zirbana_provisioning::record::{Awaited, Record, Request};
use zirbana_service_manager::ServiceId;
use zirbana_state::{Partition, Scope, StateFailure};

use self::updates::Window;
use super::{Outcome, Unfinished, claimed_by, converge, converge_machine, standing};
use crate::DeploymentError;
use crate::changes::execution::Executor;
use crate::changes::operation_timeout;
use crate::clusters;
use crate::continuity::recovery::settle_for;
use crate::continuity::{failover, lost_machine, refused};
use crate::definition::target;
use crate::host::{Host, Run, boxed};
use crate::machines::fencing::{FenceError, end_unrecorded, fence, lift, objection};
use crate::machines::filesystems::exports;
use crate::machines::servers;
use crate::network::ingress;
use crate::operator::Operator;
use crate::plan::graph::Unclaimed;
use crate::services::hosted;
use crate::state::availability::{Condition, Evidence, Fenced, Vacancy, guards_itself};
use crate::state::volumes::VolumeEntry;
use crate::state::work::lifecycle::{AdditionStage, ChangeStage, LossStage, MachineAddition, MachineChange, MachineLoss, Successor};
use crate::state::work::machines::MachineOrder;
use crate::state::work::{Infrastructure, Receipt, Resource, Work};
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod additions;
pub(crate) mod changes;
pub(crate) mod recovery;
pub(crate) mod replacements;
pub(crate) mod resizes;
pub mod updates;

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_secs(10);

const TURN: Duration = Duration::from_secs(9);

const RECHECK: Duration = Duration::from_mins(5);

const ORDERED: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wanted {
    Member,
    Gone,
}

struct Lifecycle<'run> {
    run: &'run Run,
    operator: &'run Operator<'run>,
    environment: &'run Environment,
    claim: &'run Claim,
    machine: &'run Machine,
    is_requested: bool,
}

impl Lifecycle<'_> {
    const fn name(&self) -> &Name { self.machine.id.name() }

    async fn advance(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        match step.change.work.clone() {
            Work::MachineAddition(addition) => self.add(step, &addition).await,
            Work::MachineLoss(loss) => self.recover(step, &loss).await,
            Work::MachineChange(change) => self.change(step, change).await,
            _ => Err(refused(self.name(), "has a record of another kind where its changes stand")),
        }
    }

    fn widened<Stage, Outcome>(&self, stage: Stage) -> Next<Stage, Outcome> {
        if self.claim.writes(&Address::from(&self.machine.id)) { Next::Stage(stage) } else { resting(stage, "it claims what the machine holds next") }
    }

    // --- [SERVER]

    async fn answers(&self, state: &Snapshot) -> bool {
        let connecting = async {
            let client = self.operator.connections(self.environment).open(self.machine, state.into()).await?;
            Ok::<_, DeploymentError>(Boot::observe(&client.into()).await?)
        };
        timeout(PAUSE, connecting).await.is_ok_and(|answer| answer.is_ok())
    }

    async fn replace(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, former: &ObjectReference) -> Result<(), DeploymentError> {
        self.retire(step, former, None).await?;
        self.order().await
    }

    async fn order(&self) -> Result<(), DeploymentError> {
        let down = self.install().await?;
        down.iter().for_each(|(owner, reason)| tracing::warn!(machine = %self.machine.id, %owner, reason, "does not run on a new server yet"));
        Ok(())
    }

    fn unsettled(&self, state: &Snapshot) -> Option<String> {
        let address = Address::from(&self.machine.id);
        let is_unsettled = |(recorded, record): &(&Address, &Record<Infrastructure>)| address.contains(recorded) && (!record.abandoned.is_empty() || record.open().is_some_and(Request::is_sent));
        state.records.iter().find(is_unsettled).map(|(order, _)| format!("{order} has an order that nobody settled. Settle it first"))
    }

    async fn obstacle(&self, state: &Snapshot) -> Result<Option<String>, DeploymentError> {
        match self.unsettled(state) {
            Some(unsettled) => Ok(Some(unsettled)),
            None => objection(self.operator, self.environment, self.claim, self.machine, Ending::Deletion).await,
        }
    }

    async fn retire(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, former: &ObjectReference, successor: Option<&Successor>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let Some(order) = server(&state, self.machine).filter(|server| *server == former).and_then(|_| state.work(&Address::from(&self.machine.id))).and_then(MachineOrder::work) else {
            return Ok(());
        };
        let storage = if local(&state, self.name()).is_empty() { StorageDisposition::Delete } else { StorageDisposition::Retain };
        let connections = self.operator.connections(self.environment);
        exports::release_mounts(self.operator, &state, self.machine).await;
        connections.leave_meshes(self.claim, self.name(), None, |member| state.is_departing(member)).await?;
        servers::retire(connections.accounts(self.machine).await?, &order.capacity, storage, former, step).await?;
        lost_machine::forget(self.claim, self.environment, &self.machine.id, successor).await
    }

    async fn remove(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Vacancy, DeploymentError> {
        if let Some(former) = server(&self.claim.state(), self.machine).cloned() {
            self.retire(step, &former, None).await?;
        }
        hosted::dismiss(self.run, self.operator, self.claim, self.machine).await
    }

    // --- [WORKLOADS]

    async fn relieve(&self) -> Result<Vacancy, DeploymentError> {
        let Self { run, operator, claim, machine, .. } = *self;
        let leaving = [ingress::vacate(run, operator, claim, machine).await, converge(run, operator, machine).await];
        Ok(DeploymentError::collected(leaving)?.into_iter().collect())
    }

    async fn restore(&self, running: &BTreeSet<ServiceId>) -> Result<Result<BTreeMap<Address, String>, String>, DeploymentError> {
        let Self { run, operator, claim, machine, .. } = *self;
        if let Some(reason) = self.quell().await? {
            return Ok(Err(reason));
        }
        let admitted = hosted::readmit(run, operator, claim, machine).await;
        if let Vacancy::Waiting { reason } = settle_for(run, operator, claim, machine).await? {
            return Ok(Err(reason));
        }
        let down = self.down(running).await?;
        let down = down.into_iter().chain(failover::join(run, operator, claim, machine).await?).collect::<BTreeMap<_, _>>();
        let arriving = [admitted, converge(run, operator, machine).await, clusters::readmit(run, operator, claim, machine).await];
        let led = match ingress::readmit(run, operator, claim, machine).await {
            Err(failure) if claim.state().entrance(&machine.id).is_some_and(|entrance| entrance.withdrawal.is_none()) => {
                tracing::warn!(machine = %machine.id, error = %Report::new(failure), "visitors are not led to the entrance of a machine that returns yet");
                Ok(Vacancy::Ready)
            }
            led => led,
        };
        Ok(match DeploymentError::collected(arriving.into_iter().chain([led]))?.into_iter().collect() {
            Vacancy::Waiting { reason } => Err(reason),
            Vacancy::Ready => {
                lift(claim, self.name(), &BTreeSet::from([Address::from(&machine.id)])).await?;
                Ok(down)
            }
        })
    }

    async fn quell(&self) -> Result<Option<String>, DeploymentError> {
        if let Err(failure) = end_unrecorded(self.operator, self.claim, self.machine, limit(self.machine)).await {
            return Ok(Some(format!("copies that went on elsewhere have not ended there: {}", Report::new(failure))));
        }
        let moved = barred(self.claim.state().condition(self.name())).map(|(writer, _)| writer.clone()).collect::<BTreeSet<_>>();
        if !moved.is_empty() {
            let holding = match self.claim.beside(moved.iter().map(Address::operation).collect()).await {
                Err(held @ StateFailure::Held { .. }) => return Ok(Some(held.to_string())),
                claimed => claimed?,
            };
            let fenced = match fence(self.operator, self.claim, &holding, self.name(), &moved, limit(self.machine)).await {
                Ok(_) => Ok(None),
                Err(unproven @ FenceError::Unproven { .. }) => Ok(Some(unproven.to_string())),
                Err(FenceError::Failed(failure)) => Err(failure),
            };
            if let Some(reason) = holding.finish(fenced).await? {
                return Ok(Some(reason));
            }
        }
        Ok(None)
    }

    async fn admit<Stage>(
        &self,
        (checked, down): (Timestamp, BTreeMap<Address, String>),
        running: &BTreeSet<ServiceId>,
        stage: impl FnOnce(Timestamp, BTreeMap<Address, String>) -> Stage,
    ) -> Result<Next<Stage, Outputs<Infrastructure>>, DeploymentError> {
        let now = Timestamp::now();
        let is_due = !down.is_empty() && (self.is_requested || now > checked + RECHECK);
        let (checked, down) = if is_due { (now, self.down(running).await?) } else { (checked, down) };
        let broken = (!down.is_empty()).then(|| down.iter().format_with("; ", |(owner, reason), out| out(&format_args!("{owner} does not run there: {reason}"))).to_string());
        let stage = stage(checked, down);
        let serving = [converge(self.run, self.operator, self.machine).await, ingress::readmit(self.run, self.operator, self.claim, self.machine).await];
        Ok(match (DeploymentError::collected(serving)?.into_iter().collect(), broken) {
            (Vacancy::Waiting { reason }, _) => waiting(stage, reason),
            (Vacancy::Ready, Some(broken)) => awaiting(stage, broken),
            (Vacancy::Ready, None) => Next::Complete(Outputs::default()),
        })
    }

    async fn down(&self, running: &BTreeSet<ServiceId>) -> Result<BTreeMap<Address, String>, DeploymentError> {
        let down = self.install().await?;
        let stopped = self.resume(running).await?.into_iter().map(|daemon| (daemon, "it ran before and does not start again".to_owned()));
        Ok(stopped.chain(down).collect())
    }

    async fn install(&self) -> Result<BTreeMap<Address, String>, DeploymentError> {
        let Self { run, operator, claim, machine, .. } = *self;
        let state = claim.state();
        let workloads = standing(&state, &machine.id).collect::<BTreeSet<_>>();
        let Outcome { unfinished, failures, .. } = converge_machine(run, operator, claim, machine).await?;
        let owner = |address: &Address| match address.segments() {
            [root @ Segment::App(_), ..] => Some(root.clone().into()),
            [Segment::SharedFilesystem(_), Segment::Machine(_)] => Some(address.clone()),
            _ => workloads.iter().find(|workload| workload.contains(address)).cloned(),
        };
        let (down, unready): (Vec<_>, BTreeMap<_, _>) = unfinished.into_iter().partition_map(|(address, unfinished)| match owner(&address) {
            Some(owner) => Either::Left((owner, unfinished)),
            None => Either::Right((address, unfinished)),
        });
        DeploymentError::all(Outcome { unfinished: unready, failures, ..Outcome::default() }.into_errors())?;
        let reasons = down.into_iter().rev().map(|(owner, unfinished)| match unfinished {
            Unfinished::Pending(error) | Unfinished::Failed(error) => (owner, Report::new(error).to_string()),
            Unfinished::Withheld(needs) => (owner, format!("it needs {}", needs.keys().format(", "))),
            Unfinished::Rolling(rollout) => (owner, rollout.to_string()),
        });
        Ok(reasons.collect())
    }
}

// --- [TURNS]

struct Due<'run> {
    changing: Vec<Turn<'run>>,
    updating: Option<&'run Machine>,
}

struct Turn<'run> {
    machine: &'run Machine,
    task: Task,
    is_disturbing: bool,
}

enum Task {
    Begin(Box<Work>),
    GoOn,
    TakeBack,
}

impl<'run> Due<'run> {
    async fn of(run: &Run, operator: &Operator<'_>, environment: &'run Environment) -> Result<Self, DeploymentError> {
        let state = operator.state().await?;
        let (recovery, window) = (environment.recovery.automatic().filter(|_| !state.is_stopped()), Window::current(environment).filter(|_| !state.is_stopped()));
        let losses = OptionFuture::from(recovery.map(|recovery| recovery::losses(operator, environment, &state, recovery))).await.transpose()?.unwrap_or_default();
        let changing = environment.machines.iter().filter_map(|machine| {
            let request = state.record(&operation(machine)).and_then(Record::open);
            let beginning = losses.get(&machine.id).cloned().map(Work::from).or_else(|| state.resumed(&machine.id).map(Work::from));
            let is_disturbing = beginning.as_ref().or(request.map(|request| &request.work)).map(is_disturbing)?;
            let task = match (beginning, request) {
                (Some(work), _) => Task::Begin(Box::new(work)),
                (None, Some(request)) if is_ordered_for_a_build(request) => (request.at + ORDERED < Timestamp::now()).then_some(Task::TakeBack)?,
                (None, _) => Task::GoOn,
            };
            Some(Turn { machine, task, is_disturbing })
        });
        let changing = changing.collect::<Vec<_>>();
        let window = window.filter(|_| !changing.iter().any(|turn| turn.is_disturbing));
        let updating = OptionFuture::from(window.map(|window| updates::next(run, operator, environment, &state, window))).await.transpose()?.flatten();
        Ok(Self { changing, updating })
    }

    fn beside(self, underway: &BTreeMap<&Id<{ Kind::Machine }>, bool>) -> Vec<Turn<'run>> {
        let updating = self.updating.filter(|_| !underway.values().any(|&is_disturbing| is_disturbing));
        let updating = updating.map(|machine| Turn { machine, task: Task::Begin(Box::new(MachineChange::Update.into())), is_disturbing: true });
        self.changing.into_iter().chain(updating).filter(|turn| !underway.contains_key(&turn.machine.id)).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let named = target::environment(document, environment)?;
    let operator = &Operator::connecting(run, document, Some(named), host);
    let pauses = stream::unfold(Duration::ZERO, async |pause| {
        sleep(pause).await;
        Some(((), PAUSE))
    });
    let wished = wishes(&operator.store().await?.environment(environment), &named.machines);
    let mut looks = pin!(stream::select(pauses, wished).then(async |()| run.bounded(async || Due::of(run, operator, named).await).await));
    let (mut turns, mut underway) = (FuturesUnordered::new(), BTreeMap::new());
    let (mut failures, mut unread) = (BTreeMap::new(), None);
    loop {
        tokio::select! {
            Some(due) = looks.next() => match due {
                Ok(due) => {
                    let due = due.beside(&underway);
                    underway.extend(due.iter().map(|turn| (&turn.machine.id, turn.is_disturbing)));
                    turns.extend(due.into_iter().map(|Turn { machine, task, .. }| {
                        let run = run.renewed().within(limit(machine).try_into().ok());
                        async move {
                            let turned = match task {
                                Task::Begin(work) => proceed(&run, operator, machine, Some(*work), Some(Duration::ZERO)).await,
                                Task::GoOn => proceed(&run, operator, machine, None, Some(Duration::ZERO)).await,
                                Task::TakeBack => changes::withdraw(&run, operator, machine, "the build that ordered it is gone", Some(Duration::ZERO)).await,
                            };
                            (machine, turned)
                        }
                    }));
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

pub(crate) fn wishes(partition: &Partition, machines: &[Machine]) -> impl Stream<Item = ()> + use<> {
    const POLL: Duration = Duration::from_secs(1);
    let (partition, scope) = (partition.clone(), Scope::default().reading(machines.iter().map(operation)));
    let reading = partition.changes(&scope, POLL).then(move |_| {
        let (partition, scope) = (partition.clone(), scope.clone());
        async move { partition.read::<Address, Snapshot>(&scope).await.map_or_default(|read| wished(&Snapshot::from(&read))) }
    });
    let beginning = reading.scan(BTreeSet::new(), |known, wished| {
        let is_new = !wished.is_subset(known);
        *known = wished;
        ready(Some(is_new))
    });
    beginning.filter(|is_new| ready(*is_new)).map(drop)
}

pub(crate) async fn proceed(run: &Run, operator: &Operator<'_>, machine: &Machine, work: Option<Work>, patience: Option<Duration>) -> Result<(), DeploymentError> {
    let named = operator.environment.ok_or_else(|| refused(&machine.id, "belongs to no named environment"))?;
    let is_ordered = work.is_some();
    let turn_patience = if matches!(work, Some(Work::MachineAddition(MachineAddition::Build { .. }))) { patience } else { Some(patience.unwrap_or(TURN)) };
    let is_withdrawn = |failure: &DeploymentError| matches!(failure.find::<ChangeError<Address>>(), Some(ChangeError { fault: Fault::Rejected(_), .. }));
    let (mut work, mut missing, mut own) = (work, BTreeSet::new(), None::<Uuid>);
    loop {
        let state = operator.state().await?;
        let record = state.record(&operation(machine));
        if let Some(own) = own
            && record.and_then(Record::open).is_none_or(|open| open.id != own)
        {
            let is_done = record.and_then(|record| record.current.as_ref()).is_some_and(|done| done.id == own);
            break is_done.ok_or_else(|| refused(&machine.id, "went over to another change meanwhile. `zirbana machine status` shows it"));
        }
        let (granted, requested) = (scope(&state, named, machine, work.as_ref()).writing(&missing), work.clone());
        let turn = async |claim: &Claim| perform(run, operator, claim, machine, requested, turn_patience).await;
        let failure = match operator.claimed(run, granted.clone(), format_args!("change {}", machine.id), turn).await {
            Err(failure) if is_ordered || !is_withdrawn(&failure) => failure,
            Err(_) | Ok(()) => break Ok(()),
        };
        let state = operator.state().await?;
        let is_held = matches!(failure, DeploymentError::Store(StateFailure::Held { .. }));
        work = work.filter(|_| is_held);
        own = own.or_else(|| state.record(&operation(machine)).and_then(Record::open).map(|open| open.id)).filter(|_| is_ordered && !is_held);
        let unclaimed = failure.find::<Unclaimed>().map(|unclaimed| unclaimed.missing.iter().cloned().collect::<BTreeSet<_>>());
        let pause = if is_held { open(&state, machine).map(|_| PAUSE) } else { pause(&state, machine).filter(|_| failure.is_awaited()) };
        match (unclaimed, pause.filter(|_| patience.is_none())) {
            (Some(unclaimed), _) => missing.extend(unclaimed),
            (None, _) if failure.is_awaited() && scope(&state, named, machine, None).excess(&granted).is_some() => (),
            (None, Some(pause)) => {
                tracing::info!(machine = %machine.id, reason = %Report::new(failure), "looks again soon");
                let restored = crate::continuity::recovery::tick(run, operator.document, named.id.name(), operator.host).await;
                restored.unwrap_or_else(|failure| tracing::warn!(machine = %machine.id, error = %Report::new(failure), "an open restore does not go on"));
                let followed = Box::pin(failover::tick(run, operator.document, named.id.name(), operator.host)).await;
                followed.unwrap_or_else(|failure| tracing::warn!(machine = %machine.id, error = %Report::new(failure), "a failover does not go on"));
                let pausing = async || {
                    sleep(pause).await;
                    Ok::<_, DeploymentError>(())
                };
                run.bounded(pausing).await?;
            }
            (None, None) => break Err(failure),
        }
    }
}

pub(crate) async fn perform(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine, work: Option<Work>, patience: Option<Duration>) -> Result<(), DeploymentError> {
    let environment = operator.environment.ok_or_else(|| refused(&machine.id, "belongs to no named environment"))?;
    let address = operation(machine);
    let state = claim.state();
    let work = work.map(|work| match (work, state.record(&address).and_then(Record::open).map(|request| &request.work)) {
        (Work::MachineLoss(loss), Some(Work::MachineLoss(former))) => MachineLoss { abandons: loss.abandons.or_else(|| former.abandons.clone()), resumes: former.resumes, ..loss }.into(),
        (Work::MachineLoss(loss), _) => MachineLoss { resumes: interrupted(&state, machine), ..loss }.into(),
        (work, _) => work,
    });
    claim.record(&address, |record| work.as_ref().map_or(Ok(()), |work| renew(record, work))).await?.map_err(|fault| refused(&machine.id, format_args!("cannot begin again, as {fault}")))?;
    let state = claim.state();
    let open = state.record(&address).and_then(Record::open);
    let change = match (open, work) {
        (None, None) => return Ok(()),
        (Some(request), None) => request.resumed(address.clone()),
        (Some(request), Some(work)) if continues(request, &work) => request.resumed(address.clone()),
        (_, Some(work)) => Change { address: address.clone(), action: Action::Run, reason: Reason::Requested, work, basis: state.record(&address).and_then(Record::basis), supersedes: true, .. },
    };
    let lifecycle = Lifecycle { run, operator, environment, claim, machine, is_requested: patience.is_none_or(|patience| !patience.is_zero()) };
    Executor { run, claim, patience, .. }.perform(change, async |step| boxed(|| lifecycle.advance(step)).await).await.map(drop)
}

pub(crate) async fn request(operator: &Operator<'_>, machine: &Machine, wanted: Wanted) -> Result<Vacancy, DeploymentError> {
    let (address, holder) = (operation(machine), operator.host.claimant(format_args!("say whether {} is needed", machine.id)));
    let claim = match operator.store().await?.open(&operator.name(), Scope::write([&address]), &holder).await {
        Err(held @ StateFailure::Held { .. }) => return Ok(Vacancy::Waiting { reason: held.to_string() }),
        opened => opened?,
    };
    let is_there = server(&claim.state(), machine).is_some();
    let wished = claim.record(&address, |record| changes::wish(record, machine, is_there, wanted)).await;
    claim.finish(wished.map_err(DeploymentError::from).flatten()).await
}

// --- [RECORDS]

fn renew(record: &mut Record<Infrastructure>, work: &Work) -> Result<(), Fault> {
    let is_replaced = *work == Work::from(MachineChange::Replacement) && record.open().is_some_and(|open| open.work == *work);
    if is_replaced && record.stage() == Some(ChangeStage::Drained) {
        return record.revise(|_: ChangeStage| Ok(ChangeStage::Ordering { drained: true }));
    }
    let Work::MachineLoss(loss) = work else { return Ok(()) };
    if record.stage::<LossStage>().is_some() {
        record.revise(|stage: LossStage| {
            Ok::<_, Fault>(match (stage, &loss.abandons) {
                (LossStage::Returning { .. } | LossStage::Returned { .. }, _) => LossStage::Fencing,
                (LossStage::Starting { .. } | LossStage::Reserving { .. }, Some(abandoned)) => LossStage::Reserving { abandoned: abandoned.clone() },
                (stage, _) => stage,
            })
        })?;
        record.latest.iter_mut().for_each(|open| open.work = work.clone());
    }
    Ok(())
}

fn continues(open: &Request<Infrastructure>, work: &Work) -> bool {
    match (&open.work, work) {
        (Work::MachineChange(former), Work::MachineChange(change)) =>
            former == change && !matches!(open.receipt, Some(Receipt::MachineChange(ChangeStage::Returning(_) | ChangeStage::Returned { .. }))),
        (former, work) => core::mem::discriminant(former) == core::mem::discriminant(work),
    }
}

fn interrupted(state: &Snapshot, machine: &Machine) -> Option<MachineChange> {
    match state.record(&operation(machine)).and_then(Record::open).map(|request| (&request.work, request.receipt.as_ref())) {
        Some((
            &Work::MachineChange(change),
            None | Some(Receipt::MachineChange(ChangeStage::Ordering { .. } | ChangeStage::Starting { .. } | ChangeStage::Moving { .. } | ChangeStage::Draining | ChangeStage::Drained)),
        )) => Some(change).filter(|change| !matches!(change, MachineChange::Resize | MachineChange::Update)),
        Some(_) => None,
        None => state.resumed(&machine.id),
    }
}

fn scope(state: &Snapshot, named: &Environment, machine: &Machine, work: Option<&Work>) -> Scope {
    let own = operation(machine);
    let open = state.record(&own).and_then(Record::open);
    let is_narrow = matches!(
        (work.or(open.map(|request| &request.work)), open.and_then(|request| request.receipt.as_ref())),
        (Some(Work::MachineLoss(_)), Some(Receipt::MachineLoss(LossStage::Fencing | LossStage::Starting { .. })) | None)
            | (
                Some(Work::MachineChange(_)),
                Some(Receipt::MachineChange(
                    ChangeStage::Ordering { .. } | ChangeStage::Starting { .. } | ChangeStage::Moving { .. } | ChangeStage::Dismissing { .. } | ChangeStage::Draining | ChangeStage::Drained
                )) | None
            )
    );
    if is_narrow {
        return Scope::write([own]);
    }
    let mounted = state.volumes.on(machine.id.name()).map(VolumeEntry::owner);
    claimed_by(state, named, &machine.id).writing(iter::once(own).chain(mounted))
}

const fn is_disturbing(work: &Work) -> bool { matches!(work, Work::MachineLoss(_) | Work::MachineChange(MachineChange::Replacement | MachineChange::Resize | MachineChange::Update)) }

const fn is_ordered_for_a_build(request: &Request<Infrastructure>) -> bool {
    let is_kept = request.withdrawal.is_none() && matches!(request.receipt, None | Some(Receipt::MachineAddition(AdditionStage::Ordering)));
    is_kept && matches!(request.work, Work::MachineAddition(MachineAddition::Build { .. }))
}

fn wished(state: &Snapshot) -> BTreeSet<(Uuid, bool)> {
    let open = state.operations.values().filter_map(Record::open);
    open.filter(|request| request.withdrawal.is_some() || request.receipt.is_none()).map(|request| (request.id, request.withdrawal.is_some())).collect()
}

fn operation(machine: &Machine) -> Address { Address::from(&machine.id).operation() }

fn open<'state>(state: &'state Snapshot, machine: &Machine) -> Option<&'state Work> { state.record(&operation(machine)).and_then(Record::open).map(|request| &request.work) }

fn pause(state: &Snapshot, machine: &Machine) -> Option<Duration> {
    let request = state.record(&operation(machine)).and_then(Record::open)?;
    let is_updating = matches!(request.receipt, Some(Receipt::MachineChange(ChangeStage::Updating { .. })));
    request.waiting.as_ref().filter(|waiting| waiting.awaited == Awaited::Time).map(|_| if is_updating { Duration::ZERO } else { PAUSE })
}

fn server<'state>(state: &'state Snapshot, machine: &Machine) -> Option<&'state ObjectReference> { state.outputs::<MachineOrder>(&Address::from(&machine.id)).map(|order| &order.object) }

fn local(state: &Snapshot, machine: &Name) -> BTreeSet<Address> { state.volumes.local_to(machine).map(VolumeEntry::owner).collect() }

fn limit(machine: &Machine) -> Duration { operation_timeout(&(&machine.id).into()) }

fn barred(condition: Option<&Condition>) -> impl Iterator<Item = (&Address, &Evidence)> {
    let went_on = |(writer, Fenced { evidence, .. }): &(&Address, &Fenced)| match (writer.root(), evidence) {
        (Segment::Machine(_), _) | (Segment::Volume(_), Evidence::Off { .. }) | (_, Evidence::Halted | Evidence::Gone { .. }) => false,
        (_, Evidence::Suspended { .. } | Evidence::Excluded { .. }) => true,
        (_, Evidence::Off { .. } | Evidence::Attested { .. }) => !guards_itself(writer),
    };
    condition.into_iter().flat_map(|condition| &condition.fences).filter(went_on).map(|(writer, fenced)| (writer, &fenced.evidence))
}

fn awaiting<Stage, Outcome>(stage: Stage, reason: impl fmt::Display) -> Next<Stage, Outcome> { Next::Wait { stage, until: Until::Action, reason: reason.to_string() } }

fn resting<Stage, Outcome>(stage: Stage, reason: impl fmt::Display) -> Next<Stage, Outcome> { Next::Wait { stage, until: Until::NextRun, reason: reason.to_string() } }

fn waiting<Stage, Outcome>(stage: Stage, reason: impl fmt::Display) -> Next<Stage, Outcome> { Next::Wait { stage, until: Until::After(PAUSE), reason: reason.to_string() } }
