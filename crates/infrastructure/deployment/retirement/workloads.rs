use core::iter;
use core::net::IpAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{Network, NetworkSettings, PortSummaryTypeEnum};
use itertools::Itertools;
use jiff::Timestamp;
use tokio::sync::OnceCell;
use validated::Validated;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Label, Project, ProjectClient};
use zirbana_provisioning::execution::Step;
use zirbana_reverse_proxy::traefik::Endpoint;

use super::report::{Effect, Reason, Removal, Settlement, Target};
use super::selection::Survey;
use super::services::data_on;
use super::{Removing, in_use, refusal};
use crate::DeploymentError;
use crate::application::image::discard_unneeded;
use crate::host::each;
use crate::host::ownership::{self, Component, ServiceRole, labelled};
use crate::machines::daemons::UnitName;
use crate::machines::removal::Inventory;
use crate::network::ingress::{detach, edge, edge_network, finish};
use crate::state::Claim;
use crate::state::retention::OpenJobs;
use crate::state::work::Infrastructure;
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Runtime {
    pub(super) docker: ProjectClient,
    pub(super) engine: String,
    pub(super) view: Observation,
    pub(super) storage: OnceCell<Inventory>,
    upstreams: BTreeSet<Endpoint>,
}

impl Runtime {
    pub(super) async fn read(docker: ProjectClient, live: impl Future<Output = Result<BTreeSet<Endpoint>, DeploymentError>>) -> Result<Self, DeploymentError> {
        let (engine, view, live) = tokio::join!(docker.daemon_id(), Box::pin(docker.observe()), live);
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

    pub(super) async fn current(&self) -> Result<&ProjectClient, DeploymentError> {
        (self.docker.daemon_id().await? == self.engine).then_some(&self.docker).ok_or_else(|| refusal(format!("Docker engine {} changed during removal", self.engine)))
    }

    pub(super) fn fenced(self, claim: &Claim) -> Self { Self { docker: claim.fenced(self.docker), ..self } }
}

struct Users<'run> {
    recovery: BTreeSet<&'run str>,
    upstreams: &'run BTreeSet<Endpoint>,
}

struct Workloads<'run> {
    survey: Survey<'run>,
    machine: &'run Id<{ Kind::Machine }>,
    runtime: &'run Runtime,
    replacing: BTreeSet<String>,
    instances: &'run BTreeSet<Name>,
    backends: Option<&'run BTreeSet<String>>,
    users: Option<Users<'run>>,
}

struct Container<'view> {
    inspected: &'view zirbana_docker::containers::Container,
    component: Option<Component>,
    verdict: Result<Option<Address>, Reason>,
}

impl Container<'_> {
    fn uses(&self, other: &Self) -> bool {
        match &other.component {
            Some(Component::Ingress) => matches!(self.component, Some(Component::Tunnel(_))),
            Some(Component::Service { instance: server, role: ServiceRole::Server }) =>
                matches!(&self.component, Some(Component::Service { instance, role: ServiceRole::Pooler }) if instance == server),
            Some(Component::Process { .. } | Component::Container(_) | Component::Service { role: ServiceRole::Pooler, .. } | Component::Tunnel(_)) | None => false,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Survey<'_> {
    pub(super) fn workloads(&self, machines: &BTreeMap<Name, Runtime>, is_unread: bool) -> Vec<(Target, Result<Effect, Reason>)> {
        let (state, is_whole) = (self.state, self.selection.is_whole());
        let retained = state.retained(&OpenJobs::Unread);
        let upstreams = machines.values().flat_map(|runtime| &runtime.upstreams).cloned().collect::<BTreeSet<_>>();
        let proxies = state.proxies(|address| is_whole || self.declares(address) || self.protection(address).is_some());
        let instances = self.placed.iter().flat_map(|placed| &placed.resources.instances).map(|instance| instance.name().clone()).chain(proxies).collect::<BTreeSet<_>>();
        let backends = if !is_whole || is_unread { state.backends() } else { BTreeMap::new() };
        let known = self.operator.environment.machines.iter().chain(self.emptied_machines());
        let reached = known.filter_map(|machine| Some((&machine.id, machines.get(machine.id.name())?)));
        let reviewed = reached.flat_map(|(machine, runtime)| {
            let users = || Users { recovery: retained.iter().flat_map(|release| release.containers(machine.name())).collect(), upstreams: &upstreams };
            let workloads = Workloads {
                survey: *self,
                machine,
                runtime,
                replacing: runtime.view.replacing(),
                instances: &instances,
                backends: backends.get(&ComputeTarget::from(machine.clone())),
                users: (!self.clears(machine.name())).then(users),
            };
            workloads.review()
        });
        reviewed.collect()
    }
}

// --- [REVIEW]

impl<'run> Workloads<'run> {
    fn project(&self) -> &'run Project { &self.survey.inputs.operator.project }

    fn review(&self) -> Vec<(Target, Result<Effect, Reason>)> {
        let ours = self.runtime.view.containers.iter().filter(|container| self.project().owns(container.labels()));
        let containers = ours.map(|inspected| {
            let component = Component::read(inspected.labels());
            let verdict = self.judge(inspected, component.as_ref());
            Container { inspected, component, verdict }
        });
        let containers = containers.collect::<Vec<_>>();
        [self.containers(&containers), self.networks(&containers), self.volumes(&containers)].concat()
    }

    // --- [CONTAINERS]

    fn containers(&self, containers: &[Container<'_>]) -> Vec<(Target, Result<Effect, Reason>)> {
        let judged = containers.iter().map(|container @ Container { inspected, verdict, .. }| {
            let target = Target::Container { machine: self.machine.clone(), name: inspected.name.clone(), id: inspected.id.clone() };
            let effect = verdict.clone().map(|owner| Effect::Container {
                owner,
                before: containers.iter().filter(|other| other.verdict.is_ok() && other.uses(container)).map(|other| other.inspected.id.clone()).collect(),
                status: inspected.inspection.state.as_ref().and_then(|state| state.status),
                volumes: self.runtime.view.storage(inspected).removed.into_iter().map(str::to_owned).collect(),
            });
            (target, effect)
        });
        judged.collect()
    }

    fn judge(&self, inspected: &zirbana_docker::containers::Container, component: Option<&Component>) -> Result<Option<Address>, Reason> {
        let labels = inspected.labels();
        labelled(labels, Label::Session).is_none().ok_or(Reason::Session)?;
        let unidentified = || Reason::Blocked("its labels name no process, service or container of a definition. Remove it with Docker".to_owned());
        let (name, component) = labelled(labels, Label::Name).zip(component).ok_or_else(unidentified)?;
        let (owner, is_declared) = match (component, component.program()) {
            (Component::Service { instance, .. }, _) => (Some(self.survey.state.services.address(instance)), self.instances.contains(instance)),
            (_, Some(owner)) => {
                let is_declared = self.survey.declares(&owner);
                (Some(owner), is_declared)
            }
            (_, None) => {
                self.users.is_none().ok_or_else(|| Reason::Stated("the ingress controller goes with `destroy --workloads`, or when `apply` withdraws its last route".to_owned()))?;
                self.survey.serving().map_or(Ok((None, false)), Err)?
            }
        };
        let is_settled = inspected.name == name || inspected.is_running() && component.is_copy();
        match &self.users {
            Some(_) if is_declared && is_settled => Err(Reason::Declared),
            _ if let Some(reason) = owner.as_ref().and_then(|owner| self.survey.protection(owner)) => Err(reason),
            Some(users) if users.recovery.contains(inspected.id.as_str()) => Err(Reason::Recovery),
            _ if self.is_routed(inspected) => Err(Reason::Blocked("an ingress controller owns its traffic. Apply a definition without its route first".to_owned())),
            Some(_) if !is_settled || self.replacing.contains(&inspected.name) => Err(Reason::Blocked("its replacement is unfinished. `apply` finishes it".to_owned())),
            _ if inspected.removes_itself() => Err(Reason::Blocked("it was started with `--rm`, so Docker would delete its anonymous volumes when it stops".to_owned())),
            _ => Ok(owner),
        }
    }

    fn is_routed(&self, inspected: &zirbana_docker::containers::Container) -> bool {
        let is_reached = |network: &NetworkSettings, upstreams: &BTreeSet<Endpoint>| {
            let joined = || network.networks.iter().flatten();
            let is_here = |endpoint: &Endpoint| match endpoint {
                Endpoint::Socket(socket) => {
                    let mut addresses = joined().flat_map(|(_, held)| held.ip_address.iter().chain(&held.global_ipv6_address)).filter_map(|address| address.parse::<IpAddr>().ok());
                    addresses.any(|address| address.to_canonical() == socket.ip())
                }
                Endpoint::Name { host, .. } => host.split_once('.').is_some_and(|(short, network)| inspected.id.starts_with(short) && joined().any(|(name, _)| name == network)),
            };
            let mut published = inspected.served().filter(|published| published.container.protocol == PortSummaryTypeEnum::TCP).filter_map(|published| published.socket());
            self.runtime.upstreams.iter().any(is_here) || published.any(|socket| upstreams.contains(&Endpoint::Socket(socket)))
        };
        let live = self.users.as_ref().zip(inspected.inspection.network_settings.as_ref());
        self.backends.is_some_and(|backends| backends.contains(&inspected.id)) || live.is_some_and(|(users, network)| is_reached(network, users.upstreams))
    }

    // --- [NETWORKS]

    fn networks(&self, containers: &[Container<'_>]) -> Vec<(Target, Result<Effect, Reason>)> {
        let stays = |id: &String| !self.survey.selection.is_whole() || self.runtime.view.invocation(id).is_none() || self.command(id).is_some();
        let owned = self.runtime.view.networks.iter().filter(|network| self.project().owns(network.labels.as_ref()));
        let judged = owned.filter_map(|network| {
            let id = network.id.as_ref()?;
            let members = self.runtime.view.members(network).map(|(member, _)| member.to_owned()).filter(stays).collect::<BTreeSet<_>>();
            let target = Target::Network { machine: self.machine.clone(), name: network.name.as_ref().unwrap_or(id).clone(), id: id.clone() };
            let attachment = self.attachment(network, &members, containers);
            Some((target, attachment.map_or(Ok(Effect::Network(members)), Err)))
        });
        judged.collect()
    }

    fn command(&self, id: &str) -> Option<Reason> { self.survey.protection(&Component::read(self.runtime.view.invocation(id)?.labels.as_ref())?.program()?) }

    fn attachment(&self, network: &Network, members: &BTreeSet<String>, containers: &[Container<'_>]) -> Option<Reason> {
        let is_declared =
            |name: &String| [self.project().network().name, edge_network(self.project())].contains(name) || self.instances.iter().any(|instance| *name == self.project().container_name(instance));
        let peer = network.name.as_deref().filter(|_| network.internal == Some(true)).and_then(|name| name.strip_prefix(&self.project().container_name("")));
        let is_lent = || self.survey.state.leases().any(|(_, consumer, _)| peer == Some(ownership::project(&consumer.backend, consumer.environment.name()).name.as_str()));
        let is_foreign = |(id, container): &(&String, Option<&Container<'_>>)| container.is_none() && self.runtime.view.invocation(id).is_none();
        let members = members.iter().map(|id| (id, containers.iter().find(|container| container.inspected.id == *id)));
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
                Some(Reason::Stated(format!("containers of {peer} are still on it. A later `destroy` removes it once they are gone"))),
            None => Some(Reason::Attached(staying.into_iter().map(|(id, container)| container.map_or(id, |container| &container.inspected.name).clone()).collect())),
        }
    }

    // --- [VOLUMES]

    fn volumes(&self, containers: &[Container<'_>]) -> Vec<(Target, Result<Effect, Reason>)> {
        let claimed = self.runtime.view.volumes.iter().filter(|volume| self.project().owns(Some(&volume.labels))).map(|volume| (volume.name.as_str(), labelled(Some(&volume.labels), Label::Name)));
        let staying = containers.iter().filter(|container| container.verdict.is_err()).map(|container| container.inspected);
        let staying = staying.flat_map(|container| self.runtime.view.storage(container).removed.into_iter().map(|volume| (volume, Some(container.name.as_str()))));
        let kept = claimed.chain(staying).collect::<BTreeMap<_, _>>().into_iter().map(|(name, label)| {
            let unrecorded = || {
                let stored = label.filter(|label| *label != name).into_iter().format_with("", |container, out| out(&format_args!(", which {container} stored")));
                Reason::Stated(format!("no record names an owner of its data{stored}"))
            };
            let reason = self.survey.state.volumes.find(name).map_or_else(unrecorded, |volume| Reason::Data(data_on(self.survey.state, [volume])));
            let is_made_here = || self.runtime.view.volumes.iter().any(|volume| volume.name == name && self.project().owns_volume(volume, None));
            let effect = if self.survey.is_disposable() && is_made_here() { Ok(Effect::Volume) } else { Err(reason) };
            (Target::Volume { machine: self.machine.clone(), name: name.to_owned() }, effect)
        });
        let unlisted = (self.survey.is_disposable() && !self.runtime.view.volumes_complete).then(|| Reason::Unnamed("Docker could not list every volume on it".to_owned()));
        kept.chain(unlisted.map(|reason| (Address::from(self.machine).into(), Err(reason)))).collect()
    }
}

// --- [REMOVAL]

impl Removing<'_> {
    pub(super) async fn close(&self, step: &Address) -> Result<(), DeploymentError> {
        let (machine, runtime) = self.host(step)?;
        let is_serving = runtime.view.containers.iter().any(|container| Component::read(container.labels()) == Some(Component::Ingress) && container.is_running());
        let is_declared = self.inputs.operator.find::<Machine>(machine).is_some();
        if is_serving && is_declared && self.inputs.serving().is_none() { detach(self.inputs.operator, &runtime.docker).await } else { Ok(()) }
    }

    pub(super) async fn discard(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let address = &step.change.address;
        let (machine, runtime) = self.host(address)?;
        let ids = self.leaving(address).filter_map(|removal| removal.target.id()).collect::<BTreeSet<_>>();
        let (dependent, independent): (Vec<_>, Vec<_>) = self.leaving(address).partition(|removal| removal.effect.users().any(|user| ids.contains(user)));
        let remove = async |removal: &Removal| self.settle(&removal.target, self.remove(step, runtime, removal).await);
        let first = each(independent, self.claimed.run.parallel, &remove).await;
        DeploymentError::collected::<_, ()>(iter::chain(first, each(dependent, self.claimed.run.parallel, &remove).await))?;
        match StepKind::of(address) {
            Some(StepKind::MachineRelease(_)) if self.survey(&self.inputs.state).clears(machine) => {
                let known = self.claimed.state().images_on(machine).map(|(_, digest)| digest.clone()).collect::<Vec<_>>();
                step.perform(Box::pin(discard_unneeded(&runtime.docker, &known, &[], true))).await?
            }
            _ => Ok(()),
        }
    }

    fn stands(&self, id: &str) -> bool {
        let settled = self.settled.lock();
        self.plan.removals.iter().any(|removal| removal.target.id() == Some(id) && !matches!(settled.get(&removal.target), Some(Settlement::Removed | Settlement::Absent)))
    }

    async fn remove(&self, step: &Step<'_, Infrastructure, DeploymentError>, runtime: &Runtime, removal: &Removal) -> Result<Settlement, DeploymentError> {
        let Removal { target, effect, .. } = removal;
        step.remaining()?;
        effect.users().all(|user| !self.stands(user)).ok_or_else(|| refusal("a container that uses it still stands"))?;
        (!(self.is_blocked && effect.is_service())).ok_or_else(in_use)?;
        let docker = &runtime.docker;
        let (machine, id) = match target {
            Target::Container { machine, id, .. } => (machine, id.as_str()),
            Target::Network { id, .. } => return Ok(docker.remove_owned_network(id).await.map(|()| Settlement::Removed)?),
            Target::Volume { name, .. } => {
                let volume = runtime.view.volumes.iter().find(|volume| volume.name == *name).ok_or_else(|| self.plan.changed(target))?;
                let removed = docker.remove_observed_volume(volume).await.map_err(DeploymentError::from);
                return Ok(removed.map_or_else(Settlement::unavailable, |()| Settlement::Removed));
            }
            Target::Resource(_) | Target::Program { .. } => return Err(self.plan.changed(target)),
        };
        let component = runtime.view.containers.iter().find(|container| container.id == id).and_then(|container| Component::read(container.labels()));
        if let Some(Component::Service { instance, role: ServiceRole::Pooler }) = &component {
            UnitName::Router(instance.to_string()).dismiss(docker.host().machine.clone(), &docker.project).await?;
        }
        let within = self.claimed.state().drain_left(machine, Timestamp::now());
        match component {
            Some(Component::Tunnel(_)) => return step.perform(Box::pin(edge::end(docker, id, within))).await?.map(|()| Settlement::Removed),
            Some(Component::Ingress) => step.perform(Box::pin(finish(docker, id, within, async || false))).await??,
            Some(Component::Process { .. } | Component::Container(_) | Component::Service { .. }) | None => step.perform(Box::pin(docker.drain_and_stop(id, Duration::MAX))).await??,
        }
        docker.remove_owned([id]).await?;
        Ok(Settlement::Removed)
    }
}
