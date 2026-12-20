use core::iter;
use core::net::{IpAddr, Ipv6Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, EndpointSettings, Network, NetworkCreateRequest, NetworkInspect, PortMap, PortSummaryTypeEnum};
use bollard::query_parameters::ListContainersOptions;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use validated::Validated;

use crate::container::{HOST_ALIAS, Wanted};
use crate::rollout::{filters, gone, identified};
use crate::endpoint::Docker;
use crate::project::{Label, Project, belongs, labelled, network};
use crate::error::{DockerError, Held, Holder};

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

pub(crate) fn incompatible(wanted: &NetworkCreateRequest, observed: &Network) -> Vec<&'static str> {
    let bridge_option = |option: &str| observed.options.as_ref().and_then(|options| options.get(option)).map(String::as_str);
    let ipv4_mode = bridge_option("com.docker.network.bridge.gateway_mode_ipv4");
    let ipv6_mode = bridge_option("com.docker.network.bridge.gateway_mode_ipv6");
    [
        (observed.driver.as_ref().zip(wanted.driver.as_ref()).is_some_and(|(actual, desired)| actual != desired), "driver"),
        (observed.scope.as_deref().is_some_and(|scope| scope != "local"), "scope"),
        (observed.internal == Some(true), "internal-only access"),
        (observed.config_only == Some(true) || observed.config_from.as_ref().is_some_and(|from| from.network.as_ref().is_some_and(|name| !name.is_empty())), "config-only bridge"),
        (observed.ingress == Some(true), "Swarm ingress"),
        (observed.enable_ipv4 == Some(false), "IPv4 disabled"),
        (wanted.enable_ipv6 == Some(true) && observed.enable_ipv6 == Some(false), "IPv6 disabled"),
        (observed.ipam.as_ref().and_then(|ipam| ipam.driver.as_deref()).is_some_and(|driver| !matches!(driver, "" | "default")), "IPAM driver"),
        (bridge_option("com.docker.network.bridge.enable_icc") == Some("false"), "inter-container communication disabled"),
        (ipv4_mode.is_some_and(|mode| matches!(mode, "routed" | "isolated")), "IPv4 gateway mode"),
        (wanted.enable_ipv6 == Some(true) && ipv6_mode == Some("isolated"), "IPv6 gateway mode"),
    ]
    .into_iter()
    .filter_map(|(different, field)| different.then_some(field))
    .collect()
}

pub(crate) fn connected<'id>(wanted: &Wanted, held: &ContainerInspectResponse, network_id: impl Fn(&str) -> Option<&'id str>) -> bool {
    let configured = wanted.body.networking_config.as_ref().and_then(|config| config.endpoints_config.as_ref());
    let attached = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
    let stable = |desired: &EndpointSettings, observed: &EndpointSettings| {
        let (desired_aliases, observed_aliases) = (desired.aliases.as_deref().unwrap_or_default(), observed.aliases.as_deref().unwrap_or_default());
        desired_aliases.len() == observed_aliases.len()
            && desired_aliases.iter().all(|name| observed_aliases.contains(name))
            && desired.gw_priority.is_none_or(|priority| observed.gw_priority == Some(priority))
    };
    let running = held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true));
    match (configured, attached) {
        (Some(expected), Some(observed)) =>
            expected.len() == observed.len()
                && expected.iter().all(|(name, endpoint)| {
                    observed.get(name).is_some_and(|current| {
                        let actual_id = current.network_id.as_deref().filter(|id| !id.is_empty());
                        let same_network = match (network_id(name), actual_id) {
                            (Some(wanted_id), Some(actual)) => wanted_id == actual,
                            (Some(_), None) => !running,
                            (None, Some(_)) => false,
                            (None, None) => false,
                        };
                        same_network && stable(endpoint, current)
                    })
                }),
        (Some(expected), None) => expected.is_empty() || !running,
        (None, Some(observed)) => observed.is_empty(),
        (None, None) => true,
    }
}

pub(crate) fn fixed_ports(bindings: Option<&PortMap>) -> impl Iterator<Item = (PortSummaryTypeEnum, NonZero<u16>, Option<IpAddr>)> {
    bindings
        .into_iter()
        .flatten()
        .filter_map(|(port, bindings)| {
            let protocol = port.rsplit_once('/').map_or(Ok(PortSummaryTypeEnum::TCP), |(_, protocol)| protocol.parse()).ok()?;
            Some((protocol, bindings.iter().flatten()))
        })
        .flat_map(|(protocol, bindings)| {
            bindings.filter_map(move |bound| {
                let host = bound.host_ip.as_deref().and_then(|address| address.parse::<IpAddr>().ok()).map(|address| address.to_canonical()).filter(|address| !address.is_unspecified());
                Some((protocol, bound.host_port.as_deref()?.parse().ok()?, host))
            })
        })
}

pub(crate) fn conflicting_ports(left: Option<&PortMap>, right: Option<&PortMap>) -> bool {
    fixed_ports(left).any(|(left_protocol, left_port, left_host)| {
        fixed_ports(right)
            .any(|(right_protocol, right_port, right_host)| left_protocol == right_protocol && left_port == right_port && left_host.zip(right_host).is_none_or(|(left, right)| left == right))
    })
}

pub(crate) async fn members(docker: &Docker, networks: &[Network], project: &Project, bound: NonZero<usize>) -> Validated<BTreeMap<String, BTreeSet<String>>, DockerError> {
    let owned = networks.iter().filter(|held| belongs(held.labels.as_ref(), project));
    stream::iter(owned)
        .map(async |held| {
            let id = held.id.as_deref().ok_or_else(|| DockerError::Unanswered { subject: held.name.clone().unwrap_or_else(|| project.to_string()) })?;
            Ok(attached(docker, id).await?.map(|members| (id.to_owned(), members)))
        })
        .buffer_unordered(bound.get())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .filter_map(Result::transpose)
        .collect()
}

pub(crate) async fn remove(docker: &Docker, name: &str, id: &str) -> Result<(), DockerError> {
    let attached = attached(docker, id).await?.into_iter().flatten();
    let attached = attached.map(|container| Held { name: name.to_owned(), holder: Holder::Endpoint(container) }).collect();
    NEVec::try_from_vec(attached).map_or(Ok(()), |held| Err(DockerError::Held(held)))?;
    gone(docker.remove_network(id).await).map(drop)
}

pub(crate) async fn attached(docker: &Docker, id: &str) -> Result<Option<BTreeSet<String>>, DockerError> {
    let Some(network) = gone(docker.inspect_network(id, None).await)? else { return Ok(None) };
    let network_id = network.id.ok_or_else(|| DockerError::Unanswered { subject: id.to_owned() })?;
    let listed = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(filters("network", vec![network_id])), ..ListContainersOptions::default() })).await?;
    let observed = listed.iter().map(|held| identified(held).map(str::to_owned));
    let endpoints = network.containers.into_iter().flat_map(HashMap::into_keys).map(Ok);
    observed.chain(endpoints).collect::<Result<_, _>>().map(Some)
}

pub async fn clear_network(docker: &Docker, project: &Project) -> Result<(), DockerError> {
    let name = network(project).name;
    owned_network(docker, project, &name, false).await
}

pub async fn retire_network(docker: &Docker, project: &Project, id: &str) -> Result<(), DockerError> { owned_network(docker, project, id, true).await }

async fn owned_network(docker: &Docker, project: &Project, address: &str, exact: bool) -> Result<(), DockerError> {
    match gone(docker.inspect_network(address, None).await)? {
        None => Ok(()),
        Some(NetworkInspect { id, labels, name, .. }) if belongs(labels.as_ref(), project) && (!exact || id.as_deref() == Some(address) && labelled(labels.as_ref(), Label::Session).is_none()) => {
            let id = id.ok_or_else(|| DockerError::Unanswered { subject: address.to_owned() })?;
            remove(docker, name.as_deref().unwrap_or(address), &id).await?;
            gone(docker.inspect_network(&id, None).await)?.is_none().then_some(()).ok_or(DockerError::Present { subject: id })
        }
        Some(NetworkInspect { id, .. }) => Err(DockerError::Held(nev![Held { name: address.to_owned(), holder: Holder::Network(id) }])),
    }
}
