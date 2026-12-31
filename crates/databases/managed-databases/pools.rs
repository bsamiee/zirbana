use core::{cmp::Ordering, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, future::join_all, stream};
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{Comparison, Difference, Identity, ObjectReference, Observation, Owner, ProviderError, Refusal, Resource, Supplier};

use crate::client::ServerClient;
use crate::servers::{Endpoint, Route};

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

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Request<'input> {
    pub user: &'input str,
    pub database: &'input str,
    pub size: NonZero<u32>,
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

// --- [POOLERS]

#[derive(Debug)]
pub enum Pooler<'server> {
    Absent,
    Endpoint(&'server Endpoint),
    Logins(LoginPooler<'server>),
}

#[derive(Debug)]
pub struct LoginPooler<'server> {
    pools: Box<dyn Supplier<Pool> + 'server>,
    server: &'server str,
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
        match self {
            Self::Absent | Self::Endpoint(_) => Ok(Some(allotments.iter().map(|allotment| allotment.size).collect())),
            Self::Logins(logins) => logins.apportion(allotments, total, &[Ordering::Less]).await,
        }
    }

    pub async fn serve(&self, user: &str, database: &str, allotment: &Allotment<'_>) -> Result<Option<PooledDatabase>, ProviderError> {
        match self {
            Self::Absent => Ok(None),
            Self::Endpoint(endpoint) => Ok(Some(PooledDatabase { endpoint: (*endpoint).clone(), database: database.to_owned() })),
            Self::Logins(logins) => logins.serve(user, database, allotment).await.map(Some),
        }
    }

    pub async fn resize(&self, allotments: &[Allotment<'_>], total: u64) -> Result<(), ProviderError> {
        match self {
            Self::Absent | Self::Endpoint(_) => Ok(()),
            Self::Logins(logins) => logins.apportion(allotments, total, &[Ordering::Less, Ordering::Greater]).await.map(drop),
        }
    }

    pub async fn close(&self, users: impl IntoIterator<Item: AsRef<str>>) -> Vec<(String, ProviderError)> {
        let Self::Logins(logins) = self else { return Vec::new() };
        let closing = users.into_iter().map(|user| logins.reference(user.as_ref()));
        let closing = closing.map(async |pool| logins.pools.remove(&pool, Uuid::new_v4()).await.err().map(|error| (pool.identity.id, error)));
        join_all(closing).await.into_iter().flatten().collect()
    }
}

impl LoginPooler<'_> {
    fn owner(&self, user: &str) -> Uuid { Uuid::new_v5(&Uuid::new_v5(&Uuid::NAMESPACE_OID, self.server.as_bytes()), user.as_bytes()) }

    fn name(&self, user: &str) -> String { Owner::name("pool", self.owner(user)) }

    fn reference(&self, user: &str) -> ObjectReference { ObjectReference::new::<Pool>(Identity { id: self.name(user), immutable: user.to_owned() }, Some(self.owner(user))) }

    async fn present(&self) -> Result<BTreeMap<String, Pool>, ProviderError> { self.pools.list().map_ok(|pool| (pool.identity.id, pool.observed)).try_collect().await }

    async fn settle(&self, request: Request<'_>) -> Result<Pool, ProviderError> {
        let (_, pool) = self.pools.order(&request, self.owner(request.user), None, &[], self.pools.limits().step).await?;
        Ok(pool.observed)
    }

    async fn serve(&self, user: &str, database: &str, Allotment { users, size }: &Allotment<'_>) -> Result<PooledDatabase, ProviderError> {
        let pools = self.present().await?;
        let others = users.iter().copied().filter(|other| *other != user && pools.contains_key(&self.name(other)));
        let sharing = others.chain([user]).collect::<Vec<_>>();
        let settling = stream::iter(iter::zip(sharing.iter().copied(), shares(*size, sharing.len()))).then(async |(user, size)| self.settle(Request { user, database, size }).await);
        let served = settling.try_collect::<Vec<_>>().await?.pop().and_then(|Pool { endpoints, connection_name, .. }| {
            let endpoint = endpoints.into_iter().find(|endpoint| endpoint.is_on(self.route))?;
            Some(PooledDatabase { endpoint, database: connection_name })
        });
        served.ok_or_else(|| self.pools.provider().refuse(format_args!("the pool of {user}"), Refusal::State("it has no endpoint on the selected network")))
    }

    async fn apportion(&self, allotments: &[Allotment<'_>], total: u64, changes: &[Ordering]) -> Result<Option<Vec<NonZero<u32>>>, ProviderError> {
        let pools = self.present().await?;
        let Some(sizes) = self.portions(&pools, allotments, total) else { return Ok(None) };
        let sharing = iter::zip(allotments, &sizes).flat_map(|(Allotment { users, .. }, size)| {
            let present = users.iter().filter_map(|user| Some((*user, pools.get(&self.name(user))?))).collect::<Vec<_>>();
            iter::zip(shares(*size, present.len()), present).map(|(size, (user, pool))| (size.cmp(&pool.size), Request { user, database: &pool.database, size })).collect::<Vec<_>>()
        });
        let sharing = sharing.collect::<Vec<_>>();
        for (_, request) in changes.iter().flat_map(|change| sharing.iter().filter(move |(order, _)| order == change)) {
            self.settle(*request).await?;
        }
        Ok(Some(sizes))
    }

    fn portions(&self, pools: &BTreeMap<String, Pool>, allotments: &[Allotment<'_>], total: u64) -> Option<Vec<NonZero<u32>>> {
        let connections = |size: NonZero<u32>| NonZero::<u64>::from(size).get();
        let own = allotments.iter().flat_map(|allotment| &allotment.users).map(|user| self.name(user)).collect::<BTreeSet<_>>();
        let free = total.saturating_sub(pools.iter().filter(|(name, _)| !own.contains(*name)).map(|(_, pool)| connections(pool.size)).sum());
        let desired = allotments.iter().map(|allotment| connections(allotment.size)).sum::<u64>();
        allotments.iter().map(|allotment| NonZero::new(u32::try_from(connections(allotment.size) * free.min(desired) / desired).ok()?)).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerClient {
    pub fn pooler<'server>(&'server self, route: Route<'server>) -> Pooler<'server> {
        let logins = self.service.pools(&self.server).map(|pools| Pooler::Logins(LoginPooler { pools, server: &self.reference.identity.id, route }));
        logins.or_else(|| self.server.observed.pooler(route).map(Pooler::Endpoint)).unwrap_or(Pooler::Absent)
    }
}

fn shares(size: NonZero<u32>, logins: usize) -> impl Iterator<Item = NonZero<u32>> {
    let logins = u32::try_from(logins).unwrap_or(u32::MAX);
    (0..logins).rev().map(move |left| NonZero::new((size.get() + left) / logins).unwrap_or(NonZero::<u32>::MIN))
}
