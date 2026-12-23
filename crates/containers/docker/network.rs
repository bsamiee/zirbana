use core::iter;
use core::net::{IpAddr, Ipv6Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{
    ConfigReference, ContainerInspectResponse, EndpointIpamConfig, EndpointSettings, Ipam, IpamConfig, Network, NetworkCreateRequest, NetworkCreateResponse, NetworkInspect, PortMap,
    PortSummaryTypeEnum,
};
use bollard::query_parameters::ListContainersOptions;
use futures::{StreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use validated::Validated;

use crate::container::{HOST_ALIAS, Wanted};
use crate::endpoint::Docker;
use crate::errors::{DockerError, Held, Holder};
use crate::project::{Label, Project, belongs, labelled, network, owns_scope};
use crate::rollout::{filters, gone, identified, warned};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum Drift {
    Driver,
    Scope,
    Internal,
    ConfigSource,
    Ingress,
    Attachable,
    Ipv4,
    Ipv6,
    IpamDriver,
    IpamRanges,
    IpamOptions,
    DriverOptions,
    InterContainerCommunication,
    Ipv4GatewayMode,
    Ipv6GatewayMode,
    Labels,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn desired<'row>(project: &Project, rows: impl IntoIterator<Item = &'row Wanted>) -> BTreeMap<String, NetworkCreateRequest> {
    let primary = network(project);
    let joining = rows.into_iter().flat_map(|row| row.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flat_map(HashMap::keys)).map(move |name| (name.as_str(), row)));
    let groups = joining.into_group_map();
    groups
        .into_iter()
        .map(|(name, members)| {
            let shared = |key| members.iter().map(|row| labelled(row.body.labels.as_ref(), key)).all_equal_value().ok().flatten().map(|value| (key.to_string(), value.to_owned()));
            let owner = (Label::Project.to_string(), project.to_string());
            let scoped = [Label::Session, Label::Engine, Label::Home].map(shared);
            let scoped = scoped.iter().all(Option::is_some).then_some(scoped);
            let labels = iter::once(owner).chain(scoped.into_iter().flatten().flatten()).collect();
            let ipv6_host = members
                .iter()
                .flat_map(|row| row.body.host_config.iter().flat_map(|host| host.extra_hosts.iter().flatten()))
                .filter_map(|entry| entry.split_once(':'))
                .any(|(host, address)| host == HOST_ALIAS && address.parse::<Ipv6Addr>().is_ok());
            (
                name.to_owned(),
                NetworkCreateRequest { name: name.to_owned(), driver: primary.driver.clone(), enable_ipv6: ipv6_host.then_some(true), labels: Some(labels), ..NetworkCreateRequest::default() },
            )
        })
        .collect()
}

fn accepts_labels(wanted: Option<&HashMap<String, String>>, observed: Option<&HashMap<String, String>>) -> bool {
    let scope = [Label::Session, Label::Home, Label::Engine];
    let shared = labelled(wanted, Label::Project).is_some() && scope.iter().all(|&key| labelled(observed, key).is_none());
    wanted.into_iter().flatten().all(|(key, value)| {
        (shared && scope.iter().any(|label| key == label.key())) || observed.and_then(|labels| labels.get(key)) == Some(value)
    })
}

fn canonical_ip(text: &str) -> Option<IpAddr> { text.parse::<IpAddr>().ok().map(|ip| ip.to_canonical()) }

fn agrees<T: PartialEq>(expected: Option<&String>, actual: Option<&String>, parse: impl Fn(&str) -> Option<T>) -> bool {
    expected.is_none_or(|expected| actual.is_some_and(|actual| actual == expected || parse(actual).zip(parse(expected)).is_some_and(|(actual, expected)| actual == expected)))
}

pub(crate) fn incompatible(wanted: &NetworkCreateRequest, observed: &Network) -> Vec<Drift> {
    use Drift::{
        Attachable, ConfigSource, Driver, DriverOptions, Ingress, InterContainerCommunication, Internal, IpamDriver, IpamOptions, IpamRanges, Ipv4, Ipv4GatewayMode, Ipv6, Ipv6GatewayMode, Labels,
        Scope,
    };

    fn driver(ipam: Option<&Ipam>) -> &str { ipam.and_then(|ipam| ipam.driver.as_deref()).filter(|driver| !driver.is_empty()).unwrap_or("default") }

    fn config_from(from: Option<&ConfigReference>) -> Option<&str> { from.and_then(|from| from.network.as_deref()).filter(|name| !name.is_empty()) }
    let bridge_option = |option: &str| observed.options.as_ref().and_then(|options| options.get(option)).map(String::as_str);
    let ipv4_mode = bridge_option("com.docker.network.bridge.gateway_mode_ipv4");
    let ipv6_mode = bridge_option("com.docker.network.bridge.gateway_mode_ipv6");
    let expected_options = wanted.options.as_ref();
    let mentioned = |option: &str| expected_options.is_some_and(|options| options.contains_key(option));
    let requested_ipam = wanted.ipam.as_ref();
    let live_ipam = observed.ipam.as_ref();
    let prefix = |text: &str| text.parse::<IpNet>().ok().map(|net| net.trunc());
    let range = |declared: &IpamConfig, held: &IpamConfig| {
        agrees(declared.subnet.as_ref(), held.subnet.as_ref(), prefix)
            && agrees(declared.ip_range.as_ref(), held.ip_range.as_ref(), prefix)
            && agrees(declared.gateway.as_ref(), held.gateway.as_ref(), canonical_ip)
            && declared.auxiliary_addresses.iter().flatten().all(|(name, address)| agrees(Some(address), held.auxiliary_addresses.as_ref().and_then(|addresses| addresses.get(name)), canonical_ip))
    };
    let requested_ipam_options = requested_ipam.and_then(|ipam| ipam.options.as_ref());
    let live_ipam_options = live_ipam.and_then(|ipam| ipam.options.as_ref());
    [
        (wanted.driver.as_ref().is_some_and(|desired| observed.driver.as_ref() != Some(desired)), Driver),
        (observed.scope.as_deref().is_some_and(|scope| scope != wanted.scope.as_deref().unwrap_or("local")), Scope),
        (wanted.internal.unwrap_or_default() != observed.internal.unwrap_or_default(), Internal),
        (wanted.config_only.unwrap_or_default() != observed.config_only.unwrap_or_default() || config_from(wanted.config_from.as_ref()) != config_from(observed.config_from.as_ref()), ConfigSource),
        (wanted.ingress.unwrap_or_default() != observed.ingress.unwrap_or_default(), Ingress),
        (wanted.attachable.is_some_and(|wanted| wanted != observed.attachable.unwrap_or(false)), Attachable),
        (observed.enable_ipv4.is_some_and(|enabled| enabled != wanted.enable_ipv4.unwrap_or(true)), Ipv4),
        (wanted.enable_ipv6.is_some_and(|wanted| wanted != observed.enable_ipv6.unwrap_or(false)), Ipv6),
        (driver(requested_ipam) != driver(live_ipam), IpamDriver),
        (
            requested_ipam
                .and_then(|ipam| ipam.config.as_ref())
                .filter(|asked| !asked.is_empty())
                .is_some_and(|asked| live_ipam.and_then(|ipam| ipam.config.as_ref()).is_none_or(|held| asked.iter().any(|requested| !held.iter().any(|held| range(requested, held))))),
            IpamRanges,
        ),
        (requested_ipam_options.into_iter().flatten().any(|(key, value)| live_ipam_options.and_then(|options| options.get(key)) != Some(value)), IpamOptions),
        (!accepts_labels(wanted.labels.as_ref(), observed.labels.as_ref()), Labels),
        (expected_options.into_iter().flatten().any(|(key, value)| observed.options.as_ref().and_then(|options| options.get(key)) != Some(value)), DriverOptions),
        (!mentioned("com.docker.network.bridge.enable_icc") && bridge_option("com.docker.network.bridge.enable_icc") == Some("false"), InterContainerCommunication),
        (!mentioned("com.docker.network.bridge.gateway_mode_ipv4") && ipv4_mode.is_some_and(|mode| matches!(mode, "routed" | "isolated")), Ipv4GatewayMode),
        (!mentioned("com.docker.network.bridge.gateway_mode_ipv6") && wanted.enable_ipv6 == Some(true) && ipv6_mode == Some("isolated"), Ipv6GatewayMode),
    ]
    .into_iter()
    .filter_map(|(different, field)| different.then_some(field))
    .collect()
}

pub(crate) fn connected<'id>(wanted: &Wanted, held: &ContainerInspectResponse, network_id: impl Fn(&str) -> Option<&'id str>) -> bool {
    fn configured_addresses(config: Option<&EndpointIpamConfig>) -> (Option<&String>, Option<&String>) {
        let Some(config) = config else { return (None, None) };
        (config.ipv4_address.as_ref().filter(|ip| !ip.is_empty()), config.ipv6_address.as_ref().filter(|ip| !ip.is_empty()))
    }
    let configured = wanted.body.networking_config.as_ref().and_then(|config| config.endpoints_config.as_ref());
    let attached = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
    let running = held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true));
    let stable = |desired: &EndpointSettings, observed: &EndpointSettings| {
        let (desired_aliases, observed_aliases) = (desired.aliases.as_deref().unwrap_or_default(), observed.aliases.as_deref().unwrap_or_default());
        let address = |expected: Option<&String>, assigned: Option<&String>, configured_ip: Option<&String>| agrees(expected, if running { assigned } else { configured_ip }, canonical_ip);
        let (wanted_ipam, held_ipam) = (desired.ipam_config.as_ref(), observed.ipam_config.as_ref());
        let (wanted_v4, wanted_v6) = configured_addresses(wanted_ipam);
        let (held_v4, held_v6) = configured_addresses(held_ipam);
        let link_local = |config: Option<&EndpointIpamConfig>| {
            config
                .into_iter()
                .flat_map(|config| config.link_local_ips.iter().flatten())
                .filter(|ip| !ip.is_empty())
                .map(|ip| canonical_ip(ip).map_or_else(|| ip.clone(), |ip| ip.to_string()))
                .collect::<BTreeSet<_>>()
        };
        let ipam = wanted_v4.is_some() == held_v4.is_some()
            && wanted_v6.is_some() == held_v6.is_some()
            && address(wanted_v4, observed.ip_address.as_ref(), held_v4)
            && address(wanted_v6, observed.global_ipv6_address.as_ref(), held_v6)
            && link_local(wanted_ipam) == link_local(held_ipam);
        desired_aliases.iter().collect::<BTreeSet<_>>() == observed_aliases.iter().collect::<BTreeSet<_>>()
            && desired.gw_priority.unwrap_or_default() == observed.gw_priority.unwrap_or_default()
            && desired.links.iter().flatten().collect::<BTreeSet<_>>() == observed.links.iter().flatten().collect::<BTreeSet<_>>()
            && desired.driver_opts.iter().flatten().all(|(option, value)| observed.driver_opts.as_ref().and_then(|options| options.get(option)) == Some(value))
            && desired.mac_address.as_deref().filter(|mac| !mac.is_empty()).is_none_or(|mac| observed.mac_address.as_deref().is_some_and(|actual| actual.eq_ignore_ascii_case(mac)))
            && ipam
    };
    match (configured, attached) {
        (Some(expected), Some(observed)) =>
            expected.len() == observed.len()
                && expected.iter().all(|(name, endpoint)| {
                    observed.get(name).is_some_and(|current| {
                        let actual_id = current.network_id.as_deref().filter(|id| !id.is_empty());
                        let same_network = match (network_id(name), actual_id) {
                            (Some(wanted_id), Some(actual)) => wanted_id == actual,
                            (Some(_), None) => !running,
                            (None, _) => false,
                        };
                        same_network && stable(endpoint, current)
                    })
                }),
        (Some(expected), None) => expected.is_empty() || !running,
        (None, Some(observed)) => observed.is_empty(),
        (None, None) => true,
    }
}

pub fn bindings(ports: Option<&PortMap>) -> impl Iterator<Item = (&str, Option<IpAddr>, Option<NonZero<u16>>)> {
    ports.into_iter().flatten().flat_map(|(target, bindings)| {
        bindings.iter().flatten().map(move |binding| {
            let address = binding.host_ip.as_deref().and_then(|address| address.parse::<IpAddr>().ok()).map(|address| address.to_canonical()).filter(|address| !address.is_unspecified());
            (target.as_str(), address, binding.host_port.as_deref().and_then(|port| port.parse().ok()))
        })
    })
}

pub(crate) fn fixed_ports(ports: Option<&PortMap>) -> impl Iterator<Item = (PortSummaryTypeEnum, NonZero<u16>, Option<IpAddr>)> {
    bindings(ports).filter_map(|(target, address, fixed)| {
        let protocol = target.rsplit_once('/').map_or(Ok(PortSummaryTypeEnum::TCP), |(_, protocol)| protocol.parse()).ok()?;
        Some((protocol, fixed?, address))
    })
}

pub(crate) fn conflicting_ports(left: Option<&PortMap>, right: Option<&PortMap>) -> bool {
    fixed_ports(left).any(|(left_protocol, left_port, left_host)| {
        fixed_ports(right)
            .any(|(right_protocol, right_port, right_host)| left_protocol == right_protocol && left_port == right_port && left_host.zip(right_host).is_none_or(|(ports, conflicts)| ports == conflicts))
    })
}

pub(crate) async fn members(docker: &Docker, networks: &[Network], project: &Project, bound: NonZero<usize>) -> Validated<BTreeMap<String, BTreeSet<String>>, DockerError> {
    stream::iter(networks.iter().filter(|held| belongs(held.labels.as_ref(), project)))
        .map(async |network| {
            let id = network.id.as_deref().filter(|id| !id.is_empty()).ok_or_else(|| DockerError::Unanswered { subject: network.name.clone().unwrap_or_else(|| project.to_string()) })?;
            Ok(attached(docker, id).await?.map(|members| (id.to_owned(), members)))
        })
        .buffer_unordered(bound.get())
        .filter_map(async |answer| answer.transpose())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect()
}

impl Docker {
    pub async fn ensure_network(&self, request: NetworkCreateRequest) -> Result<String, DockerError> {
        let name = &request.name;
        let checked = |observed: NetworkInspect| {
            let id = observed.id.clone().filter(|id| !id.is_empty()).ok_or_else(|| DockerError::Unanswered { subject: name.clone() })?;
            let labels = request.labels.as_ref();
            let owned = accepts_labels(labels, observed.labels.as_ref())
                && (labelled(labels, Label::Project).is_none() || owns_scope(labels, observed.labels.as_ref()))
                && observed.name.as_deref().is_none_or(|actual| actual == name.as_str());
            owned.then_some(()).ok_or_else(|| DockerError::Held(nev![Held { name: name.clone(), holder: Holder::Network(Some(id.clone())) }]))?;
            let fields = incompatible(
                &request,
                &Network {
                    id: observed.id,
                    name: observed.name,
                    driver: observed.driver,
                    scope: observed.scope,
                    enable_ipv4: observed.enable_ipv4,
                    enable_ipv6: observed.enable_ipv6,
                    ipam: observed.ipam,
                    internal: observed.internal,
                    attachable: observed.attachable,
                    ingress: observed.ingress,
                    config_from: observed.config_from,
                    config_only: observed.config_only,
                    options: observed.options,
                    labels: observed.labels,
                    ..Network::default()
                },
            );
            NEVec::try_from_vec(fields).map_or(Ok(id), |fields| Err(DockerError::Held(nev![Held { name: name.clone(), holder: Holder::Bridge(fields) }])))
        };
        match gone(self.inspect_network(name, None).await)? {
            Some(observed) => checked(observed),
            None => {
                let response = self.create_network(request.clone()).await;
                match response {
                    Ok(NetworkCreateResponse { id, warning }) => {
                        warned(name, [warning]);
                        (!id.is_empty()).then_some(()).ok_or_else(|| DockerError::Unanswered { subject: name.clone() })?;
                        checked(self.inspect_network(&id, None).await?)
                    }
                    Err(source) => match gone(self.inspect_network(name, None).await) {
                        Ok(Some(observed)) => checked(observed),
                        _ => Err(source.into()),
                    },
                }
            }
        }
    }
}

pub(crate) async fn remove(docker: &Docker, name: &str, id: &str) -> Result<(), DockerError> {
    let Some(endpoints) = attached(docker, id).await? else { return Ok(()) };
    let attached = endpoints.into_iter().map(|container| Held { name: name.to_owned(), holder: Holder::Endpoint(container) }).collect();
    NEVec::try_from_vec(attached).map_or(Ok(()), |held| Err(DockerError::Held(held)))?;
    gone(docker.remove_network(id).await).map(drop)
}

pub(crate) async fn attached(docker: &Docker, id: &str) -> Result<Option<BTreeSet<String>>, DockerError> {
    let Some(network) = gone(docker.inspect_network(id, None).await)? else { return Ok(None) };
    let network_id = network.id.filter(|network_id| !network_id.is_empty()).ok_or_else(|| DockerError::Unanswered { subject: id.to_owned() })?;
    let listed = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(filters("network", vec![network_id])), ..ListContainersOptions::default() })).await?;
    let observed = listed.iter().map(|held| identified(held).map(str::to_owned));
    let endpoints = network.containers.into_iter().flat_map(HashMap::into_keys).map(Ok);
    observed.chain(endpoints).collect::<Result<_, _>>().map(Some)
}

pub async fn retire(docker: &Docker, project: &Project, address: &str) -> Result<(), DockerError> {
    match gone(docker.inspect_network(address, None).await)? {
        None => Ok(()),
        Some(NetworkInspect { id: Some(id), labels, name, .. }) if belongs(labels.as_ref(), project) && !id.is_empty() && id == address && labelled(labels.as_ref(), Label::Session).is_none() => {
            remove(docker, name.as_deref().unwrap_or(address), address).await?;
            gone(docker.inspect_network(address, None).await)?.is_none().then_some(()).ok_or(DockerError::Present { subject: id })
        }
        Some(NetworkInspect { id, .. }) => Err(DockerError::Held(nev![Held { name: address.to_owned(), holder: Holder::Network(id) }])),
    }
}
