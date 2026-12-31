use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::ContainerSummaryStateEnum;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::{Either, Itertools, chain};
use zirbana::daemon::HostDuty;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::ProjectClient;
use zirbana_placement::dependencies::{Dependencies, Relation};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Share;
use zirbana_provisioning::graph::Action;
use zirbana_service_manager::{Control, ServiceId};

use super::{lost_machine, recovery, refused};
use crate::DeploymentError;
use crate::application::copies::Converged;
use crate::host::ownership::{Component, has_same_owner};
use crate::machines::daemons::{UnitName, service_prefix, services_on};
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::volumes::VolumeEntry;
use crate::state::work::continuity::{ControlMode, PausedService, PausedWriters};
use crate::state::work::machines::Daemon;
use crate::state::work::workloads::{Attempt, Process};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONTENT_DUTIES: [HostDuty; 3] = [HostDuty::Backup, HostDuty::BackupSanitized, HostDuty::OutboxRelay];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [WRITERS]

pub(crate) struct Writers {
    pub(super) owners: BTreeSet<Address>,
    pub(super) duties: BTreeMap<Name, Vec<HostDuty>>,
    volumes: BTreeMap<Name, Vec<(Address, String)>>,
    cutover: bool,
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
        Self { owners: BTreeSet::new(), duties: BTreeMap::new(), volumes: BTreeMap::from([(machine.clone(), volumes)]), cutover: false }
    }

    pub(super) fn for_data(state: &Snapshot, dependencies: &Dependencies, data: &BTreeSet<Address>, duties: impl IntoIterator<Item = (Name, HostDuty)>) -> Self {
        let owners = writers_for(state, dependencies, data).into_keys().collect();
        let volumes = data.iter().filter_map(|owner| state.volumes.named_at(owner)).map(VolumeEntry::from);
        let mounts = volumes.flat_map(|volume| volume.machines().map(move |machine| (machine.clone(), [(volume.owner(), volume.name().to_owned())])));
        let relays = data.iter().filter_map(|owner| state.services.home(owner)).flat_map(|(server, _)| state.relays_to(&state.services.address(server)).cloned().collect_vec());
        let duties = duties.into_iter().chain(relays.map(|on| (on.name().clone(), HostDuty::OutboxRelay)));
        Self { owners, duties: grouped(duties.map(|(machine, duty)| (machine, [duty]))), volumes: grouped(mounts), cutover: true }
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
        let attempts = requests().filter(|request| request.outcome.is_none()).filter_map(|request| request.receipt_of::<Process>());
        let tasks = attempts.filter_map(|attempt| if let Attempt::Started(run) = attempt { run.machine() } else { None }).map(Id::name);
        let daemons = requests().filter_map(|request| request.work_of::<Daemon>()).flat_map(|daemon| daemon.on.machines()).map(Id::name);
        let hosts = chain!(self.duties.keys(), self.volumes.keys(), running, placed, tasks, daemons);
        hosts.filter(|machine| state.retains_work(machine)).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Claimed<'_> {
    pub(super) async fn docker_on<'known>(&'known self, machine: &Name, state: &'known Snapshot) -> Result<(&'known Id<{ Kind::Machine }>, ProjectClient), DeploymentError> {
        let declared = self.declared_machine(machine, state).ok_or_else(|| refused(machine, "is neither declared nor recorded"))?;
        let docker = self.docker(declared, state).await.map_err(|error| error.during(format!("reach {}", declared.id)))?;
        Ok((&declared.id, self.claim.fenced(docker)))
    }

    fn holds(&self, machine: &Id<{ Kind::Machine }>, paused: &PausedWriters) -> bool {
        let state = self.state();
        state.retains_work(machine.name()) && state.hosts.get(machine) == paused.host_key.as_ref()
    }

    // --- [OBSERVATION]

    pub(super) async fn require_unpaused(&self, writers: &Writers) -> Result<(), DeploymentError> {
        let state = &self.state();
        let reading = stream::iter(writers.hosts(state)).map(async |machine| {
            let (_, docker) = self.docker_on(machine, state).await?;
            self.occupants(writers, machine, &docker).await
        });
        reading.buffered(self.run.parallel.get()).try_for_each(async |_| Ok(())).await
    }

    pub(crate) async fn observe_writers(&self, writers: &Writers, paused: BTreeMap<Id<{ Kind::Machine }>, PausedWriters>) -> Result<BTreeMap<Id<{ Kind::Machine }>, PausedWriters>, DeploymentError> {
        let state = &self.claim.current().await?;
        self.pause_workloads(state, &writers.owners).await?;
        let reading = stream::iter(writers.hosts(state)).map(|machine| self.active_writers(writers, machine, state)).buffered(self.run.parallel.get());
        let active = reading.try_collect::<Vec<_>>().await?.into_iter().filter(|(_, active)| !active.is_empty());
        let paused = paused.into_iter().filter(|(machine, paused)| self.holds(machine, paused));
        Ok(paused.chain(active).into_grouping_map().reduce(|paused, _, active| paused.joined(active)).into_iter().collect())
    }

    async fn occupants(&self, writers: &Writers, machine: &Name, docker: &ProjectClient) -> Result<(BTreeMap<String, Address>, BTreeMap<String, Address>), DeploymentError> {
        let (renames, ownership) = (self.renames(), self.project.labels());
        let volumes = writers.volumes.get(machine).into_iter().flatten().map(|(owner, volume)| (volume.as_str(), owner)).collect::<BTreeMap<_, _>>();
        self.claim.admit().await?;
        let occupants = docker.containers(HashMap::new()).await?.into_iter().filter_map(|container| {
            let labels = container.labels.as_ref();
            let component = has_same_owner(labels, Some(&ownership)).then(|| Component::read(labels)).flatten();
            let program = component.as_ref().and_then(|component| match component {
                Component::Process { process, .. } => Some(Address::from(&process.app)),
                Component::Container(id) => Some(Address::from(id)),
                Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => None,
            });
            let mounted = || container.mounts.iter().flatten().find_map(|mount| volumes.get(mount.name.as_deref()?).copied());
            let owner = program.and_then(|program| writers.owners.get(&renames.current(&program))).or_else(mounted)?.clone();
            let is_copy = component.is_some_and(|component| component.is_copy());
            match container.state? {
                ContainerSummaryStateEnum::PAUSED if !is_copy => Some(Err(refused(owner, "unpause its container before restoring data"))),
                ContainerSummaryStateEnum::PAUSED | ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::RESTARTING => Some(Ok((is_copy, (container.id?, owner)))),
                _ => None,
            }
        });
        occupants.process_results(|occupants| occupants.partition_map(|(is_copy, occupant)| if is_copy { Either::Right(occupant) } else { Either::Left(occupant) }))
    }

    async fn active_writers(&self, writers: &Writers, machine: &Name, state: &Snapshot) -> Result<(Id<{ Kind::Machine }>, PausedWriters), DeploymentError> {
        let (id, docker) = self.docker_on(machine, state).await?;
        let (containers, copies) = self.occupants(writers, machine, &docker).await?;
        let stray = copies.first_key_value().filter(|_| writers.cutover);
        stray
            .map_or(Ok(()), |(container, owner)| Err(refused(owner, format_args!("still runs in container {container} on {id}, which the state names no longer. Remove it before restoring data"))))?;
        let (renames, prefix) = (self.renames(), &service_prefix(&self.project));
        let affected = |service: &ServiceId| match UnitName::read(&self.project, &service.name)? {
            UnitName::Duty(duty @ HostDuty::Supervisor) if writers.cutover && !containers.is_empty() => Some(Address::from(id).child(duty.into())),
            UnitName::Duty(duty) if writers.duties.get(machine).is_some_and(|duties| duties.contains(&duty)) => Some(Address::from(id).child(Segment::Daemons)),
            UnitName::Daemon(daemon) => writers.owners.get(&renames.current(&Address::from(&daemon))).cloned(),
            UnitName::Duty(_) | UnitName::Member(_) | UnitName::Router(_) => None,
        };
        let manager = services_on(docker.host().machine.clone()).await?;
        self.claim.admit().await?;
        manager.recover(prefix, |service| affected(service).is_some(), self.run.parallel).await?;
        let services = manager.observe(prefix, &[]).await?.services.into_iter().filter_map(|(service, status)| {
            let owner = affected(&service)?;
            let control = status.is_active().then_some(ControlMode::Activation).or_else(|| status.needs_stop().then_some(ControlMode::Service));
            let enabled = status.enabled == Some(true);
            (control.is_some() || enabled).then_some((service, PausedService { control, enabled, owner }))
        });
        let services = services.collect();
        Ok((id.clone(), PausedWriters { host_key: state.hosts.get(id).cloned(), containers, services }))
    }

    // --- [PAUSE]

    pub(crate) async fn stop_writers(&self, paused: &BTreeMap<Id<{ Kind::Machine }>, PausedWriters>) -> Result<(), DeploymentError> {
        let state = &self.state();
        let stopping = stream::iter(paused.iter().filter(|(machine, paused)| self.holds(machine, paused))).then(async |(machine, PausedWriters { containers, services, .. })| {
            let (_, docker) = self.docker_on(machine.name(), state).await?;
            let manager = services_on(docker.host().machine.clone()).await?;
            let controls =
                services.iter().flat_map(|(service, PausedService { enabled, .. })| enabled.then_some(Control::Disable).into_iter().chain([Control::Stop]).map(move |action| (service, action)));
            let control = async |(service, action)| manager.control_with(service, action, async || Ok::<_, DeploymentError>(self.claim.admit().await?)).await;
            stream::iter(controls).then(control).try_collect::<()>().await?;
            Ok::<_, DeploymentError>(stream::iter(containers.keys()).then(|container| docker.stop(container)).try_collect::<()>().await?)
        });
        stopping.try_collect().await
    }

    pub(crate) async fn resume_writers(&self, paused: &BTreeMap<Id<{ Kind::Machine }>, PausedWriters>, stays: impl Fn(&Name, Option<&ServiceId>, &Address) -> bool) -> Result<(), DeploymentError> {
        let (state, stays) = (&self.state(), &stays);
        let starting = stream::iter(paused.iter().filter(|(machine, paused)| self.holds(machine, paused))).then(async |(machine, PausedWriters { containers, services, .. })| {
            let (_, docker) = self.docker_on(machine.name(), state).await?;
            let manager = services_on(docker.host().machine.clone()).await?;
            let launches = containers.iter().filter(|(_, owner)| !stays(machine.name(), None, owner));
            let launches = launches.map(async |(container, _)| docker.relaunch(container).await.map(drop).map_err(DeploymentError::from));
            let services = services.iter().filter(|(service, paused)| !stays(machine.name(), Some(service), &paused.owner));
            let services = services.map(async |(service, PausedService { control, enabled, .. })| {
                let current = async || Ok::<_, DeploymentError>(self.claim.admit().await?);
                OptionFuture::from(enabled.then(|| manager.control_with(service, Control::Enable, current))).await.transpose()?;
                match control {
                    Some(ControlMode::Activation) => {
                        self.claim.admit().await?;
                        manager.control(service, Control::Resume).await?;
                    }
                    Some(ControlMode::Service) => manager.control_with(service, Control::Start, current).await?,
                    None => (),
                }
                Ok::<_, DeploymentError>(())
            });
            let starting = stream::iter(launches).buffered(self.run.parallel.get()).chain(stream::iter(services).buffered(self.run.parallel.get()));
            DeploymentError::all(starting.filter_map(async |result| result.err()).collect::<Vec<_>>().await)
        });
        DeploymentError::all(starting.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }
}

// --- [DEPENDENTS]

pub(crate) fn waiting(state: &Snapshot, dependencies: &Dependencies) -> BTreeMap<Address, BTreeSet<Address>> { writers_for(state, dependencies, &lost_machine::Awaited::of(state).addresses(state)) }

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
    let consumers = grouped::<_, _, Vec<_>>(declared.chain(dependencies.readers()).chain(recorded).map(|(dependency, consumer)| (dependency, [consumer])));
    let volumes = dependencies.links().iter().filter(|link| link.from.kind() == Kind::Instance && link.to.kind() == Kind::Volume).map(|link| (&link.from, &link.to)).collect::<BTreeMap<_, _>>();
    let backing = dependencies.links().iter().filter_map(|link| Some((&link.from, *volumes.get(&link.to)?))).collect::<BTreeMap<_, _>>();
    let writers = data.iter().flat_map(|resource| {
        let consumers = &consumers;
        let home = state.services.home(resource);
        let readers = home.into_iter().flat_map(|(instance, name)| super::readers(state, instance, name));
        let stored = home.and_then(|(instance, _)| state.service_volumes(instance).find_map(VolumeEntry::named)).map(|(id, _)| Address::from(id));
        let mounts = backing.get(resource).copied().into_iter().chain(&stored).flat_map(|volume| consumers.get(volume).into_iter().flatten().copied()).filter(|owner| of(owner).is_some());
        let mut seen = iter::once(resource).chain(readers).chain(mounts).collect::<BTreeSet<_>>();
        let mut pending = seen.iter().copied().collect::<Vec<_>>();
        iter::from_fn(move || {
            let dependency = pending.pop()?;
            pending.extend(consumers.get(dependency).into_iter().flatten().copied().filter(|consumer| seen.insert(*consumer)));
            Some(dependency)
        })
        .filter_map(of)
        .map(move |owner| (owner, [resource.clone()]))
    });
    grouped(writers)
}

pub(crate) fn of(address: &Address) -> Option<Address> {
    match address.segments() {
        [owner @ (Segment::App(_) | Segment::Container(_) | Segment::Daemon(_))]
        | [owner @ Segment::App(_), Segment::Process(_) | Segment::Release]
        | [Segment::Machine(_), owner @ Segment::Daemon(_)] => Some(owner.clone().into()),
        _ => None,
    }
}

// --- [COPIES]

impl Operator<'_> {
    pub(crate) fn waiting_writers(&self, state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
        let data = &lost_machine::Awaited::of(state).addresses(state) | &recovery::paused(state);
        if data.is_empty() {
            return Ok(BTreeSet::new());
        }
        let dependencies = crate::definition::target::placement(self.document, self.environment, &state.native())?.dependencies;
        Ok(writers_for(state, &dependencies, &data).into_keys().collect())
    }
}

impl Claimed<'_> {
    pub(super) async fn end_copies(&self, writers: &Writers) -> Result<Option<String>, DeploymentError> {
        let state = self.claim.current().await?;
        let Converged { waiting, failures, .. } = self.converge_copies(&state, &writers.processes(&state)).await?;
        DeploymentError::all(failures)?;
        let state = self.claim.current().await?;
        let mut left = writers.processes(&state).into_iter().filter(|process| state.replicas.get(&Address::from(process)).is_some_and(|replicas| !replicas.members.is_empty()));
        let waiting = waiting.first_key_value().map(|(process, waiting)| format!("{process} {waiting}"));
        Ok(waiting.or_else(|| left.next().map(|process| format!("{process} still has copies"))))
    }

    pub(crate) async fn pause_waiting(&self, waiting: &BTreeMap<Address, BTreeSet<Address>>) -> Result<(), DeploymentError> {
        let state = self.state();
        let serving = lost_machine::Awaited::of(&state).databases(&state).into_iter().filter_map(|database| state.writer(&database.instance).ok()?.machine.map(|on| on.name().clone()));
        let duties = grouped(serving.flat_map(|machine| CONTENT_DUTIES.map(|duty| (machine.clone(), [duty]))));
        if waiting.is_empty() && duties.is_empty() {
            return Ok(());
        }
        let writers = Writers { owners: waiting.keys().cloned().collect(), duties, volumes: BTreeMap::new(), cutover: false };
        DeploymentError::all(self.settle_apps(&writers.owners).await?)?;
        self.stop_writers(&self.observe_writers(&writers, BTreeMap::new()).await?).await
    }
}
