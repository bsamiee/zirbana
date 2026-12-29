use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::Method;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Subnets};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, ResourceType, Subscription};
use zirbana_accounts::{Kind, Observation, Operation, Provider, ProviderError, Refusal, Scope, Submission, present};

use super::{Access, Backup, Capacity, Change, Endpoint, Engine, Login, Origin, Request, Role, Server, Source, State, access_rules};
use crate::offers::azure::{SERVERS, sku_settings};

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
        let rules = if network.is_none() { present(list_children::<FirewallRule>(subscription, id, "firewallRules").await)? } else { None };
        let networks = |rule: FirewallRule| Ipv4Subnets::new(rule.start, rule.end, 0).map(|subnet| Source::Network(subnet.into()));
        let has_standby = text("/highAvailability/mode").is_some_and(|mode| mode != "Disabled");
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
            capacity: native.sku.as_ref().and_then(|sku| sku.name.clone()).map(|size| Capacity::from_gibibytes(size, has_standby, storage)),
            state: status.map(|status| if status == "Dropping" { State::Deleting } else { State::Native(status) }),
            role,
            zone: text("/availabilityZone"),
            network,
            sources: rules.map(|held| held.into_iter().filter_map(|rule| rule.properties).flat_map(networks).collect()),
            endpoints: text("/fullyQualifiedDomainName").map(|host| Endpoint { host, port: 5432, role, private, .. }).into_iter().collect(),
            ..
        };
        let created = native.rest.get("systemData").and_then(|system| system.get("createdAt")?.as_str()).unwrap_or(id).to_owned();
        Ok(Observation { ready, failure, ..native.observe(Some(created), observed)? })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        request.require_postgres(Provider::Azure)?;
        let Request { name, origin, capacity, network, sources, .. } = request;
        let is_closed = sources.is_none_or(|stated| stated.is_empty() && network.is_none());
        is_closed.ok_or_else(|| Provider::Azure.refuse(name, Refusal::Unsupported("a public server admits networks once it exists, and a private one has no firewall")))?;
        let (version, administrator, restored) = match origin {
            Origin::Empty { administrator: None, .. } => Err(Provider::Azure.refuse(name, Refusal::Unsupported("a new server needs an administrator login"))),
            Origin::Empty { version, administrator } => Ok((version, administrator, None)),
            Origin::Restored { .. } if capacity.resize_settings::<u32>(None, Provider::Azure)?.0 == Some(true) || capacity.storage_bytes.is_some() =>
                Err(Provider::Azure.refuse(capacity, Refusal::Unsupported("a restored server starts with the storage of its source and no standby"))),
            Origin::Restored { server, point } => Ok((None, None, Some((subscription.url(SERVERS, server)?, point.timestamp_text())))),
        }?;
        let mode = match &restored {
            None => "Create",
            Some((source, _)) => subscription.client.find::<Value>(source).await?.map_or("ReviveDropped", |_| "PointInTimeRestore"),
        };
        let [sku, availability, storage] = capacity_settings(subscription, subscription.region()?, capacity, None).await?;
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
                let [sku, availability, storage] = capacity_settings(subscription, region, capacity, found.observed.capacity.as_ref()).await?;
                subscription.patch(found, request, json!({ "sku": sku, "properties": { "highAvailability": availability, "storage": storage } })).await
            }
            Change::Admit(_) if found.observed.network.is_some() => Err(Provider::Azure.refuse(&found.identity.id, Refusal::Unsupported("a private server has no firewall"))),
            Change::Admit(sources) => replace_firewall_rules(subscription, &found.identity.id, sources, request).await,
            Change::ManageAdministrator => Err(Provider::Azure.refuse(&found.identity.id, Refusal::Unsupported("managed administrator credentials"))),
        }
    }
}

#[async_trait]
impl Access for Subscription {
    async fn reset_administrator(&self, server: &Observation<Server>, login: &Login, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.patch(server, request, json!({ "properties": { "administratorLoginPassword": login.password.expose_secret() } })).await
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        Ok(list_children::<Value>(self, server, "backups")
            .await?
            .into_iter()
            .filter_map(|backup| {
                let id = backup.properties?.get("completedTime")?.as_str()?.to_owned();
                let created_at = id.parse().ok();
                Some(Backup { id, created_at, bytes: None, ready: true })
            })
            .collect())
    }
}

async fn capacity_settings(subscription: &Subscription, region: &str, capacity: &Capacity, held: Option<&Capacity>) -> Result<[Value; 3], ProviderError> {
    let (standby, gibibytes) = capacity.resize_settings::<u32>(held, Provider::Azure)?;
    let (tier, mode) = sku_settings(subscription, region, &capacity.size, standby).await?;
    let availability = mode.map(|mode| json!({ "mode": mode }));
    Ok([json!({ "name": capacity.size, "tier": tier }), json!(availability), json!(gibibytes.map(|gibibytes| json!({ "storageSizeGB": gibibytes })))])
}

async fn list_children<P>(subscription: &Subscription, server: &str, kind: &str) -> Result<Vec<Resource<P>>, ProviderError>
where P: DeserializeOwned + Send + 'static {
    let mut url = subscription.url(SERVERS, server)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(Provider::Azure, server))?.push(kind);
    subscription.client.list(url).try_collect().await
}

async fn replace_firewall_rules(subscription: &Subscription, server: &str, sources: &BTreeSet<Source>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
    let opening = |source: &Source| match source {
        Source::Network(IpNet::V4(network)) if network.trunc() == *network => {
            let rule = FirewallRule { start: network.network(), end: network.broadcast() };
            Some((format!("admit-{}-{}", rule.start.to_bits(), rule.end.to_bits()), rule))
        }
        _ => None,
    };
    let wanted = access_rules::<_, BTreeMap<_, _>>(sources, Provider::Azure, "a firewall rule admits an IPv4 network by its first address", opening)?;
    let held = list_children::<FirewallRule>(subscription, server, "firewallRules").await?;
    let held = held
        .into_iter()
        .map(|rule| {
            let missing = || ProviderError::incomplete(Provider::Azure, server);
            Ok::<_, ProviderError>((rule.name.ok_or_else(missing)?.to_ascii_lowercase(), rule.properties.ok_or_else(missing)?))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let opened = wanted.iter().filter(|(name, rule)| held.get(*name) != Some(*rule)).map(|(name, rule)| (name.clone(), Some(*rule)));
    let closed = held.keys().filter(|name| !wanted.contains_key(*name)).map(|name| (name.clone(), None));
    stream::iter(opened.chain(closed).enumerate())
        .map(Ok)
        .try_for_each(async |(index, (name, rule))| {
            let url = subscription.url(ResourceType { name: "flexibleServers/firewallRules", ..SERVERS }, &format!("{server}/firewallRules/{name}"))?;
            let (method, body) = rule.map_or((Method::Delete, None), |rule| (Method::Put, Some(json!({ "properties": rule }))));
            match subscription.client.change(method, &url, None, request, body.as_ref()).await {
                Ok(Some(operation)) => subscription.finish(&operation, "change the PostgreSQL firewall rule").await.map_err(ProviderError::unconfirmed),
                Ok(None) => Ok(()),
                Err(error) if index == 0 => Err(error),
                Err(error) => Err(error.unconfirmed()),
            }
        })
        .await
        .map(|()| None)
}
