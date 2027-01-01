use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::ContainerSummaryStateEnum;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools, chain};
use zirbana::daemon::HostDuty;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::{Owner, ProjectClient};
use zirbana_placement::dependencies::{Dependencies, Relation};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Share;
use zirbana_provisioning::graph::Action;
use zirbana_service_manager::{Control, ServiceGroup, ServiceId};

use crate::host::ownership::Component;
use crate::machines::daemons::{UnitName, service_prefix, services_on};
use crate::operator::{Claimed, Operator};
use crate::state::volumes::VolumeEntry;
use crate::state::work::continuity::{PausedService, PausedWriters};
use crate::state::work::machines::Daemon;
use crate::state::work::workloads::Process;
use crate::state::{Snapshot, writing_program};
use crate::{DeploymentError, during};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONTENT_DUTIES: [HostDuty; 3] = [HostDuty::Backup, HostDuty::BackupSanitized, HostDuty::OutboxRelay];

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Writers {
    pub(super) owners: BTreeSet<Address> = BTreeSet::new(),
    pub(super) duties: BTreeMap<Name, Vec<HostDuty>> = BTreeMap::new(),
    volumes: BTreeMap<Name, BTreeMap<String, Address>> = BTreeMap::new(),
    cutover: bool = false,
}

impl Writers {
    pub(super) fn for_data(state: &Snapshot, dependencies: &Dependencies, data: &BTreeSet<Address>, duties: impl IntoIterator<Item = (Name, HostDuty)>) -> Self {
        let owners = writers_for(state, dependencies, data).into_keys().collect();
        let volumes = data.iter().filter_map(|owner| state.volumes.at(owner));
        let mounts = volumes.flat_map(|volume| volume.machines().map(move |machine| (machine.clone(), [(volume.name().to_owned(), volume.owner())])));
        let relays = data.iter().filter_map(|owner| state.services.home(owner)).flat_map(|(server, _)| state.relays_to(server).cloned());
        let duties = duties.into_iter().chain(relays.map(|on| (on.name().clone(), HostDuty::OutboxRelay)));
        Self { owners, duties: grouped(duties.map(|(machine, duty)| (machine, [duty]))), volumes: grouped(mounts), cutover: true }
    }

    fn processes(&self, state: &Snapshot) -> BTreeSet<ProcessReference> { state.processes().map(|(process, _)| process).filter(|process| self.owners.contains(&Address::from(&process.app))).collect() }

    fn hosts<'state>(&'state self, state: &'state Snapshot) -> BTreeSet<&'state Name> {
        let is_owned = |address: &Address| self.owners.iter().any(|owner| owner.contains(address));
        let running = state.replicas.iter().filter(|(workload, _)| is_owned(workload)).flat_map(|(_, replicas)| replicas.targets());
        let placed = state.live().filter(|(address, _)| is_owned(address)).flat_map(|(_, request)| {
            let containers = request.outputs().and_then(|outputs| outputs.values.containers()).into_iter().flat_map(|containers| containers.keys());
            let task = request.receipt_of::<Process>().filter(|_| request.is_open()).and_then(|attempt| attempt.try_as_started_ref()?.machine());
            chain!(containers.filter_map(ComputeTarget::try_as_machine_ref), task, request.work_of::<Daemon>().into_iter().flat_map(|daemon| daemon.on.machines()))
        });
        let hosts = running.filter_map(ComputeTarget::try_as_machine_ref).chain(placed).map(Id::name);
        chain!(self.duties.keys(), self.volumes.keys(), hosts).filter(|machine| state.target(*machine).retains_work()).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Claimed<'_> {
    pub(crate) async fn observe_users(&self, machine: &Id<{ Kind::Machine }>, volumes: BTreeMap<String, Address>, paused: PausedWriters) -> Result<PausedWriters, DeploymentError> {
        let writers = Writers { volumes: BTreeMap::from([(machine.name().clone(), volumes)]), .. };
        Ok(self.observe_writers(&writers, BTreeMap::from([(machine.clone(), paused)])).await?.into_values().next().unwrap_or_default())
    }

    pub(super) async fn observe_writers(&self, writers: &Writers, paused: BTreeMap<Id<{ Kind::Machine }>, PausedWriters>) -> Result<BTreeMap<Id<{ Kind::Machine }>, PausedWriters>, DeploymentError> {
        let state = &self.claim.current().await?;
        self.withdraw_workloads(state, Some(&writers.owners), |_| false, async || Ok(())).await?;
        let reading = stream::iter(writers.hosts(state)).map(|machine| self.active_writers(writers, machine, state)).buffered(self.run.parallel.get());
        let active = reading.try_collect::<Vec<_>>().await?.into_iter().filter(|(_, active)| !active.is_empty());
        let paused = paused.into_iter().filter(|(machine, paused)| self.holds(machine, paused));
        Ok(paused.chain(active).into_grouping_map().reduce(|paused, _, active| paused.joined(active)).into_iter().collect())
    }

    pub(super) async fn require_unpaused(&self, writers: &Writers) -> Result<(), DeploymentError> {
        let state = &self.state();
        let reading = stream::iter(writers.hosts(state)).map(async |machine| {
            let docker = self.docker_on(machine, state).await?;
            self.occupants(writers, machine, &docker).await
        });
        reading.buffered(self.run.parallel.get()).try_for_each(async |_| Ok(())).await
    }

    pub(super) async fn docker_on(&self, machine: &Name, state: &Snapshot) -> Result<ProjectClient, DeploymentError> {
        let declared = self.declared_machine(machine, state).ok_or_else(|| DeploymentError::refused(machine, "is neither declared nor recorded"))?;
        let docker = self.docker(declared, state).await.map_err(during(format_args!("reach {}", declared.id)))?;
        Ok(self.claim.fenced(docker))
    }

    fn holds(&self, machine: &Id<{ Kind::Machine }>, paused: &PausedWriters) -> bool {
        let state = self.state();
        state.target(machine.name()).retains_work() && state.hosts.get(machine) == paused.host_key.as_ref()
    }

    async fn occupants(&self, writers: &Writers, machine: &Name, docker: &ProjectClient) -> Result<(BTreeMap<String, Address>, BTreeMap<String, Address>), DeploymentError> {
        let (renames, project, volumes) = (self.renames(), &self.project, writers.volumes.get(machine));
        self.claim.admit().await?;
        let occupants = docker.containers(HashMap::new()).await?.into_iter().filter_map(|container| {
            let labels = container.labels.as_ref();
            let component = (Owner::read(&project.namespace, labels) == project.owner).then(|| Component::read(labels)).flatten();
            let program = component.as_ref().and_then(Component::program).map(|program| program.owner());
            let mounted = || container.mounts.iter().flatten().find_map(|mount| volumes?.get(mount.name.as_deref()?));
            let owner = program.and_then(|program| writers.owners.get(&renames.current(&program))).or_else(mounted)?.clone();
            let is_copy = component.is_some_and(|component| component.is_copy());
            match container.state? {
                ContainerSummaryStateEnum::PAUSED if !is_copy => Some(Err(DeploymentError::refused(owner, "unpause its container before restoring data"))),
                ContainerSummaryStateEnum::PAUSED | ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::RESTARTING => Some(Ok((is_copy, (container.id?, owner)))),
                _ => None,
            }
        });
        occupants.process_results(|occupants| occupants.partition_map(|(is_copy, occupant)| if is_copy { Either::Right(occupant) } else { Either::Left(occupant) }))
    }

    async fn active_writers(&self, writers: &Writers, machine: &Name, state: &Snapshot) -> Result<(Id<{ Kind::Machine }>, PausedWriters), DeploymentError> {
        let (id, docker) = (Id::<{ Kind::Machine }>::from(machine.clone()), self.docker_on(machine, state).await?);
        let (containers, copies) = self.occupants(writers, machine, &docker).await?;
        let stray = copies.first_key_value().filter(|_| writers.cutover);
        stray.map_or(Ok(()), |(container, owner)| {
            Err(DeploymentError::refused(owner, format_args!("still runs in container {container} on {id}, which the state names no longer. Remove it before restoring data")))
        })?;
        let (renames, prefix) = (self.renames(), &service_prefix(&self.project));
        let affected = |service: &ServiceId| match UnitName::read(&self.project, &service.name)? {
            UnitName::Duty(duty @ HostDuty::Supervisor) if writers.cutover && !containers.is_empty() => Some(Address::from(&id).child(duty.into())),
            UnitName::Duty(duty) if writers.duties.get(machine).is_some_and(|duties| duties.contains(&duty)) => Some(Address::from(&id).child(Segment::Daemons)),
            UnitName::Daemon(daemon) => writers.owners.get(&renames.current(&Address::from(&daemon))).cloned(),
            UnitName::Duty(_) | UnitName::Member(_) | UnitName::Router(_) => None,
        };
        let manager = services_on(docker.host().machine.clone()).await?;
        self.claim.admit().await?;
        ServiceGroup { is_selected: &|service| affected(service).is_some(), bound: self.run.parallel, ..manager.group(prefix) }.recover().await?;
        let services = manager.services(prefix).await?.into_iter().filter_map(|(service, status)| {
            let owner = affected(&service)?;
            let running = status.is_active().then_some(Control::Resume).or_else(|| status.needs_stop().then_some(Control::Start));
            let resuming = (status.enabled == Some(true)).then_some(Control::Enable).into_iter().chain(running).collect::<Vec<_>>();
            (!resuming.is_empty()).then_some((service, PausedService { resuming, owner }))
        });
        let (host_key, services) = (state.hosts.get(&id).cloned(), services.collect());
        Ok((id, PausedWriters { host_key, containers, services }))
    }
}

// --- [PAUSE]

impl Claimed<'_> {
    pub(crate) async fn stop_writers<'paused>(&self, paused: impl IntoIterator<Item = (&'paused Id<{ Kind::Machine }>, &'paused PausedWriters)>) -> Result<(), DeploymentError> {
        let state = &self.state();
        let stopping = stream::iter(paused.into_iter().filter(|(machine, paused)| self.holds(machine, paused))).then(async |(machine, PausedWriters { containers, services, .. })| {
            let docker = self.docker_on(machine.name(), state).await?;
            let manager = services_on(docker.host().machine.clone()).await?;
            let controls = services.iter().flat_map(|(service, PausedService { resuming, .. })| {
                let disabling = resuming.contains(&Control::Enable).then_some(Control::Disable);
                disabling.into_iter().chain([Control::Stop]).map(move |action| (service, action))
            });
            let control = async |(service, action)| manager.control_with(service, action, async || Ok::<_, DeploymentError>(self.claim.admit().await?)).await;
            stream::iter(controls).then(control).try_collect::<()>().await?;
            Ok::<_, DeploymentError>(stream::iter(containers.keys()).then(|container| docker.stop(container)).try_collect::<()>().await?)
        });
        stopping.try_collect().await
    }

    pub(crate) async fn resume_writers<'paused>(
        &self,
        paused: impl IntoIterator<Item = (&'paused Id<{ Kind::Machine }>, &'paused PausedWriters)>,
        stays: impl Fn(&Name, Option<&ServiceId>, &Address) -> bool,
    ) -> Result<(), DeploymentError> {
        let (state, stays) = (&self.state(), &stays);
        let starting = paused.into_iter().filter(|(machine, paused)| self.holds(machine, paused)).map(async |(machine, PausedWriters { containers, services, .. })| {
            let docker = self.docker_on(machine.name(), state).await?;
            let manager = services_on(docker.host().machine.clone()).await?;
            let launches = containers.iter().filter(|(_, owner)| !stays(machine.name(), None, owner));
            let launches = launches.map(async |(container, _)| docker.relaunch(container).await.map(drop).map_err(DeploymentError::from));
            let services = services.iter().filter(|(service, paused)| !stays(machine.name(), Some(service), &paused.owner));
            let services = services.map(async |(service, PausedService { resuming, .. })| {
                let control = async |&action| manager.control_with(service, action, async || Ok::<_, DeploymentError>(self.claim.admit().await?)).await;
                stream::iter(resuming).then(control).try_collect::<()>().await
            });
            let starting = stream::iter(launches).buffered(self.run.parallel.get()).chain(stream::iter(services).buffered(self.run.parallel.get()));
            DeploymentError::collected::<_, ()>(starting.collect::<Vec<_>>().await)
        });
        DeploymentError::in_turn(starting).await
    }
}

impl PausedWriters {
    const fn is_empty(&self) -> bool { self.containers.is_empty() && self.services.is_empty() }

    fn joined(self, active: Self) -> Self {
        Self { host_key: self.host_key, containers: self.containers.into_iter().chain(active.containers).collect(), services: active.services.into_iter().chain(self.services).collect() }
    }
}

// --- [DEPENDENTS]

pub(crate) fn waiting(state: &Snapshot, dependencies: &Dependencies) -> BTreeMap<Address, BTreeSet<Address>> { writers_for(state, dependencies, &state.awaited_addresses()) }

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
    let recorded = state.live().filter(|(_, request)| request.action != Action::Remove);
    let recorded = recorded.flat_map(|(owner, request)| request.dependencies.iter().map(move |dependency| (dependency, owner)));
    let consumers = grouped::<_, _, Vec<_>>(declared.chain(recorded).map(|(dependency, consumer)| (dependency, [consumer])));
    let volumes = dependencies.links().iter().filter(|link| link.from.kind() == Kind::Instance && link.to.kind() == Kind::Volume).map(|link| (&link.from, &link.to)).collect::<BTreeMap<_, _>>();
    let backing = dependencies.links().iter().filter_map(|link| Some((&link.from, *volumes.get(&link.to)?))).collect::<BTreeMap<_, _>>();
    let writers = data.iter().flat_map(|resource| {
        let consumers = &consumers;
        let home = state.services.home(resource);
        let readers = home.into_iter().flat_map(|(instance, name)| super::readers(state, instance, name));
        let stored = home.and_then(|(instance, _)| state.service_volumes(instance).find_map(VolumeEntry::id)).map(Address::from);
        let mounts = backing.get(resource).copied().into_iter().chain(&stored).flat_map(|volume| consumers.get(volume).into_iter().flatten().copied()).filter(|owner| writing_program(owner).is_some());
        let mut seen = iter::once(resource).chain(readers).chain(mounts).collect::<BTreeSet<_>>();
        let mut pending = seen.iter().copied().collect::<Vec<_>>();
        iter::from_fn(move || {
            let dependency = pending.pop()?;
            pending.extend(consumers.get(dependency).into_iter().flatten().copied().filter(|consumer| seen.insert(*consumer)));
            Some(dependency)
        })
        .filter_map(writing_program)
        .map(move |owner| (owner, [resource.clone()]))
    });
    grouped(writers)
}

// --- [COPIES]

impl Operator<'_> {
    pub(crate) fn waiting_writers(&self, state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
        let data = &state.awaited_addresses() | &state.paused_by_restore();
        if data.is_empty() {
            return Ok(BTreeSet::new());
        }
        let dependencies = state.intent(self)?.dependencies;
        Ok(writers_for(state, &dependencies, &data).into_keys().collect())
    }
}

impl Claimed<'_> {
    pub(crate) async fn pause_waiting(&self, waiting: &BTreeMap<Address, BTreeSet<Address>>) -> Result<(), DeploymentError> {
        let state = self.state();
        let serving = state.awaited_databases().into_iter().filter_map(|database| Some(state.writing_machine(&database.instance)?.name().clone()));
        let duties = grouped(serving.flat_map(|machine| CONTENT_DUTIES.map(|duty| (machine.clone(), [duty]))));
        if waiting.is_empty() && duties.is_empty() {
            return Ok(());
        }
        let writers = Writers { owners: waiting.keys().cloned().collect(), duties, .. };
        DeploymentError::all(self.settle_apps(&writers.owners).await?)?;
        self.stop_writers(&self.observe_writers(&writers, BTreeMap::new()).await?).await
    }

    pub(super) async fn end_copies(&self, writers: &Writers) -> Result<Option<String>, DeploymentError> {
        let state = self.claim.current().await?;
        let waiting = self.converge_copies(&state, &writers.processes(&state)).await?.waiting()?;
        let state = self.claim.current().await?;
        let mut left = writers.processes(&state).into_iter().filter(|process| !state.replicas_of(Address::from(process)).members.is_empty());
        let waiting = waiting.first_key_value().map(|(process, waiting)| format!("{process} {waiting}"));
        Ok(waiting.or_else(|| left.next().map(|process| format!("{process} still has copies"))))
    }
}
