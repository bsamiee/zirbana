use core::{future::ready, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use base64::prelude::BASE64_STANDARD;
use bytesize::{GB, GIB, MIB};
use futures::{StreamExt, TryStreamExt, future::join, stream};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use reqwest::Method;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Host;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{self, Team, marked, marks, owner_tag};
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Identity, Kind, Location, Lookup, Mutations, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Resource, Scope,
    Submission, Supplier, http::omit_nulls,
};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::{DatabaseService, Trust, nonempty};
use crate::offers::{Offer, Terms};
use crate::pools::{self, MODE, Pool};
use crate::servers::{
    AdministratorLogin, AdministratorSource, Backup, Billing, Capabilities, Capacity, Change, CopyMethod, Copying, Endpoint, Engine, Firewall, Login, Missing, Network, Origin, Point, Request, Role,
    Server, Software, Source,
};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const CAPABILITIES: Capabilities = Capabilities {
    engines: &[Engine::Postgres, Engine::Valkey],
    administrator: AdministratorSource::Supplier,
    firewall: Firewall::OpenWithoutSources,
    opens_alone: true,
    most_nodes: NonZero::<u32>::MAX,
    ..
};

const ADVANCED: &str = "advanced_pg";
const EXPIRY: &str = "expires-at";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLUSTERS]

#[derive(Debug, Clone, Deserialize)]
pub struct Cluster {
    id: String,
    name: Option<String>,
    engine: Option<String>,
    version: Option<String>,
    size: Option<String>,
    num_nodes: Option<NonZero<u32>>,
    storage_size_mib: Option<u64>,
    region: Option<String>,
    status: Option<String>,
    created_at: Option<Timestamp>,
    #[serde(default, deserialize_with = "nonempty")]
    private_network_uuid: Option<String>,
    tags: Option<Vec<String>>,
    rules: Option<Vec<FirewallRule>>,
    connection: Option<Credentials>,
    private_connection: Option<Credentials>,
    standby_connection: Option<Credentials>,
    standby_private_connection: Option<Credentials>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct FirewallRule {
    #[serde(rename = "type")]
    kind: String,
    value: String,
}

impl FirewallRule {
    fn admitting(source: &Source) -> Option<Self> {
        let (kind, value) = match source {
            Source::Network(IpNet::V4(network)) if network.prefix_len() == network.max_prefix_len() => ("ip_addr", network.addr().to_string()),
            Source::Network(IpNet::V4(network)) => ("ip_addr", network.to_string()),
            Source::Machine(id) => ("droplet", id.clone()),
            Source::Tag(tag) => ("tag", tag.clone()),
            Source::Other(rule) => rule.split_once(':').map(|(kind, value)| (kind, value.to_owned()))?,
            Source::Network(IpNet::V6(_)) | Source::SecurityGroup(_) => return None,
        };
        Some(Self { kind: kind.to_owned(), value })
    }
}

impl From<FirewallRule> for Source {
    fn from(FirewallRule { kind, value }: FirewallRule) -> Self {
        match kind.as_str() {
            "ip_addr" => Self::from(value),
            "droplet" => Self::Machine(value),
            "tag" => Self::Tag(value),
            _ => Self::Other(format!("{kind}:{value}")),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Credentials {
    host: Option<String>,
    port: Option<u16>,
    #[serde(default, deserialize_with = "nonempty")]
    user: Option<String>,
    password: Option<SecretString>,
    #[serde(default, deserialize_with = "nonempty")]
    database: Option<String>,
}

impl Credentials {
    fn endpoint(&self, role: Role, private: bool) -> Option<Endpoint> {
        let (host, port) = (Host::parse(self.host.as_deref()?).ok()?, NonZero::new(self.port?)?);
        Some(Endpoint { host, port, role, private: Some(private), .. })
    }
}

#[derive(Deserialize)]
struct BackupRecord {
    created_at: Timestamp,
    size_gigabytes: Option<Decimal>,
}

#[derive(Deserialize)]
struct Certificate {
    certificate: String,
}

// --- [POOLS]

#[derive(Deserialize)]
struct ConnectionPool {
    name: Option<String>,
    mode: String,
    db: String,
    user: Option<String>,
    size: NonZero<u32>,
    connection: Option<Credentials>,
    private_connection: Option<Credentials>,
}

impl ConnectionPool {
    fn observe(self, server: &str) -> Result<Observation<Pool>, ProviderError> {
        let name = self.name.ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("a pool of {server}")))?;
        let connections = [(&self.connection, false), (&self.private_connection, true)];
        let endpoints = connections.into_iter().filter_map(|(access, private)| access.as_ref()?.endpoint(Role::Primary, private)).collect();
        let connection_name = self.connection.and_then(|access| access.database).unwrap_or_else(|| name.clone());
        let Identity { id, immutable } = Pool::identity(server, &name, &self.mode, self.user.as_deref());
        let condition = if self.mode == MODE { Condition::Ready } else { Condition::Failed(format!("it pools by {}", self.mode)) };
        let (owner, pool) = (Owner::named("pool", &name), Pool { server: server.to_owned(), database: self.db, user: self.user, size: self.size, endpoints, connection_name });
        Ok(Observation { name: Some(name), ..Observation::new(id, immutable, owner, condition, pool) })
    }
}

// --- [OFFERS]

#[derive(Deserialize)]
struct DatabaseOptions {
    options: BTreeMap<String, EngineOptions>,
    version_availability: BTreeMap<String, Option<Vec<VersionAvailability>>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct EngineOptions {
    regions: BTreeSet<String>,
    versions: BTreeSet<String>,
    layouts: Vec<ClusterLayout>,
}

#[derive(Deserialize)]
struct ClusterLayout {
    num_nodes: u32,
    sizes: BTreeSet<String>,
}

#[derive(Deserialize)]
struct VersionAvailability {
    version: String,
    end_of_availability: Option<Timestamp>,
    end_of_life: Option<Timestamp>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CLUSTERS]

#[async_trait]
impl Kind<Team> for Server {
    type Native = Cluster;

    const ENDPOINT: digitalocean::Endpoint = digitalocean::Endpoint { collection: |_| "databases", listings: &[("databases", &[])], tagged_as: Some("database") };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> Capabilities { CAPABILITIES }

    async fn complete(team: &Team, cluster: Cluster) -> Result<Cluster, ProviderError> {
        match cluster.rules {
            None if cluster.status.as_deref() == Some("online") => {
                let rules = team.client.find::<Option<Vec<FirewallRule>>>(["databases", &cluster.id, "firewall"]).await?.map(Option::unwrap_or_default);
                Ok(Cluster { rules, ..cluster })
            }
            Some(_) | None => Ok(cluster),
        }
    }

    fn observe(_: &Team, cluster: Cluster, (): &()) -> Result<Observation<Self>, ProviderError> {
        let connections = [
            (&cluster.connection, Role::Primary, false),
            (&cluster.private_connection, Role::Primary, true),
            (&cluster.standby_connection, Role::Replica, false),
            (&cluster.standby_private_connection, Role::Replica, true),
        ];
        let endpoints = connections.into_iter().filter_map(|(access, role, private)| access.as_ref()?.endpoint(role, private)).collect();
        let storage_bytes = cluster.storage_size_mib.and_then(|mib| mib.checked_mul(MIB)).and_then(NonZero::new);
        let expiries = marks(cluster.tags.iter().flatten()).filter(|(key, _)| *key == EXPIRY);
        let expires_at = expiries.filter_map(|(_, at)| Timestamp::from_second(at.split(':').next()?.parse().ok()?).ok()).all_equal_value().ok();
        let (owner, condition) = (marked(cluster.tags.iter().flatten()), Condition::from(cluster.status.as_deref() == Some("online")));
        let first_database = (cluster.engine.as_deref() == Some(slug(Engine::Valkey))).then(|| "0".to_owned());
        let observed = Self {
            engine: match cluster.engine.ok_or_else(|| ProviderError::incomplete(PROVIDER, &cluster.id))?.as_str() {
                ADVANCED => Engine::Postgres.into(),
                engine => CAPABILITIES.engines.iter().find(|known| slug(**known) == engine).map_or_else(|| Software::Other(engine.to_owned()), |known| Software::Known(*known)),
            },
            version: cluster.version,
            capacity: cluster.size.map(|size| Capacity { size, nodes: cluster.num_nodes, storage_bytes, .. }),
            state: cluster.status,
            role: Role::Primary,
            network: cluster.private_network_uuid.map(|id| Network { id, dns_zone: None, public: true }),
            sources: cluster.rules.map(|rules| if rules.is_empty() { [Source::EVERYONE].into() } else { rules.into_iter().map(Source::from).collect() }),
            endpoints,
            administrator: cluster
                .connection
                .and_then(|access| Some(AdministratorLogin { user: access.user?, database: access.database.or(first_database)?, password: AdministratorSource::Supplier })),
            created_at: cluster.created_at,
            expires_at,
            retention: Some(SignedDuration::from_hours(7 * 24)),
            ..
        };
        Ok(Observation { name: cluster.name, location: Location { region: cluster.region, zone: None }, ..Observation::new(&cluster.id, &cluster.id, owner, condition, observed) })
    }

    // --- [ORDERS]

    fn check(_: &Team, request: &Request<'_>) -> Result<(), ProviderError> {
        request.check(PROVIDER, CAPABILITIES)?;
        match (request.origin, request.sources) {
            (_, Some(sources)) => rules(sources).map(drop),
            (Origin::Restored { .. }, None) => Ok(()),
            (Origin::Empty { .. }, None) => {
                let open = "a cluster ordered without sources is open to every address. State its sources, or every address as the only one";
                Err(PROVIDER.refuse(request.name, Refusal::Unsupported(open)))
            }
        }
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Request { name, origin, capacity, network, sources, expires_at } = request;
        let (region, firewall) = (team.region()?, sources.map(rules).transpose()?);
        let (engine, version, firewall, restore) = match origin {
            Origin::Empty { engine, version, .. } => (Some(slug(engine).to_owned()), version.map(str::to_owned), firewall, None),
            Origin::Restored { server, point } => {
                let source = <Self as Kind<Team>>::fetch(team, server).await?.ok_or_else(|| PROVIDER.refuse(server, Refusal::Absent))?;
                (source.region.as_deref() == Some(region)).ok_or_else(|| PROVIDER.refuse(server, Refusal::State("it is outside the selected region")))?;
                let Cluster { name, engine, version, rules, .. } = <Self as Kind<Team>>::complete(team, source).await?;
                let firewall = firewall.or(rules).ok_or_else(|| ProviderError::incomplete(PROVIDER, server))?;
                (engine, version, Some(firewall), Some(json!({ "database_name": name, "backup_created_at": point.timestamp_text() })))
            }
        };
        let body = json!({
            "name": name,
            "engine": engine,
            "version": version,
            "size": capacity.size,
            "num_nodes": capacity.nodes.unwrap_or(NonZero::<u32>::MIN),
            "storage_size_mib": capacity.storage_bytes.map(|bytes| bytes.get().div_ceil(MIB)),
            "region": region,
            "private_network_uuid": network.map(|network| &network.id),
            "rules": firewall,
            "tags": iter::chain([owner_tag(owner)], expires_at.map(|at| expiry_tag(at, &owner.to_string()))).collect::<Vec<_>>(),
            "backup_restore": restore,
        });
        team.post(&["databases"], body).await
    }

    // --- [CHANGES]

    async fn apply(team: &Team, server: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let id = &*server.identity.id;
        let update = async |setting: &str, body: Value| team.client.submit(Method::PUT, ["databases", id, setting], Some(&omit_nulls(body))).await;
        match change.missing(Some(&server.observed)) {
            Missing { expires_at: Some(at), .. } => {
                let tag = expiry_tag(at, id);
                let former = expiry_tags(team, id).await?.into_iter().filter(|former| *former != tag).collect::<Vec<_>>();
                Mutations::new().then([team.client.tag(&tag, "database", [id])]).then(former.iter().map(|tag| team.client.delete(["tags", tag]))).await
            }
            Missing { sources: Some(sources), .. } => update("firewall", json!({ "rules": rules(&sources)? })).await,
            Missing { capacity: Some(Capacity { size, nodes, storage_bytes, .. }), .. } => {
                let nodes = nodes.or_else(|| server.observed.capacity.as_ref()?.nodes);
                update("resize", json!({ "size": size, "num_nodes": nodes, "storage_size_mib": storage_bytes.map(|bytes| bytes.get().div_ceil(MIB)) })).await
            }
            Missing { .. } => Ok(Operation::default()),
        }
    }

    async fn delete(team: &Team, server: &Observation<Self>, _: Uuid) -> Result<Operation, ProviderError> {
        let (id, tags) = (&*server.identity.id, expiry_tags(team, &server.identity.id).await?);
        Mutations::new().then(tags.iter().map(|tag| team.client.delete(["tags", tag]))).await?;
        team.client.delete(["databases", id]).await
    }
}

#[async_trait]
impl DatabaseService for Team {
    // --- [CONNECTIONS]

    async fn administrator_login(&self, server: &Observation<Server>, endpoint: &Endpoint) -> Result<Option<Login>, ProviderError> {
        let id = &server.identity.id;
        let cluster = self.client.find::<Cluster>(["databases", id]).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let selected = if endpoint.private == Some(true) { cluster.private_connection } else { cluster.connection };
        let Credentials { user, password, .. } = selected.ok_or_else(|| PROVIDER.refuse(id, Refusal::State("the selected connection is not available")))?;
        Ok(user.zip(password).map(|(user, password)| Login { user, password }))
    }

    async fn trust(&self, server: &Observation<Server>) -> Result<Trust, ProviderError> {
        const DECODE: &str = "decode the authority of the cluster";
        let id = &server.identity.id;
        match self.client.get::<Cluster>(["databases", id], &[]).await?.engine.as_deref() {
            Some(ADVANCED) => Ok(Trust::PublicRoots),
            Some(engine) if engine == slug(Engine::Valkey) => Ok(Trust::Unknown),
            Some(_) | None => {
                let Certificate { certificate } = self.client.get(["databases", id, "ca"], &[]).await?;
                let certificate = base64::Engine::decode(&BASE64_STANDARD, certificate).map_err(ProviderError::sdk(PROVIDER, DECODE))?;
                String::from_utf8(certificate).map(Trust::Authority).map_err(ProviderError::sdk(PROVIDER, DECODE))
            }
        }
    }

    async fn reset_administrator(&self, server: &Observation<Server>, user: &str, _: Option<&SecretString>, _: Uuid) -> Result<Operation, ProviderError> {
        self.client.submit(Method::POST, ["databases", &server.identity.id, "users", user, "reset_auth"], Some(&json!({}))).await
    }

    // --- [POOLS]

    fn pools(&self) -> Option<&dyn Supplier<Pool>> { Some(self) }

    async fn pools_of(&self, server: &str) -> Result<Vec<Observation<Pool>>, ProviderError> {
        self.client.rows::<ConnectionPool>(["databases", server, "pools"], []).and_then(|pool| ready(pool.observe(server))).try_collect().await
    }

    // --- [COPIES]

    fn copying(&self, _: &Observation<Server>, _: &Point) -> Result<Copying, ProviderError> {
        Ok(Copying { method: CopyMethod::Restore, billing: Billing { includes_creation: true, increment_seconds: const { NonZero::new(3_600).unwrap() }, .. }, .. })
    }

    async fn latest(&self, server: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError> {
        let newest = self.backups(&server.identity.id).await?.into_iter().filter_map(|backup| backup.created_at).max();
        let earliest = newest.or(server.observed.created_at).ok_or_else(|| ProviderError::incomplete(PROVIDER, &server.identity.id))?;
        Ok((Point::Latest, earliest))
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let backups = self.client.list::<BackupRecord>(["databases", server, "backups"], []).await?;
        let backups = backups.into_iter().map(|BackupRecord { created_at, size_gigabytes }| Backup {
            id: created_at.to_string(),
            created_at: Some(created_at),
            bytes: size_gigabytes.and_then(|size| (size * Decimal::from(GB)).to_u64()),
            ready: true,
        });
        Ok(backups.collect())
    }

    // --- [OFFERS]

    async fn find_offer(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (region, size, engine) = (self.region()?, terms.size, slug(terms.engine));
        let answer = self.client.cache.get("database-options", async || self.client.get::<DatabaseOptions>(["databases", "options"], &[]).await.map(Arc::new));
        let (answer, products) = join(answer, self.client.products(Query { service: engine, .. }, terms.at)).await;
        let answer = answer?;
        let service = answer.options.get(engine).filter(|service| service.regions.contains(region));
        Ok(service.and_then(|service| {
            let nodes = service.layouts.iter().filter(|layout| layout.sizes.contains(size)).map(|layout| layout.num_nodes).max()?;
            let releases = answer.version_availability.get(engine).into_iter().flatten().flatten();
            let ended = releases.filter(|release| [release.end_of_availability, release.end_of_life].into_iter().flatten().any(|end| end <= terms.at));
            let count = |unit: &str| size.split('-').find_map(|part| part.strip_suffix(unit)).unwrap_or_default();
            Some(Offer {
                engine: terms.engine,
                versions: Some(&service.versions - &ended.map(|release| release.version.clone()).collect::<BTreeSet<_>>()),
                high_availability: Some(nodes > 1),
                memory_bytes: count("gb").parse::<u64>().ok().and_then(|memory| memory.checked_mul(GIB)),
                vcpus: count("vcpu").parse().ok(),
                estimate: products.as_ref().map_or_else(Estimate::unknown, |products| estimate(size, [count("vcpu"), count("gb")], products)),
                ..
            })
        }))
    }
}

const fn slug(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "pg",
        Engine::Valkey => "valkey",
    }
}

fn expiry_tag(at: Timestamp, server: &str) -> String { format!("{EXPIRY}:{}:{server}", at.as_second()) }

async fn expiry_tags(team: &Team, id: &str) -> Result<Vec<String>, ProviderError> {
    let tags = team.client.find::<Cluster>(["databases", id]).await?.and_then(|cluster| cluster.tags);
    Ok(tags.into_iter().flatten().filter(|tag| tag.split_once(':').is_some_and(|(key, _)| key == EXPIRY)).collect())
}

fn rules(sources: &BTreeSet<Source>) -> Result<Vec<FirewallRule>, ProviderError> {
    let requirement = "DigitalOcean admits IPv4 networks, Droplets, tags, Kubernetes clusters and apps";
    if sources.contains(&Source::EVERYONE) { Ok(Vec::new()) } else { Source::rules(sources, PROVIDER, requirement, FirewallRule::admitting) }
}

// --- [OFFERS]

fn estimate(size: &str, [vcpus, gibibytes]: [&str; 2], products: &[Product]) -> Estimate {
    let (class, family) = match size.split('-').next() {
        Some("db") => ("Shared", "General Purpose"),
        Some(family) if family.starts_with("so") => ("Dedicated", "Storage Optimized"),
        Some(family) if family.starts_with('m') => ("Dedicated", "Memory Optimized"),
        Some(_) | None => ("Dedicated", "General Purpose"),
    };
    let shape = [("cpu_type", class), ("plan_family", family), ("vcpu", vcpus), ("memory_gb", gibibytes)];
    let is_primary = |product: &&Product| product.attribute("display_name").is_none_or(|name| name.contains("Primary"));
    let is_plan = |product: &&Product| {
        product.attribute("display_name").is_none_or(|name| processor(name) == processor(size))
            && shape.iter().all(|(attribute, value)| product.attribute(attribute).is_none_or(|actual| actual == *value))
    };
    let (plans, storage): (Vec<_>, Vec<_>) = products.iter().filter(is_primary).partition(|product| product.attribute("vcpu").is_some());
    let (growing, fixed): (Vec<_>, Vec<_>) = plans.into_iter().filter(is_plan).partition(|plan| plan.attribute("storage_max_gib").is_some());
    match growing.as_slice() {
        [] => Estimate::of(size, fixed),
        _ => [Estimate::of(size, growing), Estimate::of(&format!("the storage of {size}"), storage)].into_iter().sum(),
    }
}

fn processor(name: &str) -> Option<String> {
    let mut words = name.split(|letter: char| !letter.is_ascii_alphanumeric()).map(str::to_ascii_lowercase);
    words.find(|word| ["amd", "intel"].iter().any(|maker| word.starts_with(maker)))
}

// --- [POOLS]

#[async_trait]
impl Supplier<Pool> for Team {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Pool> {
        let is_selected = move |cluster: &Cluster| {
            let is_near = self.location().region.as_ref().is_none_or(|region| cluster.region.as_ref() == Some(region));
            ready(is_near && cluster.engine.as_deref() == Some(slug(Engine::Postgres)))
        };
        let pools = self.client.rows::<Cluster>(["databases"], []).try_filter(is_selected).map_ok(async |Cluster { id, region, .. }| {
            let pools = self.pools_of(&id).await?;
            Ok(pools.into_iter().map(move |pool| Observation { location: Location { region: region.clone(), zone: None }, ..pool }))
        });
        pools.try_buffered(self.limits().concurrency.get()).map_ok(|pools| stream::iter(pools).map(Ok)).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Pool>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return lookup.select(PROVIDER, self.list()).await };
        let path @ [_, server, ..] = pool_path(id)?;
        self.client.find::<ConnectionPool>(path).await?.map(|pool| pool.observe(server)).transpose()
    }

    // --- [ORDERS]

    fn check(&self, request: &pools::Request<'_>) -> Result<(), ProviderError> {
        let server = &request.server.identity.id;
        self.location.contains(&request.server.location).ok_or_else(|| PROVIDER.refuse(server, Refusal::State("the cluster is outside the selected region")))?;
        request.server.is_ready().ok_or_else(|| PROVIDER.refuse(server, Refusal::State("the cluster is not ready")))?;
        request.server.observed.runs(Engine::Postgres).ok_or_else(|| PROVIDER.refuse(server, Refusal::Unsupported("connection pools require a PostgreSQL cluster")))
    }

    async fn find_order(&self, request: &pools::Request<'_>, owner: Uuid) -> Result<Option<Observation<Pool>>, ProviderError> {
        let id = format!("{}/{}", request.server.identity.id, Owner::name("pool", owner));
        let Some(pool) = Supplier::<Pool>::find(self, Lookup::Id(&id)).await? else { return Ok(None) };
        match Pool::compare(&pool, request, ()).refusal {
            Some(refusal) => Err(PROVIDER.refuse(id, refusal)),
            None => Ok(Some(Observation { location: request.server.location.clone(), ..pool })),
        }
    }

    async fn create(&self, request: pools::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let pools::Request { server, database, user, size, .. } = request;
        let (id, name) = (&server.identity.id, Owner::name("pool", owner));
        let body = json!({ "name": name, "mode": MODE, "db": database, "user": user, "size": size });
        self.client.submit(Method::POST, ["databases", id, "pools"], Some(&body)).await.map(|operation| Submission::new(format!("{id}/{name}"), operation))
    }

    // --- [CHANGES]

    async fn apply(&self, pool: &Observation<Pool>, request: &pools::Request<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let pools::Request { database, user, size, .. } = request;
        self.client.submit(Method::PUT, pool_path(&pool.identity.id)?, Some(&json!({ "mode": MODE, "db": database, "user": user, "size": size }))).await
    }

    async fn delete(&self, pool: &Observation<Pool>, _: Uuid) -> Result<Operation, ProviderError> { self.client.delete(pool_path(&pool.identity.id)?).await }
}

fn pool_path(id: &str) -> Result<[&str; 4], ProviderError> {
    let (server, name) = id.split_once('/').ok_or_else(|| PROVIDER.refuse(id, "its ID names its cluster, then the pool"))?;
    Ok(["databases", server, "pools", name])
}
