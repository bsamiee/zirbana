use core::future::ready;
use core::iter;
use core::mem::take;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::stream::{self, Stream, StreamExt};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use uuid::Uuid;
use zirbana::hosting::{ComputeTargets, ServiceKind};
use zirbana::machine::Machine;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Producer, Segment};
use zirbana_compute::fencing::Halted;
use zirbana_compute::health::Health;
use zirbana_monitoring::contact::{Contact, Silence, StoreTime, losses};
use zirbana_placement::resources::Resources;
use zirbana_placement::services::{Instance, reverse_proxy};
use zirbana_provisioning::errors::{ChangeError, Fault, StepError};
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Interruption, Reason, Wait};
use zirbana_provisioning::procedure::{Awaited, Withdrawal};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::{Partition, Scope};

use self::stages::Lifecycle;
use crate::DeploymentError;
use crate::changes::execution::Executor;
use crate::changes::observation::ResourceObservation;
use crate::host::{boxed, each, take_turns};
use crate::machines::hosts::Provision;
use crate::observation::{Contacts, ticks};
use crate::operator::{Claimed, Operator};
use crate::plan::Planner;
use crate::plan::graph::Planning;
use crate::releases::Unfinished;
use crate::state::Snapshot;
use crate::state::availability::{Availability, Confirmation};
use crate::state::volumes::VolumeEntry;
use crate::state::work::lifecycle::{ChangeKind, Downtime, MachineAddition, MachineChange, MachineLoss, MachineOperation, MachineStage, OpenOperation};
use crate::state::work::machines::MachineOrder;
use crate::state::work::observed::Observed;
use crate::state::work::steps::operation_timeout;
use crate::state::work::{Infrastructure, Work};

// --- [MODULES] -------------------------------------------------------------------------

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
        async move {
            let state = partition.read::<Address, Snapshot>(&scope).await.map_or_default(|read| Snapshot::from(&read));
            let requested = state.operations.values().filter_map(Record::open).filter(|request| request.withdrawal().is_some() || request.receipt.is_none());
            requested.map(|request| (request.id, request.withdrawal().is_some())).collect::<BTreeSet<_>>()
        }
    });
    let beginning = reading.scan(BTreeSet::new(), |known, requested| {
        let is_new = !requested.is_subset(known);
        *known = requested;
        ready(Some(is_new.then_some(())))
    });
    beginning.filter_map(ready)
}

// --- [LOSSES]

impl Operator<'_> {
    async fn losses(&self, state: &Snapshot) -> Result<BTreeMap<Id<{ Kind::Machine }>, MachineLoss>, DeploymentError> {
        let Some(recovery) = self.environment.recovery.automatic().filter(|_| !state.is_stopped()) else { return Ok(BTreeMap::new()) };
        let Contacts { roster, machines: mut contacts, routes } = self.contacts().await?;
        let now = roster.at;
        let is_serving = |machine: &Id<{ Kind::Machine }>| routes.iter().any(|(route, contact)| matches!(contact, Contact::Reachable { .. }) && Address::from(machine).contains(route));
        let missed = self.environment.machines.iter().filter_map(|machine| {
            let (target, downtime) = (state.target(machine), state.machine_operation(machine.id.name()).map_or(Downtime::Unplanned, |open| open.stage.downtime()));
            let contact = match (contacts.remove(&machine.id)?, downtime) {
                (Contact::Reachable { .. }, _) | (_, Downtime::Indefinite) | (Contact::Unknown { .. }, Downtime::Limited) => return None,
                (Contact::Silent(silence), Downtime::Limited) if !is_overdue(machine, silence.since.0, now.0) => return None,
                (Contact::Silent(silence), _) => Contact::Silent(Silence { since: target.returning_since().map_or(silence.since, |returned| silence.since.max(StoreTime(returned))), ..silence }),
                (unknown @ Contact::Unknown { .. }, Downtime::Unplanned) => unknown,
            };
            target.retains_work().then_some((machine, contact))
        });
        let confirming = each(missed.collect::<Vec<_>>(), self.run.parallel, async |(machine, contact)| {
            let confirmed = self.confirmed_loss(state, machine).await.inspect_err(|error| tracing::warn!(machine = %machine.id, %error, "the supplier of a silent machine did not say how it is"));
            (&machine.id, contact, confirmed.unwrap_or_default())
        });
        let (confirmed, silent): (Vec<_>, Vec<_>) = confirming.await.into_iter().partition_map(|(machine, contact, reason)| match reason {
            Some(reason) => Either::Left((machine.clone(), MachineLoss { since: now.0, confirmation: Confirmation::Supplier { reason }, .. })),
            None => Either::Right((machine, contact)),
        });
        let observed = losses(silent.iter().map(|(machine, contact)| (*machine, contact)), is_serving, recovery.after.into(), now).filter_map(|(machine, verdict)| {
            let Silence { since, observers, of } = verdict.inspect_err(|doubt| tracing::info!(%machine, %doubt, "a silent machine is not taken for lost")).ok()?;
            Some((machine.clone(), MachineLoss { since: since.0, confirmation: Confirmation::Observers { observers, of }, .. }))
        });
        Ok(observed.chain(confirmed).collect())
    }

    pub(crate) async fn confirmed_loss(&self, state: &Snapshot, machine: &Machine) -> Result<Option<String>, DeploymentError> {
        let Some(server) = state.server(&machine.id) else { return Ok(None) };
        let account = self.accounts.compute(state.capacity(machine), Some(&server.identity.id)).await?;
        Ok(match Halted::read(account.machines(), server).await? {
            Ok(halted) => Some(halted.to_string()),
            Err(running) => match account.health(&running).await?.host {
                Health::Impaired { reason, .. } => Some(reason.unwrap_or_else(|| format!("the host of server {} is impaired", server.identity.id))),
                Health::Unreported | Health::Undetermined | Health::Healthy => None,
            },
        })
    }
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
                let begun = begun.ok_or_else(|| DeploymentError::refused(&machine.id, "went over to another change meanwhile. `zirbana machine status` shows it"))?;
                if !begun.is_open() {
                    return begun.rejection().map_or(Ok(()), |reason| Err(DeploymentError::refused(&machine.id, format_args!("does not change: {reason}"))));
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
        let keeps_claim = !patience.is_zero() && *open.operation == MachineOperation::Addition(MachineAddition::Build);
        let (lifecycle, patience) = (Lifecycle { claimed: *self, machine, operation: open.operation }, (!keeps_claim).then_some(patience));
        Executor { claimed: self.context(), patience, .. }.perform(open.request.resumed(operation(machine)), async |step| boxed(|| lifecycle.advance(step)).await).await.map(drop)
    }
}

// --- [RESIZES]

impl Planning<'_> {
    pub(crate) fn resizing(&self) -> impl Iterator<Item = (Address, ResourceObservation)> {
        self.environment.machines.iter().filter(|machine| self.is_resized_in_service(machine)).filter_map(|machine| {
            let address = Address::from(&machine.id);
            let (observation, alone) = (self.inventory.observations.get(&address)?.clone(), self.served_alone(machine));
            let interruption = if alone.is_empty() { Interruption::Connections } else { Interruption::Service };
            Some((address, ResourceObservation { effects: Some((interruption, DataEffect::Retained)), observed: Some(Observed::Serving { alone }), ..observation }))
        })
    }

    fn is_resized_in_service(&self, machine: &Machine) -> bool {
        let address = Address::from(&machine.id);
        let is_resized = self.inventory.machines.get(machine.id.name()).is_some_and(|seen| seen.provision == Some(Provision::Resize) && seen.host.is_some());
        let is_settled = self.state.record(&address).is_some_and(|record| record.current.is_some() && record.open().is_none());
        let is_serving = matches!(self.state.target(machine).availability, Availability::Active | Availability::Cordoned { cause: ChangeKind::Resize, .. });
        let is_only_one = self.environment.machines.iter().all(|other| other.id == machine.id);
        self.review.restates() && is_resized && is_settled && is_serving && !is_only_one && self.state.work(&address.child(Segment::Runtime)).is_some()
    }

    fn served_alone(&self, machine: &Machine) -> BTreeSet<Address> {
        let Resources { containers, daemons, instances, volumes } = &self.placement.resources;
        let on = &machine.id;
        let has_others = self.environment.machines.iter().any(|other| other.id != *on && self.state.target(other).accepts_work());
        let holds = |volume: &Id<{ Kind::Volume }>| volumes.iter().any(|held| held.id == *volume && held.on.machines().any(|place| place == on));
        let alone = Some(ComputeTargets::Machines(NEBTreeSet::new(on.clone().into())));
        let is_bound = |process: &Address| self.environment.place.iter().any(|rule| rule.on == alone && rule.workload.declared() == Some(process));
        let processes = self.placement.processes.iter().filter(|run| !run.trigger.is_task() && run.on.machines().eq([on]));
        let processes = processes.filter(|run| !has_others || run.mounts.values().any(holds) || is_bound(&(&run.process).into())).map(|run| Address::from(&run.process));
        let servers = instances.iter().filter(|instance| instance.category != ServiceKind::ReverseProxy && instance.hosting.machines().eq([on])).map(Instance::address);
        let containers = containers.iter().filter(|container| container.on == *on).map(|container| Address::from(&container.id));
        let daemons = daemons.iter().filter(|daemon| daemon.on == *on).map(|daemon| Address::from(&daemon.id));
        let filesystems = self.connectivity.served_disks().filter(|(_, disk)| disk.on == *on).map(|(filesystem, _)| Address::from(&filesystem.id));
        let routes = self.placement.routes.iter().filter(|_| self.state.is_only_entrance(on)).map(|routed| Address::from(Segment::Route(routed.hostname.clone())));
        processes.chain(servers).chain(containers).chain(daemons).chain(filesystems).chain(routes).collect()
    }
}

impl Planner<'_> {
    pub(crate) async fn resize_machines(&self, serving: &BTreeSet<Address>, unfinished: &mut BTreeMap<Address, Unfinished>) -> Result<(), DeploymentError> {
        if !self.is_whole() {
            return Ok(());
        }
        let state = self.state().await?;
        let is_open = |machine: &Machine| state.machine_operation(machine.id.name()).is_some_and(|open| *open.operation == MachineOperation::Change(MachineChange::Resize));
        let due = self.environment.machines.iter().map(|machine| (machine, Address::from(&machine.id))).filter(|(machine, address)| is_open(machine) || serving.contains(address));
        for (machine, address) in due.sorted_by_key(|(machine, _)| !is_open(machine)) {
            let request = if serving.contains(&address) { MachineChange::Resize.into() } else { MachineRequest::Continuation };
            let unready = unfinished.keys().filter(|address| address.root().try_as_machine_ref().is_some()).map(Address::owner);
            let unready = unready.map(|machine| (Producer::from(machine), Wait::Success)).collect::<BTreeMap<_, _>>();
            let resized = if unready.is_empty() { self.resize_machine(machine, request).await.map_err(Unfinished::Failed) } else { Err(Unfinished::Withheld(unready)) };
            if let Err(left) = resized {
                unfinished.entry(address).or_insert(left);
            }
        }
        Ok(())
    }
}

impl Operator<'_> {
    async fn resize_machine(&self, machine: &Machine, request: MachineRequest) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        disturbed(&state, &self.environment.machines, Some(&machine.id)).map_or(Ok(()), |other| {
            Err(DeploymentError::refused(&machine.id, format_args!("keeps its size for now, as {} is out of service and one machine leaves at a time. Apply again once that one is back", other.id)))
        })?;
        self.change_machine(machine, request).await?;
        let state = self.state().await?;
        let refusal = rejected_order(&state, &machine.id).and_then(Request::rejection).map(|refusal| format!(", as its supplier refused the new one: {refusal}"));
        let is_sized = refusal.is_none() && state.work_of::<MachineOrder>(&Address::from(&machine.id)).is_some_and(|order| order.capacity == machine.capacity);
        is_sized.ok_or_else(|| DeploymentError::refused(&machine.id, format_args!("is in service again with its former size{}", refusal.unwrap_or_default())))
    }
}

pub(crate) fn resized_in_service(graph: &Graph<Infrastructure>) -> BTreeSet<Address> {
    graph.changes().filter(|change| matches!(change.observed, Some(Observed::Serving { .. }))).map(|change| change.address.clone()).collect()
}

pub(crate) fn without_resizes(graph: &Graph<Infrastructure>, state: &Snapshot, machines: &BTreeSet<Address>) -> Result<Graph<Infrastructure>, DeploymentError> {
    let changes = graph.iter().cloned().map(|change| match state.work(&change.address).filter(|_| machines.contains(&change.address)) {
        Some(recorded) => Change { action: Action::Keep, reason: Reason::Standing, work: recorded.clone(), observed: None, interruption: Interruption::None, ..change },
        None => change,
    });
    Ok(Graph::new(changes, [])?)
}

pub(crate) fn is_resize_refused(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> bool {
    let begun = state.open(&Address::from(machine).operation()).map(|change| change.at);
    let ended = rejected_order(state, machine).and_then(Request::ended);
    begun.zip(ended).is_some_and(|(begun, ended)| begun <= ended)
}

fn rejected_order<'state>(state: &'state Snapshot, machine: &Id<{ Kind::Machine }>) -> Option<&'state Request<Infrastructure>> {
    let record = state.record(&Address::from(machine)).filter(|record| record.current.is_some())?;
    record.latest.as_ref().filter(|order| order.action == Action::Update && order.rejection().is_some())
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
    let is_withdrawn = OpenOperation::of(record).is_some_and(|open| !matches!(open.operation, MachineOperation::Loss(_)));
    let withdrawn = if is_withdrawn { record.withdraw::<MachineStage>(reason) } else { Ok(()) };
    record.current.iter_mut().chain(&mut record.latest).for_each(|request| {
        if let Work::MachineOperation(MachineOperation::Loss(loss)) = &mut request.work {
            loss.resumes = None;
        }
    });
    withdrawn.map(|()| MachineRequest::Continuation).map_err(|fault| DeploymentError::refused(&machine.id, format_args!("cannot return now, as {fault}")))
}

fn pause(open: OpenOperation<'_>, failure: &DeploymentError) -> Option<Duration> {
    let is_timed = failure.awaited().is_some() && open.request.waiting().is_some_and(|waiting| waiting.awaited == Awaited::After);
    let (is_held, is_short) = (failure.is_held(), open.stage.downtime() == Downtime::Limited);
    (is_held || is_timed).then_some(if is_short && !is_held { Duration::ZERO } else { PAUSE })
}

fn operation(machine: &Machine) -> Address { Address::from(&machine.id).operation() }
fn limit(machine: &Machine) -> Duration { operation_timeout(&(&machine.id).into()) }
fn is_overdue(machine: &Machine, since: Timestamp, now: Timestamp) -> bool { Duration::try_from(now.duration_since(since)).is_ok_and(|elapsed| elapsed > limit(machine)) }

fn disturbed<'run>(state: &Snapshot, machines: &'run [Machine], except: Option<&Id<{ Kind::Machine }>>) -> Option<&'run Machine> {
    machines.iter().find(|machine| except != Some(&machine.id) && state.machine_operation(machine.id.name()).is_some_and(|open| open.operation.is_disturbing()))
}
