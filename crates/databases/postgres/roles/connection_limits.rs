use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'spec> ConnectionLimits<'spec> {
    pub(crate) fn divide(spec: &ServerSpec<'spec>, observed: &LiveState, concurrency: NonZero<usize>) -> Self {
        let databases = spec.databases;
        let &LiveState { open_files, free_bytes, .. } = observed;
        let administrator = observed.administrator.as_deref().unwrap_or(ADMINISTRATOR);
        let count = databases.len() as u64;
        let maximum = u64::from(observed.max_connections);
        let backends = |connections: u64| i32::try_from(connections.min(maximum)).unwrap_or(i32::MAX);
        let replicas = |database: &DatabaseSpec<'_>| (database.replicas as u64).min(maximum);
        let reserve = |database: &DatabaseSpec<'_>| u64::from(database.reserved_connections).min(maximum);
        let weight = |database: &DatabaseSpec<'_>| replicas(database) + 1;
        let weights = || databases.iter().map(weight);
        let total = weights().sum::<u64>();
        let sockets = open_files.unwrap_or(u64::MAX).min(u64::from(i32::MAX.cast_unsigned())).saturating_sub(POOLER_DESCRIPTORS + PROBES);
        let administrators = concurrency.get().min(databases.len().max(observed.databases.len()).max(1)) as u64;
        let own = databases.iter().flat_map(|database| {
            let reader = (database.roles.reader.as_str(), replicas(database) + reserve(database));
            iter::once(reader).chain(database.schema.map(|_| (database.roles.owner.as_str(), 1)))
        });
        let logins = spec.logins.iter().map(|login| {
            let demand = login.pooled_clients.values().copied().filter(|&clients| clients > 0);
            let unserved = demand.clone().map(|clients| clients.min(sockets).saturating_sub(1)).sum::<u64>();
            (login.role, (demand.count() as u64, login.direct_connections.min(maximum), unserved))
        });
        let pooled_each = u64::from(open_files.is_some());
        let fixed = own.map(|(role, direct)| (role, (pooled_each, direct, 0))).chain(logins).filter(|(role, _)| *role != administrator).collect::<BTreeMap<_, _>>();
        let fixed_connections = administrators + pooled_each + fixed.values().map(|(pooled, direct, _)| pooled + direct).chain(databases.iter().map(reserve)).sum::<u64>();
        let occupied = u64::from(observed.reserved_connections) + fixed_connections;
        let fixed_pooled = pooled_each + fixed.values().map(|(pooled, ..)| pooled).sum::<u64>();
        let waiting_demand = fixed.values().map(|(.., waiting)| waiting).sum::<u64>();
        let reserved_clients = sockets.saturating_sub(2 * (fixed_pooled + count)).min(waiting_demand);
        let serving = ((sockets - reserved_clients) / 2).saturating_sub(fixed_pooled);
        let rest = maximum.saturating_sub(occupied).min((total - count).saturating_add(serving));
        let writers = databases
            .iter()
            .zip(portions(rest, total, weights()))
            .map(|(database, connections)| {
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
        let fixed_sessions = fixed
            .iter()
            .zip(portions(fixed_waiting, waiting_demand, fixed.values().map(|&(.., demand)| demand)))
            .map(|((&role, &(pooled, direct, _)), share)| (role, direct, UserLimits { pool_size: u64::from(pooled > 0), connections: pooled, clients: pooled + share }));
        let writer_sessions = writers
            .iter()
            .zip(portions(waiting - fixed_waiting, total, weights()))
            .map(|(&(database, pooled, direct), share)| (database.roles.writer.as_str(), direct, UserLimits { pool_size: pooled, connections: pooled, clients: pooled + share }));
        let held = fixed_sessions.chain(writer_sessions).collect::<Vec<_>>();
        Self {
            roles: held.iter().filter(|(role, ..)| *role != administrator).map(|(role, direct, limits)| (*role, backends(limits.connections + direct))).collect(),
            pooler: PoolerLimits {
                clients: clients + pooled_each * PROBES,
                users: held
                    .into_iter()
                    .map(|(role, _, limits)| (role.to_owned(), limits))
                    .chain([(administrator.to_owned(), UserLimits { pool_size: pooled_each, connections: pooled_each, clients: pooled_each * (1 + PROBES) })])
                    .collect(),
            },
            temp_files: free_bytes.into_iter().flat_map(|bytes| writers.iter().map(move |writer| (writer.0.name, temp_file_limit(bytes, writer)))).collect(),
            pooled: writers.iter().map(|&(database, pooled, _)| (database.name, pooled)).collect(),
            available: backends(rest),
        }
    }
}

fn portions(amount: u64, total: u64, weights: impl Iterator<Item = u64>) -> impl Iterator<Item = u64> {
    weights.scan((0, 0), move |(units, previous), weight| {
        *units += weight;
        let apportioned = u64::try_from(u128::from(amount) * u128::from(*units) / u128::from(total.max(1))).unwrap_or(amount);
        Some(apportioned - core::mem::replace(previous, apportioned))
    })
}

pub(crate) fn required_roles<'spec>(spec: &ServerSpec<'spec>) -> BTreeSet<&'spec str> {
    let own = spec.databases.iter().flat_map(|database| database.roles.runtime().into_iter().chain(database.schema.map(|_| database.roles.owner.as_str())));
    own.chain(spec.logins.iter().map(|login| login.role)).collect()
}
