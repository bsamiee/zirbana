use core::net::{IpAddr, SocketAddr};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, Network, NetworkSettings, PortSummaryTypeEnum};
use itertools::{Either, Itertools};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana_docker::containers::{labels, name_of, ports};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Label, Project};
use zirbana_postgres::installation::POOLER;

use super::RemovalError;
use super::discovery::Inputs;
use super::report::{Effect, Outcome, Reason, Stage, Target};
use crate::DeploymentError;
use crate::machines::removal::Inventory;
use crate::ownership::{WorkloadLabel, labelled, unit_name};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Runtime {
    pub(super) docker: Docker,
    pub(super) engine: String,
    pub(super) view: Observation,
    pub(super) storage: tokio::sync::OnceCell<Inventory>,
    pub(super) upstreams: BTreeSet<SocketAddr>,
}

impl Runtime {
    pub(super) async fn current(&self) -> Result<&Docker, DeploymentError> {
        let observed = self.docker.api().info().await?;
        (observed.id.as_ref() == Some(&self.engine)).then_some(&self.docker).ok_or_else(|| RemovalError::refused(format!("Docker engine {} changed during removal", self.engine)).into())
    }

    pub(super) fn holds(&self, id: &str) -> bool {
        let Observation { containers, listed, networks, .. } = &self.view;
        let ids = containers.iter().map(|held| &held.id).chain(listed.iter().map(|held| &held.id)).chain(networks.iter().map(|held| &held.id));
        ids.flatten().any(|held| held == id)
    }
}

pub(super) struct InUse<'run> {
    pub(super) recovery: BTreeSet<&'run str>,
    pub(super) upstreams: &'run BTreeSet<SocketAddr>,
}

pub(super) struct Observing<'run> {
    pub(super) inputs: &'run Inputs<'run>,
    pub(super) state: &'run Snapshot,
    pub(super) machine: &'run Id<{ Kind::Machine }>,
    pub(super) runtime: &'run Runtime,
    pub(super) instances: &'run BTreeSet<Name>,
    pub(super) backends: Option<&'run BTreeSet<String>>,
    pub(super) in_use: Option<InUse<'run>>,
}

struct Identified<'held> {
    owner: Option<Address>,
    stage: Stage,
    settled: Cow<'held, str>,
    is_declared: bool,
}

struct Judged<'held> {
    id: &'held str,
    name: &'held str,
    container: &'held ContainerInspectResponse,
    verdict: Result<(Option<Address>, Stage), Reason>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Observing<'run> {
    const fn project(&self) -> &'run Project { &self.inputs.operator.project }

    pub(super) fn read(&self) -> (Vec<(Target, Effect)>, Vec<Outcome>) {
        let replacing = self.runtime.view.replacing(self.project());
        let ours = self.runtime.view.containers.iter().filter(|held| self.project().owns(labels(held)));
        let judged = ours.filter_map(|container| {
            let id = container.id.as_deref()?;
            let name = name_of(container).unwrap_or(id);
            Some(Judged { id, name, container, verdict: self.judged(container, (id, name), replacing.contains(name)) })
        });
        let judged = judged.sorted_by_key(|held| held.verdict.as_ref().ok().map(|(_, stage)| *stage)).collect::<Vec<_>>();
        let (containers, kept) = self.containers(&judged);
        let (networks, attached) = self.networks(&judged);
        (containers.into_iter().chain(networks).collect(), kept.into_iter().chain(self.volumes(&judged)).chain(attached).collect())
    }

    // --- [CONTAINERS]

    fn containers(&self, judged: &[Judged<'_>]) -> (Vec<(Target, Effect)>, Vec<Outcome>) {
        let frontends = judged.iter().filter_map(|held| match &held.verdict {
            Ok((Some(owner), Stage::ServiceFrontend)) => Some((owner, [held.id.to_owned()])),
            _ => None,
        });
        let frontends = grouped::<_, _, BTreeSet<_>>(frontends);
        judged.iter().partition_map(|Judged { id, name, container, verdict }| {
            let target = Target::Container { machine: self.machine.clone(), name: (*name).to_owned(), id: (*id).to_owned() };
            match verdict {
                Ok((owner, stage)) => {
                    let before = owner.as_ref().filter(|_| *stage == Stage::Service).and_then(|owner| frontends.get(owner)).cloned().unwrap_or_default();
                    let status = container.state.as_ref().and_then(|state| state.status);
                    let volumes = self.runtime.view.storage(container).removed.into_iter().map(str::to_owned).collect();
                    Either::Left((target, Effect::Container { owner: owner.clone(), stage: *stage, status, before, volumes }))
                }
                Err(reason) => Either::Right(Outcome::kept(target, reason.clone())),
            }
        })
    }

    fn judged(&self, held: &ContainerInspectResponse, (id, name): (&str, &str), is_replacing: bool) -> Result<(Option<Address>, Stage), Reason> {
        let Identified { owner, stage, settled, is_declared } = self.identified(held, name)?;
        let is_settled = settled == name;
        let is_transient = held.host_config.as_ref().is_none_or(|configuration| configuration.auto_remove == Some(true));
        match (&self.in_use, &owner) {
            (Some(_), _) if is_declared && is_settled => Err(Reason::Declared),
            (_, Some(owner)) if let Some(protected) = self.inputs.protection(self.state, owner) => Err(Reason::Protected(protected.clone())),
            (Some(in_use), _) if in_use.recovery.contains(id) => Err(Reason::Recovery),
            _ if self.is_routed(held, id) => Err(Reason::Ingress),
            (Some(_), _) if is_replacing || !is_settled => Err(Reason::Transition),
            _ if is_transient => Err(Reason::AutoRemove),
            _ => Ok((owner, stage)),
        }
    }

    fn identified<'held>(&self, held: &'held ContainerInspectResponse, name: &'held str) -> Result<Identified<'held>, Reason> {
        let labels = labels(held);
        match (labelled(labels, WorkloadLabel::Application), labelled(labels, Label::Name)) {
            _ if labelled(labels, Label::Session).is_some() => Err(Reason::Session),
            _ if labelled(labels, WorkloadLabel::Ingress).is_some() => {
                let proxy = Identified { owner: None, stage: Stage::Workload, settled: name.into(), is_declared: false };
                self.in_use.is_none().then_some(proxy).ok_or(Reason::IngressOwner)
            }
            (Some(process), Some(original)) => {
                let owner = Address::from(&ProcessReference::from_hostname(process).map_err(|_| Reason::Unidentified)?);
                let is_declared = self.inputs.declares(&owner);
                Ok(Identified { owner: Some(owner), stage: Stage::Workload, settled: original.into(), is_declared })
            }
            (None, Some(original)) => {
                let slot = original.parse::<Id<{ Kind::Container }>>().map_err(|_| Reason::Unidentified)?;
                let (owner, stage, is_declared) = self.unit(&slot, labelled(labels, WorkloadLabel::ServiceEngine).is_some());
                Ok(Identified { owner: Some(owner), stage, settled: self.project().container_name(slot.name()).into(), is_declared })
            }
            (_, None) => Err(Reason::Unidentified),
        }
    }

    fn unit(&self, slot: &Id<{ Kind::Container }>, is_service: bool) -> (Address, Stage, bool) {
        let parts = |instance| [(None, Stage::Service), (Some(POOLER), Stage::ServiceFrontend)].map(|(part, stage)| (instance, part, stage));
        let mut units = self.state.services.instances.keys().chain(self.instances).flat_map(parts).filter(|(.., stage)| is_service || *stage == Stage::ServiceFrontend);
        match units.find(|(instance, part, _)| unit_name(instance, *part).is_ok_and(|unit| unit == *slot.name())) {
            Some((instance, _, stage)) => (self.state.services.address(instance), stage, self.instances.contains(instance)),
            None if is_service => (slot.into(), Stage::Service, false),
            None => (slot.into(), Stage::Workload, self.inputs.declares(&slot.into())),
        }
    }

    fn is_routed(&self, held: &ContainerInspectResponse, id: &str) -> bool {
        let is_reached = |network: &NetworkSettings, upstreams: &BTreeSet<SocketAddr>| {
            let endpoints = network.networks.iter().flat_map(HashMap::values).flat_map(|endpoint| endpoint.ip_address.iter().chain(&endpoint.global_ipv6_address));
            let mut published = ports::served(held).filter(|published| published.container.protocol == PortSummaryTypeEnum::TCP).filter_map(|published| published.socket());
            let mut addresses = endpoints.filter_map(|address| address.parse::<IpAddr>().ok()).map(|address| address.to_canonical());
            addresses.any(|address| self.runtime.upstreams.iter().any(|socket| socket.ip() == address)) || published.any(|socket| upstreams.contains(&socket))
        };
        let live = self.in_use.as_ref().zip(held.network_settings.as_ref());
        self.backends.is_some_and(|backends| backends.contains(id)) || live.is_some_and(|(in_use, network)| is_reached(network, in_use.upstreams))
    }

    // --- [NETWORKS]

    fn networks(&self, judged: &[Judged<'_>]) -> (Vec<(Target, Effect)>, Vec<Outcome>) {
        let Observation { networks, network_members, .. } = &self.runtime.view;
        let owned = networks.iter().filter(|network| self.project().owns(network.labels.as_ref()));
        let observed = owned.filter_map(|network| {
            let id = network.id.as_ref()?;
            Some((network, id, network_members.get(id)?))
        });
        observed.partition_map(|(network, id, members)| {
            let target = Target::Network { machine: self.machine.clone(), name: network.name.as_ref().unwrap_or(id).clone(), id: id.clone() };
            match self.attached(network, members, judged) {
                Ok(()) => Either::Left((target, Effect::Network { before: members.clone() })),
                Err(reason) => Either::Right(Outcome::kept(target, reason)),
            }
        })
    }

    fn attached(&self, network: &Network, members: &BTreeSet<String>, judged: &[Judged<'_>]) -> Result<(), Reason> {
        let is_declared = |name: &String| *name == self.project().network().name || self.instances.iter().any(|instance| *name == self.project().container_name(instance));
        let members = members.iter().map(|id| (id, judged.iter().find(|held| held.id == id)));
        let staying = members.filter(|(_, held)| held.is_none_or(|held| held.verdict.is_err())).collect::<Vec<_>>();
        let protected = staying.iter().find_map(|(_, held)| if let Err(reason @ Reason::Protected(_)) = &held.as_ref()?.verdict { Some(reason.clone()) } else { None });
        match protected {
            _ if labelled(network.labels.as_ref(), Label::Session).is_some() => Err(Reason::Session),
            _ if self.in_use.is_some() && network.name.as_ref().is_some_and(is_declared) => Err(Reason::Declared),
            Some(reason) => Err(reason),
            None if staying.is_empty() => Ok(()),
            None => Err(Reason::Attached(staying.into_iter().map(|(id, held)| held.map_or(id.as_str(), |held| held.name).to_owned()).collect())),
        }
    }

    // --- [VOLUMES]

    fn volumes(&self, judged: &[Judged<'_>]) -> Vec<Outcome> {
        let claimed = self.runtime.view.volumes.iter().filter(|volume| self.project().owns(Some(&volume.labels))).map(|volume| (volume.name.as_str(), labelled(Some(&volume.labels), Label::Name)));
        let staying = judged.iter().filter(|held| held.verdict.is_err()).flat_map(|held| self.runtime.view.storage(held.container).removed.into_iter().map(|volume| (volume, Some(held.name))));
        let kept = claimed.chain(staying).collect::<BTreeMap<_, _>>().into_iter().map(|(name, label)| {
            let owner = self.state.volumes.owner(name);
            let reason = owner
                .and_then(|owner| self.state.services.server(owner))
                .map_or_else(|| Reason::Stored(owner.map(ToString::to_string).or_else(|| label.map(str::to_owned))), |(server, held)| Reason::Data(held.data(server)));
            Outcome::kept(Target::Volume { machine: self.machine.clone(), name: name.to_owned() }, reason)
        });
        kept.collect()
    }
}
