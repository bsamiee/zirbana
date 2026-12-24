use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use bytesize::GIB;
use futures::{StreamExt, TryStreamExt};
use ipnet::{IpNet, Ipv4Subnets};
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Page, Resource, ResourceType, Subscription};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Provider, ProviderError, Refusal, Replay, Submission, Supplier};

use super::{Access, Backup, Capacity, Change, Connection, Engine, Request, Restore, Role, Server, Source, is_standby, networks, postgres_endpoint, reachable};
use crate::offers::azure::{API_VERSION, tier_of};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const SERVERS: ResourceType = ResourceType { namespace: "Microsoft.DBforPostgreSQL", name: "flexibleServers", version: API_VERSION };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
struct FirewallRule {
    #[serde(rename = "startIpAddress")]
    start: Ipv4Addr,
    #[serde(rename = "endIpAddress")]
    end: Ipv4Addr,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerBackup {
    completed_time: Option<Timestamp>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Subscription {
    fn list(&self) -> Discovery<'_, Server> { self.list::<Value>(SERVERS).map_ok(move |native| observe(self, native)).try_buffered(8).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Server>>, ProviderError> {
        match lookup {
            Lookup::Owner(_) => lookup.select(PROVIDER, Supplier::<Server>::list(self)).await,
            Lookup::Id(_) => match self.find::<Value>(SERVERS, lookup, None).await? {
                Some(native) => observe(self, native).await.map(Some),
                None => Ok(None),
            },
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (request.engine == Engine::Postgres).ok_or_else(|| PROVIDER.refuse(request.engine, Refusal::Unsupported("Flexible Server runs no such engine")))?;
        let tier = tier_of(self, &request.capacity.size).await?;
        let standby = if is_standby(request.capacity, PROVIDER)? { "ZoneRedundant" } else { "Disabled" };
        let network =
            request.network.map_or_else(|| json!({ "publicNetworkAccess": "Enabled" }), |network| json!({ "delegatedSubnetResourceId": network.id, "privateDnsZoneArmResourceId": network.dns_zone }));
        let origin = match request.restore {
            None => {
                let login = request.administrator.ok_or_else(|| PROVIDER.refuse(request.name, "creating a server needs its administrator"))?;
                json!({ "createMode": "Create", "version": request.version, "administratorLogin": login.user, "administratorLoginPassword": login.password.expose_secret() })
            }
            Some(Restore::Time { server, at }) => json!({ "createMode": "PointInTimeRestore", "sourceServerResourceId": server, "pointInTimeUTC": at }),
            Some(Restore::Backup { server, backup }) => json!({ "createMode": "PointInTimeRestore", "sourceServerResourceId": server, "pointInTimeUTC": backup }),
        };
        let mut properties = json!({
            "storage": { "storageSizeGB": request.capacity.storage_bytes.map(|bytes| bytes.get().div_ceil(GIB)) },
            "highAvailability": { "mode": standby },
            "availabilityZone": self.location.zone,
            "network": network,
        });
        if let (Some(fields), Value::Object(stated)) = (properties.as_object_mut(), origin) {
            fields.extend(stated);
        }
        self.create(SERVERS, request.name, owner, json!({ "sku": { "name": request.capacity.size, "tier": tier }, "properties": properties })).await
    }

    async fn mark(&self, found: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.mark(SERVERS, &found.identity.id, owner).await }

    async fn apply(&self, found: &Observation<Server>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match change {
            Change::Resize(capacity) => {
                let standby = if is_standby(capacity, PROVIDER)? { "ZoneRedundant" } else { "Disabled" };
                let grows = capacity.storage_bytes > found.observed.capacity.as_ref().and_then(|held| held.storage_bytes);
                let mut body = json!({ "sku": { "name": capacity.size, "tier": tier_of(self, &capacity.size).await? }, "properties": { "highAvailability": { "mode": standby } } });
                if let (Some(bytes), Some(properties)) = (capacity.storage_bytes.filter(|_| grows), body.pointer_mut("/properties").and_then(Value::as_object_mut)) {
                    properties.insert("storage".to_owned(), json!({ "storageSizeGB": bytes.get().div_ceil(GIB) }));
                }
                self.change(SERVERS, Method::Patch, found, request, Some(&body)).await
            }
            Change::Admit(sources) => admit(self, &found.identity.id, &networks(sources, PROVIDER)?, request).await,
        }
    }

    async fn delete(&self, found: &Observation<Server>, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.change(SERVERS, Method::Delete, found, request, None).await }
}

#[async_trait]
impl Access for Subscription {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        Ok(Connection { endpoint: reachable(server, PROVIDER, private)?, login: None, database: Some("postgres".to_owned()), authority: None })
    }

    async fn backups(&self, server: &Observation<Server>) -> Result<Vec<Backup>, ProviderError> {
        let held = children::<ServerBackup>(self, &server.identity.id, "backups").await?;
        let restorable = |backup: Resource<ServerBackup>| {
            let at = backup.properties?.completed_time?;
            Some(Backup { id: at.to_string(), created_at: Some(at), bytes: None, ready: true })
        };
        Ok(held.into_iter().filter_map(restorable).collect())
    }
}

async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Server>, ProviderError> {
    let id = native.id.clone().ok_or_else(|| ProviderError::incomplete(PROVIDER, "a Flexible Server"))?;
    let rules = children::<FirewallRule>(subscription, &id, "firewallRules").await?;
    let sources = rules.iter().filter_map(|rule| rule.properties.as_ref()).flat_map(|rule| Ipv4Subnets::new(rule.start, rule.end, 0)).map(|network| Source::Network(network.into())).collect();
    let sku = native.sku.as_ref().and_then(|sku| sku.name.clone());
    native.observe(|_, properties| {
        let stated = |pointer: &str| properties.pointer(pointer)?.as_str().filter(|text| !text.is_empty());
        let created = properties.pointer("/createDate").and_then(Value::as_str).unwrap_or(&id);
        let nodes = match stated("/highAvailability/mode") {
            None | Some("Disabled") => NonZero::<u32>::MIN,
            Some(_) => const { NonZero::new(2).unwrap() },
        };
        let private = stated("/network/publicNetworkAccess").map(|access| access == "Disabled");
        let role = match stated("/replicationRole").or_else(|| stated("/replica/role")) {
            Some("Primary" | "None") => Role::Primary,
            Some("AsyncReplica" | "GeoAsyncReplica") => Role::Replica,
            _ => Role::Unknown,
        };
        let state = stated("/state").map(|state| if state == "Ready" { PollerStatus::Succeeded } else { PollerStatus::InProgress });
        let observed = Server {
            engine: Engine::Postgres,
            version: stated("/version").map(str::to_owned),
            capacity: sku.map(|size| Capacity { size, nodes, storage_bytes: properties.pointer("/storage/storageSizeGB").and_then(|held| held.as_u64()?.checked_mul(GIB)).and_then(NonZero::new) }),
            state: stated("/state").map(str::to_owned),
            role,
            network: stated("/network/delegatedSubnetResourceId").map(str::to_owned),
            sources: Some(sources),
            endpoints: stated("/fullyQualifiedDomainName").map(|host| postgres_endpoint(host.to_owned(), role, private)).into_iter().collect(),
            connection_name: None,
        };
        Some((created.to_owned(), state, observed))
    })
}

async fn children<P>(subscription: &Subscription, server: &str, kind: &str) -> Result<Vec<Resource<P>>, ProviderError>
where P: serde::de::DeserializeOwned + Send + 'static {
    let mut url = subscription.url(SERVERS, server)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, server))?.push(kind);
    let pages = subscription.client.list(url, |page: &mut Page<Resource<P>>| page.next_link.take());
    pages.map_ok(|page| futures::stream::iter(page.value.into_iter().map(Ok))).try_flatten().try_collect().await
}

async fn admit(subscription: &Subscription, server: &str, wanted: &[&IpNet], request: Uuid) -> Result<Option<Operation>, ProviderError> {
    let held = children::<FirewallRule>(subscription, server, "firewallRules").await?;
    let held = held.into_iter().filter_map(|rule| Some((rule.name?, rule.properties?))).map(|(name, rule)| (name, (rule.start, rule.end))).collect::<BTreeMap<_, _>>();
    let wanted = wanted.iter().map(|network| match network {
        IpNet::V4(network) => Ok((network.network(), network.broadcast())),
        IpNet::V6(_) => Err(PROVIDER.refuse(network, Refusal::Unsupported("Flexible Server admits IPv4 networks alone"))),
    });
    let wanted = wanted.collect::<Result<BTreeSet<_>, _>>()?;
    let at = |name: &str| {
        let mut url = subscription.url(SERVERS, server)?;
        url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, server))?.extend(["firewallRules", name]);
        Ok::<_, ProviderError>(url)
    };
    let missing = wanted.iter().find(|range| !held.values().any(|rule| rule == *range));
    let extra = held.iter().find(|(_, range)| !wanted.contains(range));
    match (missing, extra) {
        (Some((start, end)), _) => {
            let body = json!({ "properties": { "startIpAddress": start, "endIpAddress": end } });
            let name = format!("admit-{}-{}", start.to_bits(), end.to_bits());
            subscription.client.change("admit a network to the server", Method::Put, &at(&name)?, None, request, Some(&body)).await
        }
        (None, Some((name, _))) => subscription.client.change("refuse a network at the server", Method::Delete, &at(name)?, None, request, None::<&Value>).await,
        (None, None) => Ok(None),
    }
}
