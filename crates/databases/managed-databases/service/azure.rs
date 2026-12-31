use core::{iter, net::Ipv4Addr, num::NonZero, ops::RangeInclusive, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::MIB;
use futures::{TryStreamExt, future::join, stream};
use ipnet::{IpNet, Ipv4Subnets};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use url::Host;
use uuid::Uuid;
use zirbana_accounts::azure::{Resource, ResourceType, Sku, Subscription};
use zirbana_accounts::{Condition, Deadline, Guarantees, Idempotency, Kind, Mutations, Observation, Operation, Ownership, Provider, ProviderError, Refusal, Scope, Submission, present};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::instances::{EXPIRY, capacity, expiry, marks};
use super::{DatabaseService, nonempty};
use crate::offers::{Offer, Restriction, Terms};
use crate::servers::{
    AdministratorLogin, AdministratorSource, Backup, Billing, Capabilities, Capacity, Change, CopyMethod, Copying, Endpoint, Engine, Login, Missing, Network, Origin, Point, Request, Role, Server,
    Source,
};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const SERVERS: ResourceType = ResourceType { namespace: "Microsoft.DBforPostgreSQL", name: "flexibleServers", version: "2026-10-01" };

const AZURE_SERVICES: &str = "AllowAllAzureServicesAndResourcesWithinAzureIps";

const OVERRIDDEN: &str = "user-override";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVERS]

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FlexibleServer {
    version: Option<String>,
    state: Option<String>,
    replication_role: Option<String>,
    #[serde(deserialize_with = "nonempty")]
    availability_zone: Option<String>,
    #[serde(deserialize_with = "nonempty")]
    administrator_login: Option<String>,
    fully_qualified_domain_name: Option<String>,
    storage: Option<Storage>,
    high_availability: Option<HighAvailability>,
    network: Option<ServerNetwork>,
    backup: Option<Retention>,
    #[serde(skip)]
    firewall: Option<Vec<FirewallRule>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Storage {
    #[serde(rename = "storageSizeGB")]
    gibibytes: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct HighAvailability {
    mode: Option<HighAvailabilityMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
enum HighAvailabilityMode {
    Disabled,
    SameZone,
    ZoneRedundant,
    #[serde(untagged)]
    Other(String),
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ServerNetwork {
    public_network_access: Option<String>,
    #[serde(deserialize_with = "nonempty")]
    delegated_subnet_resource_id: Option<String>,
    #[serde(deserialize_with = "nonempty")]
    private_dns_zone_arm_resource_id: Option<String>,
}

impl ServerNetwork {
    fn is_private(&self) -> Option<bool> { self.public_network_access.as_deref().map(|access| access == "Disabled") }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Retention {
    earliest_restore_date: Option<String>,
}

// --- [CHILDREN]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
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
            Source::Network(_) | Source::Machine(_) | Source::Tag(_) | Source::SecurityGroup(_) | Source::Other(_) => None,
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompletedBackup {
    completed_time: Option<String>,
}

// --- [OFFERS]

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Capability {
    name: String,
    status: Option<String>,
    reason: Option<String>,
    supported_features: Vec<Self>,
    supported_server_editions: Vec<Self>,
    supported_server_skus: Vec<Self>,
    supported_server_versions: Option<Vec<Self>>,
    supported_storage_editions: Vec<Self>,
    supported_ha_mode: Option<Vec<HighAvailabilityMode>>,
    supported_memory_per_vcore_mb: Option<u64>,
    supported_zones: Vec<String>,
    v_cores: Option<u32>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Server {
    type Native = Resource<FlexibleServer>;

    const ENDPOINT: ResourceType = SERVERS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    async fn complete(subscription: &Subscription, native: Resource<FlexibleServer>) -> Result<Resource<FlexibleServer>, ProviderError> {
        let network = native.properties.as_ref().and_then(|server| server.network.as_ref());
        let is_shut = network.is_some_and(|network| network.delegated_subnet_resource_id.is_some() || network.is_private() == Some(true));
        let rules = if is_shut { None } else { present(children::<FirewallRule>(subscription, native.path()?, "firewallRules").await)? };
        let firewall = rules.map(|rules| rules.into_iter().filter_map(|rule| rule.properties).collect());
        Ok(Resource { properties: native.properties.map(|server| FlexibleServer { firewall, ..server }), ..native })
    }

    fn observe(_: &Subscription, native: Resource<FlexibleServer>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let created = native.created_at().map(str::to_owned);
        let (expires_at, size, immutable) = (native.tag(EXPIRY).and_then(expiry), native.sku.as_ref().and_then(|sku| sku.name.clone()), created.clone().or_else(|| native.id.clone()));
        let (envelope, server) = native.into_parts()?;
        let role = match server.replication_role.as_deref() {
            Some("Primary" | "None") => Role::Primary,
            Some("AsyncReplica" | "GeoAsyncReplica") => Role::Replica,
            Some(_) | None => Role::Unknown,
        };
        let condition = match server.state.as_deref() {
            Some("Ready") => Condition::Ready,
            Some("Dropping") => Condition::Leaving,
            Some(state @ ("Disabled" | "Inaccessible" | "Stopped")) => Condition::Failed(format!("the server is {state}")),
            Some(_) | None => Condition::Pending,
        };
        let has_standby = server.high_availability.and_then(|availability| availability.mode).is_some_and(|mode| mode != HighAvailabilityMode::Disabled);
        let network = server.network.unwrap_or_default();
        let private = network.is_private();
        let host = server.fully_qualified_domain_name.and_then(|host| Host::parse(&host).ok());
        let observed = Self {
            engine: Engine::Postgres.into(),
            version: server.version,
            capacity: size.map(|size| capacity(size, has_standby, server.storage.and_then(|storage| storage.gibibytes))),
            state: server.state,
            role,
            zone: server.availability_zone,
            network: network.delegated_subnet_resource_id.map(|id| Network { id, dns_zone: network.private_dns_zone_arm_resource_id, public: false }),
            sources: server.firewall.map(|rules| rules.into_iter().flat_map(FirewallRule::sources).collect()),
            endpoints: host.map(|host| Endpoint { host, port: const { NonZero::new(5432).unwrap() }, role, private, .. }).into_iter().collect(),
            administrator: server.administrator_login.map(|user| AdministratorLogin { user, database: "postgres".to_owned(), password: AdministratorSource::Caller }),
            created_at: created.and_then(|at| at.parse().ok()),
            expires_at,
            ..
        };
        Ok(Observation { condition, ..envelope.observe(immutable, observed)? })
    }

    // --- [ORDERS]

    fn check(_: &Subscription, request: &Request<'_>) -> Result<(), ProviderError> {
        request.check(PROVIDER, Capabilities { .. })?;
        let refuse = |reason| Err(PROVIDER.refuse(request.name, Refusal::Unsupported(reason)));
        let rules = request.sources.map(firewall_rules).transpose()?.unwrap_or_default();
        match (request.origin, request.network) {
            (Origin::Empty { administrator: None, .. }, _) => refuse("a new server needs an administrator login"),
            (_, Some(Network { public: true, .. })) => refuse("a server in a virtual network has no public endpoint"),
            (_, Some(_)) if !rules.is_empty() => refuse("a private server has no firewall"),
            (Origin::Empty { .. } | Origin::Restored { .. }, _) => Ok(()),
        }
    }

    fn id(_: &Subscription, request: &Request<'_>, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(request.name.to_owned())) }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Request { origin, capacity, network, expires_at, .. } = request;
        let (login, version, capacity, restored) = match origin {
            Origin::Empty { version, administrator, .. } => (administrator, version, capacity.clone(), None),
            Origin::Restored { server, point } => {
                let source = subscription.url(SERVERS, server)?;
                let mode = subscription.client.resource::<FlexibleServer>(&source).await?.map_or("ReviveDropped", |_| "PointInTimeRestore");
                let at = point.timestamp_text().unwrap_or_else(|| Timestamp::now().to_string());
                (None, None, Capacity { nodes: None, storage_bytes: None, ..capacity.clone() }, Some((mode, source, at)))
            }
        };
        let (sku, availability, storage) = capacity_settings(subscription, subscription.region()?, &capacity).await?;
        let body = json!({
            "sku": sku,
            "tags": marks(owner, expires_at).collect::<BTreeMap<_, _>>(),
            "properties": {
                "createMode": restored.as_ref().map_or("Create", |(mode, ..)| *mode),
                "sourceServerResourceId": restored.as_ref().map(|(_, source, _)| source.path()),
                "pointInTimeUTC": restored.as_ref().map(|(.., at)| at),
                "version": version,
                "administratorLogin": login.map(|login| &login.user),
                "administratorLoginPassword": login.map(|login| login.password.expose_secret()),
                "storage": storage,
                "highAvailability": availability,
                "availabilityZone": subscription.location.zone,
                "network": network.map(|network| json!({ "delegatedSubnetResourceId": network.id, "privateDnsZoneArmResourceId": network.dns_zone })),
            }
        });
        subscription.put::<Self>(&request, owner, body).await
    }

    // --- [CHANGES]

    async fn apply(subscription: &Subscription, server: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Operation, ProviderError> {
        let id = &server.identity.id;
        match change.missing(Some(&server.observed)) {
            Missing { expires_at: Some(at), .. } => subscription.merge_tags(SERVERS, id, &marks(PROVIDER.owner(server)?, Some(at)).collect::<BTreeMap<_, _>>(), request).await,
            Missing { sources: Some(_), .. } if server.observed.sources.is_none() => Err(PROVIDER.refuse(id, Refusal::Unsupported("a private server has no firewall"))),
            Missing { sources: Some(sources), .. } => change_firewall(subscription, id, &sources, request).await,
            Missing { capacity: Some(capacity), .. } => {
                let region = server.location.region.as_deref().unwrap_or_default();
                let (sku, availability, storage) = capacity_settings(subscription, region, &capacity).await?;
                subscription.patch(server, request, json!({ "sku": sku, "properties": { "highAvailability": availability, "storage": storage } })).await
            }
            Missing { .. } => Ok(Operation::default()),
        }
    }
}

#[async_trait]
impl DatabaseService for Subscription {
    // --- [CONNECTIONS]

    async fn identity_login(&self, _: &Observation<Server>, _: &Endpoint, user: &str) -> Result<Login, ProviderError> {
        Ok(Login { user: user.to_owned(), password: self.client.token("https://ossrdbms-aad.database.windows.net/.default").await?.into() })
    }

    async fn reset_administrator(&self, server: &Observation<Server>, _: &str, password: Option<&SecretString>, request: Uuid) -> Result<Operation, ProviderError> {
        self.patch(server, request, json!({ "properties": { "administratorLoginPassword": password.map(ExposeSecret::expose_secret) } })).await
    }

    // --- [COPIES]

    fn copying(&self, server: &Observation<Server>, _: &Point) -> Result<Copying, ProviderError> {
        (server.observed.role == Role::Primary).ok_or_else(|| PROVIDER.refuse(&server.identity.id, Refusal::Unsupported("a replica has no backups. Copy its primary")))?;
        Ok(Copying { method: CopyMethod::Restore, billing: Billing { .. }, recoverable: Some(SignedDuration::from_hours(5 * 24)), .. })
    }

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError> {
        let native = <Server as Kind<Self>>::current(self, server).await?;
        let earliest = native.properties.and_then(|server| server.backup?.earliest_restore_date?.parse().ok());
        Ok(earliest.ok_or_else(|| ProviderError::incomplete(PROVIDER, &server.identity.id))?..=Timestamp::now())
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let completed = children::<CompletedBackup>(self, server, "backups").await?.into_iter().filter_map(|backup| backup.properties?.completed_time);
        let backups = completed.map(|id| {
            let created_at = id.parse().ok();
            Backup { id, created_at, bytes: None, ready: true }
        });
        Ok(backups.collect())
    }

    async fn latest(&self, _: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError> {
        let now = Timestamp::now();
        Ok((Point::Time(now), now - SignedDuration::from_mins(5)))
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
            let url = self.below(SERVERS, id, &["configurations", name], SERVERS.version)?;
            let operation = self.client.change(Method::PUT, &url, None, request, Some(&json!({ "properties": { "value": value, "source": OVERRIDDEN } }))).await?;
            self.finish(&operation, "change the PostgreSQL parameter", deadline.left()).await.map_err(ProviderError::unconfirmed)
        });
        changing.await?;
        let is_awaited = parameters(self, id).await?.values().any(|parameter| parameter.is_config_pending_restart);
        let operation = Mutations::new().then(is_awaited.then(|| self.act::<Server>(id, "restart", &[], request, None))).await?;
        self.finish(&operation, "restart the PostgreSQL server", deadline.left()).await
    }

    // --- [OFFERS]

    async fn find_offer(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (region, size) = (self.region()?, terms.size);
        let (locations, products) = join(capabilities(self, region), self.client.products(Query { service: "Azure Database for PostgreSQL", region: Some(region), .. }, terms.at)).await;
        Ok(offering(&locations?, size, terms.tier).map(|(location, edition, sku)| {
            let is_restricted = location.supported_features.iter().any(|feature| matches!(feature.name.as_str(), "Restricted" | "OfferRestricted") && feature.status.as_deref() == Some("Enabled"));
            let restriction = is_restricted.then(|| location.reason.clone().unwrap_or_else(|| format!("Subscription restricted in {region}")));
            Offer {
                engine: terms.engine,
                versions: location.supported_server_versions.as_deref().map(|versions| available(versions).map(|version| version.name.clone()).collect()),
                zones: sku.supported_zones.iter().cloned().collect(),
                storage: available(&edition.supported_storage_editions).map(|storage| storage.name.clone()).collect(),
                high_availability: sku.supported_ha_mode.as_ref().map(|modes| !modes.is_empty()),
                memory_bytes: sku.supported_memory_per_vcore_mb.zip(sku.v_cores).and_then(|(mebibytes, cores)| mebibytes.checked_mul(MIB)?.checked_mul(cores.into())),
                vcpus: sku.v_cores,
                estimate: estimate(size, sku.v_cores, &products),
                restrictions: restriction.map(|reason| Restriction::Restricted { reason }).into_iter().collect(),
                ..
            }
        }))
    }
}

// --- [READS]

async fn children<P>(subscription: &Subscription, server: &str, kind: &str) -> Result<Vec<Resource<P>>, ProviderError>
where P: DeserializeOwned + Send + 'static {
    subscription.client.rows(subscription.below(SERVERS, server, &[kind], SERVERS.version)?).try_collect().await
}

async fn parameters(subscription: &Subscription, server: &str) -> Result<BTreeMap<String, Parameter>, ProviderError> {
    let listed = children::<Parameter>(subscription, server, "configurations").await?;
    Ok(listed.into_iter().filter_map(|parameter| Some((parameter.name?, parameter.properties?))).collect())
}

async fn capacity_settings(
    subscription: &Subscription,
    region: &str,
    Capacity { size, nodes, storage_bytes, .. }: &Capacity,
) -> Result<(Sku, Option<HighAvailability>, Option<Storage>), ProviderError> {
    let (locations, refuse) = (capabilities(subscription, region).await?, |reason| PROVIDER.refuse(size, Refusal::Unsupported(reason)));
    let (_, edition, sku) = offering(&locations, size, None).ok_or_else(|| refuse("the region lists no such server size"))?;
    let standby = || [HighAvailabilityMode::ZoneRedundant, HighAvailabilityMode::SameZone].into_iter().find(|mode| sku.supported_ha_mode.iter().flatten().contains(mode));
    let mode = nodes.map(|nodes| if nodes.get() > 1 { standby().ok_or_else(|| refuse("the size lists no standby mode")) } else { Ok(HighAvailabilityMode::Disabled) }).transpose()?;
    let gibibytes = storage_bytes.map(|bytes| PROVIDER.gibibytes(bytes)).transpose()?;
    let sku = Sku { name: Some(size.clone()), tier: Some(edition.name.clone()) };
    Ok((sku, mode.map(|mode| HighAvailability { mode: Some(mode) }), gibibytes.map(|gibibytes| Storage { gibibytes: Some(gibibytes) })))
}

// --- [OFFERS]

async fn capabilities(subscription: &Subscription, region: &str) -> Result<Arc<[Capability]>, ProviderError> {
    let read = async || {
        let url = subscription.resource_url(["providers", SERVERS.namespace, "locations", region, "capabilities"], SERVERS.version)?;
        subscription.client.rows::<Capability>(url).try_collect::<Vec<_>>().await.map(Arc::from)
    };
    subscription.client.cache.get(&format!("{}/{region}", subscription.id), read).await
}

fn available(capabilities: &[Capability]) -> impl Iterator<Item = &Capability> { capabilities.iter().filter(|capability| matches!(capability.status.as_deref(), None | Some("Available" | "Default"))) }

fn offering<'locations>(locations: &'locations [Capability], size: &str, tier: Option<&str>) -> Option<(&'locations Capability, &'locations Capability, &'locations Capability)> {
    let editions = available(locations).flat_map(|location| available(&location.supported_server_editions).map(move |edition| (location, edition)));
    editions.filter(|(_, edition)| tier.is_none_or(|tier| edition.name.eq_ignore_ascii_case(tier))).find_map(|(location, edition)| {
        let sku = available(&edition.supported_server_skus).find(|sku| sku.name.eq_ignore_ascii_case(size))?;
        Some((location, edition, sku))
    })
}

fn estimate(size: &str, cores: Option<u32>, products: &Result<Arc<[Product]>, ProviderError>) -> Estimate {
    let shape = size.trim_start_matches("Standard_");
    let whole = Estimate::new(size, products, |product| product.has("armSkuName", size) || product.has("armSkuName", shape));
    let Some(cores) = cores.filter(|_| whole.prices.is_empty()) else { return whole };
    let series = shape.split_once('_').map_or_else(|| shape.to_owned(), |(family, version)| format!("{}{version}", family.replace(|letter: char| letter.is_ascii_digit(), "")));
    let is_of_series = |product: &Product| product.attribute("productName").is_some_and(|name| name.split(' ').any(|word| word.eq_ignore_ascii_case(&series)));
    Estimate::new(size, products, |product| product.has("skuName", "1 vCore") && is_of_series(product)).times(cores.into())
}

// --- [FIREWALL]

fn firewall_rules(sources: &BTreeSet<Source>) -> Result<Vec<FirewallRule>, ProviderError> {
    Source::rules(sources, PROVIDER, "a firewall rule admits an IPv4 network by its first address", FirewallRule::admitting)
}

async fn change_firewall(subscription: &Subscription, server: &str, desired: &BTreeSet<Source>, request: Uuid) -> Result<Operation, ProviderError> {
    let current = children::<FirewallRule>(subscription, server, "firewallRules").await?;
    let current = current.into_iter().map(|rule| Some((rule.name?, rule.properties?.sources()))).collect::<Option<Vec<_>>>().ok_or_else(|| ProviderError::incomplete(PROVIDER, server))?;
    let (leaving, retained): (Vec<_>, Vec<_>) = current.into_iter().partition(|(_, sources)| sources.iter().any(|source| !desired.contains(source)));
    let admitted = retained.into_iter().flat_map(|(_, sources)| sources).collect::<BTreeSet<_>>();
    let opened = firewall_rules(desired)?.into_iter().filter(|rule| rule.sources().iter().any(|source| !admitted.contains(source)));
    let changes = iter::chain(opened.map(|rule| (rule.name(), Some(rule))), leaving.into_iter().map(|(name, _)| (name, None)));
    let sending = changes.unique_by(|(name, _)| name.clone()).map(async |(name, rule)| {
        let url = subscription.below(SERVERS, server, &["firewallRules", &name], SERVERS.version)?;
        let (method, body) = rule.map_or((Method::DELETE, None), |rule| (Method::PUT, Some(json!({ "properties": rule }))));
        subscription.client.change(method, &url, None, request, body.as_ref()).await
    });
    Mutations::new().then_each(sending).await
}
