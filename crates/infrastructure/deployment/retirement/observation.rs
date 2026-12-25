use core::net::{IpAddr, SocketAddr};
use std::collections::{BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, MountType, Network, NetworkSettings, PortSummaryTypeEnum};
use itertools::Itertools;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana_docker::containers::{labels, ports};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Label, Project};
use zirbana_postgres::pgbouncer;

use super::discovery::Inputs;
use super::report::{Effect, Outcome, Reason, Settlement, Stage, Target};
use crate::ownership::{WorkloadLabel, labelled, unit};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Runtime {
    pub(super) docker: Docker,
    pub(super) engine: String,
    pub(super) view: Observation,
    pub(super) upstreams: BTreeSet<SocketAddr>,
}

impl Runtime {
    pub(super) fn holds(&self, id: &str) -> bool {
        let Observation { containers, listed, networks, .. } = &self.view;
        let ids = containers.iter().map(|held| &held.id).chain(listed.iter().map(|held| &held.id)).chain(networks.iter().map(|held| &held.id));
        ids.flatten().any(|held| held == id)
    }
}

pub(super) struct Observing<'run> {
    pub(super) inputs: &'run Inputs<'run>,
    pub(super) machine: &'run Id<{ Kind::Machine }>,
    pub(super) runtime: &'run Runtime,
    pub(super) instances: &'run BTreeSet<Name>,
    pub(super) state: &'run Snapshot,
    pub(super) upstreams: &'run BTreeSet<SocketAddr>,
    pub(super) needed: BTreeSet<&'run str>,
    pub(super) backends: BTreeSet<String>,
    pub(super) is_whole: bool,
}

struct Identified<'run> {
    owner: Option<Address>,
    stage: Stage,
    instance: Option<&'run Name>,
    is_replacement: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Observing<'run> {
    const fn project(&self) -> &'run Project { &self.inputs.operator.project }

    pub(super) fn read(&self) -> (Vec<(Target, Effect)>, Vec<Outcome>) {
        let view = &self.runtime.view;
        let replacing = view.replacing(self.project());
        let ours = view.containers.iter().filter(|held| self.project().owns(labels(held))).filter_map(|held| Some((held, held.id.clone()?))).collect::<Vec<_>>();
        let (removed, kept): (Vec<_>, Vec<_>) = ours
            .iter()
            .map(|(held, id)| {
                let name = held.name.as_deref().unwrap_or(id).trim_start_matches('/').to_owned();
                let judged = self.identified(held, &name).and_then(|identified| self.judged(held, id, replacing.contains(&name), identified));
                judged.map(|identified| (name.clone(), id.clone(), held, identified)).map_err(|reason| (name, id.clone(), reason))
            })
            .partition_result();
        let departing = removed.iter().map(|(_, id, ..)| id.clone()).collect::<BTreeSet<_>>();
        let protected = kept.iter().filter(|(.., reason)| *reason == Reason::Protected).map(|(_, id, _)| id.clone()).collect::<BTreeSet<_>>();
        let frontends = removed.iter().filter(|(.., held)| held.stage == Stage::ServiceFrontend).filter_map(|(_, id, _, held)| Some((held.instance?, id.clone()))).into_group_map();
        let containers = removed.into_iter().map(|(name, id, held, Identified { owner, stage, instance, .. })| {
            let before = instance.filter(|_| stage == Stage::Service).and_then(|instance| frontends.get(instance)).into_iter().flatten().cloned().collect();
            let status = held.state.as_ref().and_then(|state| state.status);
            (Target::Container { machine: self.machine.clone(), name, id }, Effect::Container { owner, stage, status, before })
        });
        let networks = view.networks.iter().filter(|network| self.project().owns(network.labels.as_ref())).filter_map(|network| {
            let target = Target::Network { machine: self.machine.clone(), name: network.name.clone().or_else(|| network.id.clone())?, id: network.id.clone()? };
            Some(match self.attached(network, &departing, &protected) {
                Ok(before) => Ok((target, Effect::Network { before })),
                Err(reason) => Err(Outcome { target, settlement: Settlement::Kept(reason) }),
            })
        });
        let (networks, attached): (Vec<_>, Vec<_>) = networks.partition_result();
        let claimed = view.volumes.iter().filter(|volume| self.project().owns(Some(&volume.labels))).map(|volume| volume.name.clone());
        let mounts = ours.iter().flat_map(|(held, _)| held.mounts.iter().flatten()).filter(|mount| mount.typ.as_deref().and_then(|kind| kind.parse::<MountType>().ok()) == Some(MountType::VOLUME));
        let volumes = claimed.chain(mounts.filter_map(|mount| mount.name.clone())).collect::<BTreeSet<_>>();
        let volumes = volumes.into_iter().map(|name| (Target::Volume { machine: self.machine.clone(), name }, Reason::Data));
        let kept = kept.into_iter().map(|(name, id, reason)| (Target::Container { machine: self.machine.clone(), name, id }, reason));
        let left = kept.chain(volumes).map(|(target, reason)| Outcome { target, settlement: Settlement::Kept(reason) });
        (containers.sorted_by_key(|(_, effect)| if let Effect::Container { stage, .. } = effect { Some(*stage) } else { None }).chain(networks).collect(), left.chain(attached).collect())
    }

    fn identified(&self, held: &ContainerInspectResponse, name: &str) -> Result<Identified<'run>, Reason> {
        let (labels, is_partial) = (labels(held), !self.is_whole);
        let workload = Identified { owner: None, stage: Stage::Workload, instance: None, is_replacement: false };
        match (labelled(labels, WorkloadLabel::Application), labelled(labels, Label::Name)) {
            _ if labelled(labels, Label::Session).is_some() => Err(Reason::Session),
            _ if labelled(labels, WorkloadLabel::Ingress).is_some() => self.is_whole.then_some(workload).ok_or(Reason::IngressOwner),
            (Some(process), Some(original)) => {
                let process = ProcessReference::from_hostname(process).map_err(|_| Reason::Transition)?;
                let is_declared = is_partial && self.inputs.placed.iter().flat_map(|placed| &placed.processes).any(|run| run.process == process);
                let is_replacement = is_partial && original != name;
                (is_replacement || !is_declared).then_some(Identified { owner: Some((&process).into()), is_replacement, ..workload }).ok_or(Reason::Declared)
            }
            (None, Some(original)) => {
                let slot = original.parse::<Id<{ Kind::Container }>>().map_err(|_| Reason::Transition)?;
                let canonical = self.project().container_name(slot.name());
                let instances = self.state.services.instances.keys().chain(self.instances);
                let named = instances
                    .flat_map(|instance| [None, Some(pgbouncer::NAME)].map(|part| (instance, part)))
                    .find(|(instance, part)| unit(self.project(), instance, *part).is_ok_and(|unit| unit == canonical));
                let is_service = labelled(labels, WorkloadLabel::ServiceEngine).is_some();
                let (stage, instance) = match named {
                    Some((instance, None)) if is_service => (Stage::Service, Some(instance)),
                    Some((instance, Some(_))) => (Stage::ServiceFrontend, Some(instance)),
                    _ => (if is_service { Stage::Service } else { Stage::Workload }, None),
                };
                let is_desired = instance.map_or_else(
                    || stage == Stage::Workload && self.inputs.placed.iter().flat_map(|placed| &placed.resources.containers).any(|container| container.id == slot),
                    |instance| self.instances.contains(instance),
                );
                let owner = instance.map_or_else(|| Address::from(&slot), |instance| self.state.services.address(instance));
                let is_replacement = is_partial && canonical != name;
                (!is_partial || is_replacement || !is_desired).then_some(Identified { owner: Some(owner), stage, instance, is_replacement }).ok_or(Reason::Declared)
            }
            (_, None) => Err(Reason::Transition),
        }
    }

    fn judged(&self, held: &ContainerInspectResponse, id: &str, is_replacing: bool, identified: Identified<'run>) -> Result<Identified<'run>, Reason> {
        let is_partial = !self.is_whole;
        let has_status = held.state.as_ref().and_then(|state| state.status).is_some();
        match &identified {
            Identified { owner: Some(owner), .. } if self.state.protection(owner).is_some() => Err(Reason::Protected),
            _ if is_partial && self.needed.contains(id) => Err(Reason::Recovery),
            _ if self.is_routed(held, id) => Err(Reason::Ingress),
            _ if !has_status || identified.is_replacement || is_partial && is_replacing => Err(Reason::Transition),
            _ if held.host_config.as_ref().is_none_or(|configuration| configuration.auto_remove == Some(true)) => Err(Reason::AutoRemove),
            _ => Ok(identified),
        }
    }

    fn is_routed(&self, held: &ContainerInspectResponse, id: &str) -> bool {
        let is_reached = |network: &NetworkSettings| {
            let endpoints = network.networks.iter().flat_map(HashMap::values).flat_map(|endpoint| endpoint.ip_address.iter().chain(&endpoint.global_ipv6_address));
            let mut published = ports::served(held).filter(|published| published.container.protocol == PortSummaryTypeEnum::TCP).filter_map(|published| published.socket());
            let mut addresses = endpoints.filter_map(|address| address.parse::<IpAddr>().ok()).map(|address| address.to_canonical());
            addresses.any(|address| self.runtime.upstreams.iter().any(|socket| socket.ip() == address)) || published.any(|socket| self.upstreams.contains(&socket))
        };
        self.backends.contains(id) || held.network_settings.as_ref().is_some_and(is_reached)
    }

    fn attached(&self, network: &Network, departing: &BTreeSet<String>, protected: &BTreeSet<String>) -> Result<BTreeSet<String>, Reason> {
        let members = network.id.as_ref().and_then(|id| self.runtime.view.network_members.get(id));
        let is_declared = |name: &String| *name == self.project().network().name || self.instances.iter().any(|instance| *name == self.project().container_name(instance));
        match members {
            _ if labelled(network.labels.as_ref(), Label::Session).is_some() => Err(Reason::Session),
            _ if !self.is_whole && network.name.as_ref().is_some_and(is_declared) => Err(Reason::Declared),
            Some(members) if members.is_subset(departing) => Ok(members.clone()),
            Some(members) if !members.is_disjoint(protected) => Err(Reason::Protected),
            Some(_) => Err(Reason::Attached),
            None => Err(Reason::Transition),
        }
    }
}
