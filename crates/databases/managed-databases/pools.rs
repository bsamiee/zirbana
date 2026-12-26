use core::{future::ready, num::NonZero};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Answer, Team};
use zirbana_accounts::http::stated;
use zirbana_accounts::{CONCURRENT_READS, Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Resource, Standing, Submission, Supplier};

use crate::servers::digitalocean::{Cluster, Credentials, slug};
use crate::servers::{Endpoint, Engine, Role, Server};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pool {
    pub server: String,
    pub database: String,
    pub user: Option<String>,
    pub size: NonZero<u32>,
    pub endpoints: Vec<Endpoint>,
    pub connection_name: String,
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub server: &'input Observation<Server>,
    pub database: &'input str,
    pub user: &'input str,
    pub size: NonZero<u32>,
}

impl Resource for Pool {
    type Request<'input> = Request<'input>;
    type Change<'input> = NonZero<u32>;

    fn compare(found: &Observation<Self>, size: &NonZero<u32>, _: Provider) -> Standing { if found.observed.size == *size { Standing::Settled } else { Standing::Differs } }
}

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
        let (id, owner) = (format!("{server}/{}", self.name), Owner::named("pool", &self.name));
        let pool = Pool { server: server.to_owned(), database: self.db, user: self.user, size: self.size, endpoints, connection_name };
        Observation { name: Some(self.name), ..Observation::new(&id, &id, owner, self.mode == "transaction", pool) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Pool> for Team {
    fn list(&self) -> Discovery<'_, Pool> {
        let clusters = self.client.rows::<Cluster>(["databases"], []).try_filter(|cluster| ready(cluster.engine == slug(Engine::Postgres)));
        let pools = clusters.map_ok(async |cluster| list_for_server(self, &cluster.id).await).try_buffered(CONCURRENT_READS);
        pools.map_ok(|observed| stream::iter(observed).map(Ok)).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Pool>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return lookup.select(Provider::Digitalocean, self.list()).await };
        let path @ [_, server, ..] = pool_path(id)?;
        Ok(self.client.find::<Answer<ConnectionPool>>(path).await?.map(|answer| answer.item.observe(server)))
    }

    fn marks(&self) -> bool { false }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (server, name) = (&request.server.identity.id, Owner::name("pool", owner));
        request.server.observed.runs(Engine::Postgres, None).ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::Unsupported("connection pools require a PostgreSQL cluster")))?;
        let body = json!({ "name": name, "mode": "transaction", "db": request.database, "user": request.user, "size": request.size });
        self.client.submit(Method::POST, ["databases", server, "pools"], Some(&body)).await.map(|()| Submission::new(format!("{server}/{name}"), None))
    }

    async fn apply(&self, found: &Observation<Pool>, size: &<Pool as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = json!({ "mode": "transaction", "db": found.observed.database, "user": found.observed.user, "size": size });
        self.client.submit(Method::PUT, pool_path(&found.identity.id)?, Some(&stated(body))).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Pool>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(pool_path(&found.identity.id)?).await.map(|()| None) }
}

pub async fn list_for_server(team: &Team, server: &str) -> Result<Vec<Observation<Pool>>, ProviderError> {
    let pools = team.client.find::<Answer<Option<Vec<ConnectionPool>>>>(["databases", server, "pools"]).await?.and_then(|answer| answer.item);
    Ok(pools.into_iter().flatten().map(|pool| pool.observe(server)).collect())
}

fn pool_path(id: &str) -> Result<[&str; 4], ProviderError> {
    let (server, name) = id.split_once('/').ok_or_else(|| Provider::Digitalocean.refuse(id, "its ID names its cluster, then the pool"))?;
    Ok(["databases", server, "pools", name])
}
