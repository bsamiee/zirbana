use core::future::ready;
use core::num::NonZero;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Answer, Team};
use zirbana_accounts::http::stated;
use zirbana_accounts::{CONCURRENT_READS, Discovery, Location, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Submission, Supplier};

use super::{Mode, Pool, Pooler, Request, Settings};
use crate::servers::Engine;
use crate::servers::digitalocean::{Cluster, Connections, PROVIDER, engine};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Native {
    name: String,
    mode: Mode,
    db: String,
    user: Option<String>,
    size: NonZero<u32>,
    #[serde(flatten)]
    connections: Connections,
}

impl Native {
    fn observe(self, server: &str, location: Location) -> Observation<Pool> {
        let endpoints = self.connections.endpoints();
        let connection_name = self.connections.public.and_then(|access| access.database).filter(|name| !name.is_empty()).unwrap_or_else(|| self.name.clone());
        let (id, owner) = (id(server, &self.name), Owner::named("pool", &self.name));
        let user = self.user.filter(|user| !user.is_empty());
        let pool = Pool { server: server.to_owned(), database: self.db, user, mode: self.mode, size: self.size, endpoints, connection_name };
        Observation { name: Some(self.name), location, ..Observation::new(id.clone(), id, owner, true, pool) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Pool> for Team {
    fn list(&self) -> Discovery<'_, Pool> {
        let clusters = self.client.rows::<Cluster>(["databases"], []).try_filter(|cluster| ready(engine(&cluster.engine).0 == Engine::Postgres));
        let pools = clusters.map_ok(|cluster| held(self, cluster.id, Location { region: Some(cluster.region), zone: None })).try_buffered(CONCURRENT_READS);
        pools.map_ok(|observed| stream::iter(observed).map(Ok)).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Pool>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => read(self, id).await,
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
        }
    }

    async fn recover(&self, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Pool>>, ProviderError> { read(self, &id(&request.server.identity.id, &Owner::name("pool", owner))).await }

    fn marks(&self) -> bool { false }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (server, name) = (&request.server.identity.id, Owner::name("pool", owner));
        (request.server.observed.engine == Engine::Postgres).ok_or_else(|| PROVIDER.refuse(server, Refusal::Unsupported("connection pools require a PostgreSQL cluster")))?;
        let body = body(Some(&name), &request.settings);
        self.client.submit(Method::POST, ["databases", server, "pools"], Some(&body)).await.map(|()| Submission::new(id(server, &name), None))
    }

    async fn apply(&self, found: &Observation<Pool>, settings: &Settings<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.submit(Method::PUT, path(&found.identity.id)?, Some(&body(None, settings))).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Pool>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(path(&found.identity.id)?).await.map(|()| None) }
}

#[async_trait]
impl Pooler for Team {
    async fn pools(&self, server: &str) -> Result<Vec<Observation<Pool>>, ProviderError> { held(self, server.to_owned(), Location::default()).await }
}

async fn held(team: &Team, server: String, location: Location) -> Result<Vec<Observation<Pool>>, ProviderError> {
    let pools = team.client.find::<Answer<Option<Vec<Native>>>>(["databases", &server, "pools"]).await?.and_then(|answer| answer.item);
    Ok(pools.into_iter().flatten().map(|pool| pool.observe(&server, location.clone())).collect())
}

async fn read(team: &Team, id: &str) -> Result<Option<Observation<Pool>>, ProviderError> {
    let path @ [_, server, ..] = path(id)?;
    Ok(team.client.find::<Answer<Native>>(path).await?.map(|answer| answer.item.observe(server, Location::default())))
}

fn id(server: &str, name: &str) -> String { format!("{server}/{name}") }

fn path(id: &str) -> Result<[&str; 4], ProviderError> {
    let (server, name) = id.split_once('/').ok_or_else(|| PROVIDER.refuse(id, "its ID names its cluster, then the pool"))?;
    Ok(["databases", server, "pools", name])
}

fn body(name: Option<&str>, settings: &Settings<'_>) -> Value { stated(json!({ "name": name, "mode": settings.mode, "db": settings.database, "user": settings.user, "size": settings.size })) }
