use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerStateStatusEnum, Network, NetworkSettings, PortSummaryTypeEnum};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;
use validated::Validated;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_accounts::Refusal;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Label, Project};
use zirbana_provisioning::execution::Step;
use zirbana_reverse_proxy::traefik::Endpoint;

use super::report::{Effect, Outcome, Reason, Settlement, Target};
use super::selection::Inputs;
use super::{RemovalError, Removing, Selection, in_use};
use crate::DeploymentError;
use crate::application::image::discard_unneeded;
use crate::changes::machine_address;
use crate::host::ownership::{self, Component, ServiceRole, labelled};
use crate::machines::removal::Inventory;
use crate::machines::servers;
use crate::network::ingress::{detach, edge, edge_network, finish, live_endpoints};
use crate::services::members::machine_of;
use crate::services::routers;
use crate::state::retention::OpenJobs;
use crate::state::volumes::VolumeEntry;
use crate::state::work::Infrastructure;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REMOVALS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    Workload,
    ServiceFrontend,
    Service,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ContainerRemoval {
    pub owner: Option<Address>,
    pub stage: Stage,
    #[schemars(with = "Option<String>")]
    pub status: Option<ContainerStateStatusEnum>,
    pub before: BTreeSet<String>,
    pub volumes: BTreeSet<String>,
}

impl ContainerRemoval {
    pub(super) fn step(&self, machine: &Name) -> Address {
        let part = match self.stage {
            Stage::Workload => Segment::Release,
            Stage::ServiceFrontend | Stage::Service => Segment::Services,
        };
        machine_address(machine, Some(part))
    }

    pub(super) fn is_confirmed(&self, current: &Self) -> bool {
        self.owner == current.owner
            && self.stage == current.stage
            && (self.status == current.status || current.status != Some(ContainerStateStatusEnum::RUNNING))
            && current.before.is_subset(&self.before)
            && current.volumes.is_subset(&self.volumes)
    }
}

impl fmt::Display for ContainerRemoval {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let status = self.status.filter(|status| *status != ContainerStateStatusEnum::EMPTY);
        out.write_str("remove it")?;
        status.iter().try_for_each(|status| write!(out, " ({status})"))?;
        out.write_str(" and discard its writable layer")?;
        self.volumes.iter().try_for_each(|volume| write!(out, " and its volume {volume}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("remove it")]
pub struct NetworkRemoval {
    pub before: BTreeSet<String>,
}

// --- [OBSERVATIONS]

pub(super) struct Runtime {
    pub(super) docker: Docker,
    pub(super) engine: String,
    pub(super) view: Observation,
    pub(super) storage: OnceCell<Inventory>,
    upstreams: BTreeSet<Endpoint>,
}

impl Runtime {
    pub(super) async fn read(docker: Docker, project: &Project, live: impl Future<Output = Result<BTreeSet<Endpoint>, DeploymentError>>, bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        let (engine, view, live) = tokio::join!(docker.daemon_id(), Box::pin(docker.observe_project(project, bound)), live);
        let runtime = Validated::from(engine.map_err(DeploymentError::from)).map3(Validated::from(view.map_err(DeploymentError::from)), Validated::from(live), |engine, view, live| {
            let upstreams = live.into_iter().map(|endpoint| match endpoint {
                Endpoint::Socket(socket) => Endpoint::Socket((socket.ip().to_canonical(), socket.port()).into()),
                name @ Endpoint::Name { .. } => name,
            });
            let upstreams = upstreams.collect();
            Self { docker, engine, view, storage: OnceCell::new(), upstreams }
        });
        runtime.ok().map_err(DeploymentError::from)
    }

    pub(super) async fn current(&self) -> Result<&Docker, DeploymentError> {
        (self.docker.daemon_id().await? == self.engine).then_some(&self.docker).ok_or_else(|| RemovalError::refused(format!("Docker engine {} changed during removal", self.engine)).into())
    }

    pub(super) fn fenced(self, claim: &Claim) -> Self { Self { docker: claim.fenced(self.docker), ..self } }

    fn holds(&self, id: &str) -> bool {
        let Observation { containers, listed, networks, .. } = &self.view;
        let summarized = listed.iter().map(|container| &container.id).chain(networks.iter().map(|network| &network.id)).flatten();
        containers.iter().map(|container| &container.id).chain(summarized).any(|known| known == id)
    }
}

struct Users<'run> {
    recovery: BTreeSet<&'run str>,
    upstreams: &'run BTreeSet<Endpoint>,
}

struct Workloads<'run> {
    inputs: &'run Inputs<'run>,
    state: &'run Snapshot,
    machine: &'run Id<{ Kind::Machine }>,
    runtime: &'run Runtime,
    instances: &'run BTreeSet<Name>,
    backends: Option<&'run BTreeSet<String>>,
    users: Option<Users<'run>>,
    ends_commands: bool,
}

struct Identity<'view> {
    is_declared: bool,
    owner: Option<Address>,
    stage: Stage,
    name: &'view str,
}

struct Container<'view> {
    id: &'view str,
    name: &'view str,
    inspected: &'view zirbana_docker::containers::Container,
    verdict: Result<(Option<Address>, Stage), Reason>,
}

struct Member<'run> {
    target: &'run Target,
    effect: &'run Effect,
    id: &'run str,
    before: &'run BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Inputs<'_> {
    pub(super) async fn reach(&self, state: &Snapshot, selection: &Selection, bound: NonZero<usize>) -> (BTreeMap<Name, Runtime>, Vec<Outcome>) {
        let (project, connections) = (&self.operator.project, self.operator.connections(self.named));
        let observe = async |machine: &Machine| {
            let access = servers::observe(&connections, machine, state).await?;
            let docker = self.operator.engine(&access.connected(machine.id.name())?)?;
            let live = async {
                match selection {
                    Selection::Obsolete { .. } => live_endpoints(&docker, project).await,
                    Selection::Workloads => Ok(BTreeSet::new()),
                }
            };
            Runtime::read(docker.clone(), project, live, bound).await
        };
        let reached = stream::iter(&self.named.machines).map(async |machine| (&machine.id, observe(machine).await)).buffer_unordered(bound.get()).collect::<BTreeMap<_, _>>().await;
        let engines = grouped::<_, _, BTreeSet<_>>(reached.iter().filter_map(|(machine, runtime)| Some((runtime.as_ref().ok()?.engine.clone(), [*machine]))));
        reached.into_iter().partition_map(|(machine, runtime)| match runtime {
            Ok(runtime) => match engines.get(&runtime.engine).filter(|machines| machines.len() > 1) {
                None => Either::Left((machine.name().clone(), runtime)),
                Some(same) => {
                    let shared = RemovalError::refused(format!("{} are one Docker engine. Keep one of them in `machines`", same.iter().format(", ")));
                    Either::Right(Outcome::unavailable(Address::from(machine), shared))
                }
            },
            Err(DeploymentError::Provider(error)) if error.refusal() == Some(Refusal::Absent) => Either::Right(Outcome::kept(Address::from(machine), Reason::Vanished)),
            Err(error) => Either::Right(Outcome::unavailable(Address::from(machine), error)),
        })
    }

    pub(super) fn workloads(&self, state: &Snapshot, selection: &Selection, machines: &BTreeMap<Name, Runtime>, is_unread: bool) -> (Vec<(Target, Effect)>, Vec<Outcome>) {
        let is_whole = selection.is_whole();
        let retained = state.retained(&OpenJobs::Unread);
        let upstreams = machines.values().flat_map(|runtime| &runtime.upstreams).cloned().collect::<BTreeSet<_>>();
        let proxies = state.proxies(|address| is_whole || self.declares(address) || self.protection(state, address).is_some());
        let instances = self.placed.iter().flat_map(|placed| &placed.resources.instances).map(|instance| instance.name().clone()).chain(proxies).collect::<BTreeSet<_>>();
        let backends = if !is_whole || is_unread { state.backends() } else { BTreeMap::new() };
        let reached = self.machines().filter_map(|machine| Some((&machine.id, machines.get(machine.id.name())?)));
        let reviewed = reached.map(|(machine, runtime)| {
            let is_staying = !is_whole && !self.former.contains(machine.name());
            let users = is_staying.then(|| Users { recovery: retained.iter().flat_map(|release| release.containers(machine.name())).collect(), upstreams: &upstreams });
            Workloads { inputs: self, state, machine, runtime, instances: &instances, backends: backends.get(&ComputeTarget::from(machine.clone())), users, ends_commands: is_whole }.review()
        });
        let (removals, kept): (Vec<_>, Vec<_>) = reviewed.unzip();
        (removals.into_iter().flatten().collect(), kept.into_iter().flatten().collect())
    }
}

// --- [REVIEW]

impl<'run> Workloads<'run> {
    const fn project(&self) -> &'run Project { &self.inputs.operator.project }

    fn review(&self) -> (Vec<(Target, Effect)>, Vec<Outcome>) {
        let replacing = self.runtime.view.replacing();
        let ours = self.runtime.view.containers.iter().filter(|container| self.project().owns(container.labels()));
        let containers = ours.map(|inspected| {
            let (id, name) = (inspected.id.as_str(), inspected.name.as_str());
            Container { id, name, inspected, verdict: self.judge(inspected, (id, name), replacing.contains(name)) }
        });
        let containers = containers.sorted_by_key(|container| container.verdict.as_ref().ok().map(|(_, stage)| *stage)).collect::<Vec<_>>();
        let (removals, kept) = self.containers(&containers);
        let (networks, attached) = self.networks(&containers);
        (removals.into_iter().chain(networks).collect(), kept.into_iter().chain(self.volumes(&containers)).chain(attached).collect())
    }

    // --- [CONTAINERS]

    fn containers(&self, containers: &[Container<'_>]) -> (Vec<(Target, Effect)>, Vec<Outcome>) {
        let frontends = containers.iter().filter_map(|container| match &container.verdict {
            Ok((Some(owner), Stage::ServiceFrontend)) => Some((owner, [container.id.to_owned()])),
            Ok(_) | Err(_) => None,
        });
        let frontends = grouped::<_, _, BTreeSet<_>>(frontends);
        let component = |container: &Container<'_>| Component::read(container.inspected.labels());
        let connectors = containers.iter().filter(|container| container.verdict.is_ok() && matches!(component(container), Some(Component::Tunnel(_))));
        let connectors = connectors.map(|container| container.id.to_owned()).collect::<BTreeSet<_>>();
        containers.iter().partition_map(|container @ Container { id, name, inspected, verdict }| {
            let target = Target::Container { machine: self.machine.clone(), name: (*name).to_owned(), id: (*id).to_owned() };
            match verdict {
                Ok((owner, stage)) => {
                    let before = match (stage, component(container)) {
                        (Stage::Service, _) => owner.as_ref().and_then(|owner| frontends.get(owner)).cloned().unwrap_or_default(),
                        (_, Some(Component::Ingress)) => connectors.clone(),
                        _ => BTreeSet::new(),
                    };
                    let status = inspected.inspection.state.as_ref().and_then(|state| state.status);
                    let volumes = self.runtime.view.storage(inspected).removed.into_iter().map(str::to_owned).collect();
                    Either::Left((target, Effect::Container(ContainerRemoval { owner: owner.clone(), stage: *stage, status, before, volumes })))
                }
                Err(reason) => Either::Right(Outcome::kept(target, reason.clone())),
            }
        })
    }

    fn judge(&self, inspected: &zirbana_docker::containers::Container, (id, name): (&str, &str), is_replacing: bool) -> Result<(Option<Address>, Stage), Reason> {
        let Identity { owner, stage, name: canonical, is_declared } = self.identify(inspected)?;
        let is_copy = || Component::read(inspected.labels()).is_some_and(|component| component.is_copy());
        let is_settled = canonical == name || inspected.is_running() && is_copy();
        match (&self.users, &owner) {
            (Some(_), _) if is_declared && is_settled => Err(Reason::Declared),
            (_, Some(owner)) if let Some(reason) = self.inputs.protection(self.state, owner) => Err(reason),
            (Some(users), _) if users.recovery.contains(id) => Err(Reason::Recovery),
            _ if self.is_routed(inspected, id) => Err(Reason::Ingress),
            (Some(_), _) if is_replacing || !is_settled => Err(Reason::Transition),
            _ if inspected.removes_itself() => Err(Reason::AutoRemove),
            _ => Ok((owner, stage)),
        }
    }

    fn identify<'view>(&self, inspected: &'view zirbana_docker::containers::Container) -> Result<Identity<'view>, Reason> {
        let labels = inspected.labels();
        labelled(labels, Label::Session).is_none().ok_or(Reason::Session)?;
        let (name, component) = labelled(labels, Label::Name).zip(Component::read(labels)).ok_or(Reason::Unidentified)?;
        let workload = |owner: Address| {
            let is_declared = self.inputs.declares(&owner);
            Ok(Identity { is_declared, owner: Some(owner), stage: Stage::Workload, name })
        };
        match component {
            Component::Process { process, .. } => workload(Address::from(&process)),
            Component::Container(id) => workload(Address::from(&id)),
            Component::Service { instance, role } => {
                let stage = match role {
                    ServiceRole::Server => Stage::Service,
                    ServiceRole::Pooler | ServiceRole::Router => Stage::ServiceFrontend,
                };
                Ok(Identity { is_declared: self.instances.contains(&instance), owner: Some(self.state.services.address(&instance)), stage, name })
            }
            Component::Ingress | Component::Tunnel(_) => {
                let proxy = Identity { is_declared: false, owner: None, stage: Stage::Workload, name };
                match (&self.users, self.inputs.serving()) {
                    (None, Some(reason)) => Err(reason),
                    (None, None) => Ok(proxy),
                    (Some(_), _) => Err(Reason::IngressOwner),
                }
            }
        }
    }

    fn is_routed(&self, inspected: &zirbana_docker::containers::Container, id: &str) -> bool {
        let is_reached = |network: &NetworkSettings, upstreams: &BTreeSet<Endpoint>| {
            let joined = || network.networks.iter().flatten();
            let is_here = |endpoint: &Endpoint| match endpoint {
                Endpoint::Socket(socket) => {
                    let mut addresses = joined().flat_map(|(_, held)| held.ip_address.iter().chain(&held.global_ipv6_address)).filter_map(|address| address.parse::<IpAddr>().ok());
                    addresses.any(|address| address.to_canonical() == socket.ip())
                }
                Endpoint::Name { host, .. } => host.split_once('.').is_some_and(|(short, network)| id.starts_with(short) && joined().any(|(name, _)| name == network)),
            };
            let mut published = inspected.served().filter(|published| published.container.protocol == PortSummaryTypeEnum::TCP).filter_map(|published| published.socket());
            self.runtime.upstreams.iter().any(is_here) || published.any(|socket| upstreams.contains(&Endpoint::Socket(socket)))
        };
        let live = self.users.as_ref().zip(inspected.inspection.network_settings.as_ref());
        self.backends.is_some_and(|backends| backends.contains(id)) || live.is_some_and(|(users, network)| is_reached(network, users.upstreams))
    }

    // --- [NETWORKS]

    fn networks(&self, containers: &[Container<'_>]) -> (Vec<(Target, Effect)>, Vec<Outcome>) {
        let Observation { networks, network_members, .. } = &self.runtime.view;
        let stays = |id: &&String| !self.ends_commands || self.runtime.view.invocation(id).is_none() || self.command(id).is_some();
        let owned = networks.iter().filter(|network| self.project().owns(network.labels.as_ref()));
        let observed = owned.filter_map(|network| {
            let id = network.id.as_ref()?;
            Some((network, id, network_members.get(id)?.keys().filter(stays).cloned().collect::<BTreeSet<_>>()))
        });
        observed.partition_map(|(network, id, members)| {
            let target = Target::Network { machine: self.machine.clone(), name: network.name.as_ref().unwrap_or(id).clone(), id: id.clone() };
            match self.attachment(network, &members, containers) {
                None => Either::Left((target, Effect::Network(NetworkRemoval { before: members }))),
                Some(reason) => Either::Right(Outcome::kept(target, reason)),
            }
        })
    }

    fn command(&self, id: &str) -> Option<Reason> {
        let workload = match Component::read(self.runtime.view.invocation(id)?.labels.as_ref())? {
            Component::Process { process, .. } => Address::from(&process),
            Component::Container(container) => Address::from(&container),
            Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => return None,
        };
        self.inputs.protection(self.state, &workload)
    }

    fn peer<'held>(&self, network: &'held Network) -> Option<&'held str> {
        let name = network.name.as_deref().filter(|_| network.internal == Some(true))?;
        name.strip_prefix(&self.project().container_name(""))
    }

    fn attachment(&self, network: &Network, members: &BTreeSet<String>, containers: &[Container<'_>]) -> Option<Reason> {
        let is_declared =
            |name: &String| [self.project().network().name, edge_network(self.project())].contains(name) || self.instances.iter().any(|instance| *name == self.project().container_name(instance));
        let peer = self.peer(network);
        let is_lent = || self.state.leases().any(|(_, consumer, _)| peer == Some(ownership::project(&consumer.backend, consumer.environment.name()).name.as_str()));
        let is_foreign = |(id, container): &(&String, Option<&Container<'_>>)| container.is_none() && self.runtime.view.invocation(id).is_none();
        let members = members.iter().map(|id| (id, containers.iter().find(|container| container.id == id)));
        let staying = members.filter(|(_, container)| container.is_none_or(|container| container.verdict.is_err())).collect::<Vec<_>>();
        let retained = staying.iter().find_map(|(id, container)| match container {
            Some(Container { verdict: Err(reason @ (Reason::Protected(_) | Reason::Restoring(..))), .. }) => Some(reason.clone()),
            Some(_) => None,
            None => self.command(id),
        });
        match retained {
            _ if labelled(network.labels.as_ref(), Label::Session).is_some() => Some(Reason::Session),
            _ if self.users.is_some() && network.name.as_ref().is_some_and(is_declared) => Some(Reason::Declared),
            Some(reason) => Some(reason),
            None if staying.is_empty() => None,
            None if self.users.is_some() && is_lent() => Some(Reason::Declared),
            None if let Some(peer) = peer
                && staying.iter().all(is_foreign) =>
                Some(Reason::Shared(peer.to_owned())),
            None => Some(Reason::Attached(staying.into_iter().map(|(id, container)| container.map_or(id.as_str(), |container| container.name).to_owned()).collect())),
        }
    }

    // --- [VOLUMES]

    fn volumes(&self, containers: &[Container<'_>]) -> Vec<Outcome> {
        let claimed = self.runtime.view.volumes.iter().filter(|volume| self.project().owns(Some(&volume.labels))).map(|volume| (volume.name.as_str(), labelled(Some(&volume.labels), Label::Name)));
        let staying = containers.iter().filter(|container| container.verdict.is_err());
        let staying = staying.flat_map(|container| self.runtime.view.storage(container.inspected).removed.into_iter().map(|volume| (volume, Some(container.name))));
        let kept = claimed.chain(staying).collect::<BTreeMap<_, _>>().into_iter().map(|(name, label)| {
            let stored = |owner: Address| match self.state.services.server(&owner) {
                Some((server, instance)) => Reason::Data(instance.data(server)),
                None => Reason::Stored(owner),
            };
            let unrecorded = || Reason::Unrecorded(label.filter(|label| *label != name).map(str::to_owned));
            let reason = self.state.volumes.find(name).map(VolumeEntry::owner).map_or_else(unrecorded, stored);
            Outcome::kept(Target::Volume { machine: self.machine.clone(), name: name.to_owned() }, reason)
        });
        kept.collect()
    }
}

// --- [REMOVAL]

impl Removing<'_> {
    pub(super) async fn close(&self, step: &Address) -> Result<(), DeploymentError> {
        let runtime = self.runtime(step)?;
        let is_serving = runtime.view.containers.iter().any(|container| Component::read(container.labels()) == Some(Component::Ingress) && container.is_running());
        let is_declared = self.inputs.named.machines.iter().any(|machine| Address::from(&machine.id).contains(step));
        if is_serving && is_declared && self.inputs.serving().is_none() { detach(&runtime.docker, self.connections.project).await } else { Ok(()) }
    }

    pub(super) async fn discard(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let address = &step.change.address;
        let runtime = self.runtime(address)?;
        let members = self.members(address).collect::<Vec<_>>();
        let ids = members.iter().map(|member| member.id).collect::<BTreeSet<_>>();
        let (dependent, independent): (Vec<_>, Vec<_>) = members.iter().partition(|member| member.before.iter().any(|user| ids.contains(user.as_str())));
        let mut failures = Vec::new();
        for wave in [independent, dependent] {
            let standing = self.standing();
            let removing = stream::iter(wave).map(|member| self.remove(step, runtime, member, &standing)).buffer_unordered(self.bound.get());
            failures.extend(removing.filter_map(async |removed| removed.err()).collect::<Vec<_>>().await);
        }
        DeploymentError::all(failures)?;
        match address.segments() {
            [Segment::Machine(name), Segment::Release] if self.plan.selection.is_whole() || self.inputs.former.contains(name) => step.bounded(Box::pin(self.discard_images(name, runtime))).await?,
            _ => Ok(()),
        }
    }

    async fn discard_images(&self, machine: &Name, runtime: &Runtime) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let known = state.images_on(machine).map(|(_, digest)| digest.clone()).collect::<Vec<_>>();
        discard_unneeded(&runtime.docker, self.connections.project, &known, &[], true, self.bound).await
    }

    fn members(&self, step: &Address) -> impl Iterator<Item = Member<'_>> {
        self.actions(step).filter_map(|(target, effect)| match (target, effect) {
            (Target::Container { id, .. }, Effect::Container(ContainerRemoval { before, .. })) | (Target::Network { id, .. }, Effect::Network(NetworkRemoval { before })) =>
                Some(Member { target, effect, id, before }),
            _ => None,
        })
    }

    fn standing(&self) -> BTreeSet<&str> {
        let settled = self.settled.lock();
        let left = self.plan.actions.iter().filter(|(target, _)| !matches!(settled.get(target), Some(Settlement::Removed | Settlement::Absent)));
        left.filter_map(|(target, _)| if let Target::Container { id, .. } = target { Some(id.as_str()) } else { None }).collect()
    }

    async fn remove(&self, step: &Step<'_, Infrastructure, DeploymentError>, runtime: &Runtime, member: &Member<'_>, standing: &BTreeSet<&str>) -> Result<(), DeploymentError> {
        let Member { target, effect, id, before } = *member;
        let removing = async {
            step.remaining()?;
            if !self.found.contains_key(target) && !runtime.holds(id) {
                return Ok(Settlement::Absent);
            }
            self.confirmed(target, effect)?;
            before.iter().all(|user| !standing.contains(user.as_str())).ok_or_else(|| RemovalError::refused("a container that uses it still stands"))?;
            let is_service = matches!(effect, Effect::Container(ContainerRemoval { stage: Stage::Service | Stage::ServiceFrontend, .. }));
            (!(self.is_blocked && is_service)).ok_or_else(in_use)?;
            let (docker, project) = (&runtime.docker, self.connections.project);
            let component = runtime.view.containers.iter().find(|container| container.id == id).and_then(|container| Component::read(container.labels()));
            if let Some(Component::Service { instance, role: ServiceRole::Router }) = &component {
                routers::dismiss(machine_of(docker), project, instance).await?;
            }
            match (target, component) {
                (Target::Network { .. }, _) => docker.remove_owned_network(project, id).await?,
                (Target::Container { machine, .. }, Some(Component::Tunnel(_))) => {
                    let within = self.claim.state().drain_left(machine, Timestamp::now());
                    step.bounded(Box::pin(edge::end(docker, project, id, within))).await??;
                }
                (Target::Container { machine, .. }, Some(Component::Ingress)) => {
                    let within = self.claim.state().drain_left(machine, Timestamp::now());
                    step.bounded(Box::pin(finish(docker, id, within, async || false))).await??;
                    docker.remove_owned(project, id).await?;
                }
                _ => {
                    step.bounded(Box::pin(docker.drain_and_stop(project, id, Duration::MAX))).await??;
                    docker.remove_owned(project, id).await?;
                }
            }
            Ok::<_, DeploymentError>(Settlement::Removed)
        };
        let removed = removing.await;
        let settlement = removed.as_ref().map_or_else(Settlement::unavailable, Settlement::clone);
        self.settled.lock().insert(target.clone(), settlement);
        removed.map(drop).map_err(|error| error.during(format!("remove {target}")))
    }
}
