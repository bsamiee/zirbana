use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{
    ContainerSummary, EndpointIpamConfig, EndpointSettings, Network, NetworkConnectRequest, NetworkCreateRequest, NetworkCreateResponse, NetworkDisconnectRequest, NetworkInspect, VolumeCreateRequest,
};
use bollard::{errors::Error, query_parameters::ListNetworksOptions};
use futures::future::OptionFuture;
use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::client::{Docker, filters, warn};
use crate::containers::comparison::{Difference, agrees};
use crate::containers::{Container, specification::ContainerSpec};
use crate::errors::{DockerError, allow_missing, decode, reject_conflicts};
use crate::ownership::{Conflict, ConflictOwner, Label, Namespace, Owner, Project, SharedNetwork};

// --- [VALUES] --------------------------------------------------------------------------

pub const HOST_ALIAS: &str = "host.docker.internal";

// --- [TYPES] ---------------------------------------------------------------------------

impl SharedNetwork {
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

pub(crate) fn requested<'spec>(project: &Project, specs: impl IntoIterator<Item = &'spec ContainerSpec>) -> BTreeMap<String, NetworkCreateRequest> {
    const GATEWAY_MODES: [&str; 2] = ["com.docker.network.bridge.gateway_mode_ipv4", "com.docker.network.bridge.gateway_mode_ipv6"];
    let None = project.external_network else { return BTreeMap::new() };
    let joining = specs.into_iter().flat_map(|spec| spec.networks().map(move |(name, _)| (name, spec))).into_group_map().into_iter();
    let requests = joining.filter_map(|(name, members)| {
        let shared = members.iter().flat_map(|spec| &spec.shared).find(|shared| shared.name(&project.namespace) == *name);
        shared.is_none_or(|shared| shared.owner == project.name).then_some(())?;
        let owner = members.iter().map(|spec| spec.project.owner.as_ref()).all_equal_value().ok().flatten().cloned();
        let network = Project { owner, ..project.clone() }.network();
        let isolation = shared.into_iter().flat_map(|_| GATEWAY_MODES.map(|mode| (mode.to_owned(), "isolated".to_owned())));
        let options = network.options.into_iter().flatten().chain(isolation).collect();
        Some((name.clone(), NetworkCreateRequest { name: name.clone(), internal: shared.map(|_| true), options: Some(options), ..network }))
    });
    requests.collect()
}

pub(crate) fn conflict(namespace: &Namespace, request: &NetworkCreateRequest, held: &Network) -> Result<Option<ConflictOwner>, DockerError> {
    if let Some(owner) = namespace.conflict(request.labels.as_ref(), held.labels.as_ref(), ConflictOwner::Network(held.id.clone())) {
        return Ok(Some(owner));
    }
    let enable_ipv6 = request.enable_ipv6.filter(|_| namespace.value(held.labels.as_ref(), Label::Ipv4Only).is_none());
    let wanted = serde_json::to_value(NetworkCreateRequest { labels: None, enable_ipv6, ..request.clone() })?;
    let held = serde_json::to_value(held)?;
    let fields = wanted.as_object().into_iter().flatten();
    let differing = fields.filter(|(field, value)| held.get(field).is_some_and(|held| !agrees(value, held))).map(|(field, _)| field.clone()).collect();
    Ok(NEVec::try_from_vec(differing).map(ConflictOwner::NetworkSettings))
}

pub(crate) fn members<'listed>(listed: &'listed [ContainerSummary], id: &str, name: &str) -> impl Iterator<Item = (String, &'listed ContainerSummary)> {
    let joins = move |held: &&ContainerSummary| {
        let mut joined = held.network_settings.iter().flat_map(|settings| settings.networks.iter().flatten());
        joined.any(|(stated, endpoint)| [id, name].contains(&endpoint.network_id.as_deref().filter(|known| !known.is_empty()).unwrap_or(stated)))
    };
    listed.iter().filter(joins).filter_map(|held| Some((held.id.clone()?, held)))
}

// --- [LIFECYCLE]

impl Docker {
    pub async fn network(&self, name: &str) -> Result<Option<NetworkInspect>, DockerError> { allow_missing(self.api().inspect_network(name, None).await) }

    pub async fn ensure_network(&self, namespace: &Namespace, request: NetworkCreateRequest) -> Result<String, DockerError> {
        match self.standing_network(namespace, &request).await? {
            Some(id) => Ok(id),
            None => self.create_network(namespace, request).await,
        }
    }

    async fn create_network(&self, namespace: &Namespace, request: NetworkCreateRequest) -> Result<String, DockerError> {
        let name = &request.name;
        let created = match self.api().create_network(request.clone()).await {
            Err(Error::DockerResponseServerError { message, .. }) if message.contains("Cannot read IPv6 setup for bridge") => {
                tracing::warn!(network = name, "the kernel of this host has no IPv6, so the network has IPv4 addresses alone");
                let labels = request.labels.iter().flatten().map(|(label, value)| (label.clone(), value.clone())).chain(namespace.keyed([(Label::Ipv4Only, "true")]));
                self.api().create_network(NetworkCreateRequest { enable_ipv6: Some(false), labels: Some(labels.collect()), ..request.clone() }).await
            }
            created => created,
        };
        match created {
            Ok(NetworkCreateResponse { id, warning }) => {
                warn(name, [warning]);
                Ok(id)
            }
            Err(refused) => self.standing_network(namespace, &request).await?.ok_or_else(|| refused.into()),
        }
    }

    async fn standing_network(&self, namespace: &Namespace, request: &NetworkCreateRequest) -> Result<Option<String>, DockerError> {
        let name = &request.name;
        let named = self.api().list_networks(Some(ListNetworksOptions { filters: Some(filters("name", vec![name.clone()])) })).await?;
        let Some(held) = named.into_iter().find(|held| held.name.as_ref() == Some(name)) else { return Ok(None) };
        let owner = conflict(namespace, request, &held)?;
        owner.map_or(Ok(()), |owner| Err(Conflict { name: name.clone(), owner }))?;
        held.id.map(Some).ok_or_else(|| DockerError::missing(name))
    }

    pub async fn remove_network(&self, name: &str, id: &str) -> Result<(), DockerError> {
        let listed = self.containers(filters("network", [name, id].map(str::to_owned).into())).await?;
        let attached = members(&listed, id, name).map(|(member, _)| Conflict { name: name.to_owned(), owner: ConflictOwner::ForeignEndpoint(member) });
        reject_conflicts(attached.collect())?;
        allow_missing(self.api().remove_network(id).await).map(drop)
    }
}

// --- [ENDPOINTS]

fn endpoints(container: &Container) -> impl Iterator<Item = (&String, &EndpointSettings)> { container.inspection.network_settings.iter().flat_map(|settings| settings.networks.iter().flatten()) }

impl Container {
    pub fn addresses<'container>(&'container self, network: &str) -> impl Iterator<Item = IpAddr> + use<'container> {
        let attached = self.inspection.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(network));
        attached.into_iter().flat_map(|endpoint| endpoint.ip_address.iter().chain(&endpoint.global_ipv6_address)).filter_map(|address| address.parse().ok())
    }

    pub fn subnets(&self) -> impl Iterator<Item = IpNet> {
        let assigned = endpoints(self).flat_map(|(_, endpoint)| [(&endpoint.ip_address, endpoint.ip_prefix_len), (&endpoint.global_ipv6_address, endpoint.global_ipv6_prefix_len)]);
        assigned.filter_map(|(address, length)| IpNet::new(address.as_deref()?.parse().ok()?, length?.try_into().ok()?).ok()).map(|subnet| subnet.trunc())
    }

    fn sole_network(&self, namespace: &Namespace) -> Option<(String, EndpointSettings)> { decode("network of a container", namespace.value(self.labels(), Label::Network)?.as_bytes()).ok() }

    pub(crate) fn gateways(&self) -> impl Iterator<Item = IpAddr> {
        endpoints(self).flat_map(|(_, endpoint)| endpoint.gateway.iter().chain(&endpoint.ipv6_gateway)).filter_map(|address| address.parse().ok())
    }
}

pub(crate) fn joined(container: &Container) -> impl Iterator<Item = (String, EndpointSettings)> {
    endpoints(container).map(|(network, endpoint)| {
        let EndpointSettings { ipam_config, links, mac_address, aliases, driver_opts, gw_priority, network_id, .. } = endpoint.clone();
        (network.clone(), EndpointSettings { ipam_config, links, mac_address, aliases, driver_opts, gw_priority, network_id, ..EndpointSettings::default() })
    })
}

pub(crate) fn aliased(container: &Container) -> BTreeMap<String, EndpointSettings> { joined(container).filter(|(_, endpoint)| !aliases(endpoint).is_empty()).collect() }

fn is_on(container: &Container, network: &str) -> bool { endpoints(container).any(|(name, endpoint)| name == network || endpoint.network_id.as_deref() == Some(network)) }

fn named(namespace: &Namespace, endpoint: &EndpointSettings) -> EndpointSettings {
    let former = namespace.value(endpoint.driver_opts.as_ref(), Label::Endpoint).and_then(|former| decode("former endpoint", former.as_bytes()).ok());
    former.unwrap_or_else(|| endpoint.clone())
}

fn is_labelled(namespace: &Namespace, container: &Container, target: Option<&EndpointSettings>) -> bool {
    let sole = container.sole_network(namespace).zip(endpoints(container).exactly_one().ok());
    sole.is_some_and(|((network, stated), (name, current))| network == *name && target.into_iter().chain([current]).any(|endpoint| is_joined_as(&stated, &named(namespace, endpoint))))
}

fn aliases(endpoint: &EndpointSettings) -> BTreeSet<&String> { endpoint.aliases.iter().flatten().collect() }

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

fn reserved(endpoint: &EndpointSettings) -> Option<&EndpointIpamConfig> { endpoint.ipam_config.as_ref().filter(|addresses| **addresses != EndpointIpamConfig::default()) }

fn assigned(endpoint: &EndpointSettings) -> EndpointIpamConfig {
    let (ipv4_address, ipv6_address) = (endpoint.ip_address.clone(), endpoint.global_ipv6_address.clone());
    EndpointIpamConfig { ipv4_address, ipv6_address, ..endpoint.ipam_config.clone().unwrap_or_default() }
}

impl Docker {
    pub async fn set_aliases(&self, namespace: &Namespace, container: &str, network: &str, aliases: &BTreeSet<String>) -> Result<(), DockerError> {
        let container = self.rejoined(namespace, container).await?.ok_or_else(|| DockerError::missing(container))?;
        let endpoint = joined(&container).find_map(|(name, endpoint)| (name == network).then_some(endpoint)).unwrap_or_default();
        let named = EndpointSettings { aliases: Some(aliases.iter().cloned().collect()), ..endpoint };
        self.attach_aliases(namespace, &container, &BTreeMap::from([(network.to_owned(), named)])).await
    }

    pub(crate) async fn change_networks(&self, namespace: &Namespace, id: &str, Membership { joins, leaves }: &Membership) -> Result<(), DockerError> {
        let container = self.rejoined(namespace, id).await?.ok_or_else(|| DockerError::missing(id))?;
        self.attach_aliases(namespace, &container, joins).await?;
        for network in leaves {
            allow_missing(self.api().disconnect_network(network, NetworkDisconnectRequest { container: id.to_owned(), force: None }).await)?;
        }
        Ok(())
    }

    pub(crate) async fn attach_aliases(&self, namespace: &Namespace, container: &Container, networks: &BTreeMap<String, EndpointSettings>) -> Result<(), DockerError> {
        let current = endpoints(container).collect::<BTreeMap<_, _>>();
        for (network, stated) in networks {
            let joined = current.get(network).copied();
            if joined.is_some_and(|joined| is_joined_as(stated, joined)) {
                continue;
            }
            let keeps_address = container.removes_itself() || aliases(stated).is_empty();
            let in_use = joined.filter(|_| container.is_running()).and_then(|joined| if keeps_address { Some(assigned(joined)) } else { joined.ipam_config.clone() });
            Box::pin(self.rejoin(namespace, container, network, stated, reserved(stated).cloned().or(in_use))).await?;
        }
        Ok(())
    }

    pub(crate) async fn withdraw_aliases(&self, namespace: &Namespace, container: &str) -> Result<(), DockerError> {
        let Some(container) = self.rejoined(namespace, container).await?.filter(Container::is_running) else { return Ok(()) };
        let unnamed = aliased(&container).into_iter().map(|(network, endpoint)| {
            let former = (namespace.key(Label::Endpoint), serde_json::to_string(&endpoint)?);
            let driver_opts = endpoint.driver_opts.into_iter().flatten().chain([former]).collect();
            Ok::<_, DockerError>((network, EndpointSettings { aliases: None, driver_opts: Some(driver_opts), ..endpoint }))
        });
        self.attach_aliases(namespace, &container, &unnamed.collect::<Result<_, _>>()?).await
    }

    pub(crate) async fn return_aliases(&self, namespace: &Namespace, container: &Container) -> Result<(), DockerError> {
        let withdrawn = endpoints(container).filter_map(|(network, endpoint)| Some((network, namespace.value(endpoint.driver_opts.as_ref(), Label::Endpoint)?)));
        for (network, former) in withdrawn {
            let former = decode::<EndpointSettings>(&format!("former endpoint of container {}", container.name), former.as_bytes())?;
            Box::pin(self.rejoin(namespace, container, network, &former, former.ipam_config.clone())).await?;
        }
        Ok(())
    }

    #[cfg(feature = "ssh")]
    pub(crate) async fn release_addresses(&self, namespace: &Namespace, container: &Container, former: &BTreeMap<String, EndpointSettings>) -> Result<(), DockerError> {
        for (network, stated) in former.iter().filter(|_| !container.is_running()) {
            let unnamed = EndpointSettings { aliases: None, ..stated.clone() };
            Box::pin(self.rejoin(namespace, container, network, &unnamed, stated.ipam_config.clone())).await?;
        }
        Ok(())
    }
}

// --- [CHANGES]

impl Docker {
    async fn rejoin(&self, namespace: &Namespace, container: &Container, network: &str, stated: &EndpointSettings, addresses: Option<EndpointIpamConfig>) -> Result<(), DockerError> {
        let (id, target) = (container.id.clone(), stated.network_id.clone().filter(|id| !id.is_empty()).unwrap_or_else(|| network.to_owned()));
        let endpoint = EndpointSettings { ipam_config: addresses, ..stated.clone() };
        if !is_on(container, network) {
            return self.join(&id, &target, endpoint).await;
        }
        let is_recorded = is_labelled(namespace, container, Some(stated));
        let record = (!is_recorded).then(|| recorded(namespace, container, &Rejoining { container: id.clone(), network: target.clone(), endpoint: stated.clone() })).transpose()?;
        let (docker, stated) = (self.clone(), stated.clone());
        let changing = async move {
            let record = OptionFuture::from(record.map(|record| docker.api().create_volume(record))).await.transpose()?;
            let leaving = NetworkDisconnectRequest { container: id.clone(), force: None };
            docker.api().disconnect_network(&target, leaving).await.map_err(DockerError::operation("disconnect", &id))?;
            let docker = docker.unfenced();
            match docker.join(&id, &target, endpoint).await {
                Err(refused) if refused.status().is_some() => docker.join(&id, &target, stated).await?,
                joined => joined?,
            }
            OptionFuture::from(record.map(async |record| docker.remove_volume(&record.name).await)).await.unwrap_or(Ok(()))
        };
        self.finishing(Box::pin(changing)).await
    }

    async fn join(&self, container: &str, network: &str, endpoint: EndpointSettings) -> Result<(), DockerError> {
        let joining = NetworkConnectRequest { container: container.to_owned(), endpoint_config: Some(endpoint) };
        self.api().connect_network(network, joining).await.map_err(DockerError::operation("connect", container))
    }

    pub(crate) async fn rejoined(&self, namespace: &Namespace, container: &str) -> Result<Option<Container>, DockerError> {
        let Some(current) = self.container(container).await? else { return Ok(None) };
        if is_labelled(namespace, &current, None) {
            return Ok(Some(current));
        }
        let records = self.volumes(filters("label", vec![namespace.key(Label::Endpoint)])).await?;
        let begun = records.iter().filter_map(|record| {
            let recorded = namespace.value(Some(&record.labels), Label::Endpoint)?;
            Some((record.name.as_str(), decode::<Rejoining>(&record.name, recorded.as_bytes()).ok()?))
        });
        let (own, others): (Vec<_>, Vec<_>) = begun.partition(|(_, rejoining)| rejoining.container == current.id);
        for (record, Rejoining { container, .. }) in others {
            let is_gone = self.container(&container).await?.is_none();
            OptionFuture::from(is_gone.then(|| self.remove_volume(record))).await.unwrap_or(Ok(()))?;
        }
        match (own.as_slice(), current.sole_network(namespace).filter(|_| endpoints(&current).next().is_none())) {
            ([], None) => return Ok(Some(current)),
            ([], Some((network, endpoint))) => self.join(&current.id, &network, endpoint).await?,
            ([_, ..], _) => (),
        }
        for (record, Rejoining { container, network, endpoint }) in own {
            let has_left = !is_on(&current, &network);
            OptionFuture::from(has_left.then(|| self.join(&container, &network, endpoint))).await.unwrap_or(Ok(()))?;
            self.remove_volume(record).await?;
        }
        self.container(&current.id).await
    }
}

fn recorded(namespace: &Namespace, container: &Container, rejoining: &Rejoining) -> Result<VolumeCreateRequest, DockerError> {
    let [home, session, engine] = namespace.owner(container.labels()).map(|value| value.map(str::to_owned));
    let owner = home.zip(session).zip(engine).map(|((home, session), engine)| Owner { home, session, engine });
    let project = Project { owner, ..Project::helper(namespace.clone()) };
    let labels = project.labels().into_iter().chain(namespace.keyed([(Label::Endpoint, serde_json::to_string(rejoining)?)])).collect();
    let name = format!("{}.{}", namespace.key(Label::Endpoint), Uuid::new_v4().simple());
    Ok(VolumeCreateRequest { name: Some(name), labels: Some(labels), ..VolumeCreateRequest::default() })
}
