use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::{TryStreamExt, future::join_all};
use itertools::Itertools;
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{Comparison, Difference, Identity, ObjectReference, Observation, Owner, ProviderError, Refusal, Resource, Supplier};

use crate::client::ServerClient;
use crate::servers::{Endpoint, Route};

// --- [VALUES] --------------------------------------------------------------------------

pub const EXHAUSTED: Refusal = Refusal::Invalid("the pools of other logins leave no connection for it. Divide the connections among the logins of all apps again");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [POOLS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pool {
    pub user: Option<String>,
    pub database: String,
    pub size: NonZero<u32>,
    pub endpoints: Vec<Endpoint>,
    pub connection_name: String,
}

impl Resource for Pool {
    type Request<'input> = Request<'input>;
    type Change<'input> = Request<'input>;

    const KIND: &'static str = "connection pool";

    fn completion<'input>(request: &Self::Request<'input>) -> Option<Self::Change<'input>> { Some(*request) }

    fn compare(pool: &Observation<Self>, request: &Request<'_>, (): ()) -> Comparison {
        let Self { database, size, .. } = &pool.observed;
        let differences =
            [(database != request.database).then(|| Difference::new("database", request.database, database)), (*size != request.size).then(|| Difference::new("size", request.size, size))];
        let refusal = (pool.identity.immutable != request.user).then_some(Refusal::Replaced);
        Comparison { refusal, differences: differences.into_iter().flatten().collect(), ..Comparison::default() }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Request<'input> {
    pub user: &'input str,
    pub database: &'input str,
    pub size: NonZero<u32>,
}

// --- [DIVISIONS]

#[derive(Debug, Clone)]
pub struct Allotment<'input> {
    pub user: &'input str,
    pub others: Vec<&'input str>,
    pub size: NonZero<u32>,
}

#[derive(Debug)]
pub struct Pools<'server> {
    pub client: &'server ServerClient,
    supplier: Option<Box<dyn Supplier<Pool> + 'server>>,
    route: Route<'server>,
    sizes: BTreeMap<String, NonZero<u32>>,
}

impl Pools<'_> {
    pub async fn serve(&self, user: &str, database: &str) -> Result<Option<PooledDatabase>, ProviderError> {
        let Some(pools) = &self.supplier else {
            let pooler = self.client.server.observed.pooler(self.route);
            return Ok(pooler.map(|endpoint| PooledDatabase { endpoint: endpoint.clone(), database: database.to_owned() }));
        };
        let refuse = |refusal| pools.provider().refuse(format_args!("the pool of {user}"), refusal);
        let size = *self.sizes.get(user).ok_or_else(|| refuse(EXHAUSTED))?;
        let Pool { endpoints, connection_name, .. } = self.client.order_pool(&**pools, Request { user, database, size }).await?;
        let endpoint = endpoints.into_iter().find(|endpoint| endpoint.is_on(self.route)).ok_or_else(|| refuse(Refusal::State("it has no endpoint on the selected network")))?;
        Ok(Some(PooledDatabase { endpoint, database: connection_name }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PooledDatabase {
    pub endpoint: Endpoint,
    pub database: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerClient {
    pub async fn divide_pools<'server>(&'server self, route: Route<'server>, allotments: &[Allotment<'_>], leaving: &[&str], total: u64) -> Result<Pools<'server>, ProviderError> {
        let supplier = self.service.pools(&self.server);
        let Some(pools) = &supplier else { return Ok(Pools { client: self, supplier, route, sizes: BTreeMap::new() }) };
        let present = pools.list().map_ok(|pool| (pool.identity, pool.observed)).try_collect::<BTreeMap<_, _>>().await?;
        let pool = |user: &str| present.get(&self.pool_reference(user).identity);

        let staying = allotments.iter().map(|Allotment { user, others, size }| (others.iter().copied().filter(|other| pool(other).is_some()).chain([*user]).collect::<Vec<_>>(), *size));
        let parts = staying.chain(leaving.iter().filter_map(|user| Some((vec![*user], pool(user)?.size)))).collect::<Vec<_>>();
        let own = parts.iter().flat_map(|(users, _)| users).map(|user| self.pool_reference(user).identity).collect::<BTreeSet<_>>();
        let connections = |size: NonZero<u32>| NonZero::<u64>::from(size).get();
        let free = total.saturating_sub(present.iter().filter(|(identity, _)| !own.contains(*identity)).map(|(_, pool)| connections(pool.size)).sum());
        let desired = parts.iter().map(|(_, size)| connections(*size)).sum::<u64>();
        let sizes = parts.iter().filter(|_| free > 0).flat_map(|(users, size)| shares(connections(*size) * free.min(desired) / desired, users)).collect::<BTreeMap<_, _>>();

        let changing = sizes.iter().filter_map(|(user, size)| Some((user, pool(user)?, *size))).filter(|(_, pool, size)| pool.size != *size);
        for (user, Pool { database, .. }, size) in changing.sorted_by_key(|(_, pool, size)| pool.size < *size) {
            self.order_pool(&**pools, Request { user, database, size }).await?;
        }
        Ok(Pools { client: self, supplier, route, sizes })
    }

    pub async fn close_pools(&self, users: impl IntoIterator<Item: AsRef<str>>) -> Vec<(String, ProviderError)> {
        let Some(pools) = self.service.pools(&self.server) else { return Vec::new() };
        let closing = users.into_iter().map(|user| self.pool_reference(user.as_ref()));
        let closing = closing.map(async |pool| pools.remove(&pool, Uuid::new_v4(), pools.limits().step).await.err().map(|error| (pool.identity.id, error)));
        join_all(closing).await.into_iter().flatten().collect()
    }

    async fn order_pool(&self, pools: &dyn Supplier<Pool>, request: Request<'_>) -> Result<Pool, ProviderError> {
        let (_, pool) = pools.order(&request, self.pool_owner(request.user), None, pools.limits().step).await?;
        Ok(pool.observed)
    }

    fn pool_owner(&self, user: &str) -> Uuid { Uuid::new_v5(&Uuid::new_v5(&Uuid::NAMESPACE_OID, self.reference.identity.id.as_bytes()), user.as_bytes()) }

    fn pool_reference(&self, user: &str) -> ObjectReference {
        let owner = self.pool_owner(user);
        ObjectReference::new::<Pool>(Identity { id: Owner::name("pool", owner), immutable: user.to_owned() }, Some(owner))
    }
}

fn shares(size: u64, users: &[&str]) -> impl Iterator<Item = (String, NonZero<u32>)> {
    let count = users.len() as u64;
    let sizes = (0..count).rev().map(move |left| u32::try_from((size + left) / count).ok().and_then(NonZero::new).unwrap_or(NonZero::<u32>::MIN));
    iter::zip(users.iter().map(|user| (*user).to_owned()), sizes)
}
