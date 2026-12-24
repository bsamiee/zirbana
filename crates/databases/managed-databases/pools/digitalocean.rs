use core::future::ready;
use core::num::NonZero;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::http::stated;
use zirbana_accounts::rest::Kind;
use zirbana_accounts::{Lookup, Observation, Operation, Owner, ProviderError, Refusal, Resource, Submission};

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
impl Kind<Team> for Pool {
    const ENDPOINT: Endpoint = Endpoint { names: |_| &["databases", "pools"], listings: &[], tagged_as: None };
    const MARKS: bool = false;

    fn rows(team: &Team) -> BoxStream<'_, Result<(String, Value), ProviderError>> {
        let clusters = team.client.rows::<Cluster>(["databases"], []).try_filter(|cluster| ready(cluster.engine() == Some(Engine::Postgres)));
        let pools = clusters.and_then(async move |cluster| {
            let server = cluster.id.to_string();
            let held = team.client.list::<Value>(["databases", &server, "pools"], []).await?;
            Ok(stream::iter(held.into_iter().map(move |pool| PROVIDER.decode::<Native>(&pool).map(|native| (format!("{server}/{}", native.name), pool)))))
        });
        pools.try_flatten().boxed()
    }

    async fn observe(_: &Team, id: String, native: Value) -> Result<Option<Observation<Self>>, ProviderError> {
        let pool = PROVIDER.decode::<Native>(native)?;
        let server = id.split_once('/').map_or_default(|(server, _)| server.to_owned());
        let connections = [(&pool.connection, false), (&pool.private_connection, true)];
        let endpoints = connections.into_iter().filter_map(|(held, private)| held.as_ref()?.endpoint(Role::Primary, private)).collect();
        let connection_name = pool.connection.and_then(|access| access.database).filter(|name| !name.is_empty()).unwrap_or_else(|| pool.name.clone());
        let observed = Self { server, database: pool.db, user: pool.user, size: pool.size, endpoints, connection_name };
        Ok(Some(Observation { name: Some(pool.name.clone()), ..Observation::new(id.clone(), id, Owner::named("pool", &pool.name), pool.mode == "transaction", observed) }))
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (server, name) = (&request.server.identity.id, Lookup::Owner(owner).name("pool"));
        (request.server.observed.engine == Engine::Postgres).ok_or_else(|| PROVIDER.refuse(server, Refusal::Unsupported("connection pools require a PostgreSQL cluster")))?;
        let body = json!({ "name": name, "mode": "transaction", "db": request.database, "user": request.user, "size": request.size });
        team.client.submit(Method::POST, ["databases", server, "pools"], Some(&body)).await.map(|()| Submission::new(format!("{server}/{name}"), None))
    }

    async fn apply(team: &Team, found: &Observation<Self>, size: &<Self as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = json!({ "mode": "transaction", "db": found.observed.database, "user": found.observed.user, "size": size });
        team.client.submit(Method::PUT, Team::path::<Self>(&found.identity.id)?, Some(&stated(body))).await.map(|()| None)
    }
}
