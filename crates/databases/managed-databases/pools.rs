use core::{iter, num::NonZero, ops::Deref};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use serde::{Serialize, Serializer};
use uuid::Uuid;
use zirbana_accounts::{Comparison, Difference, Identity, ObjectReference, Observation, Owner, ProviderError, Refusal, Resource, Supplier};

use crate::client::ServerClient;
use crate::servers::{Endpoint, Route, Server};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const MODE: &str = "transaction";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [POOLS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
    pub fn of_user(server: &ObjectReference, user: &str) -> ObjectReference {
        let owner = Self::owner(&server.identity.id, user);
        let identity = Self::identity(&server.identity.id, &Owner::name("pool", owner), MODE, Some(user));
        ObjectReference { account: server.account.clone(), scope: server.scope.clone(), ..ObjectReference::new::<Self>(identity, Some(owner)) }
    }

    fn owner(server: &str, user: &str) -> Uuid { Uuid::new_v5(&Uuid::new_v5(&Uuid::NAMESPACE_OID, server.as_bytes()), user.as_bytes()) }

    pub(crate) fn identity(server: &str, name: &str, mode: &str, user: Option<&str>) -> Identity {
        let id = format!("{server}/{name}");
        Identity { immutable: user.map_or_else(|| format!("{id}/{mode}"), |user| format!("{id}/{mode}/{user}")), id }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request<'input> {
    #[serde(serialize_with = "server_id")]
    pub server: &'input Observation<Server>,
    pub database: &'input str,
    pub previous_database: Option<&'input str> = None,
    pub user: &'input str,
    pub size: NonZero<u32>,
}

impl Resource for Pool {
    type Request<'input> = Request<'input>;
    type Change<'input> = Request<'input>;

    const KIND: &'static str = "connection pool";

    fn compare(pool: &Observation<Self>, request: &Request<'_>, (): ()) -> Comparison {
        let Self { server, database, user, size, .. } = &pool.observed;
        let serves_request = *server == request.server.identity.id && user.as_deref() == Some(request.user) && [Some(request.database), request.previous_database].contains(&Some(database.as_str()));
        let refusal = match pool.failure() {
            Some(_) => Some(Refusal::State("the pool is not in transaction mode")),
            None => (!serves_request).then_some(Refusal::State("the pool serves another database or login")),
        };
        let differences =
            [(database != request.database).then(|| Difference::new("database", request.database, database)), (*size != request.size).then(|| Difference::new("size", request.size, size))];
        Comparison { refusal, differences: differences.into_iter().flatten().collect(), ..Comparison::default() }
    }
}

// --- [POOLERS]

#[derive(Debug, Clone, Copy)]
pub enum Pooler<'server> {
    Absent,
    Endpoint(&'server Endpoint),
    Logins(LoginPooler<'server>),
}

#[derive(Debug, Clone, Copy)]
pub struct LoginPooler<'server> {
    pools: &'server dyn Supplier<Pool>,
    client: &'server ServerClient,
    route: Route<'server>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PooledDatabase {
    pub endpoint: Endpoint,
    pub database: String,
}

#[derive(Debug, Clone)]
pub struct Allotment<'input> {
    pub users: Vec<&'input str>,
    pub size: NonZero<u32>,
}

impl Pooler<'_> {
    pub async fn divide(&self, allotments: &[Allotment<'_>], total: u64) -> Result<Option<Vec<NonZero<u32>>>, ProviderError> {
        let Self::Logins(logins) = self else { return Ok(Some(allotments.iter().map(|allotment| allotment.size).collect())) };
        let pools = logins.present().await?;
        let Some(sizes) = logins.portions(&pools, allotments, total) else { return Ok(None) };
        let desired = iter::zip(allotments, &sizes).flat_map(|(Allotment { users, .. }, size)| users.iter().map(move |user| (*user, *size)));
        logins.settle_each(&pools, desired.filter(|(user, size)| logins.pool_of(&pools, user).is_some_and(|pool| pool.size > *size))).await?;
        Ok(Some(sizes))
    }

    pub async fn serve(&self, request: Request<'_>, former_user: Option<&str>) -> Result<Option<PooledDatabase>, ProviderError> {
        let logins = match self {
            Self::Absent => return Ok(None),
            Self::Endpoint(endpoint) => return Ok(Some(PooledDatabase { endpoint: (*endpoint).clone(), database: request.database.to_owned() })),
            Self::Logins(logins) => logins,
        };
        let Request { user, size, .. } = request;
        let former = former_user.map(async |former| Ok::<_, ProviderError>(logins.pools.recorded(&Pool::of_user(&logins.client.reference, former)).await?.map(|_| former)));
        let own = match OptionFuture::from(former).await.transpose()?.flatten() {
            None => size,
            Some(former) => {
                let mut parts = shares(size, 2);
                logins.settle(Request { user: former, size: parts.next().unwrap_or(size), ..request }).await?;
                parts.next().unwrap_or(size)
            }
        };
        let Pool { endpoints, connection_name, .. } = logins.settle(Request { size: own, ..request }).await?;
        let is_private = matches!(logins.route, Route::Private);
        let endpoint = endpoints.into_iter().find(|endpoint| endpoint.private.is_none_or(|private| private == is_private));
        let missing = || logins.pools.provider().refuse(format_args!("the pool of {user}"), Refusal::State("it has no endpoint on the selected network"));
        Ok(Some(PooledDatabase { endpoint: endpoint.ok_or_else(missing)?, database: connection_name }))
    }

    pub async fn resize(&self, allotments: &[Allotment<'_>], total: u64) -> Result<(), ProviderError> {
        let Self::Logins(logins) = self else { return Ok(()) };
        let pools = logins.present().await?;
        let served = allotments.iter().map(|Allotment { users, size }| Allotment { users: users.iter().copied().filter(|user| logins.pool_of(&pools, user).is_some()).collect(), size: *size });
        let served = served.filter(|allotment| !allotment.users.is_empty()).collect::<Vec<_>>();
        let sizes = logins.portions(&pools, &served, total).unwrap_or_default();
        logins.settle_each(&pools, iter::zip(&served, sizes).flat_map(|(Allotment { users, .. }, size)| iter::zip(users.iter().copied(), shares(size, users.len())))).await
    }

    pub async fn close(&self, users: impl IntoIterator<Item: AsRef<str>>) -> Vec<(String, ProviderError)> {
        let Self::Logins(LoginPooler { pools, client, .. }) = *self else { return Vec::new() };
        let closing = users.into_iter().map(|user| Pool::of_user(&client.reference, user.as_ref()));
        let closing = closing.map(async |pool| pools.remove(&pool, Uuid::new_v4()).await.err().map(|error| (pool.identity.id, error)));
        join_all(closing).await.into_iter().flatten().collect()
    }
}

impl LoginPooler<'_> {
    async fn present(&self) -> Result<BTreeMap<String, Pool>, ProviderError> {
        let pools = self.client.service.pools_of(&self.client.reference.identity.id).await?;
        Ok(pools.into_iter().map(|pool| (pool.identity.id, pool.observed)).collect())
    }

    fn pool_of<'pools>(&self, pools: &'pools BTreeMap<String, Pool>, user: &str) -> Option<&'pools Pool> { pools.get(&Pool::of_user(&self.client.reference, user).identity.id) }

    fn portions(&self, pools: &BTreeMap<String, Pool>, allotments: &[Allotment<'_>], total: u64) -> Option<Vec<NonZero<u32>>> {
        let connections = |size: NonZero<u32>| NonZero::<u64>::from(size).get();
        let own = allotments.iter().flat_map(|allotment| &allotment.users).map(|user| Pool::of_user(&self.client.reference, user).identity.id).collect::<BTreeSet<_>>();
        let free = total.saturating_sub(pools.iter().filter(|(id, _)| !own.contains(*id)).map(|(_, pool)| connections(pool.size)).sum());
        let desired = allotments.iter().map(|allotment| connections(allotment.size)).sum::<u64>();
        allotments.iter().map(|allotment| NonZero::new(u32::try_from(connections(allotment.size) * free.min(desired) / desired).ok()?)).collect()
    }

    async fn settle_each<'user>(&self, pools: &BTreeMap<String, Pool>, sizes: impl IntoIterator<Item = (&'user str, NonZero<u32>)>) -> Result<(), ProviderError> {
        let settling = sizes.into_iter().filter_map(|(user, size)| Some((self.pool_of(pools, user)?, user, size))).sorted_by_key(|(pool, _, size)| pool.size < *size);
        for (Pool { database, .. }, user, size) in settling {
            self.settle(Request { server: &self.client.server, database, user, size, .. }).await?;
        }
        Ok(())
    }

    async fn settle(&self, request: Request<'_>) -> Result<Pool, ProviderError> {
        let owner = Pool::owner(&self.client.reference.identity.id, request.user);
        let (_, pool) = self.pools.order(&request, owner, None, &[request], self.pools.limits().step).await?;
        Ok(pool.observed)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerClient {
    pub fn pooler<'server>(&'server self, route: Route<'server>) -> Pooler<'server> {
        let logins = self.service.pools().map(|pools| Pooler::Logins(LoginPooler { pools, client: self, route }));
        logins.or_else(|| self.server.observed.pooler(route).map(Pooler::Endpoint)).unwrap_or(Pooler::Absent)
    }
}

fn shares(size: NonZero<u32>, logins: usize) -> impl Iterator<Item = NonZero<u32>> {
    let logins = u32::try_from(logins).unwrap_or(u32::MAX);
    (0..logins).rev().map(move |left| NonZero::new((size.get() + left) / logins).unwrap_or(NonZero::<u32>::MIN))
}

fn server_id<S>(server: &impl Deref<Target = Observation<Server>>, serializer: S) -> Result<S::Ok, S::Error>
where S: Serializer {
    server.identity.id.serialize(serializer)
}
