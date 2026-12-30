use core::{iter, num::NonZero, ops::Deref};
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use serde::{Serialize, Serializer};
use uuid::Uuid;
use zirbana_accounts::{Comparison, Difference, Identity, ObjectReference, Observation, Owner, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus};

use crate::servers::{Access, Endpoint, Route, Server};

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
    #[must_use]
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
    pub user: &'input str,
    pub size: NonZero<u32>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change<'input> {
    pub target: Request<'input>,
    pub previous_database: Option<&'input str>,
}

impl Resource for Pool {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;

    const KIND: &'static str = "connection pool";

    fn compare(Observation { ready, observed: pool, .. }: &Observation<Self>, change: &Change<'_>, _: Provider, (): ()) -> Comparison {
        let Change { target, previous_database } = *change;
        let refusal = match pool.database.as_str() {
            _ if !ready => Some(Refusal::State("the pool is not in transaction mode")),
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

// --- [POOLERS]

#[async_trait]
pub trait PoolSupplier: Supplier<Pool> {
    async fn pools_of(&self, server: &str) -> Result<Vec<Observation<Pool>>, ProviderError>;
}

pub trait Pooling: Access {
    fn pools(&self) -> Option<&dyn PoolSupplier> { None }
}

impl dyn Pooling + '_ {
    #[must_use]
    pub fn pooler<'server>(&'server self, reference: &'server ObjectReference, server: &'server Observation<Server>, route: Route<'server>) -> Pooler<'server> {
        let logins = self.pools().map(|pools| Pooler::Logins(LoginPooler { pools, reference, server, route }));
        logins.or_else(|| server.observed.pooler(route).map(Pooler::Endpoint)).unwrap_or(Pooler::Absent)
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Pooler<'server> {
    Absent,
    Endpoint(&'server Endpoint),
    Logins(LoginPooler<'server>),
}

#[derive(Debug, Clone, Copy)]
pub struct LoginPooler<'server> {
    pools: &'server dyn PoolSupplier,
    reference: &'server ObjectReference,
    server: &'server Observation<Server>,
    route: Route<'server>,
}

#[derive(Debug, Clone, Copy)]
pub struct Tenant<'input> {
    pub database: &'input str,
    pub previous_database: Option<&'input str>,
    pub user: &'input str,
    pub former_user: Option<&'input str>,
    pub size: NonZero<u32>,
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
            Self::Logins(logins) => logins.divide(allotments, total).await,
        }
    }

    pub async fn serve(&self, tenant: &Tenant<'_>) -> Result<Option<PooledDatabase>, ProviderError> {
        match self {
            Self::Absent => Ok(None),
            Self::Endpoint(endpoint) => Ok(Some(PooledDatabase { endpoint: (*endpoint).clone(), database: tenant.database.to_owned() })),
            Self::Logins(logins) => logins.serve(tenant).await.map(Some),
        }
    }

    pub async fn resize(&self, allotments: &[Allotment<'_>], total: u64) -> Result<(), ProviderError> {
        match self {
            Self::Absent | Self::Endpoint(_) => Ok(()),
            Self::Logins(logins) => logins.resize(allotments, total).await,
        }
    }

    pub async fn close(&self, users: impl IntoIterator<Item: AsRef<str>>) -> Vec<(String, ProviderError)> {
        let Self::Logins(LoginPooler { pools, reference, .. }) = *self else { return Vec::new() };
        let closing = users.into_iter().map(|user| Pool::of_user(reference, user.as_ref()));
        let closing = closing.map(async |pool| (pools as &dyn Supplier<Pool>).remove(&pool, Uuid::new_v4()).await.err().map(|error| (pool.identity.id, error)));
        join_all(closing).await.into_iter().flatten().collect()
    }
}

impl<'server> LoginPooler<'server> {
    const fn supplier(&self) -> &'server dyn Supplier<Pool> { self.pools }

    const fn request<'input>(&self, database: &'input str, user: &'input str, size: NonZero<u32>) -> Request<'input>
    where 'server: 'input {
        Request { server: self.server, database, user, size }
    }

    async fn reconcile(&self, target: Request<'_>, previous_database: Option<&str>) -> Result<Observation<Pool>, ProviderError> {
        let (pools, owner, reference) = (self.supplier(), Pool::owner(&self.reference.identity.id, target.user), Pool::of_user(self.reference, target.user));
        match pools.recorded(&reference).await? {
            Some(_) => pools.change(&reference, &Change { target, previous_database }, owner).await,
            None => pools.create(target, owner).await,
        }?;
        let pool = pools.require(&reference).await?;
        let status = pools.compare(&pool, &Change { target, previous_database: None }).status();
        (status == SyncStatus::Synced)
            .then_some(pool)
            .ok_or_else(|| pools.provider().refuse(&reference.identity.id, Refusal::State("it does not serve the database, login and size of its request yet")))
    }

    async fn serve(&self, tenant: &Tenant<'_>) -> Result<PooledDatabase, ProviderError> {
        let Tenant { database, previous_database, user, former_user, size } = *tenant;
        let former = former_user.map(async |former| Ok::<_, ProviderError>(self.supplier().recorded(&Pool::of_user(self.reference, former)).await?.map(|_| former)));
        let own = match OptionFuture::from(former).await.transpose()?.flatten() {
            None => size,
            Some(former) => {
                let mut parts = shares(size, 2);
                self.reconcile(self.request(database, former, parts.next().unwrap_or(size)), previous_database).await?;
                parts.next().unwrap_or(size)
            }
        };
        let Pool { endpoints, connection_name, .. } = self.reconcile(self.request(database, user, own), previous_database).await?.observed;
        let is_private = matches!(self.route, Route::Private);
        let endpoint = endpoints.into_iter().find(|endpoint| endpoint.private.is_none_or(|private| private == is_private));
        let missing = || self.pools.provider().refuse(format_args!("the pool of {user}"), Refusal::State("it has no endpoint on the selected network"));
        Ok(PooledDatabase { endpoint: endpoint.ok_or_else(missing)?, database: connection_name })
    }

    async fn divide(&self, allotments: &[Allotment<'_>], total: u64) -> Result<Option<Vec<NonZero<u32>>>, ProviderError> {
        let existing = self.pools.pools_of(&self.reference.identity.id).await?;
        let claims = allotments.iter().enumerate().flat_map(|(index, allotment)| allotment.users.iter().map(move |user| (Pool::of_user(self.reference, user).identity.id, (index, *user))));
        let claims = claims.collect::<BTreeMap<_, _>>();
        let (own, others): (Vec<_>, Vec<_>) = existing.iter().partition(|pool| claims.contains_key(&pool.identity.id));
        let connections = |size: NonZero<u32>| NonZero::<u64>::from(size).get();
        let free = total.saturating_sub(others.iter().map(|pool| connections(pool.observed.size)).sum());
        let desired = allotments.iter().map(|allotment| connections(allotment.size)).sum::<u64>();
        let portion = |allotment: &Allotment<'_>| NonZero::new(u32::try_from(connections(allotment.size) * free.min(desired) / desired).ok()?);
        let Some(sizes) = allotments.iter().map(portion).collect::<Option<Vec<_>>>() else { return Ok(None) };
        let shrinking = own.into_iter().filter_map(|pool| {
            let (index, user) = *claims.get(&pool.identity.id)?;
            let size = *sizes.get(index)?;
            (pool.observed.size > size).then(|| self.request(&pool.observed.database, user, size))
        });
        for request in shrinking {
            self.reconcile(request, None).await?;
        }
        Ok(Some(sizes))
    }

    async fn resize(&self, allotments: &[Allotment<'_>], total: u64) -> Result<(), ProviderError> {
        let existing = self.pools.pools_of(&self.reference.identity.id).await?;
        let serving = |user: &str| {
            let id = Pool::of_user(self.reference, user).identity.id;
            existing.iter().find(|pool| pool.identity.id == id).map(|pool| &pool.observed)
        };
        let held = allotments.iter().map(|Allotment { users, size }| Allotment { users: users.iter().copied().filter(|user| serving(user).is_some()).collect(), size: *size });
        let held = held.filter(|allotment| !allotment.users.is_empty()).collect::<Vec<_>>();
        let sizes = self.divide(&held, total).await?.unwrap_or_default();
        let resizing = iter::zip(&held, sizes).flat_map(|(Allotment { users, .. }, size)| iter::zip(users, shares(size, users.len())));
        let resizing = resizing.filter_map(|(user, size)| Some((serving(user)?, *user, size))).sorted_by_key(|(pool, _, size)| pool.size < *size);
        for (pool, user, size) in resizing {
            self.reconcile(self.request(&pool.database, user, size), None).await?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn shares(size: NonZero<u32>, logins: usize) -> impl Iterator<Item = NonZero<u32>> {
    let logins = u32::try_from(logins).unwrap_or(u32::MAX);
    (0..logins).rev().map(move |left| NonZero::new((size.get() + left) / logins).unwrap_or(NonZero::<u32>::MIN))
}

fn server_id<S>(server: &impl Deref<Target = Observation<Server>>, serializer: S) -> Result<S::Ok, S::Error>
where S: Serializer {
    server.identity.id.serialize(serializer)
}
