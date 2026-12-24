use core::num::NonZero;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Replay, Resource, Submission, Supplier};

use super::{Pool, Request};
use crate::servers::digitalocean::{Cluster, Credentials, PROVIDER};
use crate::servers::{Engine, Role};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Answer {
    pool: Native,
}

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

impl Native {
    fn observe(self, server: &str) -> Observation<Pool> {
        let id = format!("{server}/{}", self.name);
        let owner = self.name.strip_prefix("pool-").and_then(|owner| owner.parse().ok()).map(Owner::Request);
        let connections = [(&self.connection, false), (&self.private_connection, true)];
        let endpoints = connections.into_iter().filter_map(|(held, private)| held.as_ref()?.endpoint(Role::Primary, private)).collect();
        let connection_name = self.connection.and_then(|access| access.database).filter(|name| !name.is_empty()).unwrap_or_else(|| self.name.clone());
        let observed = Pool { server: server.to_owned(), database: self.db, user: self.user, size: self.size, endpoints, connection_name };
        Observation { name: Some(self.name), ..Observation::new(id.clone(), id, owner, self.mode == "transaction", observed) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Pool> for Team {
    fn list(&self) -> Discovery<'_, Pool> {
        let clusters = self.client.rows::<Cluster>(["databases"], []).try_filter(|cluster| core::future::ready(cluster.engine() == Some(Engine::Postgres)));
        let pools = clusters.and_then(async move |cluster| {
            let server = cluster.id.to_string();
            let held = self.client.list::<Native>(["databases", &server, "pools"], []).await?;
            Ok(stream::iter(held.into_iter().map(move |pool| Ok(pool.observe(&server)))))
        });
        pools.try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Pool>>, ProviderError> {
        match lookup {
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
            Lookup::Id(id) => {
                let (server, name) = parts(id)?;
                Ok(self.client.find::<Answer>(["databases", server, "pools", name]).await?.map(|answer| answer.pool.observe(server)))
            }
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    fn marks(&self) -> bool { false }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let server = &request.server.identity.id;
        (request.server.observed.engine == Engine::Postgres).ok_or_else(|| PROVIDER.refuse(server, Refusal::Unsupported("connection pools require a PostgreSQL cluster")))?;
        let body = json!({ "name": Lookup::Owner(owner).name("pool"), "mode": "transaction", "db": request.database, "user": request.user, "size": request.size });
        self.client.write::<Answer>(Method::POST, ["databases", server, "pools"], &body).await.map(|answer| Submission::new(format!("{server}/{}", answer.pool.name), None))
    }

    async fn apply(&self, found: &Observation<Pool>, size: &<Pool as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (server, name) = parts(&found.identity.id)?;
        let body = json!({ "mode": "transaction", "db": found.observed.database, "user": found.observed.user, "size": size });
        self.client.submit(Method::PUT, ["databases", server, "pools", name], Some(&body)).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Pool>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (server, name) = parts(&found.identity.id)?;
        self.client.delete(["databases", server, "pools", name]).await.map(|()| None)
    }
}

fn parts(id: &str) -> Result<(&str, &str), ProviderError> { id.split_once('/').ok_or_else(|| PROVIDER.refuse(id, "a pool is named by its cluster and its own name")) }
