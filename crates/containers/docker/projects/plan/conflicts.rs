use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::Itertools;

use super::planner::Planner;
use crate::containers::ContainerSpec;
use crate::errors::{Conflict, ConflictOwner, DockerError};
use crate::networks;
use crate::projects::{Label, replacement::NamedContainer};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Planner<'_> {
    pub(super) fn conflicts(&self) -> Result<Vec<Conflict>, DockerError> {
        let differing = self.differing_networks()?;
        Ok(self.taken_names().into_iter().chain(differing).chain(self.foreign_endpoints()).chain(self.foreign_networks()).chain(self.taken_volumes()).collect())
    }

    fn named(&self) -> impl Iterator<Item = NamedContainer<'_>> { self.observed.listed.iter().flat_map(NamedContainer::listed).chain(self.current.iter().map(Into::into)) }

    fn taken_names(&self) -> Vec<Conflict> {
        let conflict = |spec: &ContainerSpec, NamedContainer { id, labels, .. }: &NamedContainer<'_>| {
            let managers = [spec.body.labels.as_ref(), *labels].map(|labels| self.project.namespace.value(labels, Label::Manager));
            let foreign = || ConflictOwner::Container(id.map(str::to_owned));
            let is_command = self.project.namespace.value(*labels, Label::Invocation).is_some();
            spec.project.conflict(*labels, foreign()).or_else(|| (is_command || !managers.iter().all_equal()).then(foreign))
        };
        let declared = self.specs().flat_map(|spec| spec.names().map(move |name| (name.as_str(), spec))).into_group_map();
        let taken = self.named().filter_map(|container| Some((container.name, declared.get(container.name)?.iter().find_map(|spec| conflict(spec, &container))?)));
        taken.collect::<BTreeMap<_, _>>().into_iter().map(|(name, owner)| Conflict { name: name.to_owned(), owner }).collect()
    }

    fn differing_networks(&self) -> Result<Vec<Conflict>, DockerError> {
        let requested = self.observed.networks.iter().filter_map(|network| Some((self.requests.get(network.name.as_ref()?)?, network)));
        let compared = requested.map(|(request, network)| {
            let owner = networks::conflict(&self.project.namespace, request, network)?;
            Ok(owner.map(|owner| Conflict { name: request.name.clone(), owner }))
        });
        compared.filter_map(Result::transpose).collect()
    }

    fn foreign_endpoints(&self) -> Vec<Conflict> {
        let is_own = |container: &NamedContainer<'_>| {
            let invocation = self.project.namespace.value(container.labels, Label::Invocation);
            self.ownership.covers(container.labels) && invocation.is_none_or(|name| name == container.name)
        };
        let own = self.named().filter(is_own).filter_map(|container| container.id);
        let listed = self.observed.listed.iter().filter(|container| self.project.network_peer(container)).filter_map(|container| container.id.as_deref()).collect::<BTreeSet<_>>();
        let known = own.chain(self.observed.helpers.iter().chain(&self.observed.invocations).map(String::as_str)).collect::<BTreeSet<_>>();
        let shared = self.specs().flat_map(|spec| &spec.shared).map(|network| (network.name(&self.project.namespace), &network.peer)).collect::<BTreeMap<_, _>>();
        let joined = self.requests.keys().filter_map(|name| Some((name, shared.get(name).copied(), self.observed.network_members.get(self.networks.get(name.as_str())?.id.as_deref()?)?)));
        let foreign = joined.flat_map(|(name, peer, members)| {
            let is_peer = |id: &String| peer.map_or_else(|| listed.contains(id.as_str()), |peer| self.observed.network_peers.get(id) == Some(peer));
            members.iter().filter(|id| !(known.contains(id.as_str()) || is_peer(id))).map(|id| (name, id)).collect_vec()
        });
        foreign.map(|(name, id)| Conflict { name: name.clone(), owner: ConflictOwner::ForeignEndpoint(id.clone()) }).collect()
    }

    fn foreign_networks(&self) -> Vec<Conflict> {
        let named = self.containers.values().map(|container| (container.name.as_str(), &container.inspection)).collect::<BTreeMap<_, _>>();
        let foreign = self.observed.networks.iter().filter_map(|network| network.name.as_deref()).filter(|name| !self.networks.contains_key(name)).collect::<BTreeSet<_>>();
        let current = self.specs().filter(|spec| !spec.allow_extra_networks).filter_map(|spec| spec.names().find_map(|name| named.get_key_value(name.as_str())));
        let attached = current.flat_map(|(name, container)| {
            let mode = container.host_config.as_ref().and_then(|host| host.network_mode.as_ref());
            let attached = container.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::keys));
            attached.filter(move |network| Some(*network) != mode).map(move |network| (*name, network))
        });
        let foreign = attached.filter(|(_, network)| !self.requests.contains_key(*network) && foreign.contains(network.as_str()));
        foreign.map(|(container, network)| Conflict { name: network.clone(), owner: ConflictOwner::ForeignNetwork { container: container.to_owned() } }).collect()
    }

    fn taken_volumes(&self) -> Vec<Conflict> {
        let taken = self.specs().flat_map(|spec| spec.volumes().map(move |volume| (volume, spec))).filter_map(|(volume, spec)| {
            let current = self.volumes.get(volume)?;
            Some((volume, spec.project.conflict(Some(&current.labels), ConflictOwner::Volume)?))
        });
        taken.unique_by(|(volume, _)| *volume).map(|(volume, owner)| Conflict { name: volume.to_owned(), owner }).collect()
    }
}
