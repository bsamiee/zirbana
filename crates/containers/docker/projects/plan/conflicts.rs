use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::ContainerSummary;
use itertools::Itertools;

use super::planner::Planner;
use crate::containers::{Container, names, specification::ContainerSpec};
use crate::errors::DockerError;
use crate::ownership::{Conflict, ConflictOwner, Label};
use crate::projects::replacement::NamedContainer;
use crate::{networks, volumes};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Planner<'_> {
    pub(super) fn conflicts(&self) -> Result<Vec<Conflict>, DockerError> {
        let differing = self.differing_networks()?;
        Ok(self.taken_names().into_iter().chain(differing).chain(self.foreign_endpoints()).chain(self.foreign_networks()).chain(self.taken_volumes()).collect())
    }

    fn named(&self) -> impl Iterator<Item = NamedContainer<'_>> { self.observed.listed.iter().flat_map(NamedContainer::listed).chain(self.observed.containers.iter().map(Into::into)) }

    fn taken_names(&self) -> Vec<Conflict> {
        let namespace = &self.observed.project.namespace;
        let conflict = |spec: &ContainerSpec, NamedContainer { id, labels, .. }: &NamedContainer<'_>| {
            let managers = [spec.body.labels.as_ref(), *labels].map(|labels| namespace.value(labels, Label::Manager));
            let foreign = || ConflictOwner::Container(id.map(str::to_owned));
            let is_command = namespace.value(*labels, Label::Invocation).is_some();
            spec.project.conflict(*labels, foreign()).or_else(|| (is_command || !managers.iter().all_equal()).then(foreign))
        };
        let declared = self.specs().flat_map(|spec| spec.names().map(move |name| (name.as_str(), spec))).into_group_map();
        let taken = self.named().filter_map(|container| Some((container.name, declared.get(container.name)?.iter().find_map(|spec| conflict(spec, &container))?)));
        taken.collect::<BTreeMap<_, _>>().into_iter().map(|(name, owner)| Conflict { name: name.to_owned(), owner }).collect()
    }

    fn differing_networks(&self) -> Result<Vec<Conflict>, DockerError> {
        let requested = self.observed.networks.iter().filter_map(|network| Some((self.requests.get(network.name.as_ref()?)?, network)));
        let compared = requested.map(|(request, network)| {
            let owner = networks::conflict(&self.observed.project.namespace, request, network)?;
            Ok(owner.map(|owner| Conflict { name: request.name.clone(), owner }))
        });
        compared.filter_map(Result::transpose).collect()
    }

    fn foreign_endpoints(&self) -> Vec<Conflict> {
        let namespace = &self.observed.project.namespace;
        let peers = self.specs().flat_map(|spec| &spec.shared).map(|network| (network.name(namespace), network.peer.as_str())).collect::<BTreeMap<_, _>>();
        let compared = self.requests.keys().filter(|_| !self.policy.admits_foreign_endpoints);
        let joined = compared.filter_map(|name| Some((name, self.observed.network_members.get(self.networks.get(name.as_str())?.id.as_deref()?)?)));
        let foreign = joined.flat_map(|(name, members)| {
            let peer = peers.get(name).copied();
            let foreign = members.iter().filter(move |(_, member)| !self.admits(member, peer));
            foreign.map(move |(id, _)| Conflict { name: name.clone(), owner: ConflictOwner::ForeignEndpoint(id.clone()) })
        });
        foreign.collect()
    }

    fn admits(&self, member: &ContainerSummary, peer: Option<&str>) -> bool {
        let (project, labels) = (&self.observed.project, member.labels.as_ref());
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
        foreign.map(|(container, network)| Conflict { name: network.clone(), owner: ConflictOwner::ForeignNetwork { container: container.clone() } }).collect()
    }

    fn taken_volumes(&self) -> Vec<Conflict> {
        let taken = self.specs().flat_map(|spec| volumes::stated(&self.observed.project, spec).map(move |request| (&spec.project, request))).filter_map(|(project, request)| {
            let (name, volume) = self.volumes.get_key_value(request.name.as_deref()?)?;
            let owner = project.conflict(Some(&volume.labels), ConflictOwner::Volume).or_else(|| volumes::difference(&request, volume))?;
            Some((*name, owner))
        });
        taken.unique_by(|(name, _)| *name).map(|(name, owner)| Conflict { name: name.to_owned(), owner }).collect()
    }
}
