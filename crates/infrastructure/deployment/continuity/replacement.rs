use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerSummaryStateEnum;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana::daemon::{BACKUP, LIVENESS, OUTBOX_RELAY};
use zirbana::machine::Reach;
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::{Docker, Label};
use zirbana_machine::Machine;
use zirbana_placement::dependencies::{Dependencies, Relation};
use zirbana_provisioning::graph::Action;
use zirbana_service_manager::{Control, ServiceId, ServiceManager};

use super::{lost_machine, service_restore::refused};
use crate::DeploymentError;
use crate::application::application;
use crate::machines::daemons::{manager, service_prefix};
use crate::operator::Operator;
use crate::ownership::{WorkloadLabel, has_same_owner, labelled};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Runtime<'claim> {
    pub(super) docker: Docker,
    manager: ServiceManager,
    claim: &'claim Claim,
    bound: NonZero<usize>,
}

#[serde_as]
#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Paused {
    writers: BTreeMap<String, Address>,
    #[serde_as(as = "Vec<(_, _)>")]
    services: BTreeMap<ServiceId, (Option<ControlMode>, bool, Address)>,
}

impl Paused {
    pub(super) fn extend(&mut self, current: Self) {
        self.writers.extend(current.writers);
        current.services.into_iter().for_each(|(id, service)| {
            self.services.entry(id).or_insert(service);
        });
    }
}

impl Rename for Paused {
    fn renamed(self, renames: &Renames) -> Self {
        let services = self.services.into_iter().map(|(id, (mode, enabled, owner))| (id, (mode, enabled, owner.renamed(renames)))).collect();
        Self { writers: self.writers.renamed(renames), services }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum ControlMode {
    Activation,
    Service,
}

pub(super) struct Writers {
    pub(super) owners: BTreeSet<Address>,
    pub(super) machines: BTreeSet<Name>,
    volumes: BTreeMap<Name, Vec<(Address, String)>>,
    cutover: bool,
}

impl Writers {
    pub(super) fn for_data(state: &Snapshot, dependencies: &Dependencies, data: &BTreeSet<Address>, machines: BTreeSet<Name>) -> Self {
        let owners = writers_for(state, dependencies, data).into_keys().collect();
        let mounts = state.volumes.0.iter().filter_map(|(point, held)| {
            let owner = data.get(&point.replica.owner).filter(|owner| owner.kind() == Kind::Volume)?;
            Some((point.replica.machine.clone()?, [(owner.clone(), held.volume.clone())]))
        });
        Self { owners, machines, volumes: zirbana::errors::grouped(mounts), cutover: true }
    }

    pub(super) async fn containers(&self, runtime: &BTreeMap<Name, Runtime<'_>>, operator: &Operator<'_>, bound: NonZero<usize>) -> Result<BTreeMap<Name, Paused>, DeploymentError> {
        let renames = operator.document.renames(operator.environment);
        let ownership = operator.project.labels();
        let paused = |resource: &Address| refused(resource, "unpause its container before restoring data");
        let reading = stream::iter(runtime).map(async |(machine, Runtime { docker, claim, .. })| {
            claim.admit().await?;
            let containers = docker.project_containers(&operator.project).await?;
            let managed = containers.into_iter().filter_map(|held| {
                let labels = held.labels.as_ref();
                has_same_owner(labels, Some(&ownership)).then_some(())?;
                let container = || {
                    labelled(labels, Label::Name)
                        .filter(|_| [WorkloadLabel::ServiceEngine, WorkloadLabel::Ingress].into_iter().all(|label| labelled(labels, label).is_none()))
                        .and_then(|name| name.parse::<Id<{ Kind::Container }>>().ok())
                        .map(|id| Address::from(&id))
                };
                let declared = application(&held).map(|app| Address::from(Segment::App(app))).or_else(container)?;
                let writer = self.owners.get(&renames.current(&declared))?;
                match held.state? {
                    ContainerSummaryStateEnum::PAUSED => Some(Err(paused(writer))),
                    ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::RESTARTING => Some(Ok((held.id?, writer.clone()))),
                    _ => None,
                }
            });
            let managed = managed.collect::<Result<BTreeMap<_, _>, _>>()?;
            let known = &managed;
            let mounted = stream::iter(self.volumes.get(machine).into_iter().flatten()).then(async |(owner, volume)| {
                let consumers = docker.volume_consumers(volume).await?;
                let active = consumers.into_iter().filter(move |(id, running)| *running && !known.contains_key(id));
                Ok::<_, DeploymentError>(stream::iter(active.map(move |(id, _)| Ok::<_, DeploymentError>((id, owner)))))
            });
            let active = mounted.try_flatten().and_then(async |(id, owner)| {
                let state = docker.container(&id).await?.and_then(|held| held.state);
                (state.and_then(|state| state.paused) != Some(true)).ok_or_else(|| paused(owner))?;
                Ok((id, owner.clone()))
            });
            let mut writers = active.try_collect::<BTreeMap<_, _>>().await?;
            writers.extend(managed);
            Ok::<_, DeploymentError>((machine.clone(), Paused { writers, ..Paused::default() }))
        });
        reading.buffered(bound.get()).try_collect().await
    }

    pub(super) async fn participants(
        &self,
        runtime: &BTreeMap<Name, Runtime<'_>>,
        operator: &Operator<'_>,
        state: &Snapshot,
        bound: NonZero<usize>,
    ) -> Result<BTreeMap<Name, Paused>, DeploymentError> {
        crate::workloads::pause(operator, state, &self.owners, bound).await?;
        let mut selected = self.containers(runtime, operator, bound).await?;
        let renames = operator.document.renames(operator.environment);
        let prefix = &service_prefix(&operator.project);
        let reading = stream::iter(&mut selected).map(async |(machine, Paused { writers, services })| {
            let Runtime { manager, claim, .. } = runtime.get(machine).ok_or_else(|| refused(machine, "its writers have no reachable machine"))?;
            let affected = |id: &ServiceId| match id.name.strip_prefix(prefix)? {
                LIVENESS if self.cutover && !writers.is_empty() => Some(Address::from(Segment::Machine(machine.clone())).child(Segment::Daemon(LIVENESS.parse().ok()?))),
                BACKUP | OUTBOX_RELAY if self.machines.contains(machine) => Some(Address::from(Segment::Machine(machine.clone())).child(Segment::Daemons)),
                name => self.owners.get(&renames.current(&Segment::Daemon(name.parse().ok()?).into())).cloned(),
            };
            claim.admit().await?;
            manager.recover_selected(prefix, bound, |id| affected(id).is_some()).await?;
            *services = manager
                .observe(prefix, &[])
                .await?
                .services
                .into_iter()
                .filter_map(|(id, status)| {
                    let owner = affected(&id)?;
                    let mode = status.is_active().then_some(ControlMode::Activation).or_else(|| status.needs_stop().then_some(ControlMode::Service));
                    let enabled = status.enabled == Some(true);
                    (mode.is_some() || enabled).then_some((id, (mode, enabled, owner)))
                })
                .collect();
            Ok::<_, DeploymentError>(())
        });
        reading.buffered(bound.get()).try_collect::<()>().await?;
        Ok(selected)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn writers(state: &Snapshot, dependencies: &Dependencies) -> Result<BTreeMap<Address, BTreeSet<Address>>, DeploymentError> {
    Ok(writers_for(state, dependencies, &lost_machine::awaiting(state)?))
}

pub(crate) fn waiting(operator: &Operator<'_>, state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    let data = [lost_machine::awaiting(state)?, super::service_restore::affected(state)?, super::data::affected(state)?].into_iter().flatten().collect::<BTreeSet<_>>();
    operator.environment.filter(|_| !data.is_empty()).map_or(Ok(BTreeSet::new()), |named| {
        let dependencies = crate::plan::placement(operator.document, named, &state.native())?.dependencies;
        Ok(writers_for(state, &dependencies, &data).into_keys().collect())
    })
}

fn writers_for(state: &Snapshot, dependencies: &Dependencies, data: &BTreeSet<Address>) -> BTreeMap<Address, BTreeSet<Address>> {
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
        let stored = home.and_then(|(instance, _)| state.service_volume(instance)).map(|(point, _)| &point.replica.owner).filter(|owner| owner.kind() == Kind::Volume);
        let mounts = backing.get(resource).copied().into_iter().chain(stored).flat_map(|volume| consumers.get(volume).into_iter().flatten().copied()).filter(|owner| writer(owner).is_some());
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

pub(super) async fn runtime<'claim>(
    operator: &Operator<'_>,
    state: &Snapshot,
    claim: &'claim Claim,
    bound: NonZero<usize>,
    required: &BTreeSet<Name>,
) -> Result<BTreeMap<Name, Runtime<'claim>>, DeploymentError> {
    let named = operator.environment.ok_or_else(|| refused(operator.name(), "needs a named environment"))?;
    let connections = operator.connections(named);
    let former = state.declared.iter().flat_map(|prior| &prior.machines).filter(|old| named.machines.iter().all(|machine| machine.id != old.id));
    let available =
        named.machines.iter().chain(former).filter(|machine| machine.reach() != Reach::Priced).filter(|machine| state.hosts.contains_key(machine.id.name()) || required.contains(machine.id.name()));
    let connecting = stream::iter(available).map(async |machine| {
        let ssh = connections.client(machine, state).await?;
        let docker = claim.fenced(Docker::connect(zirbana_docker::Host::from(&ssh))?);
        let reached = Machine::from(ssh);
        let home = reached.home().await?;
        Ok::<_, DeploymentError>((machine.id.name().clone(), Runtime { docker, manager: manager(reached, &home), claim, bound }))
    });
    connecting.buffered(bound.get()).try_collect().await
}

pub(crate) async fn pause(operator: &Operator<'_>, claim: &Claim, waiting: &BTreeMap<Address, BTreeSet<Address>>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let machines = lost_machine::databases_awaiting(&state)?.into_iter().filter_map(|database| state.home(&database.instance).cloned()).collect::<BTreeSet<_>>();
    match operator.environment {
        Some(_) if !waiting.is_empty() || !machines.is_empty() => {
            let selected = Writers { owners: waiting.keys().cloned().collect(), machines, volumes: BTreeMap::new(), cutover: false };
            let runtime = runtime(operator, &state, claim, bound, &BTreeSet::new()).await?;
            let paused = selected.participants(&runtime, operator, &state, bound).await?;
            pause_writers(&runtime, &paused, claim).await
        }
        _ => Ok(()),
    }
}

pub(super) async fn pause_writers(runtime: &BTreeMap<Name, Runtime<'_>>, paused: &BTreeMap<Name, Paused>, claim: &Claim) -> Result<(), DeploymentError> {
    let stopping = stream::iter(paused).then(async |(name, participants)| {
        let Runtime { docker, manager, .. } = runtime.get(name).ok_or_else(|| refused(name, "its writers have no reachable machine"))?;
        let controls = participants.services.iter().flat_map(|(service, (_, enabled, _))| enabled.then_some(Control::Disable).into_iter().chain([Control::Stop]).map(move |action| (service, action)));
        let stop = async |(service, action)| manager.control_with(service, action, async || Ok::<_, DeploymentError>(claim.admit().await?)).await;
        stream::iter(controls).then(stop).try_collect::<()>().await?;
        stream::iter(participants.writers.keys()).then(|container| docker.stop(container)).try_collect::<()>().await?;
        Ok::<_, DeploymentError>(())
    });
    stopping.try_collect().await
}

pub(super) async fn resume(runtime: &BTreeMap<Name, Runtime<'_>>, paused: &BTreeMap<Name, Paused>, excluding: &BTreeSet<Address>, claim: &Claim) -> Result<(), DeploymentError> {
    let starting = stream::iter(paused).then(async |(name, participants)| {
        let Runtime { docker, manager, bound, .. } = runtime.get(name).ok_or_else(|| refused(name, "its writers have no reachable machine"))?;
        let launches = participants.writers.iter().filter(|(_, owner)| !excluding.contains(*owner)).map(async |(container, _)| docker.launch(container).await.map(drop).map_err(DeploymentError::from));
        let services = participants.services.iter().filter(|(_, (_, _, owner))| !excluding.contains(owner)).map(async |(service, (mode, enabled, _))| {
            let current = async || Ok::<_, DeploymentError>(claim.admit().await?);
            OptionFuture::from(enabled.then(|| manager.control_with(service, Control::Enable, current))).await.transpose()?;
            match mode {
                Some(ControlMode::Activation) => {
                    claim.admit().await?;
                    manager.resume(service).await?;
                }
                Some(ControlMode::Service) => manager.control_with(service, Control::Start, current).await?,
                None => (),
            }
            Ok::<_, DeploymentError>(())
        });
        let starting = stream::iter(launches).buffered(bound.get()).chain(stream::iter(services).buffered(bound.get()));
        DeploymentError::all(starting.filter_map(async |result| result.err()).collect::<Vec<_>>().await)
    });
    DeploymentError::all(starting.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
}
