use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::ContainerSummary;
use itertools::Itertools;

use super::planner::Planner;
use crate::containers::{Container, names, specification::ContainerSpec};
use crate::errors::DockerError;
use crate::ownership::{Conflict, ConflictReason, Label, Resource};
use crate::{networks, volumes};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Planner<'_> {
    pub(super) fn conflicts(&self) -> Result<Vec<Conflict>, DockerError> {
        let differing = self.differing_networks()?;
        Ok(self.taken_names().into_iter().chain(differing).chain(self.foreign_endpoints()).chain(self.foreign_networks()).chain(self.taken_volumes()).collect())
    }

    fn taken_names(&self) -> Vec<Conflict> {
        let namespace = &self.project.namespace;
        let conflict = |spec: &ContainerSpec, id: Option<&str>, labels: Option<&HashMap<String, String>>| {
            let managers = [spec.body.labels.as_ref(), labels].map(|labels| namespace.value(labels, Label::Manager));
            let is_command = namespace.value(labels, Label::Invocation).is_some();
            let outside = || (is_command || !managers.iter().all_equal()).then(|| ConflictReason::Outside(id.map(str::to_owned)));
            spec.project(self.project).conflict(labels, id).or_else(outside)
        };
        let declared = self.specs().flat_map(|spec| spec.names().map(move |name| (name.as_str(), spec))).into_group_map();
        let listed = self.observed.listed.iter().flat_map(|held| names(held).map(move |name| (name, held.id.as_deref(), held.labels.as_ref())));
        let named = listed.chain(self.observed.containers.iter().map(|held| (held.name.as_str(), Some(held.id.as_str()), held.labels())));
        let taken = named.filter_map(|(name, id, labels)| Some((name, declared.get(name)?.iter().find_map(|spec| conflict(spec, id, labels))?)));
        taken.collect::<BTreeMap<_, _>>().into_iter().map(|(name, reason)| Conflict { resource: Resource::Container(name.to_owned()), reason }).collect()
    }

    fn differing_networks(&self) -> Result<Vec<Conflict>, DockerError> {
        let requested = self.observed.networks.iter().filter_map(|network| Some((self.requests.get(network.name.as_ref()?)?, network)));
        let compared = requested.map(|(request, network)| {
            let reason = networks::conflict(&self.project.namespace, request, network)?;
            Ok(reason.map(|reason| Conflict { resource: Resource::Network(request.name.clone()), reason }))
        });
        compared.filter_map(Result::transpose).collect()
    }

    fn foreign_endpoints(&self) -> Vec<Conflict> {
        let namespace = &self.project.namespace;
        let peers = self.specs().flat_map(|spec| &spec.shared).map(|network| (network.name(namespace), network.peer.as_str())).collect::<BTreeMap<_, _>>();
        let compared = self.requests.keys().filter(|_| !self.desired.admits_foreign_endpoints);
        let joined = compared.filter_map(|name| Some((name, self.observed.network_members.get(self.networks.get(name.as_str())?.id.as_deref()?)?)));
        let foreign = joined.flat_map(|(name, members)| {
            let peer = peers.get(name).copied();
            let foreign = members.iter().filter(move |(_, member)| !self.admits(member, peer));
            foreign.map(move |(id, _)| Conflict { resource: Resource::Network(name.clone()), reason: ConflictReason::User(id.clone()) })
        });
        foreign.collect()
    }

    fn admits(&self, member: &ContainerSummary, peer: Option<&str>) -> bool {
        let (project, labels) = (&self.project, member.labels.as_ref());
        let is_own = self.ownership.covers(labels) && project.namespace.value(labels, Label::Invocation).is_none_or(|invocation| names(member).any(|name| name == invocation));
        let is_peer = || peer.map_or_else(|| project.is_network_peer(labels), |peer| project.namespace.durable_project(labels) == Some(peer));
        is_own || project.namespace.is_helper(labels) || is_peer()
    }

    fn foreign_networks(&self) -> Vec<Conflict> {
        let named = self.containers.values().map(|container| (container.name.as_str(), *container)).collect::<BTreeMap<_, _>>();
        let foreign = self.observed.networks.iter().filter_map(|network| network.name.as_deref()).filter(|name| !self.networks.contains_key(name)).collect::<BTreeSet<_>>();
        let current = self.specs().filter(|spec| !spec.allow_extra_networks).filter_map(|spec| spec.names().find_map(|name| named.get(name.as_str()).copied()));
        let attached = current.flat_map(|Container { name, inspection, .. }| {
            let mode = inspection.host_config.as_ref().and_then(|host| host.network_mode.as_ref());
            let attached = inspection.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::keys));
            attached.filter(move |network| Some(*network) != mode).map(move |network| (name, network))
        });
        let foreign = attached.filter(|(_, network)| !self.requests.contains_key(*network) && foreign.contains(network.as_str()));
        foreign.map(|(container, network)| Conflict { resource: Resource::Container(container.clone()), reason: ConflictReason::Attached { network: network.clone() } }).collect()
    }

    fn taken_volumes(&self) -> Vec<Conflict> {
        let taken = self.specs().flat_map(|spec| volumes::stated(self.project, spec).map(move |request| (spec, request))).filter_map(|(spec, request)| {
            let (name, volume) = self.volumes.get_key_value(request.name.as_deref()?)?;
            let reason = spec.project(self.project).conflict(Some(&volume.labels), None).or_else(|| volumes::difference(&request, volume))?;
            Some((*name, reason))
        });
        taken.unique_by(|(name, _)| *name).map(|(name, reason)| Conflict { resource: Resource::Volume(name.to_owned()), reason }).collect()
    }
}
