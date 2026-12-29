use core::net::{IpAddr, Ipv6Addr};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{
    ContainerInspectResponse, ContainerSummary, EndpointIpamConfig, EndpointSettings, Network, NetworkConnectRequest, NetworkCreateRequest, NetworkCreateResponse, NetworkDisconnectRequest,
    NetworkInspect,
};
use bollard::query_parameters::ListNetworksOptions;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

use crate::containers::comparison::Difference;
use crate::containers::{ContainerSpec, auto_removes, id_of, is_running};
use crate::errors::{Conflict, ConflictOwner, DockerError, allow_missing, reject_conflicts};
use crate::projects::{Label, Namespace, Project, filters, warn};
use crate::{client::Docker, containers::comparison::agrees};

// --- [VALUES] --------------------------------------------------------------------------

pub const HOST_ALIAS: &str = "host.docker.internal";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct SharedNetwork {
    pub owner: String,
    pub peer: String,
}

impl SharedNetwork {
    #[must_use]
    pub fn name(&self, namespace: &Namespace) -> String { format!("{namespace}.{}.{}", self.owner, self.peer) }

    pub(crate) fn is_joined_by(project: &Project, held: &Network) -> bool {
        let owner = project.namespace.value(held.labels.as_ref(), Label::Project);
        owner.is_some_and(|owner| held.name == Some(Self { owner: owner.to_owned(), peer: project.name.clone() }.name(&project.namespace)))
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Membership {
    pub joins: BTreeMap<String, EndpointSettings>,
    pub leaves: BTreeSet<String>,
}

impl Membership {
    pub(crate) fn between<'id>(spec: &ContainerSpec, held: &ContainerInspectResponse, network_id: impl Fn(&str) -> Option<&'id str>) -> Result<Option<Self>, Difference> {
        let Some(_) = &spec.body.networking_config else { return Ok(None) };
        let attached = endpoints(held).collect::<BTreeMap<_, _>>();
        let is_same = |name: &str, stated: &EndpointSettings, current: &EndpointSettings| {
            let [stated_id, joined_id] = [stated, current].map(|endpoint| endpoint.network_id.as_deref().filter(|id| !id.is_empty()));
            let expected = network_id(name).or(stated_id);
            expected.is_some() && [expected, stated_id, joined_id].into_iter().flatten().all_equal() && (joined_id.is_some() || !is_running(held))
        };
        let joins = spec.networks().filter_map(|(name, stated)| match attached.get(name) {
            Some(&current) if !is_same(name, stated, current) => Some(Err(Difference::NETWORKS)),
            Some(&current) if aliases(current) == aliases(stated) => None,
            Some(_) | None => Some(Ok((name.clone(), stated.clone()))),
        });
        let joins = joins.collect::<Result<BTreeMap<_, _>, _>>()?;
        let declared = spec.networks().map(|(name, _)| name).collect::<BTreeSet<_>>();
        let leaves = attached.into_keys().filter(|name| !spec.allow_extra_networks && !declared.contains(name)).cloned().collect();
        Ok(Some(Self { joins, leaves }).filter(|membership| *membership != Self::default()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMPARISON]

pub(crate) fn requested<'spec>(project: &Project, specs: impl IntoIterator<Item = &'spec ContainerSpec>) -> BTreeMap<String, NetworkCreateRequest> {
    let None = project.external_network else { return BTreeMap::new() };
    let joining = specs.into_iter().flat_map(|spec| spec.networks().map(move |(name, _)| (name.as_str(), spec)));
    joining
        .into_group_map()
        .into_iter()
        .filter_map(|(name, members)| {
            let shared = members.iter().copied().flat_map(|spec| &spec.shared).find(|shared| shared.name(&project.namespace) == name);
            shared.is_none_or(|shared| shared.owner == project.name).then_some((name, members, shared.map(|_| true)))
        })
        .map(|(name, members, internal)| {
            let owner = members.iter().map(|spec| spec.project.owner.as_ref()).all_equal_value().ok().flatten().cloned();
            let labels = Project { owner, ..project.clone() }.labels();
            let ipv6_host = members
                .iter()
                .flat_map(|spec| spec.body.host_config.iter().flat_map(|host| host.extra_hosts.iter().flatten()))
                .filter_map(|entry| entry.split_once(':'))
                .any(|(host, address)| host == HOST_ALIAS && address.parse::<Ipv6Addr>().is_ok());
            (name.to_owned(), NetworkCreateRequest { name: name.to_owned(), internal, enable_ipv6: ipv6_host.then_some(true), labels: Some(labels), ..project.network() })
        })
        .collect()
}

pub(crate) fn conflict(namespace: &Namespace, request: &NetworkCreateRequest, held: &Network) -> Result<Option<ConflictOwner>, DockerError> {
    if let Some(owner) = namespace.conflict(request.labels.as_ref(), held.labels.as_ref(), ConflictOwner::Network(held.id.clone())) {
        return Ok(Some(owner));
    }
    let wanted = serde_json::to_value(NetworkCreateRequest { labels: None, ..request.clone() })?;
    let held = serde_json::to_value(held)?;
    let fields = wanted.as_object().into_iter().flatten();
    let differing = fields.filter(|(field, value)| held.get(field).is_some_and(|held| !agrees(value, held))).map(|(field, _)| field.clone()).collect();
    Ok(NEVec::try_from_vec(differing).map(ConflictOwner::NetworkSettings))
}

pub(crate) fn members(listed: &[ContainerSummary], id: &str, name: &str) -> impl Iterator<Item = String> {
    let joins = move |held: &&ContainerSummary| {
        let mut joined = held.network_settings.iter().flat_map(|settings| settings.networks.iter().flatten());
        joined.any(|(stated, endpoint)| [id, name].contains(&endpoint.network_id.as_deref().filter(|known| !known.is_empty()).unwrap_or(stated)))
    };
    listed.iter().filter(joins).filter_map(|held| held.id.clone())
}

// --- [LIFECYCLE]

impl Docker {
    pub async fn network(&self, name: &str) -> Result<Option<NetworkInspect>, DockerError> { allow_missing(self.api().inspect_network(name, None).await) }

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

    pub async fn remove_network(&self, name: &str, id: &str) -> Result<(), DockerError> {
        let listed = self.containers(filters("network", [name, id].map(str::to_owned).into())).await?;
        let attached = members(&listed, id, name).map(|member| Conflict { name: name.to_owned(), owner: ConflictOwner::ForeignEndpoint(member) });
        reject_conflicts(attached.collect())?;
        allow_missing(self.api().remove_network(id).await).map(drop)
    }
}

// --- [ALIASES]

fn aliases(endpoint: &EndpointSettings) -> BTreeSet<&String> { endpoint.aliases.iter().flatten().collect() }

fn endpoints(held: &ContainerInspectResponse) -> impl Iterator<Item = (&String, &EndpointSettings)> { held.network_settings.iter().flat_map(|settings| settings.networks.iter().flatten()) }

pub fn addresses<'held>(held: &'held ContainerInspectResponse, network: &str) -> impl Iterator<Item = IpAddr> + use<'held> {
    let attached = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(network));
    attached.into_iter().flat_map(|endpoint| endpoint.ip_address.iter().chain(&endpoint.global_ipv6_address)).filter_map(|address| address.parse().ok())
}

pub(crate) fn joined(held: &ContainerInspectResponse) -> impl Iterator<Item = (String, EndpointSettings)> {
    endpoints(held).map(|(network, endpoint)| {
        let EndpointSettings { ipam_config, links, mac_address, aliases, driver_opts, gw_priority, network_id, .. } = endpoint.clone();
        (network.clone(), EndpointSettings { ipam_config, links, mac_address, aliases, driver_opts, gw_priority, network_id, ..EndpointSettings::default() })
    })
}

pub(crate) fn aliased(held: &ContainerInspectResponse) -> BTreeMap<String, EndpointSettings> {
    joined(held).filter(|(_, endpoint)| endpoint.aliases.as_ref().is_some_and(|aliases| !aliases.is_empty())).collect()
}

fn assigned_ipam(joined: &EndpointSettings) -> EndpointIpamConfig {
    let (ipv4_address, ipv6_address) = (joined.ip_address.clone(), joined.global_ipv6_address.clone());
    EndpointIpamConfig { ipv4_address, ipv6_address, ..joined.ipam_config.clone().unwrap_or_default() }
}

impl Docker {
    pub(crate) async fn change_networks(&self, id: &str, Membership { joins, leaves }: &Membership) -> Result<(), DockerError> {
        let held = self.container(id).await?.ok_or_else(|| DockerError::missing(id))?;
        self.attach_aliases(&held, joins).await?;
        for network in leaves {
            allow_missing(self.api().disconnect_network(network, NetworkDisconnectRequest { container: id.to_owned(), force: None }).await)?;
        }
        Ok(())
    }

    pub(crate) async fn attach_aliases(&self, held: &ContainerInspectResponse, networks: &BTreeMap<String, EndpointSettings>) -> Result<(), DockerError> {
        let container = id_of(held)?;
        let current = endpoints(held).collect::<BTreeMap<_, _>>();
        let removes_itself = auto_removes(held.host_config.as_ref());
        for (network, stated) in networks.iter().filter(|(network, stated)| current.get(network).is_none_or(|joined| aliases(joined) != aliases(stated))) {
            let joined = current.get(network);
            let in_use = joined.filter(|_| is_running(held)).and_then(|joined| if removes_itself { Some(assigned_ipam(joined)) } else { joined.ipam_config.clone() });
            let endpoint = EndpointSettings { ipam_config: in_use.or_else(|| stated.ipam_config.clone()), ..stated.clone() };
            Box::pin(self.rejoin(container, network, joined.is_some(), endpoint)).await?;
        }
        Ok(())
    }

    pub(crate) async fn withdraw_aliases(&self, held: &ContainerInspectResponse) -> Result<(), DockerError> {
        let current = endpoints(held).collect::<BTreeMap<_, _>>();
        for (network, stated) in aliased(held) {
            let addresses = current.get(&network).map(|joined| assigned_ipam(joined));
            Box::pin(self.rejoin(id_of(held)?, &network, true, EndpointSettings { aliases: None, ipam_config: addresses, ..stated })).await?;
        }
        Ok(())
    }

    pub(crate) async fn release_addresses(&self, held: &ContainerInspectResponse, former: &BTreeMap<String, EndpointSettings>) -> Result<(), DockerError> {
        for (network, stated) in former.iter().filter(|_| !is_running(held)) {
            Box::pin(self.rejoin(id_of(held)?, network, true, EndpointSettings { aliases: None, ..stated.clone() })).await?;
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
