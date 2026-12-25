use core::net::Ipv6Addr;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{
    ContainerInspectResponse, ContainerSummary, EndpointIpamConfig, EndpointResource, EndpointSettings, Network, NetworkConnectRequest, NetworkCreateRequest, NetworkCreateResponse,
    NetworkDisconnectRequest, NetworkInspect,
};
use bollard::query_parameters::ListNetworksOptions;
use itertools::Itertools;
use nonempty_collections::NEVec;

use crate::client::Docker;
use crate::containers::comparison::agrees;
use crate::containers::{ContainerSpec, id_of, is_running, names, summary_id};
use crate::errors::{Conflict, ConflictOwner, DockerError, found, unclaimed};
use crate::projects::{Namespace, Project, filters, warn};

// --- [VALUES] --------------------------------------------------------------------------

pub const HOST_ALIAS: &str = "host.docker.internal";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Membership {
    pub(crate) id: String,
    name: String,
    pub(crate) members: BTreeMap<String, Option<ContainerSummary>>,
}

impl Membership {
    fn read(network: NetworkInspect, listed: &[ContainerSummary]) -> Result<Self, DockerError> {
        let name = network.name.unwrap_or_default();
        let id = network.id.ok_or_else(|| DockerError::missing(&name))?;
        let is_named = |container: &ContainerSummary, endpoint: &EndpointResource| names(container).any(|held| Some(held) == endpoint.name.as_deref());
        let holder = |key: &str, endpoint: &EndpointResource| {
            let is_between = key.starts_with("ep-");
            listed.iter().find(|container| if is_between { is_named(container, endpoint) } else { container.id.as_deref() == Some(key) })
        };
        let has_joined = |container: &&ContainerSummary| {
            let mut joined = container.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::values));
            joined.any(|endpoint| endpoint.network_id.as_ref() == Some(&id))
        };
        let member = |container: &ContainerSummary| summary_id(container).map(|member| (member.to_owned(), Some(container.clone())));
        let attached = network.containers.into_iter().flatten().map(|(key, endpoint)| holder(&key, &endpoint).map_or(Ok((key, None)), member));
        let members = attached.chain(listed.iter().filter(has_joined).map(member)).collect::<Result<_, DockerError>>()?;
        Ok(Self { id, name, members })
    }

    pub(crate) fn owned_by(&self, project: &Project) -> impl Iterator<Item = &String> {
        self.members.iter().filter(move |(_, held)| held.as_ref().is_some_and(|held| project.owns(held.labels.as_ref()))).map(|(id, _)| id)
    }
}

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

pub(crate) fn conflict(namespace: &Namespace, request: &NetworkCreateRequest, held: &Network) -> Result<Option<ConflictOwner>, DockerError> {
    if !namespace.accepts(request.labels.as_ref(), held.labels.as_ref()) {
        return Ok(Some(namespace.holder(request.labels.as_ref(), held.labels.as_ref(), ConflictOwner::Network(held.id.clone()))));
    }
    let wanted = serde_json::to_value(NetworkCreateRequest { labels: None, ..request.clone() })?;
    let held = serde_json::to_value(held)?;
    let fields = wanted.as_object().into_iter().flatten();
    let differing = fields.filter(|(field, value)| held.get(field).is_some_and(|held| !agrees(value, held))).map(|(field, _)| field.clone()).collect();
    Ok(NEVec::try_from_vec(differing).map(ConflictOwner::NetworkSettings))
}

pub(crate) fn connected<'id>(spec: &ContainerSpec, held: &ContainerInspectResponse, network_id: impl Fn(&str) -> Option<&'id str>) -> bool {
    let joins = |name: &str, stated: &EndpointSettings, current: &EndpointSettings| {
        let [stated_id, joined_id] = [stated, current].map(|endpoint| endpoint.network_id.as_deref().filter(|id| !id.is_empty()));
        let expected = network_id(name).or(stated_id);
        expected.is_some()
            && [expected, stated_id, joined_id].into_iter().flatten().all_equal()
            && (joined_id.is_some() || !is_running(held))
            && [stated, current].map(|endpoint| endpoint.aliases.iter().flatten().collect::<BTreeSet<_>>()).iter().all_equal()
    };
    let attached = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
    match (&spec.body.networking_config, attached) {
        (None, _) => true,
        (Some(_), None) => spec.networks().next().is_none() || !is_running(held),
        (Some(_), Some(attached)) => spec.networks().count() == attached.len() && spec.networks().all(|(name, stated)| attached.get(name).is_some_and(|current| joins(name, stated, current))),
    }
}

// --- [LIFECYCLE]

impl Docker {
    pub async fn network(&self, name: &str) -> Result<Option<NetworkInspect>, DockerError> { found(self.api().inspect_network(name, None).await) }

    pub async fn ensure_network(&self, namespace: &Namespace, request: NetworkCreateRequest) -> Result<String, DockerError> {
        let name = &request.name;
        match self.api().create_network(request.clone()).await {
            Ok(NetworkCreateResponse { id, warning }) => {
                warn(name, [warning]);
                Ok(id)
            }
            Err(refused) => {
                let named = self.api().list_networks(Some(ListNetworksOptions { filters: Some(filters("name", vec![name.clone()])) })).await.unwrap_or_default();
                let held = named.into_iter().find(|held| held.name.as_ref() == Some(name)).ok_or_else(|| DockerError::from(refused))?;
                let owner = conflict(namespace, &request, &held)?;
                owner.map_or(Ok(()), |owner| Err(Conflict { name: name.clone(), owner }))?;
                held.id.ok_or_else(|| DockerError::missing(name))
            }
        }
    }

    pub(crate) async fn remove_network(&self, id: &str) -> Result<(), DockerError> {
        let joined = self.memberships(async || Ok::<_, DockerError>(self.network(id).await?.into_iter().collect::<Vec<_>>())).await?;
        let attached = joined.into_iter().flat_map(|Membership { name, members, .. }| {
            let owners = members.into_keys().map(ConflictOwner::ForeignEndpoint);
            owners.map(move |owner| Conflict { name: name.clone(), owner })
        });
        unclaimed(attached.collect())?;
        found(self.api().remove_network(id).await).map(drop)
    }
}

// --- [MEMBERSHIP]

impl Docker {
    pub(crate) async fn memberships<E: From<DockerError>>(&self, inspect: impl AsyncFn() -> Result<Vec<NetworkInspect>, E>) -> Result<Vec<Membership>, E> {
        let mut unlisted = BTreeSet::new();
        loop {
            let networks = inspect().await?;
            let joining = networks.iter().flat_map(|network| [&network.name, &network.id]).flatten().cloned().collect::<Vec<_>>();
            let listed = if joining.is_empty() { Vec::new() } else { self.containers(filters("network", joining)).await? };
            let memberships = networks.into_iter().map(|network| Membership::read(network, &listed)).collect::<Result<Vec<_>, _>>()?;
            let unknown = memberships.iter().flat_map(|membership| &membership.members).filter(|(_, held)| held.is_none()).map(|(endpoint, _)| endpoint.clone()).collect::<BTreeSet<_>>();
            if unknown.is_subset(&unlisted) {
                break Ok(memberships);
            }
            unlisted = unknown;
        }
    }
}

// --- [ALIASES]

fn endpoints(held: &ContainerInspectResponse) -> impl Iterator<Item = (&String, &EndpointSettings)> { held.network_settings.iter().flat_map(|settings| settings.networks.iter().flatten()) }

pub(crate) fn aliased(held: &ContainerInspectResponse) -> BTreeMap<String, EndpointSettings> {
    let named = endpoints(held).filter(|(_, endpoint)| endpoint.aliases.as_ref().is_some_and(|aliases| !aliases.is_empty()));
    let stated = named.map(|(network, EndpointSettings { ipam_config, links, mac_address, aliases, driver_opts, gw_priority, network_id, .. })| {
        let stated = EndpointSettings {
            ipam_config: ipam_config.clone(),
            links: links.clone(),
            mac_address: mac_address.clone(),
            aliases: aliases.clone(),
            driver_opts: driver_opts.clone(),
            gw_priority: *gw_priority,
            network_id: network_id.clone(),
            ..EndpointSettings::default()
        };
        (network.clone(), stated)
    });
    stated.collect()
}

fn addresses(held: &ContainerInspectResponse) -> BTreeSet<[Option<String>; 3]> {
    endpoints(held).map(|(_, endpoint)| [&endpoint.network_id, &endpoint.ip_address, &endpoint.global_ipv6_address].map(Clone::clone)).collect()
}

impl Docker {
    pub(crate) async fn attach_aliases(&self, held: &ContainerInspectResponse, networks: &BTreeMap<String, EndpointSettings>) -> Result<(), DockerError> {
        let container = id_of(held)?;
        let current = endpoints(held).collect::<BTreeMap<_, _>>();
        let names = |endpoint: &EndpointSettings| endpoint.aliases.iter().flatten().cloned().collect::<BTreeSet<_>>();
        let missing = networks.iter().filter(|(network, stated)| current.get(network).is_none_or(|joined| names(joined) != names(stated))).collect::<Vec<_>>();
        for (network, stated) in &missing {
            let joined = current.get(network);
            let in_use = joined.filter(|_| is_running(held)).and_then(|joined| joined.ipam_config.clone());
            let endpoint = EndpointSettings { ipam_config: in_use.or_else(|| stated.ipam_config.clone()), ..(*stated).clone() };
            Box::pin(self.rejoin(container, network, joined.is_some(), endpoint)).await?;
        }
        let moved = match missing.as_slice() {
            [_, ..] if is_running(held) => self.container(container).await?.filter(is_running).is_some_and(|now| addresses(&now) != addresses(held)),
            _ => false,
        };
        if moved {
            self.stop(container).await?;
            self.launch(container).await?;
        }
        Ok(())
    }

    pub(crate) async fn withdraw_aliases(&self, held: &ContainerInspectResponse) -> Result<(), DockerError> {
        let current = endpoints(held).collect::<BTreeMap<_, _>>();
        for (network, stated) in aliased(held) {
            let addresses = current.get(&network).map(|joined| EndpointIpamConfig {
                ipv4_address: joined.ip_address.clone(),
                ipv6_address: joined.global_ipv6_address.clone(),
                ..stated.ipam_config.clone().unwrap_or_default()
            });
            Box::pin(self.rejoin(id_of(held)?, &network, true, EndpointSettings { aliases: None, ipam_config: addresses, ..stated })).await?;
        }
        Ok(())
    }

    async fn rejoin(&self, container: &str, network: &str, leaves: bool, endpoint: EndpointSettings) -> Result<(), DockerError> {
        let id = endpoint.network_id.clone().filter(|id| !id.is_empty());
        let network = id.as_deref().unwrap_or(network);
        if leaves {
            let leaving = NetworkDisconnectRequest { container: container.to_owned(), force: None };
            self.api().disconnect_network(network, leaving).await.map_err(DockerError::operation("disconnect", container))?;
        }
        let joining = NetworkConnectRequest { container: container.to_owned(), endpoint_config: Some(endpoint) };
        self.api().connect_network(network, joining).await.map_err(DockerError::operation("connect", container))
    }
}
