use core::num::NonZero;

use bytesize::MIB;
use itertools::Itertools;
use reqwest::Method;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Connection, Endpoint, Engine, Role, Server, ServerSpec, mismatch};

// --- [MODULES] -------------------------------------------------------------------------

pub mod connection_pools;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Servers {
    pub client: Client,
    pub region: String,
}

impl Servers {
    pub async fn read(&self, id: &str) -> Result<Option<Server>, ProviderError> { self.cluster(id).await?.map(|cluster| self.server(cluster)).transpose() }

    pub async fn list(&self) -> Result<Vec<Server>, ProviderError> { self.clusters().await.map(|clusters| clusters.into_iter().filter_map(|cluster| self.server(cluster).ok()).collect()) }

    pub async fn find(&self, spec: &ServerSpec<'_>, request: Uuid) -> Result<Option<Server>, ProviderError> {
        self.clusters()
            .await?
            .into_iter()
            .filter(|cluster| cluster.name == spec.name)
            .at_most_one()
            .map_err(|_| ProviderError::Ambiguous { provider: Provider::Digitalocean, resource: spec.name.to_owned() })?
            .map(|cluster| {
                (self.fulfils(&cluster, spec) && cluster.is_owned(request)).ok_or_else(|| refused(spec.name, "the cluster belongs to another request or network"))?;
                self.server(cluster)
            })
            .transpose()
    }

    pub async fn create(&self, spec: &ServerSpec<'_>, request: Uuid) -> Result<Server, ProviderError> {
        let resize = Resize::new(spec)?;
        match self.find(spec, request).await? {
            Some(current) => Ok(current),
            None => {
                let body = Create { resize, name: spec.name, region: &self.region, engine: slug(spec.engine), version: spec.version, private_network_uuid: spec.network, tags: [owner_tag(request)] };
                let Answer { database } = self.client.write::<Answer>(Method::POST, ["databases"], &body).await?;
                self.fulfils(&database, spec).ok_or_else(|| refused(spec.name, "the create response identifies a different cluster").unconfirmed())?;
                self.server(database).map_err(ProviderError::unconfirmed)
            }
        }
    }

    pub async fn update(&self, id: &str, spec: &ServerSpec<'_>, request: Uuid) -> Result<(), ProviderError> {
        let resize = Resize::new(spec)?;
        let current = self.server(self.owned(id, request).await?.ok_or_else(|| refused(spec.name, "the recorded cluster is absent"))?)?;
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
            .find::<Answer>(["databases", &expected.to_string()])
            .await?
            .map(|Answer { database }| (database.id == expected && database.region == self.region).then_some(database).ok_or_else(|| mismatch(Provider::Digitalocean, id, &self.region)))
            .transpose()
    }

    async fn clusters(&self) -> Result<Vec<Cluster>, ProviderError> {
        #[derive(Deserialize)]
        struct Databases {
            #[serde(default)]
            databases: Vec<Cluster>,
        }

        self.client.list(["databases"], [], |page: Databases| page.databases).await
    }

    fn server(&self, cluster: Cluster) -> Result<Server, ProviderError> {
        let id = cluster.id.to_string();
        let engine = [Engine::Postgres, Engine::Valkey].into_iter().find(|engine| slug(*engine) == cluster.engine).ok_or_else(|| mismatch(Provider::Digitalocean, &id, &self.region))?;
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
            && spec.network.is_none_or(|expected| cluster.private_network_uuid.as_deref().is_some_and(|network| network.eq_ignore_ascii_case(expected)))
    }
}

#[derive(Deserialize)]
struct Answer {
    database: Cluster,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn slug(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "pg",
        Engine::Valkey => "valkey",
    }
}

fn owner_tag(request: Uuid) -> String { format!("database-{}", request.simple()) }

fn refused(resource: &str, reason: &'static str) -> ProviderError { ProviderError::Configuration { provider: Provider::Digitalocean, resource: resource.to_owned(), reason } }
