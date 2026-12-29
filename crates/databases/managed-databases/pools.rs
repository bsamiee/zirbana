use core::{future::ready, num::NonZero};
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Answer, Team};
use zirbana_accounts::http::omit_nulls;
use zirbana_accounts::{
    CONCURRENT_READS, Comparison, Difference, Discovery, Identity, Lookup, ObjectReference, Observation, Operation, Owner, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier,
    SyncStatus,
};

use crate::servers::digitalocean::{Cluster, Credentials, slug};
use crate::servers::{Access, Endpoint, Engine, Role, Server};

// --- [VALUES] --------------------------------------------------------------------------

const MODE: &str = "transaction";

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

impl Pool {
    #[must_use]
    pub fn of_user(server: &ObjectReference, user: &str) -> ObjectReference { Self::record(server, Self::owner(&server.identity.id, user), user) }

    #[must_use]
    pub fn record(server: &ObjectReference, owner: Uuid, user: &str) -> ObjectReference {
        let identity = Self::identity(&server.identity.id, &Owner::name("pool", owner), MODE, Some(user));
        ObjectReference { identity, owner: Some(owner), account: server.account.clone(), scope: server.scope.clone() }
    }

    fn owner(server: &str, user: &str) -> Uuid { Uuid::new_v5(&Uuid::new_v5(&Uuid::NAMESPACE_OID, server.as_bytes()), user.as_bytes()) }

    fn identity(server: &str, name: &str, mode: &str, user: Option<&str>) -> Identity {
        let id = format!("{server}/{name}");
        Identity { immutable: user.map_or_else(|| format!("{id}/{mode}"), |user| format!("{id}/{mode}/{user}")), id }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub server: &'input Observation<Server>,
    pub database: &'input str,
    pub user: &'input str,
    pub size: NonZero<u32>,
}

#[derive(Debug, Clone, Copy)]
pub struct Change<'input> {
    pub target: Request<'input>,
    pub previous_database: Option<&'input str>,
}

#[derive(Debug, Clone)]
pub struct Allotment<'input> {
    pub users: Vec<&'input str>,
    pub size: NonZero<u32>,
}

impl Resource for Pool {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;

    fn compare(found: &Observation<Self>, change: &Change<'_>, _: Provider, (): ()) -> Comparison {
        let Change { target, previous_database } = *change;
        let pool = &found.observed;
        let refusal = match pool.database.as_str() {
            _ if !found.ready => Some(Refusal::State("the pool is not in transaction mode")),
            db if pool.server != target.server.identity.id || pool.user.as_deref() != Some(target.user) || db != target.database && Some(db) != previous_database =>
                Some(Refusal::State("the pool serves another database or login")),
            _ => None,
        };
        let differences = [
            (pool.database != target.database).then(|| Difference::new("database", target.database, &pool.database)),
            (pool.size != target.size).then(|| Difference::new("size", target.size, pool.size)),
        ];
        Comparison { refusal, differences: differences.into_iter().flatten().collect(), ..Comparison::default() }
    }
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
        let Identity { id, immutable } = Pool::identity(server, &self.name, &self.mode, self.user.as_deref());
        let owner = Owner::named("pool", &self.name);
        let pool = Pool { server: server.to_owned(), database: self.db, user: self.user, size: self.size, endpoints, connection_name };
        Observation { name: Some(self.name), ..Observation::new(id, immutable, owner, self.mode == MODE, pool) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Pool> for Team {
    fn list(&self) -> Discovery<'_, Pool> {
        let clusters = self
            .client
            .rows::<Cluster>(["databases"], [])
            .try_filter(move |cluster| ready(cluster.engine == slug(Engine::Postgres) && self.location().region.as_ref().is_none_or(|region| region == &cluster.region)));
        let pools = clusters
            .map_ok(async |cluster| {
                let pools = list_for_server(self, &cluster.id).await?;
                Ok(pools.into_iter().map(move |mut pool| {
                    pool.location.region = Some(cluster.region.clone());
                    pool
                }))
            })
            .try_buffered(CONCURRENT_READS);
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

    fn marks(&self) -> bool { false }

    async fn find_order(&self, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Pool>>, ProviderError> {
        let id = format!("{}/{}", request.server.identity.id, Owner::name("pool", owner));
        let found = Supplier::<Pool>::find(self, Lookup::Id(&id)).await?;
        let Some(pool) = found else { return Ok(None) };
        match Pool::compare(&pool, &Change { target: *request, previous_database: None }, Provider::Digitalocean, ()).refusal {
            Some(refusal) => Err(Provider::Digitalocean.refuse(id, refusal)),
            None => Ok(Some(Observation { location: request.server.location.clone(), ..pool })),
        }
    }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (server, name) = (&request.server.identity.id, Owner::name("pool", owner));
        self.location.contains(Provider::Digitalocean, &request.server.location).ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::State("the cluster is outside the selected region")))?;
        request.server.ready.ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::State("the cluster is not ready")))?;
        request.server.observed.runs(Engine::Postgres, None).ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::Unsupported("connection pools require a PostgreSQL cluster")))?;
        let body = json!({ "name": name, "mode": MODE, "db": request.database, "user": request.user, "size": request.size });
        self.client.submit(Method::POST, ["databases", server, "pools"], Some(&body)).await.map(|()| Submission::new(format!("{server}/{name}"), None))
    }

    async fn apply(&self, found: &Observation<Pool>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Request { database, user, size, .. } = change.target;
        let body = json!({ "mode": MODE, "db": database, "user": user, "size": size });
        self.client.submit(Method::PUT, pool_path(&found.identity.id)?, Some(&omit_nulls(body))).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Pool>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(pool_path(&found.identity.id)?).await.map(|()| None) }
}

pub async fn reconcile(pools: &dyn Supplier<Pool>, server: &ObjectReference, target: Request<'_>, previous_database: Option<&str>) -> Result<Observation<Pool>, ProviderError> {
    let (owner, reference) = (Pool::owner(&server.identity.id, target.user), Pool::of_user(server, target.user));
    match pools.recorded(&reference).await? {
        Some(_) => pools.change(&reference, &Change { target, previous_database }, owner).await,
        None => pools.create(target, owner).await,
    }?;
    let pool = pools.require(&reference).await?;
    let status = pools.compare(&pool, &Change { target, previous_database: None }).status();
    (status == SyncStatus::Synced)
        .then_some(pool)
        .ok_or_else(|| Provider::Digitalocean.refuse(&reference.identity.id, Refusal::State("it does not serve the database, login and size of its request yet")))
}

pub async fn allot(account: &dyn Access, (held, server): (&ObjectReference, &Observation<Server>), allotments: &[Allotment<'_>], total: u64) -> Result<Option<Vec<NonZero<u32>>>, ProviderError> {
    let Some(pools) = account.pools() else { return Ok(Some(allotments.iter().map(|allotment| allotment.size).collect())) };
    let existing = account.list_pools(&held.identity.id).await?;
    let claims = allotments.iter().enumerate().flat_map(|(index, allotment)| allotment.users.iter().map(move |user| (Pool::of_user(held, user).identity.id, (index, *user))));
    let claims = claims.collect::<BTreeMap<_, _>>();
    let (own, others): (Vec<_>, Vec<_>) = existing.iter().partition(|pool| claims.contains_key(&pool.identity.id));
    let connections = |size: NonZero<u32>| NonZero::<u64>::from(size).get();
    let free = total.saturating_sub(others.iter().map(|pool| connections(pool.observed.size)).sum());
    let asked = allotments.iter().map(|allotment| connections(allotment.size)).sum::<u64>();
    let portion = |allotment: &Allotment<'_>| NonZero::new(u32::try_from(connections(allotment.size) * free.min(asked) / asked).ok()?);
    let Some(sizes) = allotments.iter().map(portion).collect::<Option<Vec<_>>>() else { return Ok(None) };
    let shrinking = own.into_iter().filter_map(|pool| {
        let (index, user) = *claims.get(&pool.identity.id)?;
        let size = *sizes.get(index)?;
        (pool.observed.size > size).then(|| Request { server, database: &pool.observed.database, user, size })
    });
    for request in shrinking {
        reconcile(pools, held, request, None).await?;
    }
    Ok(Some(sizes))
}

pub(crate) async fn list_for_server(team: &Team, server: &str) -> Result<Vec<Observation<Pool>>, ProviderError> {
    team.client.rows::<ConnectionPool>(["databases", server, "pools"], []).map_ok(|pool| pool.observe(server)).try_collect().await
}

fn pool_path(id: &str) -> Result<[&str; 4], ProviderError> {
    let (server, name) = id.split_once('/').ok_or_else(|| Provider::Digitalocean.refuse(id, "its ID names its cluster, then the pool"))?;
    Ok(["databases", server, "pools", name])
}
