use core::{net::Ipv4Addr, ops::RangeInclusive, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::Method;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use ipnet::{IpNet, Ipv4Subnets};
use jiff::{SignedDuration, Timestamp};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, ResourceType, Revision, Subscription};
use zirbana_accounts::{Kind, Observation, Operation, Provider, ProviderError, Refusal, STEP_LIMIT, Scope, Submission, http::omit_nulls, present};

use super::{Access, Backup, Capacity, Change, EXPIRY, Endpoint, Engine, Login, Origin, Point, Principal, Request, Role, Server, Source, State, Trust, access_rules, expiry, marks};
use crate::offers::azure::{SERVERS, sku_settings};

// --- [VALUES] --------------------------------------------------------------------------

const AZURE_SERVICES: &str = "AllowAllAzureServicesAndResourcesWithinAzureIps";

const LOG_DELAY: SignedDuration = SignedDuration::from_mins(5);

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

    fn sources(self) -> Vec<Source> {
        if self == Self::AZURE { vec![Source::Other(AZURE_SERVICES.to_owned())] } else { Ipv4Subnets::new(self.start, self.end, 0).map(|subnet| Source::Network(subnet.into())).collect() }
    }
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
            endpoints: text("/fullyQualifiedDomainName").map(|host| Endpoint { host, port: 5432, role, private, database: Some("postgres".to_owned()), .. }).into_iter().collect(),
            administrator: text("/administratorLogin"),
            created_at: created.and_then(|at| at.parse().ok()),
            expires_at: native.tag(EXPIRY).and_then(expiry),
            ..
        };
        let created = created.unwrap_or(id).to_owned();
        Ok(Observation { ready, failure, ..native.observe(Some(created), observed)? })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        request.require_postgres(Provider::Azure)?;
        let Request { name, origin, capacity, network, sources, expires_at, .. } = request;
        let rules = sources.map(firewall_rules).transpose()?.unwrap_or_default();
        (network.is_none() || rules.is_empty()).ok_or_else(|| Provider::Azure.refuse(name, Refusal::Unsupported("a private server has no firewall")))?;
        let (version, administrator, restored) = match origin {
            Origin::Empty { administrator: None, .. } => Err(Provider::Azure.refuse(name, Refusal::Unsupported("a new server needs an administrator login"))),
            Origin::Empty { version, administrator } => Ok((version, administrator, None)),
            Origin::Restored { server, point } => {
                capacity.resize_settings::<u32>(None, Provider::Azure)?;
                Ok((None, None, Some((subscription.url(SERVERS, server)?, point.timestamp_text().unwrap_or_else(|| Timestamp::now().to_string())))))
            }
        }?;
        let mode = match &restored {
            None => "Create",
            Some((source, _)) => subscription.client.find::<Value>(source).await?.map_or("ReviveDropped", |_| "PointInTimeRestore"),
        };
        let ordered = match origin {
            Origin::Empty { .. } => capacity.clone(),
            Origin::Restored { .. } => Capacity { size: capacity.size.clone(), nodes: None, storage_bytes: None },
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
        let (id, Change { capacity, sources, expires_at, managed_administrator }) = (&server.identity.id, change.missing(&server.observed));
        let refuse = |reason| Provider::Azure.refuse(id, Refusal::Unsupported(reason));
        (!managed_administrator).ok_or_else(|| refuse("managed administrator credentials"))?;
        (sources.is_none() || server.observed.sources.is_some()).ok_or_else(|| refuse("a private server has no firewall"))?;
        let rules = sources.map(firewall_rules).transpose()?;
        let region = server.location.region.as_deref().unwrap_or_default();
        let sizing = capacity.map(async |capacity| capacity_settings(subscription, region, capacity, server.observed.capacity.as_ref()).await);
        let settings = OptionFuture::from(sizing).await.transpose()?;
        let is_first_resize = expires_at.is_none() && rules.is_none();
        if let Some(at) = expires_at {
            let tags = marks(Provider::Azure.owner(server)?, Some(at)).collect::<BTreeMap<_, _>>();
            subscription.client.tag(&subscription.url(SERVERS, id)?, "Merge", &tags, request).await?;
        }
        if let Some(rules) = rules {
            replace_firewall_rules(subscription, id, &rules, request).await.map_err(|error| if expires_at.is_some() { error.unconfirmed() } else { error })?;
        }
        let Some([sku, availability, storage]) = settings else { return Ok(None) };
        let body = json!({ "sku": sku, "properties": { "highAvailability": availability, "storage": storage } });
        let url = subscription.url(SERVERS, id)?;
        let resizing = subscription.client.change(Method::Patch, &url, server.revision.as_deref().filter(|_| is_first_resize).map(Revision::Match), request, Some(&omit_nulls(body))).await;
        resizing.map_err(|error| if is_first_resize { error } else { error.unconfirmed() })
    }
}

#[async_trait]
impl Access for Subscription {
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

    async fn reset_administrator(&self, server: &Observation<Server>, login: &Login, request: Uuid, within: Duration) -> Result<(), ProviderError> {
        let operation = self.patch(server, request, json!({ "properties": { "administratorLoginPassword": login.password.expose_secret() } })).await?;
        self.finish(operation.as_ref(), "set the password of the database administrator", within).await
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

fn firewall_rules(sources: &BTreeSet<Source>) -> Result<BTreeMap<String, FirewallRule>, ProviderError> {
    let opening = |source: &Source| match source {
        Source::Network(IpNet::V4(network)) if network.trunc() == *network => {
            let rule = FirewallRule { start: network.network(), end: network.broadcast() };
            Some((format!("admit-{}-{}", rule.start.to_bits(), rule.end.to_bits()), rule))
        }
        Source::Other(name) if name == AZURE_SERVICES => Some((AZURE_SERVICES.to_ascii_lowercase(), FirewallRule::AZURE)),
        _ => None,
    };
    access_rules(sources, Provider::Azure, "a firewall rule admits an IPv4 network by its first address", opening)
}

async fn replace_firewall_rules(subscription: &Subscription, server: &str, desired: &BTreeMap<String, FirewallRule>, request: Uuid) -> Result<(), ProviderError> {
    let current = list_children::<FirewallRule>(subscription, server, "firewallRules").await?;
    let current = current
        .into_iter()
        .map(|rule| {
            let missing = || ProviderError::incomplete(Provider::Azure, server);
            Ok::<_, ProviderError>((rule.name.ok_or_else(missing)?.to_ascii_lowercase(), rule.properties.ok_or_else(missing)?))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let opened = desired.iter().filter(|(name, rule)| current.get(*name) != Some(*rule)).map(|(name, rule)| (name.clone(), Some(*rule)));
    let closed = current.keys().filter(|name| !desired.contains_key(*name)).map(|name| (name.clone(), None));
    stream::iter(opened.chain(closed).enumerate())
        .map(Ok)
        .try_for_each(async |(index, (name, rule))| {
            let url = subscription.url(ResourceType { name: "flexibleServers/firewallRules", ..SERVERS }, &format!("{server}/firewallRules/{name}"))?;
            let (method, body) = rule.map_or((Method::Delete, None), |rule| (Method::Put, Some(json!({ "properties": rule }))));
            match subscription.client.change(method, &url, None, request, body.as_ref()).await {
                Ok(operation) => subscription.finish(operation.as_ref(), "change the PostgreSQL firewall rule", STEP_LIMIT).await.map_err(ProviderError::unconfirmed),
                Err(error) if index == 0 => Err(error),
                Err(error) => Err(error.unconfirmed()),
            }
        })
        .await
}
