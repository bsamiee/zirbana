use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::errors::Error;
use bollard::models::{
    ContainerSummary, EndpointIpamConfig, EndpointSettings, Network, NetworkConnectRequest, NetworkCreateRequest, NetworkCreateResponse, NetworkDisconnectRequest, NetworkInspect, Volume,
    VolumeCreateRequest,
};
use bollard::query_parameters::ListNetworksOptions;
use futures::FutureExt;
use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::client::{Docker, ProjectClient, filters, warn};
use crate::containers::comparison::{Difference, differing, object, record};
use crate::containers::{Container, specification::ContainerSpec};
use crate::errors::{DockerError, allow_missing, decode, reject_conflicts};
use crate::ownership::{Conflict, ConflictReason, Label, Namespace, Owner, Project, Resource, SharedNetwork};

// --- [VALUES] --------------------------------------------------------------------------

pub const HOST_ALIAS: &str = "host.docker.internal";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Membership {
    pub joins: BTreeMap<String, EndpointSettings>,
    pub leaves: BTreeSet<String>,
}

impl Membership {
    pub(crate) fn between<'id>(spec: &ContainerSpec, container: &Container, network_id: impl Fn(&str) -> Option<&'id str>) -> Result<Option<Self>, Difference> {
        let mode = spec.body.host_config.as_ref().and_then(|host| host.network_mode.as_deref()).filter(|mode| !["", "default"].contains(mode)).unwrap_or("bridge");
        let attached = endpoints(container).collect::<BTreeMap<_, _>>();
        let is_same = |name: &str, stated: &EndpointSettings, current: &EndpointSettings| {
            let [stated_id, joined_id] = [stated, current].map(|endpoint| endpoint.network_id.as_deref().filter(|id| !id.is_empty()));
            let expected = network_id(name).or(stated_id);
            expected.is_some() && [expected, stated_id, joined_id].into_iter().flatten().all_equal() && (joined_id.is_some() || !container.is_running())
        };
        let joins = spec.networks().filter_map(|(name, stated)| match attached.get(name) {
            Some(&current) if !is_same(name, stated, current) => Some(Err(Difference::NETWORKS)),
            Some(&current) if is_joined_as(stated, current) => None,
            Some(_) | None => Some(Ok((name.clone(), stated.clone()))),
        });
        let joins = joins.collect::<Result<BTreeMap<_, _>, _>>()?;
        let declared = spec.networks().map(|(name, _)| name).collect::<BTreeSet<_>>();
        let is_default = |name: &str| declared.is_empty() && [Some(name), network_id(name)].contains(&Some(mode));
        let (kept, extra) = attached.into_keys().partition::<BTreeSet<_>, _>(|name| declared.contains(name) || is_default(name));
        let lacks_default = declared.is_empty() && kept.is_empty() && !extra.is_empty();
        lacks_default.then_some(Difference::NETWORKS).map_or(Ok(()), Err)?;
        let leaves = extra.into_iter().filter(|_| !spec.allow_extra_networks).cloned().collect();
        Ok(Some(Self { joins, leaves }).filter(|membership| *membership != Self::default()))
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Rejoining {
    container: String,
    network: String,
    endpoint: EndpointSettings,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMPARISON]

pub fn labels(namespace: &Namespace, request: &NetworkCreateRequest) -> Result<HashMap<String, String>, DockerError> {
    let settings = record(object(&NetworkCreateRequest { labels: None, ..request.clone() })?)?;
    Ok(request.labels.clone().into_iter().flatten().chain(namespace.keyed([(Label::ConfigHash, settings)])).collect())
}

pub(crate) fn requested<'spec>(project: &Project, specs: impl IntoIterator<Item = &'spec ContainerSpec>) -> BTreeMap<String, NetworkCreateRequest> {
    const GATEWAY_MODES: [&str; 2] = ["com.docker.network.bridge.gateway_mode_ipv4", "com.docker.network.bridge.gateway_mode_ipv6"];
    let None = project.external_network else { return BTreeMap::new() };
    let joining = specs.into_iter().flat_map(|spec| spec.networks().map(move |(name, _)| (name, spec))).into_group_map().into_iter();
    let requests = joining.filter_map(|(name, members)| {
        let shared = members.iter().flat_map(|spec| &spec.shared).find(|shared| shared.name(&project.namespace) == *name);
        shared.is_none_or(|shared| shared.owner == project.name).then_some(())?;
        let owner = members.iter().map(|spec| spec.owner.as_ref()).all_equal_value().ok().flatten().cloned();
        let network = Project { owner, ..project.clone() }.network();
        let isolation = shared.into_iter().flat_map(|_| GATEWAY_MODES.map(|mode| (mode.to_owned(), "isolated".to_owned())));
        let options = network.options.into_iter().flatten().chain(isolation).collect();
        Some((name.clone(), NetworkCreateRequest { name: name.clone(), internal: shared.map(|_| true), options: Some(options), ..network }))
    });
    requests.collect()
}

pub(crate) fn conflict(namespace: &Namespace, request: &NetworkCreateRequest, held: &Network) -> Result<Option<ConflictReason>, DockerError> {
    let (stated, recorded) = (labels(namespace, request)?, held.labels.as_ref());
    let differing = || NEVec::try_from_vec(differing(namespace, &stated, recorded)).map(ConflictReason::Settings);
    Ok(namespace.conflict(request.labels.as_ref(), recorded, held.id.as_deref()).or_else(differing))
}

pub(crate) fn members<'held>(listed: &'held [ContainerSummary], id: &'held str, name: &'held str) -> impl Iterator<Item = (&'held str, &'held ContainerSummary)> {
    let joins = move |held: &&ContainerSummary| {
        let mut joined = held.network_settings.iter().flat_map(|settings| settings.networks.iter().flatten());
        joined.any(|(stated, endpoint)| [id, name].contains(&endpoint.network_id.as_deref().filter(|known| !known.is_empty()).unwrap_or(stated)))
    };
    listed.iter().filter(joins).filter_map(|held| Some((held.id.as_deref()?, held)))
}

impl SharedNetwork {
    pub(crate) fn is_joined_by(project: &Project, held: &Network) -> bool {
        let owner = project.namespace.value(held.labels.as_ref(), Label::Project);
        owner.is_some_and(|owner| held.name == Some(Self { owner: owner.to_owned(), peer: project.name.clone() }.name(&project.namespace)))
    }
}

// --- [LIFECYCLE]

impl Docker {
    pub async fn network(&self, name: &str) -> Result<Option<NetworkInspect>, DockerError> { allow_missing(self.api().inspect_network(name, None).await) }

    pub async fn remove_network(&self, name: &str, id: &str) -> Result<(), DockerError> {
        let listed = self.containers(filters("network", [name, id].map(str::to_owned).into())).await?;
        let attached = members(&listed, id, name).map(|(member, _)| Conflict { resource: Resource::Network(name.to_owned()), reason: ConflictReason::User(member.to_owned()) });
        reject_conflicts(attached.collect())?;
        allow_missing(self.api().remove_network(id).await).map(drop)
    }
}

impl ProjectClient {
    pub async fn ensure_network(&self, request: NetworkCreateRequest) -> Result<String, DockerError> {
        if let Some(id) = self.standing_network(&request).await? {
            return Ok(id);
        }
        let (name, labels) = (&request.name, Some(labels(&self.project.namespace, &request)?));
        let created = match self.api().create_network(NetworkCreateRequest { labels: labels.clone(), ..request.clone() }).await {
            Err(Error::DockerResponseServerError { message, .. }) if message.contains("Cannot read IPv6 setup for bridge") => {
                tracing::warn!(network = name, "the kernel of this host has no IPv6, so the network has IPv4 addresses alone");
                self.api().create_network(NetworkCreateRequest { enable_ipv6: Some(false), labels, ..request.clone() }).await
            }
            created => created,
        };
        match created {
            Ok(NetworkCreateResponse { id, warning }) => {
                warn(name, [warning]);
                Ok(id)
            }
            Err(refused) => self.standing_network(&request).await?.ok_or_else(|| refused.into()),
        }
    }

    async fn standing_network(&self, request: &NetworkCreateRequest) -> Result<Option<String>, DockerError> {
        let name = &request.name;
        let named = self.api().list_networks(Some(ListNetworksOptions { filters: Some(filters("name", vec![name.clone()])) })).await?;
        let Some(held) = named.into_iter().find(|held| held.name.as_ref() == Some(name)) else { return Ok(None) };
        Conflict::over(Resource::Network(name.clone()), conflict(&self.project.namespace, request, &held)?)?;
        held.id.map(Some).ok_or_else(|| DockerError::missing(name))
    }
}

// --- [ENDPOINTS]

impl Container {
    pub fn addresses<'container>(&'container self, network: &str) -> impl Iterator<Item = IpAddr> + use<'container> {
        let attached = self.inspection.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(network));
        attached.into_iter().flat_map(|endpoint| endpoint.ip_address.iter().chain(&endpoint.global_ipv6_address)).filter_map(|address| address.parse().ok())
    }

    pub fn subnets(&self) -> impl Iterator<Item = IpNet> {
        let assigned = endpoints(self).flat_map(|(_, endpoint)| [(&endpoint.ip_address, endpoint.ip_prefix_len), (&endpoint.global_ipv6_address, endpoint.global_ipv6_prefix_len)]);
        assigned.filter_map(|(address, length)| IpNet::new(address.as_deref()?.parse().ok()?, length?.try_into().ok()?).ok()).map(|subnet| subnet.trunc())
    }

    pub(crate) fn gateways(&self) -> impl Iterator<Item = IpAddr> {
        endpoints(self).flat_map(|(_, endpoint)| endpoint.gateway.iter().chain(&endpoint.ipv6_gateway)).filter_map(|address| address.parse().ok())
    }
}

impl ProjectClient {
    pub async fn change_networks(&self, id: &str, Membership { joins, leaves }: &Membership) -> Result<(), DockerError> {
        let container = self.rejoined(id).await?;
        self.attach_aliases(&container, joins).await?;
        for network in leaves {
            allow_missing(self.api().disconnect_network(network, NetworkDisconnectRequest { container: id.to_owned(), force: None }).await)?;
        }
        Ok(())
    }

    pub(crate) async fn attach_aliases(&self, container: &Container, networks: &BTreeMap<String, EndpointSettings>) -> Result<(), DockerError> {
        let current = endpoints(container).collect::<BTreeMap<_, _>>();
        for (network, stated) in networks.iter().filter(|(network, stated)| current.get(network).is_none_or(|joined| !is_joined_as(stated, joined))) {
            let in_use = current.get(network).filter(|_| container.is_running()).and_then(|joined| {
                let keeps_address = container.removes_itself() || aliases(stated).is_empty();
                if keeps_address { Some(assigned(joined)) } else { joined.ipam_config.clone() }
            });
            let target = stated.network_id.clone().filter(|id| !id.is_empty()).unwrap_or_else(|| network.clone());
            let endpoint = EndpointSettings { ipam_config: reserved(stated).cloned().or(in_use), ..stated.clone() };
            if is_on(container, network) { self.rejoin(container, target, stated, endpoint).boxed().await? } else { self.join(&container.id, &target, endpoint).await? }
        }
        Ok(())
    }

    pub(crate) async fn withdraw_aliases(&self, container: &str) -> Result<(), DockerError> {
        let container = self.rejoined(container).await?;
        let unnamed = aliased(&container).into_iter().filter(|_| container.is_running()).map(|(network, endpoint)| {
            let former = (self.project.namespace.key(Label::Endpoint), serde_json::to_string(&endpoint)?);
            let driver_opts = endpoint.driver_opts.into_iter().flatten().chain([former]).collect();
            Ok::<_, DockerError>((network, EndpointSettings { aliases: None, driver_opts: Some(driver_opts), ..endpoint }))
        });
        self.attach_aliases(&container, &unnamed.collect::<Result<_, _>>()?).await
    }

    pub(crate) async fn return_aliases(&self, container: &Container) -> Result<(), DockerError> {
        let withdrawn = endpoints(container).filter_map(|(network, endpoint)| {
            let former = self.project.namespace.value(endpoint.driver_opts.as_ref(), Label::Endpoint)?;
            Some(decode(&format!("former endpoint of container {}", container.name), former.as_bytes()).map(|former| (network.clone(), former)))
        });
        self.attach_aliases(container, &withdrawn.collect::<Result<_, _>>()?).await
    }
}

pub(crate) fn joined(container: &Container) -> impl Iterator<Item = (String, EndpointSettings)> {
    endpoints(container).map(|(network, endpoint)| {
        let EndpointSettings { ipam_config, links, mac_address, aliases, driver_opts, gw_priority, network_id, .. } = endpoint.clone();
        (network.clone(), EndpointSettings { ipam_config, links, mac_address, aliases, driver_opts, gw_priority, network_id, ..EndpointSettings::default() })
    })
}

pub(crate) fn aliased(container: &Container) -> BTreeMap<String, EndpointSettings> { joined(container).filter(|(_, endpoint)| !aliases(endpoint).is_empty()).collect() }

fn endpoints(container: &Container) -> impl Iterator<Item = (&String, &EndpointSettings)> { container.inspection.network_settings.iter().flat_map(|settings| settings.networks.iter().flatten()) }
fn is_on(container: &Container, network: &str) -> bool { endpoints(container).any(|(name, endpoint)| name == network || endpoint.network_id.as_deref() == Some(network)) }
fn aliases(endpoint: &EndpointSettings) -> BTreeSet<&String> { endpoint.aliases.iter().flatten().collect() }
fn reserved(endpoint: &EndpointSettings) -> Option<&EndpointIpamConfig> { endpoint.ipam_config.as_ref().filter(|addresses| **addresses != EndpointIpamConfig::default()) }

fn is_joined_as(stated: &EndpointSettings, current: &EndpointSettings) -> bool {
    let settings = |endpoint: &EndpointSettings| {
        let (links, options) = (endpoint.links.clone().unwrap_or_default(), endpoint.driver_opts.clone().unwrap_or_default());
        (links.into_iter().collect::<BTreeSet<_>>(), options, endpoint.gw_priority.unwrap_or_default())
    };
    let mac_address = |endpoint: &EndpointSettings| endpoint.mac_address.as_ref().filter(|address| !address.is_empty()).map(|address| address.to_ascii_lowercase());
    aliases(current) == aliases(stated)
        && settings(current) == settings(stated)
        && reserved(stated).is_none_or(|addresses| current.ipam_config.as_ref() == Some(addresses))
        && mac_address(stated).zip(mac_address(current)).is_none_or(|(stated, current)| stated == current)
}

fn assigned(endpoint: &EndpointSettings) -> EndpointIpamConfig {
    let (ipv4_address, ipv6_address) = (endpoint.ip_address.clone(), endpoint.global_ipv6_address.clone());
    EndpointIpamConfig { ipv4_address, ipv6_address, ..endpoint.ipam_config.clone().unwrap_or_default() }
}

// --- [CHANGES]

impl ProjectClient {
    pub(crate) async fn rejoined(&self, container: &str) -> Result<Container, DockerError> {
        let (namespace, current) = (&self.project.namespace, self.container(container).await?.ok_or_else(|| DockerError::missing(container))?);
        for Volume { name, labels, .. } in self.volumes(filters("label", vec![namespace.key(Label::Endpoint)])).await? {
            let Some(recorded) = namespace.value(Some(&labels), Label::Endpoint) else { continue };
            let Ok(Rejoining { container, network, endpoint }) = decode(&name, recorded.as_bytes()) else { continue };
            match self.container(&container).await? {
                Some(other) if other.id != current.id => continue,
                Some(own) if !is_on(&own, &network) => self.join(&own.id, &network, endpoint).await?,
                Some(_) | None => (),
            }
            self.remove_volume(&name).await?;
        }
        self.container(&current.id).await?.ok_or_else(|| DockerError::missing(current.name))
    }

    async fn rejoin(&self, container: &Container, target: String, stated: &EndpointSettings, endpoint: EndpointSettings) -> Result<(), DockerError> {
        let (docker, namespace, id, stated) = (self.clone(), &self.project.namespace, container.id.clone(), stated.clone());
        let rejoining = serde_json::to_string(&Rejoining { container: id.clone(), network: target.clone(), endpoint: stated.clone() })?;
        let owner = Project { owner: Owner::read(namespace, container.labels()), ..Project::helper(namespace.clone()) };
        let labels = Some(owner.labels().into_iter().chain(namespace.keyed([(Label::Endpoint, rejoining)])).collect());
        let record = VolumeCreateRequest { name: Some(format!("{}.{}", namespace.key(Label::Endpoint), Uuid::new_v4().simple())), labels, ..VolumeCreateRequest::default() };
        let changing = async move {
            let record = docker.api().create_volume(record).await?;
            let leaving = NetworkDisconnectRequest { container: id.clone(), force: None };
            docker.api().disconnect_network(&target, leaving).await.map_err(DockerError::operation("disconnect", &id))?;
            let docker = docker.unfenced();
            match docker.join(&id, &target, endpoint).await {
                Err(refused) if refused.status().is_some() => docker.join(&id, &target, stated).await?,
                joined => joined?,
            }
            docker.remove_volume(&record.name).await
        };
        self.finishing(Box::pin(changing)).await
    }

    async fn join(&self, container: &str, network: &str, endpoint: EndpointSettings) -> Result<(), DockerError> {
        let joining = NetworkConnectRequest { container: container.to_owned(), endpoint_config: Some(endpoint) };
        self.api().connect_network(network, joining).await.map_err(DockerError::operation("connect", container))
    }
}
