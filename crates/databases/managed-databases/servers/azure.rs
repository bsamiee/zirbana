use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use bytesize::GIB;
use futures::TryStreamExt;
use ipnet::{IpNet, Ipv4Subnets};
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, ResourceType, Subscription};
use zirbana_accounts::{Collection, Observation, Operation, Owner, Provider, ProviderError, Refusal, Submission};

use super::{Access, Backup, Capacity, Change, Connection, Engine, Request, Restore, Role, Server, Source, is_standby, networks, postgres_endpoint, reachable};
use crate::offers::azure::{API_VERSION, tier_of};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const SERVERS: ResourceType = ResourceType { namespace: "Microsoft.DBforPostgreSQL", name: "flexibleServers", version: API_VERSION, expand: None };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct FlexibleServer {
    create_date: Option<String>,
    fully_qualified_domain_name: Option<String>,
    high_availability: HighAvailability,
    network: Network,
    replica: Replica,
    replication_role: Option<String>,
    state: Option<String>,
    storage: Storage,
    version: Option<String>,
}

#[derive(Default, Deserialize)]
struct HighAvailability {
    mode: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Network {
    delegated_subnet_resource_id: Option<String>,
    public_network_access: Option<String>,
}

#[derive(Default, Deserialize)]
struct Replica {
    role: Option<String>,
}

#[derive(Default, Deserialize)]
struct Storage {
    #[serde(rename = "storageSizeGB")]
    gibibytes: Option<u64>,
}

#[derive(Deserialize)]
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
impl Collection<Subscription> for Server {
    const ENDPOINT: ResourceType = SERVERS;

    fn id(_: &Subscription, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn observe(subscription: &Subscription, id: String, native: Resource<Value>) -> Result<Option<Observation<Self>>, ProviderError> {
        let server = native.decode::<FlexibleServer>()?;
        let rules = children::<FirewallRule>(subscription, &id, "firewallRules").await?;
        let sources = rules.into_iter().filter_map(|rule| rule.properties).flat_map(|rule| Ipv4Subnets::new(rule.start, rule.end, 0)).map(|network| Source::Network(network.into())).collect();
        let nodes = if server.high_availability.mode.is_none_or(|mode| mode == "Disabled") { NonZero::<u32>::MIN } else { const { NonZero::new(2).unwrap() } };
        let storage_bytes = server.storage.gibibytes.and_then(|held| held.checked_mul(GIB)).and_then(NonZero::new);
        let private = server.network.public_network_access.map(|access| access == "Disabled");
        let role = match server.replication_role.or(server.replica.role).as_deref() {
            Some("Primary" | "None") => Role::Primary,
            Some("AsyncReplica" | "GeoAsyncReplica") => Role::Replica,
            _ => Role::Unknown,
        };
        let status = server.state.as_deref().map(|state| if state == "Ready" { PollerStatus::Succeeded } else { PollerStatus::InProgress });
        let observed = Self {
            engine: Engine::Postgres,
            version: server.version,
            capacity: native.sku.as_ref().and_then(|sku| sku.name.clone()).map(|size| Capacity { size, nodes, storage_bytes }),
            state: server.state,
            role,
            network: server.network.delegated_subnet_resource_id,
            sources: Some(sources),
            endpoints: server.fully_qualified_domain_name.map(|host| postgres_endpoint(host, role, private)).into_iter().collect(),
            connection_name: None,
        };
        native.observe(server.create_date.or(Some(id)), status.as_ref(), observed)
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (request.engine == Engine::Postgres).ok_or_else(|| PROVIDER.refuse(request.engine, Refusal::Unsupported("Flexible Server runs no such engine")))?;
        let administrator = match (request.restore, request.administrator) {
            (Some(_), _) => None,
            (None, None) => return Err(PROVIDER.refuse(request.name, "creating a server needs its administrator")),
            (None, login) => login,
        };
        let origin = request.restore.map(|restore| match restore {
            Restore::Time { server, at } => (server, at.to_string()),
            Restore::Backup { server, backup } => (server, backup.to_owned()),
        });
        let body = json!({
            "location": subscription.region()?,
            "tags": { (Owner::KEY): owner },
            "sku": { "name": request.capacity.size, "tier": tier_of(subscription, &request.capacity.size).await? },
            "properties": {
                "createMode": if origin.is_some() { "PointInTimeRestore" } else { "Create" },
                "sourceServerResourceId": origin.as_ref().map(|(server, _)| server),
                "pointInTimeUTC": origin.as_ref().map(|(_, at)| at),
                "version": administrator.and(request.version),
                "administratorLogin": administrator.map(|login| &login.user),
                "administratorLoginPassword": administrator.map(|login| login.password.expose_secret()),
                "storage": { "storageSizeGB": request.capacity.storage_bytes.map(|bytes| bytes.get().div_ceil(GIB)) },
                "highAvailability": { "mode": availability(request.capacity)? },
                "availabilityZone": subscription.location.zone,
                "network": {
                    "publicNetworkAccess": request.network.is_none().then_some("Enabled"),
                    "delegatedSubnetResourceId": request.network.map(|network| &network.id),
                    "privateDnsZoneArmResourceId": request.network.and_then(|network| network.dns_zone.as_ref()),
                },
            }
        });
        subscription.put::<Self>(request.name, owner, body).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match change {
            Change::Resize(capacity) => {
                let held = found.observed.capacity.as_ref().and_then(|held| held.storage_bytes);
                let grown = capacity.storage_bytes.filter(|bytes| Some(*bytes) > held).map(|bytes| json!({ "storageSizeGB": bytes.get().div_ceil(GIB) }));
                let sku = json!({ "name": capacity.size, "tier": tier_of(subscription, &capacity.size).await? });
                subscription.patch(found, request, json!({ "sku": sku, "properties": { "highAvailability": { "mode": availability(capacity)? }, "storage": grown } })).await
            }
            Change::Admit(sources) => admit(subscription, &found.identity.id, &networks(sources, PROVIDER)?, request).await,
        }
    }
}

#[async_trait]
impl Access for Subscription {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        Ok(Connection { endpoint: reachable(server, PROVIDER, private)?, login: None, database: Some("postgres".to_owned()), authority: None })
    }

    async fn backups(&self, server: &Observation<Server>) -> Result<Vec<Backup>, ProviderError> {
        let held = children::<ServerBackup>(self, &server.identity.id, "backups").await?;
        let completed = held.into_iter().filter_map(|backup| backup.properties?.completed_time);
        Ok(completed.map(|at| Backup { id: at.to_string(), created_at: Some(at), bytes: None, ready: true }).collect())
    }
}

fn availability(capacity: &Capacity) -> Result<&'static str, ProviderError> { is_standby(capacity, PROVIDER).map(|standby| if standby { "ZoneRedundant" } else { "Disabled" }) }

fn child(subscription: &Subscription, server: &str, path: &[&str]) -> Result<Url, ProviderError> {
    let mut url = subscription.url(SERVERS, server)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, server))?.extend(path);
    Ok(url)
}

async fn children<P>(subscription: &Subscription, server: &str, kind: &str) -> Result<Vec<Resource<P>>, ProviderError>
where P: DeserializeOwned + Send + 'static {
    subscription.client.list(child(subscription, server, &[kind])?).try_collect().await
}

async fn admit(subscription: &Subscription, server: &str, wanted: &[&IpNet], request: Uuid) -> Result<Option<Operation>, ProviderError> {
    let held = children::<FirewallRule>(subscription, server, "firewallRules").await?;
    let held = held.into_iter().filter_map(|rule| Some((rule.name?, rule.properties?))).map(|(name, rule)| (name, (rule.start, rule.end))).collect::<BTreeMap<_, _>>();
    let wanted = wanted.iter().map(|network| match network {
        IpNet::V4(network) => Ok((network.network(), network.broadcast())),
        IpNet::V6(_) => Err(PROVIDER.refuse(network, Refusal::Unsupported("Flexible Server admits IPv4 networks alone"))),
    });
    let wanted = wanted.collect::<Result<BTreeSet<_>, _>>()?;
    let missing = wanted.iter().find(|range| !held.values().any(|rule| rule == *range));
    let extra = held.iter().find(|(_, range)| !wanted.contains(range));
    match (missing, extra) {
        (Some((start, end)), _) => {
            let body = json!({ "properties": { "startIpAddress": start, "endIpAddress": end } });
            let url = child(subscription, server, &["firewallRules", &format!("admit-{}-{}", start.to_bits(), end.to_bits())])?;
            subscription.client.change("admit a network to the server", Method::Put, &url, None, request, Some(&body)).await
        }
        (None, Some((name, _))) => {
            let url = child(subscription, server, &["firewallRules", name])?;
            subscription.client.change("refuse a network at the server", Method::Delete, &url, None, request, None::<&Value>).await
        }
        (None, None) => Ok(None),
    }
}
