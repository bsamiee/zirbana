use core::future::ready;
use core::num::NonZero;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Answer, Team};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Resource, Submission, Supplier};

use super::{Pool, Request};
use crate::servers::digitalocean::{Cluster, Credentials, PROVIDER};
use crate::servers::{Engine, Role};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Native {
    name: String,
    mode: String,
    db: String,
    user: Option<String>,
    size: NonZero<u32>,
    connection: Option<Credentials>,
    private_connection: Option<Credentials>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Pool> for Team {
    fn list(&self) -> Discovery<'_, Pool> {
        let clusters = self.client.rows::<Cluster>(["databases"], []).try_filter(|cluster| ready(cluster.engine() == Engine::Postgres));
        let pools = clusters.map_ok(|cluster| {
            let server = cluster.id.to_string();
            let held = self.client.rows::<Native>(["databases", &server, "pools"], []);
            held.map_ok(move |pool| pool.observe(&server))
        });
        pools.try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Pool>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return lookup.select(PROVIDER, self.list()).await };
        let (server, name) = path(id)?;
        Ok(self.client.find::<Answer<Native>>(["databases", server, "pools", name]).await?.map(|answer| answer.item.observe(server)))
    }

    fn marks(&self) -> bool { false }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (server, name) = (&request.server.identity.id, Owner::name("pool", owner));
        (request.server.observed.engine == Engine::Postgres).ok_or_else(|| PROVIDER.refuse(server, Refusal::Unsupported("connection pools require a PostgreSQL cluster")))?;
        let body = json!({ "name": name, "mode": "transaction", "db": request.database, "user": request.user, "size": request.size });
        self.client.submit(Method::POST, ["databases", server, "pools"], Some(&body)).await.map(|()| Submission::new(format!("{server}/{name}"), None))
    }

    async fn apply(&self, found: &Observation<Pool>, size: &<Pool as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (server, name) = path(&found.identity.id)?;
        let body = json!({ "mode": "transaction", "db": found.observed.database, "user": found.observed.user, "size": size });
        self.client.submit(Method::PUT, ["databases", server, "pools", name], Some(&stated(body))).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Pool>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (server, name) = path(&found.identity.id)?;
        self.client.delete(["databases", server, "pools", name]).await.map(|()| None)
    }
}

impl Native {
    fn observe(self, server: &str) -> Observation<Pool> {
        let connections = [(&self.connection, false), (&self.private_connection, true)];
        let endpoints = connections.into_iter().filter_map(|(held, private)| held.as_ref()?.endpoint(Role::Primary, private)).collect();
        let connection_name = self.connection.and_then(|access| access.database).filter(|name| !name.is_empty()).unwrap_or_else(|| self.name.clone());
        let (id, owner) = (format!("{server}/{}", self.name), Owner::named("pool", &self.name));
        let pool = Pool { server: server.to_owned(), database: self.db, user: self.user, size: self.size, endpoints, connection_name };
        Observation { name: Some(self.name), ..Observation::new(&id, &id, owner, self.mode == "transaction", pool) }
    }
}

fn path(id: &str) -> Result<(&str, &str), ProviderError> { id.split_once('/').ok_or_else(|| PROVIDER.refuse(id, "its ID names its cluster, then the pool")) }
