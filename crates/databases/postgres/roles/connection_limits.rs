use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;

use crate::connection::ADMINISTRATOR;
use crate::databases::{DatabaseSpec, ServerSpec};
use crate::pgbouncer::{PoolerLimits, UserLimits};
use crate::server::LiveState;

// --- [VALUES] --------------------------------------------------------------------------

const POOLER_DESCRIPTORS: u64 = 10;

const PROBES: u64 = 1;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct ConnectionLimits<'spec> {
    pub(crate) roles: BTreeMap<&'spec str, i32>,
    pub(crate) pooler: PoolerLimits,
    pub(crate) temp_files: BTreeMap<&'spec str, i32>,
    pub(crate) pooled: Vec<(&'spec str, u64)>,
    pub(crate) available: i32,
}

#[derive(Debug)]
struct Sessions<'spec> {
    role: &'spec str,
    direct: u64,
    pooled: u64,
    pool_size: u64,
    queue_demand: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'spec> ConnectionLimits<'spec> {
    pub(crate) fn divide(spec: &ServerSpec<'spec>, observed: &LiveState, concurrency: NonZero<usize>) -> Self {
        let databases = spec.databases;
        let administrator = observed.administrator.as_deref().unwrap_or(ADMINISTRATOR);
        let maximum = u64::from(observed.max_connections);
        let single_pool = u64::from(observed.open_files.is_some());
        let sockets = observed.open_files.unwrap_or(u64::MAX).min(u64::from(i32::MAX.cast_unsigned())).saturating_sub(POOLER_DESCRIPTORS + PROBES);
        let replicas = |database: &DatabaseSpec<'_>| (database.replicas as u64).min(maximum);
        let reserve = |database: &DatabaseSpec<'_>| u64::from(database.reserved_connections).min(maximum);
        let weight = |database: &DatabaseSpec<'_>| replicas(database) + 1;

        let single = |role: &'spec str, direct: u64| Sessions { role, direct, pooled: single_pool, pool_size: single_pool, queue_demand: 0 };
        let own = databases.iter().flat_map(|database| {
            let reader = single(&database.roles.reader, replicas(database) + reserve(database));
            iter::once(reader).chain(database.schema.map(|_| single(&database.roles.owner, 1)))
        });
        let logins = spec.logins.iter().map(|login| {
            let clients = login.pooled_clients.values().copied().filter(|&wanted| wanted > 0);
            let pooled = (clients.clone().count() as u64).max(single_pool);
            let queue_demand = clients.map(|wanted| wanted.min(sockets).saturating_sub(1)).sum();
            Sessions { role: login.role, direct: login.direct_connections.min(maximum), pooled, pool_size: pooled.min(1), queue_demand }
        });
        let stated = own.chain(logins).filter(|sessions| sessions.role != administrator).map(|sessions| (sessions.role, sessions)).collect::<BTreeMap<_, _>>();
        let stated_pooled = single_pool + stated.values().map(|sessions| sessions.pooled).sum::<u64>();
        let stated_demand = stated.values().map(|sessions| sessions.queue_demand).sum::<u64>();

        let administrators = concurrency.get().min(databases.iter().map(|database| database.name).unique().count().max(observed.databases.len()).max(1)) as u64;
        let unpooled = administrators + stated.values().map(|sessions| sessions.direct).chain(databases.iter().map(reserve)).sum::<u64>();
        let unallocated = maximum.saturating_sub(u64::from(observed.reserved_connections) + unpooled + stated_pooled);
        let demanded = sockets.saturating_sub(2 * (stated_pooled + databases.len() as u64)).min(stated_demand);
        let poolable = ((sockets - demanded) / 2).saturating_sub(stated_pooled);
        let available = unallocated.min(databases.iter().map(replicas).sum::<u64>() + poolable);
        let shared = |(database, share): (&'spec DatabaseSpec<'spec>, u64)| {
            let direct = replicas(database).min(share);
            Sessions { role: &database.roles.writer, direct: direct + reserve(database), pooled: share - direct, pool_size: share - direct, queue_demand: weight(database) }
        };
        let writers = databases.iter().zip(portions(available, databases.iter().map(weight))).map(shared).collect::<Vec<_>>();

        let pooled = stated_pooled + writers.iter().map(|sessions| sessions.pooled).sum::<u64>();
        let clients = sockets.saturating_sub(pooled);
        let waiting = clients.saturating_sub(pooled);
        let demand = |sessions: &Sessions<'_>| sessions.queue_demand;
        let queues = portions(waiting.min(stated_demand), stated.values().map(demand)).chain(portions(waiting.saturating_sub(stated_demand), writers.iter().map(demand)));
        let users = stated.values().chain(&writers).zip(queues);
        let users = users.map(|(sessions, queue)| (sessions.role, UserLimits { pool_size: sessions.pool_size, connections: sessions.pooled, clients: sessions.pooled + queue }));
        let administration = UserLimits { pool_size: single_pool, connections: single_pool, clients: single_pool * (1 + PROBES) };

        let sharing = databases.iter().zip(&writers).map(|(database, writer)| writer.direct + writer.pooled + weight(database) + reserve(database)).collect::<Vec<_>>();
        let every_session = sharing.iter().sum::<u64>();
        let temp_file_limit = |free: u64, database: &DatabaseSpec<'_>, sessions: u64| {
            let (percent, sessions) = database.temp_file_percent.map_or((50, every_session), |percent| (percent.get().min(100).into(), sessions));
            let kibibytes = free.saturating_mul(percent).saturating_sub(1) / (100 * 1024) / sessions;
            kibibytes.checked_ilog2().map_or(0, |power| 1 << power.min(i32::MAX.ilog2()))
        };
        let temp_files = |free| databases.iter().zip(&sharing).map(move |(database, &sessions)| (database.roles.writer.as_str(), temp_file_limit(free, database, sessions)));

        let backends = |connections: u64| i32::try_from(connections.min(maximum)).unwrap_or(i32::MAX);
        let roles = stated.values().chain(&writers).filter(|sessions| sessions.role != administrator);
        Self {
            roles: roles.map(|sessions| (sessions.role, backends(sessions.direct + sessions.pooled))).collect(),
            pooler: PoolerLimits { clients: clients + single_pool * PROBES, users: users.chain([(administrator, administration)]).map(|(role, limits)| (role.to_owned(), limits)).collect() },
            temp_files: observed.free_bytes.into_iter().flat_map(temp_files).collect(),
            pooled: writers.iter().map(|sessions| (sessions.role, sessions.pooled)).collect(),
            available: backends(available),
        }
    }
}

fn portions(amount: u64, weights: impl Iterator<Item = u64> + Clone) -> impl Iterator<Item = u64> {
    let total = u128::from(weights.clone().sum::<u64>().max(1));
    let portion = move |weight: u64| u64::try_from(u128::from(amount) * u128::from(weight) / total).unwrap_or(amount);
    weights.scan(0, move |preceding, weight| {
        let start = portion(*preceding);
        *preceding += weight;
        Some(portion(*preceding) - start)
    })
}

pub(crate) fn required_roles<'spec>(spec: &ServerSpec<'spec>) -> BTreeSet<&'spec str> {
    let own = spec.databases.iter().flat_map(|database| database.roles.runtime().into_iter().chain(database.schema.map(|_| database.roles.owner.as_str())));
    own.chain(spec.logins.iter().map(|login| login.role)).collect()
}
