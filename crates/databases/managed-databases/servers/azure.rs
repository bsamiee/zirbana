use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::Method;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Subnets};
use secrecy::ExposeSecret;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, ResourceType, Subscription};
use zirbana_accounts::{Kind, Observation, Operation, Provider, ProviderError, Refusal, Scope, Submission, present};

use super::{Access, Backup, Capacity, Change, Endpoint, Engine, Origin, Request, Role, Server, Source, State, admitted, check_engine};
use crate::offers::azure::{SERVERS, compute};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
struct FirewallRule {
    #[serde(rename = "startIpAddress")]
    start: Ipv4Addr,
    #[serde(rename = "endIpAddress")]
    end: Ipv4Addr,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Server {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = SERVERS;

    fn id(_: &Subscription, request: &Request<'_>, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(request.name.to_owned())) }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let (id, properties) = (native.path()?, native.properties.as_ref().ok_or_else(|| native.incomplete())?);
        let text = |path: &str| properties.pointer(path)?.as_str().filter(|stated| !stated.is_empty()).map(str::to_owned);
        let network = text("/network/delegatedSubnetResourceId");
        let rules = if network.is_none() { present(children::<FirewallRule>(subscription, id, "firewallRules").await)? } else { None };
        let networks = |rule: FirewallRule| Ipv4Subnets::new(rule.start, rule.end, 0).map(|subnet| Source::Network(subnet.into()));
        let is_replicated = text("/highAvailability/mode").is_some_and(|mode| mode != "Disabled");
        let private = text("/network/publicNetworkAccess").map(|access| access == "Disabled");
        let role = match text("/replicationRole").as_deref() {
            Some("Primary" | "None") => Role::Primary,
            Some("AsyncReplica" | "GeoAsyncReplica") => Role::Replica,
            _ => Role::Unknown,
        };
        let status = text("/state");
        let (ready, is_ended) = (status.as_deref() == Some("Ready"), matches!(status.as_deref(), Some("Disabled" | "Inaccessible" | "Stopped")));
        let failure = status.as_ref().filter(|_| is_ended).map(|status| format!("the server is {status}"));
        let storage = properties.pointer("/storage/storageSizeGB").and_then(Value::as_u64);
        let observed = Self {
            engine: Engine::Postgres.into(),
            version: text("/version"),
            capacity: native.sku.as_ref().and_then(|sku| sku.name.clone()).map(|size| Capacity::observed(size, is_replicated, storage)),
            state: status.map(|status| if status == "Dropping" { State::Deleting } else { State::Native(status) }),
            role,
            zone: text("/availabilityZone"),
            network,
            sources: rules.map(|held| held.into_iter().filter_map(|rule| rule.properties).flat_map(networks).collect()),
            endpoints: text("/fullyQualifiedDomainName").map(|host| Endpoint { host, port: 5432, role, private, .. }).into_iter().collect(),
            ..
        };
        let created = native.rest.get("systemData").and_then(|system| system.get("createdAt")?.as_str()).unwrap_or(id).to_owned();
        Ok(Observation { ready, failure, ..native.observe(Some(created), None, observed)? })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        check_engine(&request, PROVIDER)?;
        let Request { name, origin, capacity, network, sources, .. } = request;
        let is_closed = sources.is_none_or(|stated| stated.is_empty() && network.is_none());
        is_closed.ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("a public server admits networks once it exists, and a private one has no firewall")))?;
        let (version, administrator, restored) = match origin {
            Origin::Empty { version, administrator } => Ok((version, administrator, None)),
            Origin::Restored { .. } if capacity.storage_bytes.is_some() || capacity.nodes.is_some_and(|nodes| nodes.get() > 1) =>
                Err(PROVIDER.refuse(capacity, Refusal::Unsupported("a restored server starts with the storage of its source and no standby"))),
            Origin::Restored { server, point } => Ok((None, None, Some((subscription.url(SERVERS, server)?, point.timestamp())))),
        }?;
        let mode = match &restored {
            None => "Create",
            Some((source, _)) => subscription.client.find::<Value>(source).await?.map_or("ReviveDropped", |_| "PointInTimeRestore"),
        };
        let [sku, availability, storage] = sized(subscription, subscription.region()?, capacity, None).await?;
        let body = json!({
            "sku": sku,
            "properties": {
                "createMode": mode,
                "sourceServerResourceId": restored.as_ref().map(|(source, _)| source.path()),
                "pointInTimeUTC": restored.as_ref().map(|(_, at)| at),
                "version": version,
                "administratorLogin": administrator.map(|login| &login.user),
                "administratorLoginPassword": administrator.map(|login| login.password.expose_secret()),
                "storage": storage,
                "highAvailability": availability,
                "availabilityZone": subscription.location.zone,
                "network": network.map(|network| json!({ "delegatedSubnetResourceId": network.id, "privateDnsZoneArmResourceId": network.dns_zone })),
            }
        });
        subscription.put::<Self>(&request, owner, body).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match change {
            Change::Resize(capacity) => {
                let region = found.location.region.as_deref().unwrap_or_default();
                let [sku, availability, storage] = sized(subscription, region, capacity, found.observed.capacity.as_ref()).await?;
                subscription.patch(found, request, json!({ "sku": sku, "properties": { "highAvailability": availability, "storage": storage } })).await
            }
            Change::Admit(sources) => admit(subscription, &found.identity.id, sources, request).await,
        }
    }
}

#[async_trait]
impl Access for Subscription {
    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let held = children::<Value>(self, server, "backups").await?;
        let completed = held.into_iter().filter_map(|backup| Some(backup.properties?.get("completedTime")?.as_str()?.to_owned()));
        Ok(completed.map(|at| (at.parse().ok(), at)).map(|(created_at, id)| Backup { id, created_at, bytes: None, ready: true }).collect())
    }
}

async fn sized(subscription: &Subscription, region: &str, capacity: &Capacity, held: Option<&Capacity>) -> Result<[Value; 3], ProviderError> {
    let (standby, gibibytes) = capacity.difference::<u32>(held, PROVIDER)?;
    let (tier, redundancy) = compute(subscription, region, &capacity.size).await?;
    let availability = standby.map(|is_kept| json!({ "mode": if is_kept { redundancy } else { "Disabled" } }));
    Ok([json!({ "name": capacity.size, "tier": tier }), json!(availability), json!(gibibytes.map(|gibibytes| json!({ "storageSizeGB": gibibytes })))])
}

async fn children<P>(subscription: &Subscription, server: &str, kind: &str) -> Result<Vec<Resource<P>>, ProviderError>
where P: DeserializeOwned + Send + 'static {
    let mut url = subscription.url(SERVERS, server)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, server))?.push(kind);
    subscription.client.list(url).try_collect().await
}

async fn admit(subscription: &Subscription, server: &str, sources: &BTreeSet<Source>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
    let opening = |source: &Source| match source {
        Source::Network(IpNet::V4(network)) if network.trunc() == *network => {
            let rule = FirewallRule { start: network.network(), end: network.broadcast() };
            Some((format!("admit-{}-{}", rule.start.to_bits(), rule.end.to_bits()), rule))
        }
        _ => None,
    };
    let wanted = admitted::<_, BTreeMap<_, _>>(sources, PROVIDER, "a firewall rule admits an IPv4 network by its first address", opening)?;
    let held = children::<FirewallRule>(subscription, server, "firewallRules").await?;
    let held = held.into_iter().filter_map(|rule| rule.name.zip(rule.properties)).collect::<BTreeMap<_, _>>();
    let opened = wanted.iter().filter(|(name, rule)| held.get(*name) != Some(*rule)).map(|(name, rule)| (name.clone(), Some(*rule)));
    let closed = held.keys().filter(|name| !wanted.contains_key(*name)).map(|name| (name.clone(), None));
    stream::iter(opened.chain(closed))
        .map(Ok)
        .try_fold(None, async |earlier, (name, rule)| {
            let url = subscription.url(ResourceType { name: "flexibleServers/firewallRules", ..SERVERS }, &format!("{server}/firewallRules/{name}"))?;
            let (method, body) = rule.map_or((Method::Delete, None), |rule| (Method::Put, Some(json!({ "properties": rule }))));
            subscription.client.change(method, &url, None, request, body.as_ref()).await.map(|started| started.or(earlier))
        })
        .await
}
