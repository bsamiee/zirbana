use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::{Method, Url};
use futures::future::{OptionFuture, join};
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Subnets};
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, ResourceType, Subscription};
use zirbana_accounts::{Kind, Observation, Operation, Provider, ProviderError, Refusal, Submission, present};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Origin, Request, Role, Server, Source, State, check_engine, has_standby, reachable};
use crate::offers::azure::{SERVERS, compute, regional_capabilities};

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

    fn admitting(source: &Source) -> Result<Self, ProviderError> {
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

    fn id(_: &Subscription, request: &Request<'_>, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(request.name.to_owned())) }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let (id, server) = (native.path()?, native.decode::<FlexibleServer>()?);
        let sources = match server.network.delegated_subnet_resource_id {
            Some(_) => None,
            None => present(rules(subscription, id).await)?.map(|held| held.into_values().flatten().collect()),
        };
        let is_replicated = server.high_availability.mode.is_some_and(|mode| mode != "Disabled");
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
            capacity: native.sku.as_ref().and_then(|sku| sku.name.clone()).map(|size| Capacity::observed(size, is_replicated, server.storage.gibibytes)),
            state: server.state.map(|state| if state == "Dropping" { State::Deleting } else { State::Native(state) }),
            role,
            zone: server.availability_zone.filter(|zone| !zone.is_empty()),
            network: server.network.delegated_subnet_resource_id,
            sources,
            endpoints: server.fully_qualified_domain_name.map(|host| Endpoint { host, port: 5432, role, private, tls: None }).into_iter().collect(),
            connection_name: None,
        };
        let created = native.rest.get("systemData").and_then(|system| system.get("createdAt")?.as_str()).unwrap_or(id).to_owned();
        Ok(Observation { ready, failure, ..native.observe(Some(created), None, observed)? })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        check_engine(&request, PROVIDER)?;
        let Request { name, origin, capacity, network, sources, .. } = request;
        let is_closed = sources.is_none_or(|stated| stated.is_empty() && network.is_none());
        is_closed.ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("a public server admits networks once it exists, and a private one has no firewall")))?;
        let restored = |server: &str, at: Value| {
            let source = subscription.url(SERVERS, server)?;
            Ok::<_, ProviderError>((vec![("sourceServerResourceId", source.path().into()), ("pointInTimeUTC", at)], Some(source)))
        };
        let (stated, source) = match origin {
            Origin::Empty { administrator: None, .. } => Err(PROVIDER.refuse(name, "creating a server needs its administrator")),
            Origin::Empty { edition: Some(edition), .. } => Err(PROVIDER.refuse(edition, Refusal::Unsupported("Azure has one edition of PostgreSQL, and the size selects its tier"))),
            Origin::Empty { version, administrator: Some(Login { user, password }), .. } =>
                Ok((vec![("version", json!(version)), ("administratorLogin", json!(user)), ("administratorLoginPassword", json!(password.expose_secret()))], None)),
            _ if capacity.storage_bytes.is_some() || has_standby(capacity, PROVIDER)? == Some(true) =>
                Err(PROVIDER.refuse(capacity, Refusal::Unsupported("a restored server starts with the storage of its source and no standby"))),
            Origin::Backup { server, backup } => restored(server, json!(backup)),
            Origin::Time { server, at } => restored(server, json!(at)),
        }?;
        let original = OptionFuture::from(source.as_ref().map(|url| subscription.client.find::<Value>(url)));
        let (original, sizing) = join(original, sized(subscription, regional_capabilities(subscription)?, capacity, None)).await;
        let mode = original.transpose()?.map_or("Create", |held| held.map_or("ReviveDropped", |_| "PointInTimeRestore"));
        let (sku, standby) = sizing?;
        let properties = stated.into_iter().chain([
            ("createMode", json!(mode)),
            ("storage", json!(storage(capacity.storage_bytes)?)),
            ("highAvailability", json!(standby)),
            ("availabilityZone", json!(subscription.location.zone)),
            ("network", json!(network.map(|network| json!({ "delegatedSubnetResourceId": network.id, "privateDnsZoneArmResourceId": network.dns_zone })))),
        ]);
        subscription.put::<Self>(name, owner, json!({ "sku": sku, "properties": properties.collect::<Value>() })).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match change {
            Change::Resize(capacity) => {
                let capabilities = child(subscription, &found.identity.id, &["capabilities"])?;
                let (sku, standby) = sized(subscription, capabilities, capacity, found.observed.capacity.as_ref()).await?;
                let properties = json!({ "highAvailability": standby, "storage": storage(capacity.growth(found))? });
                subscription.patch(found, request, json!({ "sku": sku, "properties": properties })).await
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

async fn sized(subscription: &Subscription, capabilities: Url, capacity: &Capacity, held: Option<&Capacity>) -> Result<(Option<Value>, Option<Value>), ProviderError> {
    let standby = has_standby(capacity, PROVIDER)?.filter(|_| held.is_none_or(|held| held.nodes != capacity.nodes));
    let is_read = standby == Some(true) || held.is_none_or(|held| !held.size.eq_ignore_ascii_case(&capacity.size));
    let (tier, supported) = OptionFuture::from(is_read.then(|| compute(subscription, capabilities, &capacity.size))).await.transpose()?.unzip();
    let mode = match standby {
        Some(true) => Some(supported.flatten().ok_or_else(|| PROVIDER.refuse(capacity, Refusal::Unsupported("Azure keeps no standby of this size there")))?),
        stated => stated.map(|_| "Disabled"),
    };
    Ok((tier.map(|tier| json!({ "name": capacity.size, "tier": tier })), mode.map(|mode| json!({ "mode": mode }))))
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

async fn rules(subscription: &Subscription, server: &str) -> Result<BTreeMap<String, BTreeSet<Source>>, ProviderError> {
    let held = children::<FirewallRule>(subscription, server, "firewallRules").await?;
    held.into_iter().map(|rule| rule.name.clone().zip(rule.properties.map(FirewallRule::sources)).ok_or_else(|| rule.incomplete())).collect()
}

async fn admit(subscription: &Subscription, found: &Observation<Server>, sources: &BTreeSet<Source>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
    let server = &found.identity.id;
    found.observed.network.is_none().ok_or_else(|| PROVIDER.refuse(server, Refusal::Unsupported("a server on a private network has no firewall")))?;
    let (kept, closed) = rules(subscription, server).await?.into_iter().partition::<BTreeMap<_, _>, _>(|(_, admitted)| admitted.is_subset(sources));
    let admitted = kept.into_values().flatten().collect::<BTreeSet<_>>();
    let opened = sources.difference(&admitted).map(|source| FirewallRule::admitting(source).map(|rule| (format!("admit-{}-{}", rule.start.to_bits(), rule.end.to_bits()), Some(rule))));
    let opened = opened.collect::<Result<BTreeMap<_, _>, _>>()?;
    let closed = closed.into_keys().filter(|name| !opened.contains_key(name)).map(|name| (name, None)).collect::<Vec<_>>();
    stream::iter(opened.into_iter().chain(closed))
        .map(Ok)
        .try_fold(None, async |earlier, (name, rule)| {
            let url = child(subscription, server, &["firewallRules", &name])?;
            let (method, body) = rule.map_or((Method::Delete, None), |rule| (Method::Put, Some(json!({ "properties": rule }))));
            subscription.client.change(method, &url, None, request, body.as_ref()).await.map(|started| started.or(earlier))
        })
        .await
}
