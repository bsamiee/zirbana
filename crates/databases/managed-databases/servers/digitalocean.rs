use core::{future::ready, iter, num::NonZero, ops::RangeInclusive, time::Duration};
use std::collections::BTreeSet;

use async_trait::async_trait;
use base64::prelude::BASE64_STANDARD;
use bytesize::{GB, MIB};
use futures::{StreamExt, TryStreamExt, future::join_all, stream};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use reqwest::Method;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{self, Answer, Team, marked, owner_tag};
use zirbana_accounts::{
    Discovery, Guarantees, Idempotency, Identity, Kind, Location, Lookup, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier,
    http::omit_nulls,
};

use super::encoding::{EXPIRY, access_rules, expiry, parse_host};
use super::orders::Missing;
use super::{
    Access, AdministratorLogin, AdministratorSource, Backup, Billing, Capabilities, Capacity, Change, CopyMethod, Copying, Endpoint, Engine, Firewall, Login, Network, Origin, Point, Principal,
    Request, Role, Server, Software, Source, State, Trust,
};
use crate::pools::{self, MODE, Pool, PoolSupplier, Pooling};

// --- [VALUES] --------------------------------------------------------------------------

const ADVANCED: &str = "advanced_pg";

const RETENTION: SignedDuration = SignedDuration::from_hours(7 * 24);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLUSTERS]

#[derive(Deserialize)]
struct Cluster {
    id: String,
    name: String,
    engine: String,
    version: Option<String>,
    size: Option<String>,
    num_nodes: Option<NonZero<u32>>,
    storage_size_mib: Option<u64>,
    region: String,
    status: Option<String>,
    created_at: Option<Timestamp>,
    private_network_uuid: Option<String>,
    tags: Option<Vec<String>>,
    rules: Option<Vec<FirewallRule>>,
    connection: Option<Credentials>,
    private_connection: Option<Credentials>,
    standby_connection: Option<Credentials>,
    standby_private_connection: Option<Credentials>,
}

#[derive(Deserialize)]
struct FirewallRule {
    #[serde(rename = "type")]
    kind: String,
    value: String,
}

impl From<FirewallRule> for Source {
    fn from(FirewallRule { kind, value }: FirewallRule) -> Self {
        match kind.as_str() {
            "ip_addr" => Self::parse_network(value),
            "droplet" => Self::Machine(value),
            "tag" => Self::Tag(value),
            _ => Self::Other(format!("{kind}:{value}")),
        }
    }
}

#[derive(Deserialize)]
struct Credentials {
    host: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    password: Option<SecretString>,
    database: Option<String>,
}

impl Credentials {
    fn endpoint(&self, role: Role, private: bool) -> Option<Endpoint> {
        let (host, port) = (parse_host(self.host.as_deref()?)?, NonZero::new(self.port?)?);
        Some(Endpoint { host, port, role, private: Some(private), .. })
    }

    fn administrator(&self) -> Option<AdministratorLogin> {
        let stated = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
        Some(AdministratorLogin { user: stated(&self.user)?, database: stated(&self.database)?, password: AdministratorSource::Supplier })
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
    name: String,
    mode: String,
    db: String,
    user: Option<String>,
    size: NonZero<u32>,
    connection: Option<Credentials>,
    private_connection: Option<Credentials>,
}

impl ConnectionPool {
    fn observe(self, server: &str) -> Observation<Pool> {
        let connections = [(&self.connection, false), (&self.private_connection, true)];
        let endpoints = connections.into_iter().filter_map(|(access, private)| access.as_ref()?.endpoint(Role::Primary, private)).collect();
        let connection_name = self.connection.and_then(|access| access.database).filter(|name| !name.is_empty()).unwrap_or_else(|| self.name.clone());
        let Identity { id, immutable } = Pool::identity(server, &self.name, &self.mode, self.user.as_deref());
        let owner = Owner::named("pool", &self.name);
        let pool = Pool { server: server.to_owned(), database: self.db, user: self.user, size: self.size, endpoints, connection_name };
        Observation { name: Some(self.name), ..Observation::new(id, immutable, owner, self.mode == MODE, pool) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CLUSTERS]

#[async_trait]
impl Kind<Team> for Server {
    type Native = Value;

    const ENDPOINT: digitalocean::Endpoint = digitalocean::Endpoint { collection: |_| "databases", listings: &[("databases", &[])], tagged_as: Some("database") };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> Capabilities { Capabilities { engines: &[Engine::Postgres, Engine::Valkey], administrator: AdministratorSource::Supplier, firewall: Firewall::OpenWithoutSources, .. } }

    async fn observe(team: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let cluster = Provider::Digitalocean.decode::<Cluster>(native)?;
        let ready = cluster.status.as_deref() == Some("online");
        let firewall = match cluster.rules {
            None if ready => team.client.find::<Answer<Option<Vec<FirewallRule>>>>(["databases", &cluster.id, "firewall"]).await?.map(|answer| answer.item.unwrap_or_default()),
            stated => stated,
        };
        let sources = firewall.map(|rules| if rules.is_empty() { [Source::EVERYONE].into() } else { rules.into_iter().map(Source::from).collect() });
        let connections = [
            (&cluster.connection, Role::Primary, false),
            (&cluster.private_connection, Role::Primary, true),
            (&cluster.standby_connection, Role::Replica, false),
            (&cluster.standby_private_connection, Role::Replica, true),
        ];
        let endpoints = connections.into_iter().filter_map(|(access, role, private)| access.as_ref()?.endpoint(role, private)).collect();
        let storage_bytes = cluster.storage_size_mib.and_then(|mib| mib.checked_mul(MIB)).and_then(NonZero::new);
        let observed = Self {
            engine: match cluster.engine.as_str() {
                ADVANCED => Engine::Postgres.into(),
                engine => [Engine::Postgres, Engine::Valkey].into_iter().find(|&known| slug(known) == engine).map_or_else(|| Software::Other(engine.to_owned()), Software::Known),
            },
            version: cluster.version,
            capacity: cluster.size.map(|size| Capacity { size, nodes: cluster.num_nodes, storage_bytes, .. }),
            state: cluster.status.map(State::Native),
            role: Role::Primary,
            network: cluster.private_network_uuid.filter(|network| !network.is_empty()).map(|id| Network { id, dns_zone: None, public: true }),
            sources,
            endpoints,
            administrator: cluster.connection.as_ref().and_then(Credentials::administrator),
            created_at: cluster.created_at,
            expires_at: cluster.tags.iter().flatten().filter_map(|tag| expiry(tag.strip_prefix(EXPIRY)?.strip_prefix(':')?.split(':').next()?)).all_equal_value().ok(),
            ..
        };
        let (owner, location) = (marked(cluster.tags.iter().flatten()), Location { region: Some(cluster.region), zone: None });
        Ok(Observation { name: Some(cluster.name), location, ..Observation::new(&cluster.id, &cluster.id, owner, ready, observed) })
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (team as &dyn Access).supports(&request)?;
        let Capacity { size, nodes, storage_bytes, .. } = request.capacity;
        let firewall = request.sources.map(rules).transpose()?;
        let (engine, version, firewall, restore) = match request.origin {
            Origin::Empty { engine, version, .. } => (slug(engine).to_owned(), version.map(str::to_owned), firewall, None),
            Origin::Restored { server, point } => {
                let servers: &dyn Supplier<Self> = team;
                let source = servers.read(Lookup::Id(server)).await?.ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::Absent))?;
                let name = source.name.ok_or_else(|| ProviderError::incomplete(Provider::Digitalocean, server))?;
                let inherited = || source.observed.sources.as_ref().ok_or_else(|| ProviderError::incomplete(Provider::Digitalocean, server)).and_then(rules);
                let firewall = firewall.map_or_else(inherited, Ok)?;
                let edition = team.client.get::<Answer<Cluster>>(["databases", server], &[]).await?.item.engine;
                (edition, source.observed.version, Some(firewall), Some(json!({ "database_name": name, "backup_created_at": point.timestamp_text() })))
            }
        };
        let body = json!({
            "name": request.name,
            "engine": engine,
            "version": version,
            "size": size,
            "num_nodes": nodes.unwrap_or(NonZero::<u32>::MIN),
            "storage_size_mib": storage_bytes.map(|bytes| bytes.get().div_ceil(MIB)),
            "region": team.region()?,
            "private_network_uuid": request.network.map(|network| &network.id),
            "rules": firewall,
            "tags": iter::chain([owner_tag(owner)], request.expires_at.map(|at| expiry_tag(at, &owner.to_string()))).collect::<Vec<_>>(),
            "backup_restore": restore,
        });
        team.post(&["databases"], body).await
    }

    async fn apply(team: &Team, server: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &server.identity.id;
        let update = async |setting: &str, body: Value| team.client.submit(Method::PUT, ["databases", id, setting], Some(&omit_nulls(body))).await.map(|()| None);
        match change.missing(Some(&server.observed)) {
            Missing { expires_at: Some(at), .. } => {
                let tag = expiry_tag(at, id);
                let former = expiry_tags(team, id).await?.into_iter().filter(|former| *former != tag).collect::<Vec<_>>();
                team.client.tag(&tag, "database", [id.as_str()]).await?;
                delete_tags(team, &former).await.map(|()| None).map_err(ProviderError::unconfirmed)
            }
            Missing { sources: Some(sources), .. } => update("firewall", json!({ "rules": rules(&sources)? })).await,
            Missing { capacity: Some(capacity), .. } => {
                let current = server.observed.capacity.as_ref();
                let grown = capacity.increased_storage(current).map(|bytes| bytes.get().div_ceil(MIB));
                update("resize", json!({ "size": capacity.size, "num_nodes": capacity.nodes.or(current.and_then(|current| current.nodes)), "storage_size_mib": grown })).await
            }
            Missing { .. } => Ok(None),
        }
    }

    async fn delete(team: &Team, server: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        delete_tags(team, &expiry_tags(team, &server.identity.id).await?).await?;
        team.erase(<Self as Kind<Team>>::ENDPOINT, server, request).await
    }
}

#[async_trait]
impl Access for Team {
    fn encodes(&self, request: &Request<'_>) -> Result<(), ProviderError> {
        match (request.origin, request.sources) {
            (_, Some(sources)) => rules(sources).map(drop),
            (Origin::Restored { .. }, None) => Ok(()),
            (Origin::Empty { .. }, None) => {
                let open = "a cluster ordered without sources is open to every address. State its sources, or every address as the only one";
                Err(Provider::Digitalocean.refuse(request.name, Refusal::Unsupported(open)))
            }
        }
    }

    async fn login(&self, server: &Observation<Server>, endpoint: &Endpoint, principal: Principal<'_>) -> Result<Option<Login>, ProviderError> {
        let id = &server.identity.id;
        let Principal::Administrator = principal else { return Err(Provider::Digitalocean.refuse(id, Refusal::Unsupported("a cluster takes passwords alone"))) };
        let cluster = self.client.find::<Answer<Cluster>>(["databases", id]).await?.ok_or_else(|| Provider::Digitalocean.refuse(id, Refusal::Absent))?.item;
        let selected = if endpoint.private == Some(true) { cluster.private_connection } else { cluster.connection };
        let Credentials { user, password, .. } = selected.ok_or_else(|| Provider::Digitalocean.refuse(id, Refusal::State("the selected connection is not available")))?;
        Ok(user.zip(password).map(|(user, password)| Login { user, password }))
    }

    async fn trust(&self, server: &Observation<Server>) -> Result<Trust, ProviderError> {
        const DECODE: &str = "decode the authority of the cluster";
        let id = &server.identity.id;
        match self.client.get::<Answer<Cluster>>(["databases", id], &[]).await?.item.engine.as_str() {
            ADVANCED => Ok(Trust::PublicRoots),
            engine if engine == slug(Engine::Valkey) => Ok(Trust::Unknown),
            _ => {
                let Certificate { certificate } = self.client.get::<Answer<_>>(["databases", id, "ca"], &[]).await?.item;
                let certificate = base64::Engine::decode(&BASE64_STANDARD, certificate).map_err(ProviderError::sdk(Provider::Digitalocean, DECODE))?;
                String::from_utf8(certificate).map(Trust::Authority).map_err(ProviderError::sdk(Provider::Digitalocean, DECODE))
            }
        }
    }

    fn copying(&self, _: &Observation<Server>, _: &Point) -> Result<Copying, ProviderError> {
        const HOUR: NonZero<u64> = NonZero::new(3_600).unwrap();
        Ok(Copying { method: CopyMethod::Restore, billing: Billing { includes_creation: true, increment_seconds: HOUR, .. }, .. })
    }

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError> {
        let now = Timestamp::now();
        let retained = now - RETENTION;
        Ok(server.observed.created_at.map_or(retained, |created| created.max(retained))..=now)
    }

    async fn reset_administrator(&self, server: &Observation<Server>, user: &str, _: Option<&SecretString>, _: Uuid, _: Duration) -> Result<(), ProviderError> {
        self.client.submit(Method::POST, ["databases", &server.identity.id, "users", user, "reset_auth"], Some(&json!({}))).await
    }

    async fn latest(&self, server: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError> {
        let newest = self.backups(&server.identity.id).await?.into_iter().filter_map(|backup| backup.created_at).max();
        let earliest = newest.or(server.observed.created_at).ok_or_else(|| ProviderError::incomplete(Provider::Digitalocean, &server.identity.id))?;
        Ok((Point::Latest, earliest))
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let listed = self.client.list::<BackupRecord>(["databases", server, "backups"], []).await?;
        let backups = listed.into_iter().map(|BackupRecord { created_at, size_gigabytes }| Backup {
            id: created_at.to_string(),
            created_at: Some(created_at),
            bytes: size_gigabytes.and_then(|size| (size * Decimal::from(GB)).to_u64()),
            ready: true,
        });
        Ok(backups.collect())
    }
}

fn expiry_tag(at: Timestamp, server: &str) -> String { format!("{EXPIRY}:{}:{server}", at.as_second()) }

async fn expiry_tags(team: &Team, id: &str) -> Result<Vec<String>, ProviderError> {
    let cluster = team.client.find::<Answer<Cluster>>(["databases", id]).await?;
    let tags = cluster.into_iter().filter_map(|answer| answer.item.tags).flatten();
    Ok(tags.filter(|tag| tag.split_once(':').is_some_and(|(key, _)| key == EXPIRY)).collect())
}

async fn delete_tags(team: &Team, tags: &[String]) -> Result<(), ProviderError> { join_all(tags.iter().map(|tag| team.client.delete(["tags", tag]))).await.into_iter().collect() }

fn rules(sources: &BTreeSet<Source>) -> Result<Value, ProviderError> {
    let rule = |source: &Source| {
        let (kind, value) = match source {
            Source::Network(IpNet::V4(network)) if network.prefix_len() == network.max_prefix_len() => ("ip_addr", network.addr().to_string()),
            Source::Network(IpNet::V4(network)) => ("ip_addr", network.to_string()),
            Source::Machine(id) => ("droplet", id.clone()),
            Source::Tag(tag) => ("tag", tag.clone()),
            Source::Other(rule) => rule.split_once(':').map(|(kind, value)| (kind, value.to_owned()))?,
            Source::Network(IpNet::V6(_)) | Source::SecurityGroup(_) => return None,
        };
        Some(json!({ "type": kind, "value": value }))
    };
    let refuse = |subject: &str, reason| Provider::Digitalocean.refuse(subject, Refusal::Unsupported(reason));
    match (sources.len(), sources.contains(&Source::EVERYONE)) {
        (1, true) => Ok(json!([])),
        (_, true) => Err(refuse("every address beside other sources", "a cluster that is open to every address has no other rule")),
        (_, false) => access_rules(sources, Provider::Digitalocean, "DigitalOcean admits IPv4 networks, Droplets, tags, Kubernetes clusters and apps", rule),
    }
}

pub(crate) const fn slug(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "pg",
        Engine::Valkey => "valkey",
    }
}

// --- [POOLS]

#[async_trait]
impl Supplier<Pool> for Team {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Pool> {
        let clusters = self
            .client
            .rows::<Cluster>(["databases"], [])
            .try_filter(move |cluster| ready(cluster.engine == slug(Engine::Postgres) && self.location().region.as_ref().is_none_or(|region| region == &cluster.region)));
        let pools = clusters
            .map_ok(async |cluster| {
                let pools = self.pools_of(&cluster.id).await?;
                Ok(pools.into_iter().map(move |mut pool| {
                    pool.location.region = Some(cluster.region.clone());
                    pool
                }))
            })
            .try_buffered(self.limits().concurrency.get());
        pools.map_ok(|observed| stream::iter(observed).map(Ok)).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Pool>>, ProviderError> {
        match lookup {
            Lookup::Owner(_) => lookup.select(Provider::Digitalocean, self.list()).await,
            Lookup::Id(id) => {
                let path @ [_, server, ..] = pool_path(id)?;
                Ok(self.client.find::<Answer<ConnectionPool>>(path).await?.map(|answer| answer.item.observe(server)))
            }
        }
    }

    async fn find_order(&self, request: &pools::Request<'_>, owner: Uuid) -> Result<Option<Observation<Pool>>, ProviderError> {
        let id = format!("{}/{}", request.server.identity.id, Owner::name("pool", owner));
        let Some(pool) = Supplier::<Pool>::find(self, Lookup::Id(&id)).await? else { return Ok(None) };
        match Pool::compare(&pool, &pools::Change { target: *request, previous_database: None }, Provider::Digitalocean, ()).refusal {
            Some(refusal) => Err(Provider::Digitalocean.refuse(id, refusal)),
            None => Ok(Some(Observation { location: request.server.location.clone(), ..pool })),
        }
    }

    async fn create(&self, request: pools::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (server, name) = (&request.server.identity.id, Owner::name("pool", owner));
        self.location.contains(Provider::Digitalocean, &request.server.location).ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::State("the cluster is outside the selected region")))?;
        request.server.ready.ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::State("the cluster is not ready")))?;
        request.server.observed.runs(Engine::Postgres).ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::Unsupported("connection pools require a PostgreSQL cluster")))?;
        let body = json!({ "name": name, "mode": MODE, "db": request.database, "user": request.user, "size": request.size });
        self.client.submit(Method::POST, ["databases", server, "pools"], Some(&body)).await.map(|()| Submission::new(format!("{server}/{name}"), None))
    }

    async fn apply(&self, pool: &Observation<Pool>, change: &pools::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let pools::Request { database, user, size, .. } = change.target;
        let body = json!({ "mode": MODE, "db": database, "user": user, "size": size });
        self.client.submit(Method::PUT, pool_path(&pool.identity.id)?, Some(&omit_nulls(body))).await.map(|()| None)
    }

    async fn delete(&self, pool: &Observation<Pool>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(pool_path(&pool.identity.id)?).await.map(|()| None) }
}

#[async_trait]
impl PoolSupplier for Team {
    async fn pools_of(&self, server: &str) -> Result<Vec<Observation<Pool>>, ProviderError> {
        self.client.rows::<ConnectionPool>(["databases", server, "pools"], []).map_ok(|pool| pool.observe(server)).try_collect().await
    }
}

impl Pooling for Team {
    fn pools(&self) -> Option<&dyn PoolSupplier> { Some(self) }
}

fn pool_path(id: &str) -> Result<[&str; 4], ProviderError> {
    let (server, name) = id.split_once('/').ok_or_else(|| Provider::Digitalocean.refuse(id, "its ID names its cluster, then the pool"))?;
    Ok(["databases", server, "pools", name])
}
