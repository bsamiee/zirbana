use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerSummaryStateEnum;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::{Either, Itertools};
use tokio::sync::OnceCell;
use zirbana::daemon::HostDuty;
use zirbana::machine;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::{Docker, containers::State};
use zirbana_machine::Machine;
use zirbana_placement::dependencies::{Dependencies, Relation};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Share;
use zirbana_provisioning::graph::Action;
use zirbana_service_manager::{Control, ServiceId, ServiceManager};

use super::{lost_machine, recovery, refused};
use crate::DeploymentError;
use crate::application::copies::{self, Converged, Waiting};
use crate::host::Run;
use crate::host::ownership::{Component, has_same_owner};
use crate::machines::daemons::{manager, service_prefix};
use crate::operator::Operator;
use crate::releases::standing::{Selection, Standing};
use crate::state::volumes::VolumeEntry;
use crate::state::work::continuity::{ControlMode, PausedService, PausedWriters};
use crate::state::work::machines::Daemon;
use crate::state::work::workloads::{Attempt, Process};
use crate::state::work::{Resource, Work};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MACHINES]

pub(crate) struct Runtime {
    pub(crate) docker: Docker,
    manager: ServiceManager,
}

struct Host<'held> {
    machine: &'held machine::Machine,
    runtime: OnceCell<Runtime>,
}

pub(crate) struct Machines<'held> {
    pub(crate) operator: &'held Operator<'held>,
    pub(super) state: &'held Snapshot,
    pub(crate) claim: &'held Claim,
    pub(super) bound: NonZero<usize>,
    hosts: BTreeMap<&'held Name, Host<'held>>,
}

impl<'held> Machines<'held> {
    pub(crate) fn new(operator: &'held Operator<'held>, state: &'held Snapshot, claim: &'held Claim, bound: NonZero<usize>) -> Self {
        let former = state.declared.iter().flat_map(|prior| &prior.machines);
        let declared = operator.environment.into_iter().flat_map(|named| &named.machines);
        let hosts = former.chain(declared).map(|machine| (machine.id.name(), Host { machine, runtime: OnceCell::new() }));
        Self { operator, state, claim, bound, hosts: hosts.collect() }
    }

    fn host(&self, machine: &Name) -> Result<&Host<'held>, DeploymentError> { self.hosts.get(machine).ok_or_else(|| refused(machine, "is neither declared nor recorded")) }

    pub(super) fn is_lost(&self, machine: &Name) -> bool { !self.claim.state().retains_work(machine) }

    fn holds(&self, machine: &Id<{ Kind::Machine }>, paused: &PausedWriters) -> bool { !self.is_lost(machine.name()) && self.claim.state().hosts.get(machine) == paused.host_key.as_ref() }

    pub(crate) async fn reach(&self, machine: &Name) -> Result<&Runtime, DeploymentError> {
        let Host { machine: declared, runtime } = self.host(machine)?;
        let connecting = async || {
            let named = self.operator.environment.ok_or_else(|| refused(self.operator.name(), "needs a named environment"))?;
            let ssh = self.operator.connections(named).client(declared, self.state).await?;
            let docker = self.claim.fenced(self.operator.engine(&ssh)?);
            let reached = Machine::from(ssh);
            let home = reached.home().await?;
            Ok::<_, DeploymentError>(Runtime { docker, manager: manager(reached, &home) })
        };
        (!self.is_lost(machine)).ok_or_else(|| refused(machine, "is recorded as lost"))?;
        runtime.get_or_try_init(connecting).await.map_err(|error| error.during(format!("reach machine:{machine}")))
    }
}

// --- [WRITERS]

pub(crate) struct Writers {
    pub(super) owners: BTreeSet<Address>,
    machines: BTreeSet<Name>,
    pub(super) relays: BTreeSet<Name>,
    volumes: BTreeMap<Name, Vec<(Address, String)>>,
    cutover: bool,
}

enum Occupant {
    Program(Address),
    Copy(Address),
}

impl PausedWriters {
    fn joined(self, active: Self) -> Self {
        Self { host_key: self.host_key, containers: self.containers.into_iter().chain(active.containers).collect(), services: active.services.into_iter().chain(self.services).collect() }
    }

    const fn is_empty(&self) -> bool { self.containers.is_empty() && self.services.is_empty() }
}

impl Writers {
    pub(crate) fn on<'state>(machine: &Name, volumes: impl Iterator<Item = VolumeEntry<'state>>) -> Self {
        let volumes = volumes.map(|volume| (volume.owner(), volume.name().to_owned())).collect();
        Self { owners: BTreeSet::new(), machines: BTreeSet::new(), relays: BTreeSet::new(), volumes: BTreeMap::from([(machine.clone(), volumes)]), cutover: false }
    }

    pub(crate) async fn running(&self, machines: &Machines<'_>, state: &Snapshot, machine: &Name, paused: PausedWriters) -> Result<PausedWriters, DeploymentError> {
        let (id, active) = self.active_on(machines, state, machine).await?;
        Ok(if machines.holds(&id, &paused) { paused.joined(active) } else { active })
    }

    pub(super) fn for_data(state: &Snapshot, dependencies: &Dependencies, data: &BTreeSet<Address>, machines: BTreeSet<Name>) -> Self {
        let owners = writers_for(state, dependencies, data).into_keys().collect();
        let volumes = data.iter().filter_map(|owner| state.volumes.named_at(owner)).map(VolumeEntry::from);
        let mounts = volumes.flat_map(|volume| volume.machines().map(move |machine| (machine.clone(), [(volume.owner(), volume.name().to_owned())])));
        let relays = data.iter().filter_map(|owner| state.services.home(owner)).flat_map(|(server, _)| state.relays_to(&state.services.address(server)).map(|on| on.name().clone()).collect_vec());
        Self { owners, machines, relays: relays.collect(), volumes: zirbana::errors::grouped(mounts), cutover: true }
    }

    fn processes(&self, state: &Snapshot) -> BTreeSet<ProcessReference> {
        let copied = state.replicas.keys().filter_map(|workload| ProcessReference::try_from(workload).ok());
        copied.filter(|process| self.owners.contains(&Address::from(&process.app))).collect()
    }

    fn hosts<'state>(&'state self, state: &'state Snapshot) -> BTreeSet<&'state Name> {
        let requests = || state.records.iter().filter(|(address, _)| self.owners.iter().any(|owner| owner.contains(address))).flat_map(|(_, record)| record.live());
        let places = state.replicas.iter().flat_map(|(owner, replicas)| replicas.places.keys().map(move |on| (owner, on)));
        let running = state.copies().map(|(owner, on, _)| (owner, on)).chain(places).filter(|(workload, _)| self.owners.iter().any(|owner| owner.contains(workload)));
        let running = running.filter_map(|(_, on)| on.try_as_machine_ref()).map(Id::name);
        let outputs = requests().filter_map(|request| request.outputs()?.values.containers());
        let placed = outputs.flat_map(|containers| containers.keys()).filter_map(|target| target.try_as_machine_ref()).map(Id::name);
        let attempts = requests().filter(|request| request.outcome.is_none()).filter_map(|request| Process::receipt(request.receipt.as_ref()?));
        let tasks = attempts.filter_map(|attempt| if let Attempt::Started(run) = attempt { run.machine() } else { None }).map(Id::name);
        let daemons = requests().filter_map(|request| if let Work::Daemon(Daemon { on, .. }) = &request.work { on.as_ref() } else { None }).map(Id::name);
        self.machines.iter().chain(&self.relays).chain(self.volumes.keys()).chain(running).chain(placed).chain(tasks).chain(daemons).collect()
    }

    async fn containers(&self, machines: &Machines<'_>, machine: &Name) -> Result<BTreeMap<String, Occupant>, DeploymentError> {
        let Machines { operator, claim, .. } = machines;
        let docker = &machines.reach(machine).await?.docker;
        let (renames, ownership) = (operator.document.renames(operator.environment), operator.project.labels());
        let paused = |resource: &Address| refused(resource, "unpause its container before restoring data");
        claim.admit().await?;
        let managed = docker.project_containers(&operator.project).await?.into_iter().filter_map(|held| {
            let labels = held.labels.as_ref();
            has_same_owner(labels, Some(&ownership)).then_some(())?;
            let component = Component::read(labels)?;
            let declared = match &component {
                Component::Process { process, .. } => Address::from(&process.app),
                Component::Container(id) => Address::from(id),
                Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => return None,
            };
            let writer = self.owners.get(&renames.current(&declared))?;
            match (held.state?, component.is_copy()) {
                (ContainerSummaryStateEnum::PAUSED, false) => Some(Err(paused(writer))),
                (ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::RESTARTING, false) => Some(Ok((held.id?, Occupant::Program(writer.clone())))),
                (ContainerSummaryStateEnum::PAUSED | ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::RESTARTING, true) => Some(Ok((held.id?, Occupant::Copy(writer.clone())))),
                _ => None,
            }
        });
        let managed = managed.collect::<Result<BTreeMap<_, _>, _>>()?;
        let known = &managed;
        let mounted = stream::iter(self.volumes.get(machine).into_iter().flatten()).then(async |(owner, volume)| {
            let active = docker.volume_consumers(volume).await?.into_iter().filter(|(id, running)| *running && !known.contains_key(id));
            Ok::<_, DeploymentError>(stream::iter(active.map(move |(id, _)| Ok::<_, DeploymentError>((id, owner)))))
        });
        let active = mounted.try_flatten().try_filter_map(async |(id, owner)| {
            let Some(held) = docker.container(&id).await? else { return Ok(None) };
            let is_own = has_same_owner(held.labels(), Some(&ownership)) && Component::read(held.labels()).is_some_and(|component| component.is_copy());
            (is_own || held.state != State::Paused).ok_or_else(|| paused(owner))?;
            Ok(Some((id, if is_own { Occupant::Copy(owner.clone()) } else { Occupant::Program(owner.clone()) })))
        });
        let others = active.try_collect::<BTreeMap<_, _>>().await?;
        Ok(others.into_iter().chain(managed).collect())
    }

    pub(super) async fn require_unpaused(&self, machines: &Machines<'_>) -> Result<(), DeploymentError> {
        let hosts = self.hosts(machines.state);
        let reached = hosts.into_iter().filter(|machine| !machines.is_lost(machine));
        stream::iter(reached).map(|machine| self.containers(machines, machine)).buffered(machines.bound.get()).try_for_each(async |_| Ok(())).await
    }

    async fn active(&self, run: &Run, machines: &Machines<'_>) -> Result<BTreeMap<Id<{ Kind::Machine }>, PausedWriters>, DeploymentError> {
        let Machines { operator, claim, bound, .. } = machines;
        let state = claim.current().await?;
        crate::application::workloads::pause(run, operator, &state, &self.owners).await?;
        let hosts = self.hosts(&state);
        let reading = stream::iter(hosts.into_iter().filter(|machine| !machines.is_lost(machine))).map(|machine| self.active_on(machines, &state, machine));
        reading.buffered(bound.get()).try_filter(|(_, writers)| core::future::ready(!writers.is_empty())).try_collect().await
    }

    async fn active_on(&self, machines: &Machines<'_>, state: &Snapshot, machine: &Name) -> Result<(Id<{ Kind::Machine }>, PausedWriters), DeploymentError> {
        let Machines { operator, claim, bound, .. } = machines;
        let (renames, prefix) = (operator.document.renames(operator.environment), &service_prefix(&operator.project));
        let (containers, copies): (BTreeMap<_, _>, Vec<_>) = self.containers(machines, machine).await?.into_iter().partition_map(|(id, occupant)| match occupant {
            Occupant::Program(owner) => Either::Left((id, owner)),
            Occupant::Copy(owner) => Either::Right((id, owner)),
        });
        let stray = copies.first().filter(|_| self.cutover);
        stray.map_or(Ok(()), |(id, owner)| Err(refused(owner, format_args!("still runs in container {id} on machine:{machine}, which the state names no longer. Remove it before restoring data"))))?;
        let Runtime { manager, .. } = machines.reach(machine).await?;
        let on_machine = |segment: Segment| Address::from(Segment::Machine(machine.clone())).child(segment);
        let affected = |id: &ServiceId| {
            let name = id.name.strip_prefix(prefix)?.parse().ok()?;
            match HostDuty::try_from(&name) {
                Ok(duty @ HostDuty::Supervisor) if self.cutover && !containers.is_empty() => Some(on_machine(duty.into())),
                Ok(HostDuty::Backup | HostDuty::BackupSanitized | HostDuty::OutboxRelay) if self.machines.contains(machine) => Some(on_machine(Segment::Daemons)),
                Ok(HostDuty::OutboxRelay) if self.relays.contains(machine) => Some(on_machine(Segment::Daemons)),
                Ok(_) | Err(_) => self.owners.get(&renames.current(&Segment::Daemon(name).into())).cloned(),
            }
        };
        claim.admit().await?;
        manager.recover(prefix, |id| affected(id).is_some(), *bound).await?;
        let services = manager.observe(prefix, &[]).await?.services.into_iter().filter_map(|(id, status)| {
            let owner = affected(&id)?;
            let control = status.is_active().then_some(ControlMode::Activation).or_else(|| status.needs_stop().then_some(ControlMode::Service));
            let enabled = status.enabled == Some(true);
            (control.is_some() || enabled).then_some((id, PausedService { control, enabled, owner }))
        });
        let services = services.collect();
        let id = machines.host(machine)?.machine.id.clone();
        let host_key = state.hosts.get(&id).cloned();
        Ok((id, PausedWriters { host_key, containers, services }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DEPENDENTS]

pub(crate) fn writers(state: &Snapshot, dependencies: &Dependencies) -> BTreeMap<Address, BTreeSet<Address>> { writers_for(state, dependencies, &lost_machine::Awaited::of(state).addresses(state)) }

pub(crate) fn waiting(operator: &Operator<'_>, state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    let data = &lost_machine::Awaited::of(state).addresses(state) | &recovery::paused(state);
    operator.environment.filter(|_| !data.is_empty()).map_or(Ok(BTreeSet::new()), |named| {
        let dependencies = crate::definition::target::placement(operator.document, named, &state.native())?.dependencies;
        Ok(writers_for(state, &dependencies, &data).into_keys().collect())
    })
}

pub(crate) fn users(state: &Snapshot, placement: &Placement, server: &Address) -> BTreeSet<Address> {
    let recorded = state.services.server(server).into_iter().flat_map(|(_, instance)| instance.owners());
    let declared = placement.instance(server).into_iter().flat_map(|instance| &instance.shares).flat_map(Share::sources);
    writers_for(state, &placement.dependencies, &iter::once(server).chain(recorded).chain(declared).cloned().collect()).into_keys().collect()
}

pub(super) fn writers_for(state: &Snapshot, dependencies: &Dependencies, data: &BTreeSet<Address>) -> BTreeMap<Address, BTreeSet<Address>> {
    if data.is_empty() {
        return BTreeMap::new();
    }
    let declared = dependencies.links().iter().flat_map(|link| iter::once((&link.to, &link.from)).chain((link.relation == Relation::Runs).then_some((&link.from, &link.to))));
    let recorded = state
        .records
        .iter()
        .flat_map(|(owner, record)| record.live().filter(|request| request.action != Action::Remove).flat_map(move |request| request.dependencies.iter().map(move |dependency| (dependency, owner))));
    let consumers = zirbana::errors::grouped::<_, _, Vec<_>>(declared.chain(dependencies.readers()).chain(recorded).map(|(dependency, consumer)| (dependency, [consumer])));
    let volumes = dependencies.links().iter().filter(|link| link.from.kind() == Kind::Instance && link.to.kind() == Kind::Volume).map(|link| (&link.from, &link.to)).collect::<BTreeMap<_, _>>();
    let backing = dependencies.links().iter().filter_map(|link| Some((&link.from, *volumes.get(&link.to)?))).collect::<BTreeMap<_, _>>();
    let writers = data.iter().flat_map(|resource| {
        let consumers = &consumers;
        let home = state.services.home(resource);
        let readers = home.into_iter().flat_map(|(instance, name)| super::readers(state, instance, name));
        let stored = home.and_then(|(instance, _)| state.service_volumes(instance).find_map(VolumeEntry::named)).map(|(id, _)| Address::from(id));
        let mounts = backing.get(resource).copied().into_iter().chain(&stored).flat_map(|volume| consumers.get(volume).into_iter().flatten().copied()).filter(|owner| writer(owner).is_some());
        let mut seen = iter::once(resource).chain(readers).chain(mounts).collect::<BTreeSet<_>>();
        let mut pending = seen.iter().copied().collect::<Vec<_>>();
        iter::from_fn(move || {
            let dependency = pending.pop()?;
            pending.extend(consumers.get(dependency).into_iter().flatten().copied().filter(|consumer| seen.insert(*consumer)));
            Some(dependency)
        })
        .filter_map(writer)
        .map(move |owner| (owner, [resource.clone()]))
    });
    zirbana::errors::grouped(writers)
}

pub(crate) fn writer(address: &Address) -> Option<Address> {
    match address.segments() {
        [owner @ (Segment::App(_) | Segment::Container(_) | Segment::Daemon(_))]
        | [owner @ Segment::App(_), Segment::Process(_) | Segment::Release]
        | [Segment::Machine(_), owner @ Segment::Daemon(_)] => Some(owner.clone().into()),
        _ => None,
    }
}

// --- [COPIES]

pub(super) async fn end_copies(run: &Run, operator: &Operator<'_>, claim: &Claim, writers: &Writers) -> Result<Option<String>, DeploymentError> {
    let state = claim.current().await?;
    let Converged { waiting, failed, .. } = converge(run, operator, &state, &writers.processes(&state)).await?;
    DeploymentError::all(failures(failed))?;
    let state = claim.current().await?;
    let mut left = writers.processes(&state).into_iter().filter(|process| state.replicas.get(&Address::from(process)).is_some_and(|replicas| !replicas.members.is_empty()));
    let waiting = waiting.first_key_value().map(|(process, waiting)| format!("{process} {waiting}"));
    Ok(waiting.or_else(|| left.next().map(|process| format!("{process} still has copies"))))
}

pub(crate) async fn settle_copies(
    run: &Run,
    operator: &Operator<'_>,
    state: &Snapshot,
    owners: &BTreeSet<Address>,
    is_expected: impl Fn(&Waiting) -> bool,
) -> Result<Vec<DeploymentError>, DeploymentError> {
    let unsettled = copies::unsettled(operator, state)?.into_iter().filter(|process| owners.contains(&Address::from(&process.app))).collect::<BTreeSet<_>>();
    let mut converged = converge(run, operator, state, &unsettled).await?;
    while converged.waiting.values().any(|waiting| matches!(waiting, Waiting::Starting { .. } | Waiting::Former { source: None, .. })) {
        let state = run.bounded(async || operator.state().await).await?;
        converged = converge(run, operator, &state, &unsettled).await?;
    }
    let (expected, waiting): (Vec<_>, Vec<_>) = converged.waiting.into_iter().partition(|(_, waiting)| is_expected(waiting));
    expected.into_iter().for_each(|(process, waiting)| tracing::info!(%process, "{waiting}, so its copies there are left as they are"));
    Ok(failures(converged.failed).chain(waiting.into_iter().map(|(process, waiting)| refused(process, waiting))).collect())
}

pub(crate) async fn converge(run: &Run, operator: &Operator<'_>, state: &Snapshot, processes: &BTreeSet<ProcessReference>) -> Result<Converged, DeploymentError> {
    if processes.is_empty() {
        return Ok(Converged::default());
    }
    let apps = processes.iter().map(|process| Address::from(&process.app)).collect();
    let converging = async |operator: &Operator<'_>, standing: &Standing<'_>| copies::converge(run, operator, standing, processes).await;
    Box::pin(Standing::during(run, operator, state, Selection::Apps(&apps), converging)).await
}

pub(crate) fn failures(failed: BTreeMap<ProcessReference, DeploymentError>) -> impl Iterator<Item = DeploymentError> { failed.into_iter().map(|(process, error)| error.at(Address::from(&process))) }

// --- [PAUSE]

pub(crate) async fn pause(run: &Run, operator: &Operator<'_>, claim: &Claim, waiting: &BTreeMap<Address, BTreeSet<Address>>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let machines = lost_machine::Awaited::of(&state)
        .databases(&state)
        .into_iter()
        .filter_map(|database| state.writer(&database.instance).ok()?.machine.map(|machine| machine.name().clone()))
        .collect::<BTreeSet<_>>();
    if operator.environment.is_none() || waiting.is_empty() && machines.is_empty() {
        return Ok(());
    }
    let writers = Writers { owners: waiting.keys().cloned().collect(), machines, relays: BTreeSet::new(), volumes: BTreeMap::new(), cutover: false };
    let is_expected = |waiting: &Waiting| matches!(waiting, Waiting::Claimed(_) | Waiting::Unavailable { .. } | Waiting::Short { .. } | Waiting::Outdated { .. });
    DeploymentError::all(settle_copies(run, operator, &state, &writers.owners, is_expected).await?)?;
    let machines = Machines::new(operator, &state, claim, run.parallel);
    let active = observe(run, &machines, &writers, BTreeMap::new()).await?;
    stop(&machines, &active).await
}

pub(super) async fn observe(
    run: &Run,
    machines: &Machines<'_>,
    writers: &Writers,
    paused: BTreeMap<Id<{ Kind::Machine }>, PausedWriters>,
) -> Result<BTreeMap<Id<{ Kind::Machine }>, PausedWriters>, DeploymentError> {
    let mut active = writers.active(run, machines).await?;
    let earlier = paused.into_iter().map(|(machine, writers)| {
        let active = active.remove(&machine).unwrap_or_default();
        let joined = if machines.holds(&machine, &writers) { writers.joined(active) } else { active };
        (machine, joined)
    });
    let earlier = earlier.collect::<BTreeMap<_, _>>();
    Ok(earlier.into_iter().chain(active).collect())
}

pub(crate) async fn stop(machines: &Machines<'_>, paused: &BTreeMap<Id<{ Kind::Machine }>, PausedWriters>) -> Result<(), DeploymentError> {
    let reached = paused.iter().filter(|(machine, writers)| machines.holds(machine, writers)).map(|(machine, writers)| (machine.name(), writers));
    let stopping = stream::iter(reached).then(async |(machine, PausedWriters { containers, services, .. })| {
        let Runtime { docker, manager } = machines.reach(machine).await?;
        let controls = services.iter().flat_map(|(service, PausedService { enabled, .. })| enabled.then_some(Control::Disable).into_iter().chain([Control::Stop]).map(move |action| (service, action)));
        let control = async |(service, action)| manager.control_with(service, action, async || Ok::<_, DeploymentError>(machines.claim.admit().await?)).await;
        stream::iter(controls).then(control).try_collect::<()>().await?;
        stream::iter(containers.keys()).then(|container| docker.stop(container)).try_collect::<()>().await?;
        Ok::<_, DeploymentError>(())
    });
    stopping.try_collect().await
}

pub(crate) async fn resume(
    machines: &Machines<'_>,
    paused: &BTreeMap<Id<{ Kind::Machine }>, PausedWriters>,
    stays: impl Fn(&Name, Option<&ServiceId>, &Address) -> bool,
) -> Result<(), DeploymentError> {
    let reached = paused.iter().filter(|(machine, writers)| machines.holds(machine, writers)).map(|(machine, writers)| (machine.name(), writers));
    let (stays, claim) = (&stays, machines.claim);
    let starting = stream::iter(reached).then(async |(machine, PausedWriters { containers, services, .. })| {
        let Runtime { docker, manager } = machines.reach(machine).await?;
        let launches = containers
            .iter()
            .filter(|(_, owner)| !stays(machine, None, owner))
            .map(async |(container, _)| docker.relaunch(&machines.operator.project, container).await.map(drop).map_err(DeploymentError::from));
        let services = services.iter().filter(|(service, paused)| !stays(machine, Some(service), &paused.owner)).map(async |(service, PausedService { control, enabled, .. })| {
            let current = async || Ok::<_, DeploymentError>(claim.admit().await?);
            OptionFuture::from(enabled.then(|| manager.control_with(service, Control::Enable, current))).await.transpose()?;
            match control {
                Some(ControlMode::Activation) => {
                    claim.admit().await?;
                    manager.control(service, Control::Resume).await?;
                }
                Some(ControlMode::Service) => manager.control_with(service, Control::Start, current).await?,
                None => (),
            }
            Ok::<_, DeploymentError>(())
        });
        let starting = stream::iter(launches).buffered(machines.bound.get()).chain(stream::iter(services).buffered(machines.bound.get()));
        DeploymentError::all(starting.filter_map(async |result| result.err()).collect::<Vec<_>>().await)
    });
    DeploymentError::all(starting.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
}
