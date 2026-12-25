use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::{Method, Url};
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Subnets};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, ResourceType, Subscription};
use zirbana_accounts::{Kind, Location, Observation, Operation, Provider, ProviderError, Refusal, Submission};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Origin, Request, Role, Server, Source, State, check_engine, has_standby, reachable};
use crate::offers::azure::{SERVERS, Sku, compute, regional_capabilities};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const EVERY_AZURE_ADDRESS: &str = "AzureCloud";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct FlexibleServer {
    availability_zone: Option<String>,
    fully_qualified_domain_name: Option<String>,
    high_availability: HighAvailability,
    minor_version: Option<String>,
    network: Network,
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
struct Storage {
    #[serde(rename = "storageSizeGB")]
    gibibytes: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerBackup {
    completed_time: Option<Timestamp>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct FirewallRule {
    #[serde(rename = "startIpAddress")]
    start: Ipv4Addr,
    #[serde(rename = "endIpAddress")]
    end: Ipv4Addr,
}

impl FirewallRule {
    fn sources(self) -> BTreeSet<Source> {
        if self.end.is_unspecified() {
            [Source::Tag(EVERY_AZURE_ADDRESS.to_owned())].into()
        } else {
            Ipv4Subnets::new(self.start, self.end, 0).map(|network| Source::Network(network.into())).collect()
        }
    }
}

impl TryFrom<&Source> for FirewallRule {
    type Error = ProviderError;

    fn try_from(source: &Source) -> Result<Self, ProviderError> {
        match source {
            Source::Tag(tag) if tag == EVERY_AZURE_ADDRESS => Ok(Self { start: Ipv4Addr::UNSPECIFIED, end: Ipv4Addr::UNSPECIFIED }),
            Source::Network(IpNet::V4(network)) if network.addr() == network.network() && !network.broadcast().is_unspecified() => Ok(Self { start: network.network(), end: network.broadcast() }),
            source => Err(PROVIDER.refuse(source, Refusal::Unsupported("a firewall rule admits an IPv4 network by its first address, or the tag AzureCloud"))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Server {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = SERVERS;

    fn id(_: &Subscription, _: &Request<'_>, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let (id, server) = (native.path()?, native.decode::<FlexibleServer>()?);
        let sources = match server.network.delegated_subnet_resource_id {
            Some(_) => None,
            None => Some(rules(subscription, id).await?.into_values().flat_map(FirewallRule::sources).collect()),
        };
        let standby = server.high_availability.mode.filter(|mode| mode != "Disabled");
        let private = server.network.public_network_access.map(|access| access == "Disabled");
        let role = match server.replication_role.as_deref() {
            Some("Primary" | "None") => Role::Primary,
            Some("AsyncReplica" | "GeoAsyncReplica") => Role::Replica,
            _ => Role::Unknown,
        };
        let ready = server.state.as_deref() == Some("Ready");
        let failure = server.state.as_deref().filter(|state| matches!(*state, "Disabled" | "Inaccessible" | "Stopped")).map(|state| format!("the server is {state}"));
        let observed = Self {
            engine: Engine::Postgres,
            edition: None,
            version: server.version.map(|major| server.minor_version.map_or_else(|| major.clone(), |minor| format!("{major}.{minor}"))),
            capacity: native.sku.as_ref().and_then(|sku| sku.name.clone()).map(|size| Capacity::observed(size, standby.is_some(), server.storage.gibibytes)),
            state: server.state.map(|state| if state == "Dropping" { State::Deleting } else { State::Native(state) }),
            role,
            zone: server.availability_zone.filter(|zone| !zone.is_empty()),
            network: server.network.delegated_subnet_resource_id,
            sources,
            endpoints: server.fully_qualified_domain_name.map(|host| Endpoint { host, port: 5432, role, private, tls: None }).into_iter().collect(),
            connection_name: None,
        };
        let created = native.rest.get("systemData").and_then(|system| system.get("createdAt")?.as_str()).or(native.id.as_deref()).map(str::to_owned);
        let found = native.observe(created, None, observed)?;
        Ok(Observation { location: Location { zone: None, ..found.location }, ready, failure, ..found })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        check_engine(&request, PROVIDER)?;
        let Request { name, origin, capacity, network, sources, .. } = request;
        sources.is_none_or(BTreeSet::is_empty).ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("a server admits networks once it exists")))?;
        let (version, administrator, restored) = match origin {
            Origin::Empty { administrator: None, .. } => Err(PROVIDER.refuse(name, "creating a server needs its administrator")),
            Origin::Empty { edition: Some(edition), .. } => Err(PROVIDER.refuse(edition, Refusal::Unsupported("Azure has one edition of PostgreSQL, and the size selects its tier"))),
            Origin::Empty { version, administrator, .. } => Ok((version, administrator, None)),
            _ if capacity.storage_bytes.is_some() || has_standby(capacity, PROVIDER)? == Some(true) =>
                Err(PROVIDER.refuse(capacity, Refusal::Unsupported("a restored server starts with the storage of its source and no standby"))),
            Origin::Backup { server, backup } => Ok((None, None, Some((subscription.url(SERVERS, server)?, backup.to_owned())))),
            Origin::Time { server, at } => Ok((None, None, Some((subscription.url(SERVERS, server)?, at.to_string())))),
        }?;
        let mode = match &restored {
            None => "Create",
            Some((source, _)) => subscription.client.find::<Value>(source).await?.map_or("ReviveDropped", |_| "PointInTimeRestore"),
        };
        let (tier, sku) = compute(subscription, regional_capabilities(subscription)?, &capacity.size).await?;
        let body = json!({
            "sku": { "name": capacity.size, "tier": tier },
            "properties": {
                "createMode": mode,
                "sourceServerResourceId": restored.as_ref().map(|(source, _)| source.path()),
                "pointInTimeUTC": restored.as_ref().map(|(_, at)| at),
                "version": version,
                "administratorLogin": administrator.map(|login| &login.user),
                "administratorLoginPassword": administrator.map(|login| login.password.expose_secret()),
                "storage": storage(capacity.storage_bytes)?,
                "highAvailability": availability(capacity, &sku)?,
                "availabilityZone": subscription.location.zone,
                "network": network.map(|network| json!({ "delegatedSubnetResourceId": network.id, "privateDnsZoneArmResourceId": network.dns_zone })),
            }
        });
        subscription.put::<Self>(name, owner, body).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match change {
            Change::Resize(capacity) => {
                let (tier, sku) = compute(subscription, child(subscription, &found.identity.id, &["capabilities"])?, &capacity.size).await?;
                let keeps_nodes = found.observed.capacity.as_ref().is_some_and(|held| held.nodes == capacity.nodes);
                let standby = if keeps_nodes { None } else { availability(capacity, &sku)? };
                let properties = json!({ "highAvailability": standby, "storage": storage(capacity.growth(found))? });
                subscription.patch(found, request, json!({ "sku": { "name": capacity.size, "tier": tier }, "properties": properties })).await
            }
            Change::Admit(sources) => admit(subscription, found, sources, request).await,
        }
    }
}

#[async_trait]
impl Access for Subscription {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        Ok(Connection { endpoint: reachable(server, PROVIDER, private)?, login: None, database: Some("postgres".to_owned()), authority: None })
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let held = children::<ServerBackup>(self, server, "backups").await?;
        let completed = held.into_iter().filter_map(|backup| backup.properties?.completed_time);
        Ok(completed.map(|at| Backup { id: at.to_string(), created_at: Some(at), bytes: None, ready: true }).collect())
    }
}

fn storage(bytes: Option<NonZero<u64>>) -> Result<Option<Value>, ProviderError> { bytes.map(|bytes| Ok(json!({ "storageSizeGB": PROVIDER.gibibytes::<u32>(bytes)? }))).transpose() }

fn availability(capacity: &Capacity, sku: &Sku) -> Result<Option<Value>, ProviderError> {
    let unsupported = || PROVIDER.refuse(capacity, Refusal::Unsupported("Azure keeps no standby of this size there"));
    let mode = has_standby(capacity, PROVIDER)?.map(|standby| if standby { sku.standby() } else { Some("Disabled") });
    mode.map(|mode| mode.map(|mode| json!({ "mode": mode })).ok_or_else(unsupported)).transpose()
}

fn child(subscription: &Subscription, server: &str, path: &[&str]) -> Result<Url, ProviderError> {
    let mut url = subscription.url(SERVERS, server)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, server))?.extend(path);
    Ok(url)
}

async fn children<P>(subscription: &Subscription, server: &str, kind: &str) -> Result<Vec<Resource<P>>, ProviderError>
where P: DeserializeOwned + Send + 'static {
    subscription.client.list(child(subscription, server, &[kind])?).try_collect().await
}

async fn rules(subscription: &Subscription, server: &str) -> Result<BTreeMap<String, FirewallRule>, ProviderError> {
    let held = children::<FirewallRule>(subscription, server, "firewallRules").await?;
    held.into_iter().map(|rule| rule.name.clone().zip(rule.properties).ok_or_else(|| rule.incomplete())).collect()
}

async fn admit(subscription: &Subscription, found: &Observation<Server>, sources: &BTreeSet<Source>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
    let server = &found.identity.id;
    found.observed.network.is_none().ok_or_else(|| PROVIDER.refuse(server, Refusal::Unsupported("a server on a private network has no firewall")))?;
    let (kept, closed) = rules(subscription, server).await?.into_iter().partition::<BTreeMap<_, _>, _>(|(_, rule)| rule.sources().is_subset(sources));
    let admitted = kept.into_values().flat_map(FirewallRule::sources).collect::<BTreeSet<_>>();
    let opened = sources.difference(&admitted).map(|source| {
        let rule = FirewallRule::try_from(source)?;
        Ok((format!("admit-{}-{}", rule.start.to_bits(), rule.end.to_bits()), Some(rule)))
    });
    let opened = opened.collect::<Result<Vec<_>, ProviderError>>()?;
    let changes = closed.into_keys().map(|name| (name, None)).chain(opened).collect::<BTreeMap<_, _>>();
    let ordered = changes.into_iter().sorted_by_key(|(_, rule)| rule.is_none());
    stream::iter(ordered)
        .map(Ok)
        .try_fold(None, async |earlier, (name, rule)| {
            let (url, body) = (child(subscription, server, &["firewallRules", &name])?, rule.map(|rule| json!({ "properties": rule })));
            let method = if body.is_some() { Method::Put } else { Method::Delete };
            subscription.client.change(method, &url, None, request, body.as_ref()).await.map(|started| started.or(earlier))
        })
        .await
}
