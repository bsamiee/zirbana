use core::net::Ipv6Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerInspectResponse, EndpointSettings, Network, NetworkConnectRequest, NetworkCreateRequest, NetworkCreateResponse, NetworkDisconnectRequest, NetworkInspect};
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use tokio::sync::RwLock;
use validated::Validated;

use crate::client::Docker;
use crate::containers::comparison::agrees;
use crate::containers::{ContainerSpec, summary_id};
use crate::errors::{Conflict, ConflictOwner, DockerError, found, unclaimed};
use crate::projects::plan::{Inputs, Resource};
use crate::projects::{Label, Namespace, Project, filters, warn};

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

pub(crate) fn conflicting(request: &NetworkCreateRequest, observed: &impl Serialize) -> Result<Vec<String>, DockerError> {
    let (wanted, held) = (serde_json::to_value(NetworkCreateRequest { labels: None, ..request.clone() })?, serde_json::to_value(observed)?);
    let fields = wanted.as_object().into_iter().flatten();
    Ok(fields.filter(|(field, value)| held.get(field).is_some_and(|held| !agrees(value, held))).map(|(field, _)| field.clone()).collect())
}

pub(crate) fn connected<'id>(spec: &ContainerSpec, held: &ContainerInspectResponse, network_id: impl Fn(&str) -> Option<&'id str>) -> bool {
    let running = held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true));
    let aliases = |endpoint: &EndpointSettings| endpoint.aliases.iter().flatten().cloned().collect::<BTreeSet<_>>();
    let wanted = spec.networks().collect::<Vec<_>>();
    match held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()) {
        _ if spec.body.networking_config.is_none() => true,
        None => wanted.is_empty() || !running,
        Some(attached) =>
            wanted.len() == attached.len()
                && wanted.into_iter().all(|(name, endpoint)| {
                    attached.get(name).is_some_and(|current| {
                        let stated = endpoint.network_id.as_deref().filter(|id| !id.is_empty());
                        let observed = network_id(name);
                        let joined = current.network_id.as_deref().filter(|id| !id.is_empty());
                        stated.zip(observed).is_none_or(|(stated, observed)| stated == observed)
                            && observed.or(stated).is_some_and(|id| joined.map_or(!running, |joined| joined == id))
                            && aliases(endpoint) == aliases(current)
                    })
                }),
    }
}

// --- [LIFECYCLE]

impl Docker {
    pub async fn network(&self, name: &str) -> Result<Option<NetworkInspect>, DockerError> { found(self.api().inspect_network(name, None).await) }

    pub(crate) async fn network_pin(&self, name: &str, stated: Option<&str>, inputs: &RwLock<Inputs>) -> Result<String, DockerError> {
        let planned = inputs.read().await.network(name).map(str::to_owned);
        match (planned, stated.filter(|id| !id.is_empty())) {
            (Some(planned), Some(stated)) if planned != stated => Err(DockerError::InputChanged { resource: Resource::Network(name.to_owned()) }),
            (Some(id), _) => Ok(id),
            (None, Some(id)) => Ok(id.to_owned()),
            (None, None) => self.network(name).await?.and_then(|network| network.id).filter(|id| !id.is_empty()).ok_or_else(|| DockerError::missing(name)),
        }
    }

    pub async fn ensure_network(&self, namespace: &Namespace, request: NetworkCreateRequest) -> Result<String, DockerError> {
        let name = &request.name;
        let checked = |observed: NetworkInspect| {
            let id = observed.id.clone().filter(|id| !id.is_empty()).ok_or_else(|| DockerError::missing(name))?;
            let settings = conflicting(&request, &observed)?;
            let owned = namespace.admits(request.labels.as_ref(), observed.labels.as_ref()) && observed.name.as_ref().is_none_or(|actual| actual == name);
            owned.ok_or_else(|| Conflict { name: name.clone(), owner: ConflictOwner::Network(Some(id.clone())) })?;
            NEVec::try_from_vec(settings).map_or(Ok(id), |settings| Err(Conflict { name: name.clone(), owner: ConflictOwner::NetworkSettings(settings) }.into()))
        };
        if let Some(observed) = self.network(name).await? {
            return checked(observed);
        }
        match self.api().create_network(request.clone()).await {
            Ok(NetworkCreateResponse { id, warning }) => {
                warn(name, [warning]);
                (!id.is_empty()).ok_or_else(|| DockerError::missing(name))?;
                checked(self.api().inspect_network(&id, None).await?)
            }
            Err(source) => match self.network(name).await {
                Ok(Some(observed)) => checked(observed),
                _ => Err(source.into()),
            },
        }
    }

    pub async fn remove_owned_network(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        match self.network(id).await? {
            None => Ok(()),
            Some(held) if held.id.as_deref() == Some(id) && project.owns(held.labels.as_ref()) && project.label(held.labels.as_ref(), Label::Session).is_none() => {
                self.remove_network(held.name.as_deref().unwrap_or(id), id).await?;
                self.network(id).await?.is_none().ok_or_else(|| DockerError::NotRemoved { subject: id.to_owned() })
            }
            Some(held) => Err(Conflict { name: id.to_owned(), owner: ConflictOwner::Network(held.id) }.into()),
        }
    }

    pub(crate) async fn remove_network(&self, name: &str, id: &str) -> Result<(), DockerError> {
        let Some(members) = self.endpoints(id).await? else { return Ok(()) };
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

    pub(crate) async fn network_members(&self, networks: &[Network], project: &Project, bound: NonZero<usize>) -> Validated<BTreeMap<String, BTreeSet<String>>, DockerError> {
        stream::iter(networks.iter().filter(|held| project.owns(held.labels.as_ref())))
            .map(async |network| {
                let id = network.id.as_deref().filter(|id| !id.is_empty()).ok_or_else(|| DockerError::missing(network.name.clone().unwrap_or_else(|| project.to_string())))?;
                Ok(self.endpoints(id).await?.map(|members| (id.to_owned(), members)))
            })
            .buffer_unordered(bound.get())
            .filter_map(async |answer| answer.transpose())
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect()
    }

    async fn endpoints(&self, network: &str) -> Result<Option<BTreeSet<String>>, DockerError> {
        let Some(held) = self.network(network).await? else { return Ok(None) };
        let id = held.id.filter(|id| !id.is_empty()).ok_or_else(|| DockerError::missing(network))?;
        let listed = self.containers(filters("network", vec![id])).await?;
        let is_listed = |name: Option<&str>| listed.iter().flat_map(|container| container.names.iter().flatten()).any(|listed| Some(listed.trim_start_matches('/')) == name);
        let attached = held.containers.into_iter().flatten().filter(|(key, endpoint)| !(key.starts_with("ep-") && is_listed(endpoint.name.as_deref())));
        listed.iter().map(|container| summary_id(container).map(str::to_owned)).chain(attached.map(|(key, _)| Ok(key))).collect::<Result<_, _>>().map(Some)
    }
}
