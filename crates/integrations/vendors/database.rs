use core::num::NonZero;

use itertools::Itertools;
use reqwest::Method;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::account::{Accounts, Provider};
use crate::digitalocean::Api;
use crate::errors::VendorsError;

// --- [CLUSTERS] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Engine {
    #[serde(rename = "pg")]
    Postgres,
    #[serde(rename = "valkey")]
    Valkey,
}

impl Engine {
    const fn slug(self) -> &'static str {
        match self {
            Self::Postgres => "pg",
            Self::Valkey => "valkey",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ClusterSpec<'input> {
    pub name: &'input str,
    pub region: &'input str,
    pub size: &'input str,
    pub engine: Engine,
    pub version: Option<&'input str>,
    pub nodes: NonZero<u32>,
    pub network: Option<Uuid>,
    pub storage_mib: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cluster {
    pub id: Uuid,
    pub name: String,
    pub region: String,
    pub size: Option<String>,
    pub version: Option<String>,
    pub num_nodes: Option<NonZero<u32>>,
    pub storage_size_mib: Option<NonZero<u64>>,
    pub status: Option<String>,
    pub connection: Option<Endpoint>,
    pub private_connection: Option<Endpoint>,
    pub standby_connection: Option<Endpoint>,
    pub standby_private_connection: Option<Endpoint>,
}

impl Cluster {
    #[must_use]
    pub fn ready(&self) -> bool { self.status.as_deref() == Some("online") }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub ssl: Option<bool>,
}

#[derive(Debug, Clone, Copy)]
pub struct PoolSpec<'input> {
    pub database: &'input str,
    pub user: &'input str,
    pub size: NonZero<u32>,
    pub private: bool,
}

#[derive(Debug)]
pub struct Connection {
    pub endpoint: Endpoint,
    pub user: String,
    pub password: SecretString,
    pub database: Option<String>,
}

#[derive(Deserialize)]
struct Native {
    #[serde(flatten)]
    cluster: Cluster,
    engine: String,
    private_network_uuid: Option<String>,
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Response<T> {
    database: T,
}

#[derive(Deserialize)]
struct Listed {
    databases: Vec<Native>,
}

#[derive(Serialize)]
struct Capacity<'spec> {
    size: &'spec str,
    num_nodes: NonZero<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage_size_mib: Option<NonZero<u64>>,
}

#[derive(Serialize)]
struct Create<'spec> {
    #[serde(flatten)]
    capacity: Capacity<'spec>,
    name: &'spec str,
    region: &'spec str,
    engine: Engine,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<&'spec str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    private_network_uuid: Option<Uuid>,
    tags: [String; 1],
}

impl ClusterSpec<'_> {
    pub async fn observe(&self, accounts: &Accounts, attempt: Uuid) -> Result<Option<Cluster>, VendorsError> {
        self.locate(&accounts.digitalocean(self.name)?, attempt).await.map(|found| found.map(|native| native.cluster))
    }

    pub async fn create(&self, accounts: &Accounts, attempt: Uuid) -> Result<Cluster, VendorsError> {
        self.storage()?;
        let api = accounts.digitalocean(self.name)?;
        match self.locate(&api, attempt).await? {
            Some(current) => Ok(current.cluster),
            None => {
                let desired =
                    Create { capacity: self.capacity(), name: self.name, region: self.region, engine: self.engine, version: self.version, private_network_uuid: self.network, tags: [tag(attempt)] };
                let received: Response<Native> = api.write(Method::POST, ["databases"], &desired).await?;
                self.matches(&received.database).then_some(received.database.cluster).ok_or_else(|| self.refuse("the create response identifies a different cluster").unconfirmed())
            }
        }
    }

    pub async fn resize(&self, accounts: &Accounts, expected: &Cluster, attempt: Uuid) -> Result<(), VendorsError> {
        self.storage()?;
        let api = accounts.digitalocean(self.name)?;
        let current = self.find(&api, expected.id, attempt).await?.ok_or_else(|| self.refuse("the recorded cluster is absent"))?;
        let current = current.cluster;
        let size = current.size.as_deref() == Some(self.size) && current.num_nodes == Some(self.nodes);
        let storage = self.storage_mib.is_none_or(|wanted| current.storage_size_mib.is_some_and(|present| present >= wanted));
        match (size, storage) {
            (true, true) => Ok(()),
            _ => {
                let capacity = Capacity { storage_size_mib: self.storage_mib.filter(|_| !storage), ..self.capacity() };
                api.submit(Method::PUT, ["databases", &expected.id.to_string(), "resize"], Some(&capacity)).await
            }
        }
    }

    pub async fn retire(&self, accounts: &Accounts, expected: &Cluster, attempt: Uuid) -> Result<(), VendorsError> {
        let api = accounts.digitalocean(self.name)?;
        match self.find(&api, expected.id, attempt).await? {
            None => Ok(()),
            Some(_) => api.remove(["databases", &expected.id.to_string()]).await,
        }
    }

    pub async fn connection(&self, accounts: &Accounts, expected: &Cluster, attempt: Uuid, private: bool) -> Result<Connection, VendorsError> {
        #[derive(Deserialize)]
        struct NativeConnection {
            #[serde(flatten)]
            endpoint: Endpoint,
            user: String,
            password: SecretString,
            database: Option<String>,
        }

        #[derive(Deserialize)]
        struct Connections {
            #[serde(flatten)]
            native: Native,
            connection: Option<NativeConnection>,
            private_connection: Option<NativeConnection>,
        }

        let api = accounts.digitalocean(self.name)?;
        let Response { database } = api.get::<Response<Connections>>(["databases", &expected.id.to_string()], &[]).await?;
        self.verify(&database.native, expected.id, attempt)?;
        let NativeConnection { endpoint, user, password, database } =
            if private { database.private_connection } else { database.connection }
                .filter(|native| usable(&native.endpoint))
                .ok_or_else(|| self.refuse("the selected connection is not available"))?;
        Ok(Connection { endpoint, user, password, database })
    }

    pub async fn pool(&self, accounts: &Accounts, expected: &Cluster, attempt: Uuid, desired: PoolSpec<'_>) -> Result<(Endpoint, String), VendorsError> {
        #[derive(Deserialize)]
        struct PoolEndpoint {
            #[serde(flatten)]
            endpoint: Endpoint,
            database: Option<String>,
        }

        #[derive(Deserialize)]
        struct Pool {
            name: String,
            mode: String,
            db: String,
            user: Option<String>,
            size: NonZero<u32>,
            connection: Option<PoolEndpoint>,
            private_connection: Option<PoolEndpoint>,
        }

        #[derive(Deserialize)]
        struct Answer {
            pool: Pool,
        }

        #[derive(Serialize)]
        struct Settings<'input> {
            mode: &'static str,
            db: &'input str,
            user: &'input str,
            size: NonZero<u32>,
        }

        #[derive(Serialize)]
        struct CreatePool<'input> {
            name: &'input str,
            #[serde(flatten)]
            settings: Settings<'input>,
        }

        (self.engine == Engine::Postgres).then_some(()).ok_or_else(|| self.refuse("connection pools require a PostgreSQL cluster"))?;
        let api = accounts.digitalocean(self.name)?;
        self.find(&api, expected.id, attempt).await?.ok_or_else(|| self.refuse("the recorded cluster is absent"))?;
        let id = expected.id.to_string();
        let key = Uuid::new_v5(&attempt, format!("{}\0{}", desired.database, desired.user).as_bytes());
        let name = format!("pool-{}", key.simple());
        let mode = "transaction";
        let settings = Settings { mode, db: desired.database, user: desired.user, size: desired.size };
        let matches = |pool: &Pool| pool.name == name && pool.mode == mode && pool.db == desired.database && pool.user.as_deref() == Some(desired.user);
        let pool = match api.find::<Answer>(["databases", &id, "pools", &name]).await? {
            Some(Answer { pool }) if matches(&pool) => {
                if pool.size != desired.size {
                    api.submit(Method::PUT, ["databases", &id, "pools", &name], Some(&settings)).await?;
                }
                pool
            }
            Some(_) => return Err(self.refuse("the pool points to another database, role, or mode")),
            None => {
                let Answer { pool } = api.write(Method::POST, ["databases", &id, "pools"], &CreatePool { name: &name, settings }).await?;
                (matches(&pool) && pool.size == desired.size).then_some(pool).ok_or_else(|| self.refuse("the provider returned a different pool").unconfirmed())?
            }
        };
        let address = if desired.private { pool.private_connection } else { pool.connection }
            .filter(|address| usable(&address.endpoint))
            .ok_or_else(|| self.refuse("the pool has no connection on the selected network"))?;
        Ok((address.endpoint, address.database.filter(|database| !database.is_empty()).unwrap_or(pool.name)))
    }

    const fn capacity(&self) -> Capacity<'_> { Capacity { size: self.size, num_nodes: self.nodes, storage_size_mib: self.storage_mib } }

    fn storage(&self) -> Result<(), VendorsError> {
        (self.engine == Engine::Postgres || self.storage_mib.is_none()).then_some(()).ok_or_else(|| self.refuse("custom storage size requires a PostgreSQL cluster"))
    }

    fn verify(&self, native: &Native, id: Uuid, attempt: Uuid) -> Result<(), VendorsError> {
        (native.cluster.id == id).then_some(()).ok_or_else(|| self.refuse("the cluster ID changed"))?;
        self.owned(native, attempt)
    }

    fn matches(&self, native: &Native) -> bool {
        native.cluster.name == self.name
            && native.cluster.region == self.region
            && native.engine == self.engine.slug()
            && self.network.is_none_or(|expected| native.private_network_uuid.as_deref().and_then(|uuid| uuid.parse::<Uuid>().ok()) == Some(expected))
    }

    fn owned(&self, native: &Native, attempt: Uuid) -> Result<(), VendorsError> {
        let marker = tag(attempt);
        (self.matches(native) && native.tags.as_ref().is_some_and(|tags| tags.contains(&marker))).then_some(()).ok_or_else(|| self.refuse("the cluster belongs to another request or network"))
    }

    async fn locate(&self, api: &Api, attempt: Uuid) -> Result<Option<Native>, VendorsError> {
        let rows = api.list(["databases"], [], |page: Listed| page.databases).await?;
        rows.into_iter()
            .filter(|row| row.cluster.name == self.name)
            .at_most_one()
            .map_err(|_| VendorsError::Ambiguous { provider: Provider::Digitalocean, resource: self.name.to_owned() })?
            .map(|native| self.owned(&native, attempt).map(|()| native))
            .transpose()
    }

    async fn find(&self, api: &Api, id: Uuid, attempt: Uuid) -> Result<Option<Native>, VendorsError> {
        api.find::<Response<Native>>(["databases", &id.to_string()])
            .await?
            .map(|Response { database }| self.verify(&database, id, attempt).map(|()| database))
            .transpose()
    }

    fn refuse(&self, reason: &'static str) -> VendorsError { VendorsError::Configuration { provider: Provider::Digitalocean, resource: self.name.to_owned(), reason } }
}

const fn usable(endpoint: &Endpoint) -> bool { !endpoint.host.is_empty() && endpoint.port != 0 }

fn tag(attempt: Uuid) -> String { format!("database-{}", attempt.simple()) }
