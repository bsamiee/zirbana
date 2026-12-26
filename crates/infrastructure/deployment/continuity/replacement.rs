use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerSummaryStateEnum;
use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana::daemon::{BACKUP, LIVENESS, OUTBOX_RELAY};
use zirbana::machine::Reach;
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Kind, Segment};
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Label};
use zirbana_machine::Machine;
use zirbana_placement::dependencies::{Dependencies, Relation};
use zirbana_provisioning::graph::Action;
use zirbana_service_manager::{Control, ProcessState, ServiceId, ServiceManager};

use super::{lost_machine, service_restore::refused};
use crate::DeploymentError;
use crate::application::application;
use crate::machines::daemons::{manager, service_prefix};
use crate::operator::Operator;
use crate::ownership::{WorkloadLabel, labelled};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Runtime<'claim> {
    pub(super) docker: Docker,
    manager: ServiceManager,
    claim: &'claim Claim,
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
            let owner = &point.replica.owner;
            (owner.kind() == Kind::Volume && data.contains(owner)).then_some((point.replica.machine.clone()?, [(owner.clone(), held.volume.clone())]))
        });
        Self { owners, machines, volumes: zirbana::errors::grouped(mounts), cutover: true }
    }

    pub(super) async fn participants(
        &self,
        runtime: &BTreeMap<Name, Runtime<'_>>,
        operator: &Operator<'_>,
        state: &Snapshot,
        bound: NonZero<usize>,
    ) -> Result<BTreeMap<Name, Paused>, DeploymentError> {
        crate::workloads::pause(operator, state, &self.owners, bound).await?;
        let named = operator.environment;
        let renames = &operator.document.renames(named);
        let prefix = &service_prefix(&operator.project);
        let custom = self
            .owners
            .iter()
            .filter_map(|owner| match owner.segments() {
                [Segment::Container(name)] => Some((operator.project.container_name(name), owner)),
                _ => None,
            })
            .collect::<BTreeMap<_, _>>();
        let reading = stream::iter(runtime).map(async |(machine, Runtime { docker, manager, claim })| {
            claim.admit().await?;
            manager.recover(prefix, bound).await?;
            let (containers, services) = tokio::join!(docker.project_containers(&operator.project), manager.observe(prefix, &[]));
            let active =
                containers?.into_iter().filter(|held| matches!(held.state, Some(ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::RESTARTING | ContainerSummaryStateEnum::PAUSED)));
            let managed = active.filter_map(|held| {
                let labels = held.labels.as_ref();
                let container = || {
                    labelled(labels, Label::Name)
                        .filter(|_| [WorkloadLabel::ServiceEngine, WorkloadLabel::Ingress].into_iter().all(|label| labelled(labels, label).is_none()))
                        .and_then(|name| Name::try_new(name).ok())
                        .map(Segment::Container)
                };
                let owner = application(&held).map(Segment::App).or_else(container).map(|owner| renames.current(&owner.into()));
                let owner = owner.filter(|owner| self.owners.contains(owner)).or_else(|| names(&held).find_map(|name| custom.get(name).copied().cloned()))?;
                Some((held.id?, owner))
            });
            let mut writers = BTreeMap::new();
            for (owner, volume) in self.volumes.get(machine).into_iter().flatten() {
                writers.extend(docker.volume_consumers(volume).await?.into_iter().filter_map(|(id, running)| running.then(|| (id, owner.clone()))));
            }
            writers.extend(managed);
            let services = services?
                .services
                .into_iter()
                .filter_map(|(id, status)| {
                    let owner = match id.name.strip_prefix(prefix)? {
                        LIVENESS if self.cutover && !writers.is_empty() => Address::from(Segment::Machine(machine.clone())).child(Segment::Daemon(LIVENESS.parse().ok()?)),
                        BACKUP | OUTBOX_RELAY if self.machines.contains(machine) => Address::from(Segment::Machine(machine.clone())).child(Segment::Daemons),
                        name => self.owners.get(&renames.current(&Segment::Daemon(name.parse().ok()?).into()))?.clone(),
                    };
                    let mode = match (status.is_active(), status.process) {
                        (true, _) => Some(ControlMode::Activation),
                        (false, ProcessState::Running { .. }) => Some(ControlMode::Service),
                        (false, ProcessState::NotLoaded | ProcessState::Ended(_)) => None,
                    };
                    let enabled = status.enabled == Some(true);
                    (mode.is_some() || enabled).then_some((id, (mode, enabled, owner)))
                })
                .collect();
            Ok::<_, DeploymentError>((machine.clone(), Paused { writers, services }))
        });
        reading.buffered(bound.get()).try_collect().await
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

pub(crate) fn writers_for(state: &Snapshot, dependencies: &Dependencies, data: &BTreeSet<Address>) -> BTreeMap<Address, BTreeSet<Address>> {
    if data.is_empty() {
        return BTreeMap::new();
    }
    let declared = dependencies.links().iter().flat_map(|link| [Some((&link.to, &link.from)), (link.relation == Relation::Runs).then_some((&link.from, &link.to))].into_iter().flatten());
    let recorded = state
        .records
        .iter()
        .flat_map(|(owner, record)| record.live().filter(|request| request.action != Action::Remove).flat_map(move |request| request.dependencies.iter().map(move |dependency| (dependency, owner))));
    let consumers = zirbana::errors::grouped::<_, _, Vec<_>>(declared.chain(recorded).map(|(dependency, consumer)| (dependency, [consumer])));
    let mut writers = BTreeMap::<_, BTreeSet<_>>::new();
    for resource in data {
        let mut seen = BTreeSet::from([resource]);
        let mut pending = vec![resource];
        while let Some(dependency) = pending.pop() {
            pending.extend(consumers.get(dependency).into_iter().flatten().copied().filter(|consumer| seen.insert(*consumer)));
            if let Some(owner) = writer(dependency) {
                writers.entry(owner).or_default().insert(resource.clone());
            }
        }
    }
    writers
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
        Ok::<_, DeploymentError>((machine.id.name().clone(), Runtime { docker, manager: manager(reached, &home), claim }))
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
    for (name, participants) in paused {
        let Runtime { docker, manager, .. } = runtime.get(name).ok_or_else(|| refused(name, "its writers have no reachable machine"))?;
        for (service, (_, enabled, _)) in &participants.services {
            let current = async || Ok::<_, DeploymentError>(claim.admit().await?);
            if *enabled {
                manager.control_with(service, Control::Disable, current).await?;
            }
            manager.control_with(service, Control::Stop, current).await?;
        }
        for container in participants.writers.keys() {
            docker.stop(container).await?;
        }
    }
    Ok(())
}

pub(super) async fn resume(runtime: &BTreeMap<Name, Runtime<'_>>, paused: &BTreeMap<Name, Paused>, excluding: &BTreeSet<Address>, claim: &Claim) -> Result<(), DeploymentError> {
    let starting = stream::iter(paused).then(async |(name, participants)| {
        let Runtime { docker, manager, .. } = runtime.get(name).ok_or_else(|| refused(name, "its writers have no reachable machine"))?;
        let launches = participants.writers.iter().filter(|(_, owner)| !excluding.contains(*owner)).map(async |(container, _)| Ok::<_, DeploymentError>(docker.launch(container).await.map(drop)?));
        let services = participants.services.iter().filter(|(_, (_, _, owner))| !excluding.contains(owner)).map(async |(service, (mode, enabled, _))| {
            if *enabled {
                manager.control_with(service, Control::Enable, async || Ok::<_, DeploymentError>(claim.admit().await?)).await?;
            }
            claim.admit().await?;
            match mode {
                Some(ControlMode::Activation) => manager.resume(service).await?,
                Some(ControlMode::Service) => manager.control(service, Control::Start).await?,
                None => (),
            }
            Ok::<_, DeploymentError>(())
        });
        let (started, resumed) = tokio::join!(futures::future::join_all(launches), futures::future::join_all(services));
        DeploymentError::all(started.into_iter().chain(resumed).filter_map(Result::err))
    });
    DeploymentError::all(starting.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
}
