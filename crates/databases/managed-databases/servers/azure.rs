use core::{net::Ipv4Addr, ops::RangeInclusive, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{TryStreamExt, future::OptionFuture, stream};
use ipnet::{IpNet, Ipv4Subnets};
use jiff::{SignedDuration, Timestamp};
use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, ResourceType, Subscription};
use zirbana_accounts::{Deadline, Guarantees, Idempotency, Kind, MutationBatch, Observation, Operation, Ownership, Provider, ProviderError, Refusal, Scope, Submission, present};

use super::connections::UNRECORDED;
use super::encoding::{EXPIRY, POSTGRES_PORT, access_rules, expiry, parse_host};
use super::orders::Missing;
use super::tags::marks;
use super::{
    Access, AdministratorLogin, AdministratorSource, Backup, Billing, Capacity, Change, CopyMethod, Copying, Endpoint, Engine, Login, Network, Origin, Point, Principal, Request, Role, Server, Source,
    State, Trust,
};
use crate::offers::azure::{SERVERS, sku_settings};
use crate::pools::Pooling;

// --- [VALUES] --------------------------------------------------------------------------

const AZURE_SERVICES: &str = "AllowAllAzureServicesAndResourcesWithinAzureIps";

const OVERRIDDEN: &str = "user-override";

const LOG_DELAY: SignedDuration = SignedDuration::from_mins(5);

const REVIVAL: SignedDuration = SignedDuration::from_hours(5 * 24);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
struct FirewallRule {
    #[serde(rename = "startIpAddress")]
    start: Ipv4Addr,
    #[serde(rename = "endIpAddress")]
    end: Ipv4Addr,
}

impl FirewallRule {
    const AZURE: Self = Self { start: Ipv4Addr::UNSPECIFIED, end: Ipv4Addr::UNSPECIFIED };

    fn admitting(source: &Source) -> Option<Self> {
        match source {
            Source::Network(IpNet::V4(network)) if network.trunc() == *network => Some(Self { start: network.network(), end: network.broadcast() }),
            Source::Other(name) if name == AZURE_SERVICES => Some(Self::AZURE),
            _ => None,
        }
    }

    fn name(self) -> String { if self == Self::AZURE { AZURE_SERVICES.to_ascii_lowercase() } else { format!("admit-{}-{}", self.start.to_bits(), self.end.to_bits()) } }

    fn sources(self) -> Vec<Source> {
        if self == Self::AZURE { vec![Source::Other(AZURE_SERVICES.to_owned())] } else { Ipv4Subnets::new(self.start, self.end, 0).map(|subnet| Source::Network(subnet.into())).collect() }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Parameter {
    value: Option<String>,
    source: Option<String>,
    #[serde(default)]
    is_read_only: bool,
    #[serde(default)]
    is_config_pending_restart: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Server {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = SERVERS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn id(_: &Subscription, request: &Request<'_>, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(request.name.to_owned())) }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let (id, properties) = (native.path()?, native.properties.as_ref().ok_or_else(|| native.incomplete())?);
        let text = |path: &str| properties.pointer(path)?.as_str().filter(|stated| !stated.is_empty()).map(str::to_owned);
        let network = text("/network/delegatedSubnetResourceId").map(|id| Network { id, dns_zone: text("/network/privateDnsZoneArmResourceId"), public: false });
        let is_closed = network.is_some() || text("/network/publicNetworkAccess").is_some_and(|access| access == "Disabled");
        let rules = if is_closed { None } else { present(list_children::<FirewallRule>(subscription, id, "firewallRules").await)? };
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
        let created = native.rest.get("systemData").and_then(|system| system.get("createdAt")?.as_str());
        let observed = Self {
            engine: Engine::Postgres.into(),
            version: text("/version"),
            capacity: native.sku.as_ref().and_then(|sku| sku.name.clone()).map(|size| Capacity::from_gibibytes(size, has_standby, storage)),
            state: status.map(|status| if status == "Dropping" { State::Deleting } else { State::Native(status) }),
            role,
            zone: text("/availabilityZone"),
            network,
            sources: rules.map(|rules| rules.into_iter().filter_map(|rule| rule.properties).flat_map(FirewallRule::sources).collect()),
            endpoints: text("/fullyQualifiedDomainName").and_then(|host| parse_host(&host)).map(|host| Endpoint { host, port: POSTGRES_PORT, role, private, .. }).into_iter().collect(),
            administrator: text("/administratorLogin").map(|user| AdministratorLogin { user, database: "postgres".to_owned(), password: AdministratorSource::Caller }),
            created_at: created.and_then(|at| at.parse().ok()),
            expires_at: native.tag(EXPIRY).and_then(expiry),
            ..
        };
        let created = created.unwrap_or(id).to_owned();
        Ok(Observation { ready, failure, ..native.observe(Some(created), observed)? })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (subscription as &dyn Access).supports(&request)?;
        let Request { origin, capacity, network, expires_at, .. } = request;
        let (version, administrator, restored) = match origin {
            Origin::Empty { version, administrator, .. } => (version, administrator, None),
            Origin::Restored { server, point } => (None, None, Some((subscription.url(SERVERS, server)?, point.timestamp_text().unwrap_or_else(|| Timestamp::now().to_string())))),
        };
        let mode = match &restored {
            None => "Create",
            Some((source, _)) => subscription.client.find::<Value>(source).await?.map_or("ReviveDropped", |_| "PointInTimeRestore"),
        };
        let ordered = match origin {
            Origin::Empty { .. } => capacity.clone(),
            Origin::Restored { .. } => Capacity { size: capacity.size.clone(), nodes: None, storage_bytes: None, .. },
        };
        let [sku, availability, storage] = capacity_settings(subscription, subscription.region()?, &ordered, None).await?;
        let body = json!({
            "sku": sku,
            "tags": marks(owner, expires_at).collect::<BTreeMap<_, _>>(),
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

    async fn apply(subscription: &Subscription, server: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &server.identity.id;
        match change.missing(Some(&server.observed)) {
            Missing { expires_at: Some(at), .. } => {
                let tags = marks(Provider::Azure.owner(server)?, Some(at)).collect::<BTreeMap<_, _>>();
                subscription.client.tag(&subscription.url(SERVERS, id)?, "Merge", &tags, request).await.map(|()| None)
            }
            Missing { sources: Some(_), .. } if server.observed.sources.is_none() => Err(Provider::Azure.refuse(id, Refusal::Unsupported("a private server has no firewall"))),
            Missing { sources: Some(sources), .. } => change_firewall(subscription, id, &sources, request).await,
            Missing { capacity: Some(capacity), .. } => {
                let region = server.location.region.as_deref().unwrap_or_default();
                let [sku, availability, storage] = capacity_settings(subscription, region, capacity, server.observed.capacity.as_ref()).await?;
                subscription.patch(server, request, json!({ "sku": sku, "properties": { "highAvailability": availability, "storage": storage } })).await
            }
            Missing { .. } => Ok(None),
        }
    }
}

#[async_trait]
impl Access for Subscription {
    fn encodes(&self, request: &Request<'_>) -> Result<(), ProviderError> {
        let refuse = |reason| Err(Provider::Azure.refuse(request.name, Refusal::Unsupported(reason)));
        let rules = request.sources.map(firewall_rules).transpose()?.unwrap_or_default();
        match (request.origin, request.network) {
            (Origin::Empty { administrator: None, .. }, _) => refuse("a new server needs an administrator login"),
            (_, Some(Network { public: true, .. })) => refuse("a server in a virtual network has no public endpoint"),
            (_, Some(_)) if !rules.is_empty() => refuse("a private server has no firewall"),
            (Origin::Empty { .. } | Origin::Restored { .. }, _) => request.capacity.resize_settings::<u32>(None, Provider::Azure).map(drop),
        }
    }

    async fn trust(&self, _: &Observation<Server>) -> Result<Trust, ProviderError> { Ok(Trust::PublicRoots) }

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError> {
        let native = self.client.resource::<Value>(&self.url(SERVERS, &server.identity.id)?).await?.and_then(|native| native.properties);
        let earliest = native.and_then(|properties| properties.pointer("/backup/earliestRestoreDate")?.as_str()?.parse().ok());
        Ok(earliest.ok_or_else(|| ProviderError::incomplete(Provider::Azure, &server.identity.id))?..=Timestamp::now())
    }

    async fn login(&self, _: &Observation<Server>, _: &Endpoint, principal: Principal<'_>) -> Result<Option<Login>, ProviderError> {
        match principal {
            Principal::Administrator => Ok(None),
            Principal::Identity(user) => Ok(Some(Login { user: user.to_owned(), password: self.client.token("https://ossrdbms-aad.database.windows.net/.default").await?.into() })),
        }
    }

    async fn reset_administrator(&self, server: &Observation<Server>, _: &str, password: Option<&SecretString>, request: Uuid, within: Duration) -> Result<(), ProviderError> {
        let password = password.ok_or_else(|| Provider::Azure.refuse(&server.identity.id, Refusal::State(UNRECORDED)))?;
        let operation = self.patch(server, request, json!({ "properties": { "administratorLoginPassword": password.expose_secret() } })).await?;
        self.finish(operation.as_ref(), "set the password of the database administrator", within).await
    }

    fn copying(&self, server: &Observation<Server>, _: &Point) -> Result<Copying, ProviderError> {
        (server.observed.role == Role::Primary).ok_or_else(|| Provider::Azure.refuse(&server.identity.id, Refusal::Unsupported("a replica has no backups. Copy its primary")))?;
        Ok(Copying { method: CopyMethod::Restore, billing: Billing { .. }, recoverable: Some(REVIVAL), .. })
    }

    async fn parameters(&self, server: &Observation<Server>) -> Result<BTreeMap<String, String>, ProviderError> {
        let changed = parameters(self, &server.identity.id).await?.into_iter().filter(|(_, parameter)| !parameter.is_read_only && parameter.source.as_deref() == Some(OVERRIDDEN));
        Ok(changed.filter_map(|(name, parameter)| Some((name, parameter.value?))).collect())
    }

    async fn configure(&self, server: &Observation<Server>, desired: &BTreeMap<String, String>, request: Uuid, within: Duration) -> Result<(), ProviderError> {
        let (id, deadline) = (&server.identity.id, Deadline::after(within));
        let current = parameters(self, id).await?;
        let changing = desired.iter().filter(|(name, value)| current.get(*name).and_then(|parameter| parameter.value.as_ref()) != Some(*value)).map(Ok);
        let changing = stream::iter(changing).try_for_each(async |(name, value)| {
            let url = self.url(ResourceType { name: "flexibleServers/configurations", ..SERVERS }, &format!("{id}/configurations/{name}"))?;
            let operation = self.client.change(Method::PUT, &url, None, request, Some(&json!({ "properties": { "value": value, "source": OVERRIDDEN } }))).await?;
            self.finish(operation.as_ref(), "change the PostgreSQL parameter", deadline.left()).await.map_err(ProviderError::unconfirmed)
        });
        changing.await?;
        let is_awaited = parameters(self, id).await?.values().any(|parameter| parameter.is_config_pending_restart);
        let restarting = OptionFuture::from(is_awaited.then(|| self.act::<Server>(id, "restart", &[], request, None))).await.transpose()?;
        self.finish(restarting.flatten().as_ref(), "restart the PostgreSQL server", deadline.left()).await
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

    async fn latest(&self, _: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError> {
        let now = Timestamp::now();
        Ok((Point::Time(now), now - LOG_DELAY))
    }
}

impl Pooling for Subscription {}

async fn parameters(subscription: &Subscription, server: &str) -> Result<BTreeMap<String, Parameter>, ProviderError> {
    let listed = list_children::<Parameter>(subscription, server, "configurations").await?;
    Ok(listed.into_iter().filter_map(|parameter| Some((parameter.name?, parameter.properties?))).collect())
}

async fn capacity_settings(subscription: &Subscription, region: &str, capacity: &Capacity, current: Option<&Capacity>) -> Result<[Value; 3], ProviderError> {
    let (standby, gibibytes) = capacity.resize_settings::<u32>(current, Provider::Azure)?;
    let (tier, mode) = sku_settings(subscription, region, &capacity.size, standby).await?;
    let availability = mode.map(|mode| json!({ "mode": mode }));
    Ok([json!({ "name": capacity.size, "tier": tier }), json!(availability), json!(gibibytes.map(|gibibytes| json!({ "storageSizeGB": gibibytes })))])
}

async fn list_children<P>(subscription: &Subscription, server: &str, kind: &str) -> Result<Vec<Resource<P>>, ProviderError>
where P: DeserializeOwned + Send + 'static {
    let mut url = subscription.url(SERVERS, server)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(Provider::Azure, server))?.push(kind);
    subscription.client.rows(url).try_collect().await
}

fn firewall_rules(sources: &BTreeSet<Source>) -> Result<Vec<FirewallRule>, ProviderError> {
    access_rules(sources, Provider::Azure, "a firewall rule admits an IPv4 network by its first address", FirewallRule::admitting)
}

async fn change_firewall(subscription: &Subscription, server: &str, desired: &BTreeSet<Source>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
    let current = list_children::<FirewallRule>(subscription, server, "firewallRules").await?;
    let current = current.into_iter().map(|rule| Some((rule.name?, rule.properties?.sources()))).collect::<Option<Vec<_>>>().ok_or_else(|| ProviderError::incomplete(Provider::Azure, server))?;
    let due = firewall_changes(firewall_rules(desired)?, &current, desired);
    let sending = due.into_iter().map(|(name, rule)| change_firewall_rule(subscription, server, name, rule, request)).collect::<Vec<_>>();
    MutationBatch::default().then_each(sending).await.map(|batch| batch.operation)
}

fn firewall_changes(rules: Vec<FirewallRule>, current: &[(String, Vec<Source>)], desired: &BTreeSet<Source>) -> Vec<(String, Option<FirewallRule>)> {
    let is_open = |rule: FirewallRule, without: Option<&str>| {
        let others = || current.iter().filter(|(name, _)| Some(name.as_str()) != without);
        rule.sources().iter().all(|source| others().any(|(_, sources)| sources.contains(source)))
    };
    let open = |rule: FirewallRule| (rule.name(), Some(rule));
    let missing = rules.iter().copied().find(|rule| !is_open(*rule, None));
    match (missing, current.iter().find(|(_, sources)| sources.iter().any(|source| !desired.contains(source)))) {
        (Some(missing), _) => vec![open(missing)],
        (None, Some((leaving, _))) => rules.into_iter().filter(|rule| !is_open(*rule, Some(leaving))).map(open).chain([(leaving.clone(), None)]).collect(),
        (None, None) => Vec::new(),
    }
}

async fn change_firewall_rule(subscription: &Subscription, server: &str, name: String, rule: Option<FirewallRule>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
    let url = subscription.url(ResourceType { name: "flexibleServers/firewallRules", ..SERVERS }, &format!("{server}/firewallRules/{name}"))?;
    let (method, body) = rule.map_or((Method::DELETE, None), |rule| (Method::PUT, Some(json!({ "properties": rule }))));
    subscription.client.change(method, &url, None, request, body.as_ref()).await
}
