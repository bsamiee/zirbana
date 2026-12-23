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

impl Sessions {
    const fn server_connections(&self) -> u64 { self.pooled + self.direct }
}

#[derive(Debug)]
pub(crate) struct ConnectionLimits<'spec> {
    pub(crate) roles: BTreeMap<&'spec str, i32>,
    pub(crate) pooler: Vec<u8>,
    pub(crate) temporary_file_kibibytes: Option<i32>,
    pub(crate) unpooled: Vec<&'spec str>,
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
        let weight = |database: &DatabaseSpec<'_>| replicas(database) + 1;
        let total = databases.iter().map(weight).sum::<u64>();
        let sockets = open_files.min(u64::from(i32::MAX.cast_unsigned())).saturating_sub(POOLER_DESCRIPTORS);
        let administrators = concurrency.get().min(databases.len().max(observed_databases).max(1)) as u64;
        let own = databases.iter().flat_map(|database| {
            let reader = (database.roles.reader.as_str(), weight(database));
            core::iter::once(reader).chain(database.schema.map(|_| (database.roles.owner.as_str(), 1)))
        });
        let logins = spec.logins.iter().map(|login| {
            let unserved = login.pooled_clients.values().map(|clients| (*clients).min(sockets).saturating_sub(1)).sum::<u64>();
            (login.role, (login.pooled_clients.len() as u64, login.direct_connections.min(maximum), unserved))
        });
        let fixed = core::iter::once((ADMINISTRATOR, administrators)).chain(own).map(|(role, direct)| (role, (1, direct, 0))).chain(logins).collect::<BTreeMap<_, _>>();
        let fixed_connections = fixed.values().map(|(pooled, direct, _)| pooled + direct).sum::<u64>() + count;
        let reserved = u64::from(superuser_reserved_connections) + u64::from(reserved_connections) + fixed_connections;
        let fixed_pooled = fixed.values().map(|(pooled, ..)| pooled).sum::<u64>();
        let waiting_demand = fixed.values().map(|(.., waiting)| waiting).sum::<u64>();
        let reserved_clients = sockets.saturating_sub(2 * (fixed_pooled + count)).min(waiting_demand);
        let serving = ((sockets - reserved_clients) / 2).saturating_sub(fixed_pooled);
        let rest = maximum.saturating_sub(reserved).min((total - count).saturating_add(serving));
        let writers = databases
            .iter()
            .map(|database| {
                let connections = portion(rest, weight(database), total);
                let direct = replicas(database).min(connections);
                (database, connections - direct, direct + 1)
            })
            .collect::<Vec<_>>();
        let summed = writers.iter().map(|(_, pooled, direct)| pooled + direct).sum::<u64>() + total + count;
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
        let sessions = fixed_sessions.chain(writer_sessions).collect::<BTreeMap<_, _>>();
        Self {
            roles: sessions.iter().filter(|(role, _)| **role != ADMINISTRATOR).map(|(&role, held)| (role, backends(held.server_connections()))).collect(),
            pooler: pgbouncer::render(clients, sessions.iter().map(|(&role, held)| (role, UserLimits { pool_size: held.pool, connections: held.pooled, clients: held.clients }))),
            temporary_file_kibibytes: free_bytes.map(|bytes| (bytes.saturating_sub(1) / 2048).checked_div(summed).and_then(u64::checked_ilog2).map_or(0, |power| 1 << power.min(30))),
            unpooled: writers.iter().filter(|(_, pooled, _)| *pooled == 0).map(|(database, ..)| database.name).collect(),
            available: backends(rest),
        }
    }
}

fn portion(amount: u64, units: u64, aggregate: u64) -> u64 { u64::try_from(u128::from(amount) * u128::from(units) / u128::from(aggregate.max(1))).unwrap_or(u64::MAX) }

pub(crate) fn required_roles<'spec>(spec: &ServerSpec<'spec>) -> BTreeSet<&'spec str> {
    let own = spec.databases.iter().flat_map(|database| database.roles.runtime().into_iter().chain(database.schema.map(|_| database.roles.owner.as_str())));
    own.chain(spec.logins.iter().map(|login| login.role)).collect()
}
