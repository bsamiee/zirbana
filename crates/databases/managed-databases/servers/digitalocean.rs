use core::num::NonZero;

use async_trait::async_trait;
use bytesize::MIB;
use itertools::Itertools;
use reqwest::Method;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Connection, Endpoint, Engine, Role, Server, ServerProvider, ServerSpec, mismatch};

// --- [VALUES] --------------------------------------------------------------------------

const TRANSACTION_MODE: &str = "transaction";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVERS]

#[derive(Debug, Clone)]
pub struct Servers {
    pub client: Client,
    pub region: String,
}

#[async_trait(?Send)]
impl ServerProvider for Servers {
    async fn read(&self, id: &str) -> Result<Option<Server>, ProviderError> { self.cluster(id).await?.map(|cluster| self.server(cluster)).transpose() }
}

impl Servers {
    pub async fn list(&self) -> Result<Vec<Server>, ProviderError> {
        self.clusters().await?.into_iter().filter(|cluster| cluster.region == self.region && cluster.engine().is_some()).map(|cluster| self.server(cluster)).collect()
    }

    pub async fn read_owned(&self, id: &str, request: Uuid, spec: &ServerSpec<'_>) -> Result<Option<Server>, ProviderError> {
        self.owned(id, request)
            .await?
            .map(|cluster| {
                self.fulfils(&cluster, spec).ok_or_else(|| refused(id, "the recorded cluster differs in name, network or engine version"))?;
                self.server(cluster)
            })
            .transpose()
    }

    pub async fn find(&self, spec: &ServerSpec<'_>, owner: Option<Uuid>) -> Result<Option<Server>, ProviderError> {
        self.clusters()
            .await?
            .into_iter()
            .filter(|cluster| cluster.name == spec.name)
            .at_most_one()
            .map_err(|_| ProviderError::Ambiguous { provider: Provider::Digitalocean, resource: spec.name.to_owned() })?
            .map(|cluster| {
                (self.fulfils(&cluster, spec) && owner.is_none_or(|request| cluster.is_owned(request)))
                    .ok_or_else(|| refused(spec.name, "the named cluster differs in identity, ownership or location"))?;
                self.server(cluster)
            })
            .transpose()
    }

    pub async fn create(&self, spec: &ServerSpec<'_>, request: Uuid) -> Result<Server, ProviderError> {
        let resize = Resize::new(spec)?;
        match self.find(spec, Some(request)).await? {
            Some(current) => Ok(current),
            None => {
                let body = Create { resize, name: spec.name, region: &self.region, engine: slug(spec.engine), version: spec.version, private_network_uuid: spec.network, tags: [owner_tag(request)] };
                let Answer { item: database } = self.client.write::<Answer<_>>(Method::POST, ["databases"], &body).await?;
                (self.fulfils(&database, spec) && database.is_owned(request)).ok_or_else(|| refused(spec.name, "the create response identifies a different cluster").unconfirmed())?;
                self.server(database).map_err(ProviderError::unconfirmed)
            }
        }
    }

    pub async fn update(&self, expected: &Server, spec: &ServerSpec<'_>, request: Uuid) -> Result<(), ProviderError> {
        let id = expected.id.as_str();
        let resize = Resize::new(spec)?;
        let current = self.read_owned(id, request, spec).await?.ok_or_else(|| refused(spec.name, "the recorded cluster is absent"))?;
        (current.ready && matches_resize_source(expected, &current)).ok_or_else(|| refused(spec.name, "the cluster changed before the resize request"))?;
        if spec.matches_capacity(&current) {
            Ok(())
        } else {
            let grows = spec.storage_bytes > current.storage_bytes;
            let body = Resize { storage_size_mib: resize.storage_size_mib.filter(|_| grows), ..resize };
            self.client.submit(Method::PUT, ["databases", id, "resize"], Some(&body)).await
        }
    }

    pub async fn delete(&self, id: &str, request: Uuid) -> Result<(), ProviderError> {
        match self.owned(id, request).await? {
            None => Ok(()),
            Some(_) => self.client.delete(["databases", id]).await,
        }
    }

    pub async fn connection(&self, id: &str, request: Uuid, private: bool) -> Result<Connection, ProviderError> {
        let cluster = self.owned(id, request).await?.ok_or_else(|| refused(id, "the recorded cluster is absent"))?;
        let selected = if private { cluster.private_connection } else { cluster.connection };
        selected
            .and_then(|access| {
                let endpoint = access.endpoint(Role::Primary, private)?;
                Some(Connection { endpoint, user: access.user?, password: access.password?, database: access.database })
            })
            .ok_or_else(|| refused(id, "the selected connection is not available"))
    }

    async fn owned(&self, id: &str, request: Uuid) -> Result<Option<Cluster>, ProviderError> {
        self.cluster(id).await?.map(|cluster| cluster.is_owned(request).then_some(cluster).ok_or_else(|| refused(id, "the cluster belongs to another request"))).transpose()
    }

    async fn cluster(&self, id: &str) -> Result<Option<Cluster>, ProviderError> {
        let expected = id.parse::<Uuid>().map_err(ProviderError::sdk(Provider::Digitalocean, "decode the cluster ID"))?;
        self.client
            .find::<Answer<Cluster>>(["databases", &expected.to_string()])
            .await?
            .map(|Answer { item: database }| (database.id == expected && database.region == self.region).then_some(database).ok_or_else(|| mismatch(Provider::Digitalocean, id, &self.region)))
            .transpose()
    }

    async fn clusters(&self) -> Result<Vec<Cluster>, ProviderError> {
        #[derive(Deserialize)]
        struct Databases {
            databases: Vec<Cluster>,
        }

        self.client.list(["databases"], [], |page: Databases| page.databases).await
    }

    fn server(&self, cluster: Cluster) -> Result<Server, ProviderError> {
        let id = cluster.id.to_string();
        let engine = cluster.engine().ok_or_else(|| mismatch(Provider::Digitalocean, &id, &self.region))?;
        let endpoints = [
            (&cluster.connection, Role::Primary, false),
            (&cluster.private_connection, Role::Primary, true),
            (&cluster.standby_connection, Role::Replica, false),
            (&cluster.standby_private_connection, Role::Replica, true),
        ]
        .into_iter()
        .filter_map(|(access, role, private)| access.as_ref()?.endpoint(role, private))
        .collect();
        let nodes = cluster.num_nodes.and_then(NonZero::new);
        Ok(Server {
            provider: Provider::Digitalocean,
            id: id.clone(),
            immutable_id: Some(id),
            name: cluster.name,
            engine,
            version: cluster.version,
            size: cluster.size,
            nodes,
            storage_bytes: cluster.storage_size_mib.and_then(|size| size.checked_mul(MIB)).and_then(NonZero::new),
            region: cluster.region,
            zone: None,
            ready: cluster.status.as_deref() == Some("online"),
            state: cluster.status,
            role: Role::Primary,
            high_availability: nodes.map(|nodes| nodes > NonZero::<u32>::MIN),
            endpoints,
            connection_name: None,
        })
    }

    fn fulfils(&self, cluster: &Cluster, spec: &ServerSpec<'_>) -> bool {
        cluster.name == spec.name
            && cluster.region == self.region
            && cluster.engine == slug(spec.engine)
            && spec.matches_version(cluster.version.as_deref())
            && spec.network.is_none_or(|expected| cluster.private_network_uuid.as_deref().is_some_and(|network| network.eq_ignore_ascii_case(expected)))
    }
}

#[derive(Deserialize)]
struct Answer<T> {
    #[serde(alias = "database", alias = "pool")]
    item: T,
}

#[derive(Deserialize)]
struct Cluster {
    id: Uuid,
    name: String,
    engine: String,
    version: Option<String>,
    size: Option<String>,
    num_nodes: Option<u32>,
    storage_size_mib: Option<u64>,
    region: String,
    status: Option<String>,
    private_network_uuid: Option<String>,
    tags: Option<Vec<String>>,
    connection: Option<Access>,
    private_connection: Option<Access>,
    standby_connection: Option<Access>,
    standby_private_connection: Option<Access>,
}

impl Cluster {
    fn engine(&self) -> Option<Engine> { [Engine::Postgres, Engine::Valkey].into_iter().find(|engine| slug(*engine) == self.engine) }

    fn has_pools(&self) -> bool { self.engine == slug(Engine::Postgres) }

    fn is_owned(&self, request: Uuid) -> bool { self.tags.iter().flatten().any(|tag| *tag == owner_tag(request)) }
}

#[derive(Deserialize)]
struct Access {
    host: Option<String>,
    port: Option<u16>,
    ssl: Option<bool>,
    user: Option<String>,
    password: Option<SecretString>,
    database: Option<String>,
}

impl Access {
    fn endpoint(&self, role: Role, private: bool) -> Option<Endpoint> {
        let host = self.host.clone().filter(|host| !host.is_empty())?;
        let port = self.port.filter(|&port| port != 0)?;
        Some(Endpoint { host, port, role, private: Some(private), tls: self.ssl })
    }
}

#[derive(Serialize)]
struct Create<'spec> {
    #[serde(flatten)]
    resize: Resize<'spec>,
    name: &'spec str,
    region: &'spec str,
    engine: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<&'spec str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    private_network_uuid: Option<&'spec str>,
    tags: [String; 1],
}

#[derive(Serialize)]
struct Resize<'spec> {
    size: &'spec str,
    num_nodes: NonZero<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage_size_mib: Option<u64>,
}

impl<'spec> Resize<'spec> {
    fn new(spec: &ServerSpec<'spec>) -> Result<Self, ProviderError> {
        (spec.engine == Engine::Postgres || spec.storage_bytes.is_none()).ok_or_else(|| refused(spec.name, "custom storage size requires a PostgreSQL cluster"))?;
        Ok(Self { size: spec.size, num_nodes: spec.nodes, storage_size_mib: spec.storage_bytes.map(|size| size.get().div_ceil(MIB)) })
    }
}

// --- [CONNECTION_POOLS]

#[derive(Debug, Clone, Copy)]
pub struct PoolSpec<'input> {
    pub database: &'input str,
    pub user: &'input str,
    pub size: NonZero<u32>,
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pool {
    pub endpoint: Endpoint,
    pub database: String,
}

impl Servers {
    pub async fn apply_pool(&self, server: &str, request: Uuid, spec: &PoolSpec<'_>) -> Result<Pool, ProviderError> {
        let client = &self.client;
        let cluster = self.owned(server, request).await?.ok_or_else(|| refused(server, "the recorded cluster is absent"))?;
        cluster.has_pools().ok_or_else(|| refused(server, "connection pools require a PostgreSQL cluster"))?;
        let name = pool_name(request, spec.database, spec.user);
        let settings = PoolSettings { name: None, mode: TRANSACTION_MODE, db: spec.database, user: spec.user, size: spec.size };
        let fulfils = |pool: &NativePool| pool.matches(&name, spec.database, spec.user);
        let pool = match client.find::<Answer<NativePool>>(["databases", server, "pools", &name]).await? {
            Some(Answer { item: pool }) if fulfils(&pool) => {
                if pool.size != spec.size {
                    client.submit(Method::PUT, ["databases", server, "pools", &name], Some(&settings)).await?;
                }
                pool
            }
            Some(_) => return Err(refused(server, "the pool points to another database, role, or mode")),
            None => {
                let named = PoolSettings { name: Some(&name), ..settings };
                let Answer { item: pool } = client.write::<Answer<_>>(Method::POST, ["databases", server, "pools"], &named).await?;
                (fulfils(&pool) && pool.size == spec.size).then_some(pool).ok_or_else(|| refused(server, "the provider returned a different pool").unconfirmed())?
            }
        };
        let access = if spec.private { pool.private_connection } else { pool.connection };
        access
            .and_then(|access| Some((access.endpoint(Role::Primary, spec.private)?, access.database)))
            .map(|(endpoint, database)| Pool { endpoint, database: database.filter(|database| !database.is_empty()).unwrap_or(pool.name) })
            .ok_or_else(|| refused(server, "the pool has no connection on the selected network"))
    }

    pub async fn remove_pool(&self, server: &str, request: Uuid, database: &str, user: &str) -> Result<(), ProviderError> {
        let Some(cluster) = self.owned(server, request).await? else { return Ok(()) };
        cluster.has_pools().ok_or_else(|| refused(server, "connection pools require a PostgreSQL cluster"))?;
        let name = pool_name(request, database, user);
        let path = ["databases", server, "pools", name.as_str()];
        match self.client.find::<Answer<NativePool>>(path).await? {
            None => Ok(()),
            Some(Answer { item }) if item.matches(&name, database, user) => self.client.delete(path).await,
            Some(_) => Err(refused(server, "the pool points to another database, role, or mode")),
        }
    }
}

#[derive(Deserialize)]
struct NativePool {
    name: String,
    mode: String,
    db: String,
    user: Option<String>,
    size: NonZero<u32>,
    connection: Option<Access>,
    private_connection: Option<Access>,
}

impl NativePool {
    fn matches(&self, name: &str, database: &str, user: &str) -> bool { self.name == name && self.mode == TRANSACTION_MODE && self.db == database && self.user.as_deref() == Some(user) }
}

#[derive(Clone, Copy, Serialize)]
struct PoolSettings<'input> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'input str>,
    mode: &'static str,
    db: &'input str,
    user: &'input str,
    size: NonZero<u32>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn matches_resize_source(expected: &Server, current: &Server) -> bool {
    expected.id == current.id
        && expected.immutable_id == current.immutable_id
        && expected.provider == current.provider
        && expected.region == current.region
        && expected.name == current.name
        && expected.engine == current.engine
        && expected.version.as_deref().map(major) == current.version.as_deref().map(major)
        && expected.size == current.size
        && expected.nodes == current.nodes
        && expected.storage_bytes == current.storage_bytes
        && expected.ready == current.ready
}

fn major(version: &str) -> &str { version.split_once('.').map_or(version, |(major, _)| major) }

const fn slug(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "pg",
        Engine::Valkey => "valkey",
    }
}

fn owner_tag(request: Uuid) -> String { format!("database-{}", request.simple()) }

fn refused(resource: &str, reason: &'static str) -> ProviderError { ProviderError::Configuration { provider: Provider::Digitalocean, resource: resource.to_owned(), reason } }

fn pool_name(request: Uuid, database: &str, user: &str) -> String { format!("pool-{}", Uuid::new_v5(&request, format!("{database}\0{user}").as_bytes()).simple()) }
