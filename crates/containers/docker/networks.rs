use core::net::Ipv6Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{
    ContainerInspectResponse, ContainerSummary, EndpointSettings, Network, NetworkConnectRequest, NetworkCreateRequest, NetworkCreateResponse, NetworkDisconnectRequest, NetworkInspect,
};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;

use crate::client::Docker;
use crate::containers::comparison::agrees;
use crate::containers::{ContainerSpec, is_running, summary_id};
use crate::errors::{Conflict, ConflictOwner, DockerError, found, unclaimed};
use crate::projects::{Namespace, Project, each, ensured, filters, warn};

// --- [VALUES] --------------------------------------------------------------------------

pub const HOST_ALIAS: &str = "host.docker.internal";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMPARISON]

pub(crate) fn requested<'spec>(project: &Project, specs: impl IntoIterator<Item = &'spec ContainerSpec>) -> BTreeMap<String, NetworkCreateRequest> {
    let joining = specs.into_iter().flat_map(|spec| spec.networks().map(move |(name, _)| (name.as_str(), spec)));
    joining
        .into_group_map()
        .into_iter()
        .map(|(name, members)| {
            let owner = members.iter().map(|spec| spec.project.owner.as_ref()).all_equal_value().ok().flatten().cloned();
            let labels = Project { owner, ..project.clone() }.labels();
            let ipv6_host = members
                .iter()
                .flat_map(|spec| spec.body.host_config.iter().flat_map(|host| host.extra_hosts.iter().flatten()))
                .filter_map(|entry| entry.split_once(':'))
                .any(|(host, address)| host == HOST_ALIAS && address.parse::<Ipv6Addr>().is_ok());
            (name.to_owned(), NetworkCreateRequest { name: name.to_owned(), enable_ipv6: ipv6_host.then_some(true), labels: Some(labels), ..project.network() })
        })
        .collect()
}

pub(crate) fn conflict(
    namespace: &Namespace,
    request: &NetworkCreateRequest,
    (id, labels): (Option<&String>, Option<&HashMap<String, String>>),
    observed: &impl Serialize,
) -> Result<Option<ConflictOwner>, DockerError> {
    if !namespace.accepts(request.labels.as_ref(), labels) {
        return Ok(Some(ConflictOwner::Network(id.cloned())));
    }
    let (wanted, held) = (serde_json::to_value(NetworkCreateRequest { labels: None, ..request.clone() })?, serde_json::to_value(observed)?);
    let fields = wanted.as_object().into_iter().flatten();
    let differing = fields.filter(|(field, value)| held.get(field).is_some_and(|held| !agrees(value, held))).map(|(field, _)| field.clone()).collect();
    Ok(NEVec::try_from_vec(differing).map(ConflictOwner::NetworkSettings))
}

pub(crate) fn connected<'id>(spec: &ContainerSpec, held: &ContainerInspectResponse, network_id: impl Fn(&str) -> Option<&'id str>) -> bool {
    let aliases = |endpoint: &EndpointSettings| endpoint.aliases.iter().flatten().cloned().collect::<BTreeSet<_>>();
    let wanted = spec.networks().collect::<Vec<_>>();
    let joins = |(name, endpoint): (&String, &EndpointSettings), current: &EndpointSettings| {
        let [stated, joined] = [endpoint, current].map(|endpoint| endpoint.network_id.as_deref().filter(|id| !id.is_empty()));
        let expected = network_id(name).or(stated);
        expected.is_some() && [expected, stated, joined].into_iter().flatten().all_equal() && (joined.is_some() || !is_running(held)) && aliases(endpoint) == aliases(current)
    };
    let attached = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
    spec.body.networking_config.is_none()
        || attached.map_or_else(
            || wanted.is_empty() || !is_running(held),
            |attached| wanted.len() == attached.len() && wanted.iter().all(|&(name, endpoint)| attached.get(name).is_some_and(|current| joins((name, endpoint), current))),
        )
}

// --- [LIFECYCLE]

impl Docker {
    pub async fn network(&self, name: &str) -> Result<Option<NetworkInspect>, DockerError> { found(self.api().inspect_network(name, None).await) }

    pub async fn ensure_network(&self, namespace: &Namespace, request: NetworkCreateRequest) -> Result<String, DockerError> {
        let name = &request.name;
        let observed = ensured(
            async || self.network(name).await,
            async || {
                let NetworkCreateResponse { id, warning } = self.api().create_network(request.clone()).await?;
                warn(name, [warning]);
                self.network(&id).await?.ok_or_else(|| DockerError::missing(name))
            },
        );
        let observed = observed.await?;
        let id = observed.id.clone().ok_or_else(|| DockerError::missing(name))?;
        let owner = match &observed.name {
            Some(actual) if actual != name => Some(ConflictOwner::Network(Some(id.clone()))),
            _ => conflict(namespace, &request, (Some(&id), observed.labels.as_ref()), &observed)?,
        };
        owner.map_or(Ok(id), |owner| Err(Conflict { name: name.clone(), owner }.into()))
    }

    pub(crate) async fn remove_network(&self, name: &str, id: &str) -> Result<(), DockerError> {
        let Some(members) = self.endpoints(name, id).await? else { return Ok(()) };
        let attached = members.into_iter().map(|container| Conflict { name: name.to_owned(), owner: ConflictOwner::ForeignEndpoint(container) }).collect();
        unclaimed(attached)?;
        found(self.api().remove_network(id).await).map(drop)
    }

    pub(crate) async fn attach_aliases(&self, container: &str, networks: &BTreeMap<String, EndpointSettings>) -> Result<(), DockerError> {
        for (network, endpoint) in networks {
            let network = endpoint.network_id.as_ref().unwrap_or(network);
            self.api().disconnect_network(network, NetworkDisconnectRequest { container: container.to_owned(), force: None }).await?;
            self.api().connect_network(network, NetworkConnectRequest { container: container.to_owned(), endpoint_config: Some(endpoint.clone()) }).await?;
        }
        Ok(())
    }

    pub(crate) async fn network_members(&self, networks: &[Network], project: &Project, bound: NonZero<usize>) -> Result<BTreeMap<String, BTreeSet<String>>, NEVec<DockerError>> {
        let members = async |network: &Network| {
            let name = network.name.as_deref().unwrap_or_default();
            let id = network.id.as_deref().ok_or_else(|| DockerError::missing(name))?;
            Ok(self.endpoints(name, id).await?.map(|members| (id.to_owned(), members)))
        };
        each(networks.iter().filter(|held| project.owns(held.labels.as_ref())).map(members).collect(), bound).await.map(|members| members.into_iter().flatten().collect())
    }

    async fn endpoints(&self, name: &str, id: &str) -> Result<Option<BTreeSet<String>>, DockerError> {
        let joining = filters("network", vec![name.to_owned(), id.to_owned()]);
        let before = self.containers(joining.clone()).await?;
        let Some(held) = self.network(id).await? else { return Ok(None) };
        let after = self.containers(joining).await?;
        let is_listed = |endpoint: Option<&str>| before.iter().chain(&after).flat_map(|container| container.names.iter().flatten()).any(|listed| Some(listed.trim_start_matches('/')) == endpoint);
        let attached = held.containers.into_iter().flatten().filter(|(key, endpoint)| !(key.starts_with("ep-") && is_listed(endpoint.name.as_deref())));
        let has_joined = |container: &&ContainerSummary| {
            let networks = container.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::values));
            networks.into_iter().any(|endpoint| endpoint.network_id.as_deref() == Some(id))
        };
        after.iter().filter(has_joined).map(|container| summary_id(container).map(str::to_owned)).chain(attached.map(|(key, _)| Ok(key))).collect::<Result<_, _>>().map(Some)
    }
}
