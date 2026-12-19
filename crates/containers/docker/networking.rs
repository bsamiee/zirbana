use core::iter;
use core::net::Ipv6Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, EndpointSettings, Network, NetworkCreateRequest, NetworkInspect};
use bollard::query_parameters::ListContainersOptions;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use validated::Validated;

use crate::container::{HOST_ALIAS, Wanted};
use crate::convergence::{filters, gone, identified};
use crate::endpoint::Docker;
use crate::project::{Label, Project, belongs, labelled, network};
use crate::{DockerError, Held, Holder};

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

pub(crate) fn connected(wanted: &Wanted, held: &ContainerInspectResponse, networks: &BTreeMap<&str, &Network>) -> bool {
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
                        let member = networks.get(name.as_str());
                        let actual_id = current.network_id.as_deref().filter(|id| !id.is_empty());
                        let same_network = member.is_some_and(|network| match (network.id.as_deref(), actual_id) {
                            (Some(wanted_id), Some(actual)) => wanted_id == actual,
                            (_, None) => !running,
                            (None, Some(_)) => false,
                        });
                        same_network && stable(endpoint, current)
                    })
                }),
        (Some(expected), None) => expected.is_empty() || !running,
        (None, Some(observed)) => observed.is_empty(),
        (None, None) => true,
    }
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
    let name = network.name.ok_or_else(|| DockerError::Unanswered { subject: id.to_owned() })?;
    let listed = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(filters("network", vec![name])), ..ListContainersOptions::default() })).await?;
    let observed = listed.iter().map(|held| identified(held).map(str::to_owned));
    let endpoints = network.containers.into_iter().flat_map(HashMap::into_keys).map(Ok);
    observed.chain(endpoints).collect::<Result<_, _>>().map(Some)
}

pub async fn clear_network(docker: &Docker, project: &Project) -> Result<(), DockerError> {
    let name = network(project).name;
    match gone(docker.inspect_network(&name, None).await)? {
        None => Ok(()),
        Some(NetworkInspect { id, labels, .. }) if belongs(labels.as_ref(), project) => {
            let id = id.ok_or_else(|| DockerError::Unanswered { subject: name.clone() })?;
            remove(docker, &name, &id).await
        }
        Some(NetworkInspect { id, .. }) => Err(DockerError::Held(nev![Held { name, holder: Holder::Network(id) }])),
    }
}
