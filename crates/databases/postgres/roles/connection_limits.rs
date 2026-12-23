use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use crate::connection::ADMINISTRATOR;
use crate::databases::{DatabaseSpec, ServerSpec};
use crate::pgbouncer::{self, UserLimits};
use crate::server::Capacity;

// --- [VALUES] --------------------------------------------------------------------------

const POOLER_DESCRIPTORS: u64 = 10;

pub(crate) const MINIMUM_DESCRIPTORS: u64 = POOLER_DESCRIPTORS + 2;

// --- [TYPES] ---------------------------------------------------------------------------

struct Sessions {
    pool: u64,
    pooled: u64,
    direct: u64,
    clients: u64,
}

#[derive(Debug)]
pub(crate) struct ConnectionLimits<'spec> {
    pub(crate) roles: BTreeMap<&'spec str, i32>,
    pub(crate) pooler: Vec<u8>,
    pub(crate) temp_files: BTreeMap<&'spec str, i32>,
    pub(crate) pooled: Vec<(&'spec str, u64)>,
    pub(crate) available: i32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'spec> ConnectionLimits<'spec> {
    pub(crate) fn divide(spec: &ServerSpec<'spec>, capacity: Capacity, free_bytes: Option<u64>, observed_databases: usize, concurrency: NonZero<usize>) -> Self {
        let Capacity { max_connections, superuser_reserved_connections, reserved_connections, open_files } = capacity;
        let databases = spec.databases;
        let count = databases.len() as u64;
        let maximum = u64::from(max_connections);
        let backends = |connections: u64| i32::try_from(connections.min(maximum)).unwrap_or(i32::MAX);
        let replicas = |database: &DatabaseSpec<'_>| (database.replicas as u64).min(maximum);
        let reserve = |database: &DatabaseSpec<'_>| u64::from(database.reserved_connections.unwrap_or(1)).min(maximum);
        let weight = |database: &DatabaseSpec<'_>| replicas(database) + 1;
        let total = databases.iter().map(weight).sum::<u64>();
        let sockets = open_files.unwrap_or(u64::MAX).min(u64::from(i32::MAX.cast_unsigned())).saturating_sub(POOLER_DESCRIPTORS);
        let administrators = concurrency.get().min(databases.len().max(observed_databases).max(1)) as u64;
        let own = databases.iter().flat_map(|database| {
            let reader = (database.roles.reader.as_str(), replicas(database) + reserve(database));
            iter::once(reader).chain(database.schema.map(|_| (database.roles.owner.as_str(), 1)))
        });
        let logins = spec.logins.iter().map(|login| {
            let unserved = login.pooled_clients.values().map(|clients| (*clients).min(sockets).saturating_sub(1)).sum::<u64>();
            (login.role, (login.pooled_clients.len() as u64, login.direct_connections.min(maximum), unserved))
        });
        let pooled_each = u64::from(open_files.is_some());
        let fixed = iter::once((ADMINISTRATOR, administrators)).chain(own).map(|(role, direct)| (role, (pooled_each, direct, 0))).chain(logins).collect::<BTreeMap<_, _>>();
        let fixed_connections = fixed.values().map(|(pooled, direct, _)| pooled + direct).chain(databases.iter().map(reserve)).sum::<u64>();
        let occupied = u64::from(superuser_reserved_connections) + u64::from(reserved_connections) + fixed_connections;
        let fixed_pooled = fixed.values().map(|(pooled, ..)| pooled).sum::<u64>();
        let waiting_demand = fixed.values().map(|(.., waiting)| waiting).sum::<u64>();
        let reserved_clients = sockets.saturating_sub(2 * (fixed_pooled + count)).min(waiting_demand);
        let serving = ((sockets - reserved_clients) / 2).saturating_sub(fixed_pooled);
        let rest = maximum.saturating_sub(occupied).min((total - count).saturating_add(serving));
        let writers = databases
            .iter()
            .map(|database| {
                let connections = portion(rest, weight(database), total);
                let direct = replicas(database).min(connections);
                (database, connections - direct, direct + reserve(database))
            })
            .collect::<Vec<_>>();
        let sessions = |(database, pooled, direct): &(&DatabaseSpec<'_>, u64, u64)| pooled + direct + replicas(database) + reserve(database) + 1;
        let every_session = writers.iter().map(sessions).sum::<u64>();
        let temp_file_limit = |bytes: u64, writer: &(&DatabaseSpec<'_>, u64, u64)| {
            let (percent, sharing) = writer.0.temp_file_percent.map_or((50, every_session), |percent| (percent.get().min(100).into(), sessions(writer)));
            let kibibytes = bytes.saturating_mul(percent).saturating_sub(1) / (100 * 1024);
            kibibytes.checked_div(sharing).and_then(u64::checked_ilog2).map_or(0, |power| 1 << power.min(30))
        };
        let pooled_connections = fixed_pooled + writers.iter().map(|(_, pooled, _)| pooled).sum::<u64>();
        let clients = sockets.saturating_sub(pooled_connections);
        let waiting = clients.saturating_sub(pooled_connections);
        let fixed_waiting = waiting.min(waiting_demand);
        let fixed_sessions = fixed.iter().scan(0_u64, |demand, (&role, &(pooled, direct, unserved))| {
            let previous = portion(fixed_waiting, *demand, waiting_demand);
            *demand += unserved;
            Some((role, Sessions { pool: 1, pooled, direct, clients: pooled + portion(fixed_waiting, *demand, waiting_demand) - previous }))
        });
        let writer_sessions = writers.iter().map(|&(database, pooled, direct)| {
            (database.roles.writer.as_str(), Sessions { pool: pooled, pooled, direct, clients: pooled + portion(waiting - fixed_waiting, weight(database), total) })
        });
        let held = fixed_sessions.chain(writer_sessions).collect::<BTreeMap<_, _>>();
        Self {
            roles: held.iter().filter(|(role, _)| **role != ADMINISTRATOR).map(|(&role, share)| (role, backends(share.pooled + share.direct))).collect(),
            pooler: pgbouncer::render(clients, held.iter().map(|(&role, share)| (role, UserLimits { pool_size: share.pool, connections: share.pooled, clients: share.clients }))),
            temp_files: free_bytes.into_iter().flat_map(|bytes| writers.iter().map(move |writer| (writer.0.name, temp_file_limit(bytes, writer)))).collect(),
            pooled: writers.iter().map(|&(database, pooled, _)| (database.name, pooled)).collect(),
            available: backends(rest),
        }
    }
}

fn portion(amount: u64, units: u64, aggregate: u64) -> u64 { u64::try_from(u128::from(amount) * u128::from(units) / u128::from(aggregate.max(1))).unwrap_or(u64::MAX) }

pub(crate) fn required_roles<'spec>(spec: &ServerSpec<'spec>) -> BTreeSet<&'spec str> {
    let own = spec.databases.iter().flat_map(|database| database.roles.runtime().into_iter().chain(database.schema.map(|_| database.roles.owner.as_str())));
    own.chain(spec.logins.iter().map(|login| login.role)).collect()
}
