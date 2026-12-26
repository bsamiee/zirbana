use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;

use crate::databases::{DatabaseSpec, LiveState, ServerSpec};
use crate::installation::ADMINISTRATOR;
use crate::pgbouncer::{PoolerLimits, UserLimits};

// --- [VALUES] --------------------------------------------------------------------------

const POOLER_DESCRIPTORS: u64 = 10;

const PROBES: u64 = 1;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct ConnectionLimits<'spec> {
    pub(crate) roles: BTreeMap<&'spec str, i32>,
    pub(crate) pooler: PoolerLimits,
    pub(crate) temp_files: BTreeMap<&'spec str, i32>,
    pub pooled: BTreeMap<&'spec str, u64>,
    pub unserved: BTreeMap<&'spec str, u64>,
    pub(crate) available: i32,
}

struct Share<'spec> {
    role: &'spec str,
    direct: u64,
    pooled: UserLimits,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'spec> DatabaseSpec<'spec> {
    fn copies(&self) -> u64 { u32::try_from(self.replicas).unwrap_or(u32::MAX).into() }

    fn granted(&self, sessions: u64) -> (Share<'spec>, [(&'spec str, u64); 2]) {
        let replicas = self.copies();
        let (surge, spare) = (self.surge as u64, sessions.saturating_sub(replicas + 1));
        let writer_surge = surge.min(spare);
        let reader_surge = surge.min(spare - writer_surge);
        let direct = replicas.min(sessions) + writer_surge;
        let pool_size = sessions - direct - reader_surge;
        let pooled = UserLimits { pool_size, connections: pool_size, clients: pool_size + replicas + 1 };
        (Share { role: &self.roles.writer, direct: direct + u64::from(self.reserved_connections), pooled }, [(&self.roles.writer, writer_surge), (&self.roles.reader, reader_surge)])
    }
}

impl<'spec> ConnectionLimits<'spec> {
    #[must_use]
    pub fn divide(spec: &ServerSpec<'spec>, observed: &LiveState, concurrency: NonZero<usize>) -> Self {
        let administrator = observed.administrator.as_deref().unwrap_or(ADMINISTRATOR);
        let maximum = u64::from(observed.max_connections);
        let poolers = u64::from(observed.open_files.is_some());
        let sockets = observed.open_files.unwrap_or(u64::MAX).min(u64::from(i32::MAX.cast_unsigned())).saturating_sub(POOLER_DESCRIPTORS + PROBES);

        let own = spec.databases.iter().flat_map(|database| {
            let login = |role, direct| Share { role, direct, pooled: UserLimits { pool_size: 1, connections: poolers, clients: poolers } };
            iter::once(login(&database.roles.reader, database.copies() + u64::from(database.reserved_connections))).chain(database.schema.map(|_| login(&database.roles.owner, 1)))
        });
        let logins = spec.logins.iter().map(|login| {
            let clients = login.pooled_clients.values().filter(|&&clients| clients > 0).map(|&clients| clients.min(sockets));
            let connections = (clients.clone().count() as u64).max(poolers);
            Share { role: login.role, direct: login.direct_connections.min(maximum), pooled: UserLimits { pool_size: 1, connections, clients: clients.sum() } }
        });
        let fixed = own.chain(logins).filter(|share| share.role != administrator).sorted_by_key(|share| share.role).collect::<Vec<_>>();
        let fixed_pooled = poolers + fixed.iter().map(|share| share.pooled.connections).sum::<u64>();
        let waiting = |share: &Share<'_>| share.pooled.clients.saturating_sub(share.pooled.connections);
        let fixed_waiting = fixed.iter().map(waiting).sum::<u64>();

        let administrators = concurrency.get().min(spec.databases.iter().map(|database| database.name).unique().count().max(observed.databases.len()).max(1)) as u64;
        let reserved = spec.databases.iter().map(|database| u64::from(database.reserved_connections)).sum::<u64>() + u64::from(observed.reserved_connections);
        let unallocated = maximum.saturating_sub(administrators + reserved + fixed_pooled + fixed.iter().map(|share| share.direct).sum::<u64>());
        let free_sockets = sockets.saturating_sub(2 * fixed_pooled);
        let poolable = (free_sockets - free_sockets.saturating_sub(2 * spec.databases.len() as u64).min(fixed_waiting)) / 2;
        let available = unallocated.min(spec.databases.iter().map(DatabaseSpec::copies).sum::<u64>() + poolable);
        let portioned = iter::zip(spec.databases, portions(available, spec.databases.iter().map(|database| database.copies() + 1)));
        let (writers, surges): (Vec<_>, Vec<_>) = portioned.clone().map(|(database, sessions)| database.granted(sessions)).unzip();
        let unserved = iter::zip(spec.databases, &surges).flat_map(|(database, granted)| granted.map(|(login, held)| (login, (database.surge as u64).saturating_sub(held))));

        let pooled = fixed_pooled + writers.iter().map(|share| share.pooled.connections).sum::<u64>();
        let queue = sockets.saturating_sub(2 * pooled);
        let queues = portions(queue.min(fixed_waiting), fixed.iter().map(waiting)).chain(portions(queue.saturating_sub(fixed_waiting), writers.iter().map(waiting)));
        let users = iter::zip(fixed.iter().chain(&writers), queues).map(|(share, queued)| (share.role, UserLimits { clients: share.pooled.connections + queued, ..share.pooled }));
        let users = users.chain([(administrator, UserLimits { pool_size: 1, connections: 1, clients: 1 + PROBES })]);

        let sharing = portioned.map(|(database, sessions)| (database, sessions + database.copies() + 1 + 2 * u64::from(database.reserved_connections)));
        let every_session = sharing.clone().map(|(_, sessions)| sessions).sum::<u64>();
        let temp_file_limit = |free: u64, (database, own_sessions): (&'spec DatabaseSpec<'spec>, u64)| {
            let (percent, sessions) = database.temp_file_percent.map_or((50, every_session), |percent| (percent.get().min(100).into(), own_sessions));
            let kibibytes = free.saturating_mul(percent).saturating_sub(1) / (100 * 1024) / sessions;
            (database.roles.writer.as_str(), i32::try_from(kibibytes).unwrap_or(i32::MAX).isolate_highest_one())
        };

        let backends = |sessions: u64| i32::try_from(sessions.min(maximum)).unwrap_or(i32::MAX);
        let roles = fixed.iter().chain(&writers).map(|share| (share.role, share.direct + share.pooled.connections)).chain(surges.iter().map(|[_, reader]| *reader));
        let roles = roles.filter(|(role, _)| *role != administrator).into_grouping_map().sum();
        Self {
            roles: roles.into_iter().map(|(role, sessions)| (role, backends(sessions))).collect(),
            pooler: PoolerLimits { clients: sockets.saturating_sub(pooled) + PROBES, users: users.map(|(role, limits)| (role.to_owned(), limits)).collect() },
            temp_files: observed.free_bytes.map_or_default(|free| sharing.map(|share| temp_file_limit(free, share)).collect()),
            pooled: writers.iter().map(|share| (share.role, share.pooled.connections)).collect(),
            unserved: unserved.filter(|(_, copies)| *copies > 0).collect(),
            available: backends(available),
        }
    }
}

impl ServerSpec<'_> {
    #[must_use]
    pub fn connections_for_release(&self, observed: &LiveState, concurrency: NonZero<usize>) -> Option<u32> {
        const HIGHEST_BIT: u32 = 17;
        let is_served = |max_connections| ConnectionLimits::divide(self, &LiveState { max_connections, ..observed.clone() }, concurrency).unserved.is_empty();
        let steps = (0..=HIGHEST_BIT).rev().map(|bit| 1 << bit);
        let refused = steps.fold(observed.max_connections.saturating_sub(1), |refused, step| if is_served(refused + step) { refused } else { refused + step });
        (refused < (2 << HIGHEST_BIT) - 1).then_some(refused + 1)
    }
}

fn portions(amount: u64, weights: impl Iterator<Item = u64> + Clone) -> impl Iterator<Item = u64> + Clone {
    let total = u128::from(weights.clone().sum::<u64>().max(1));
    weights.scan((0, 0), move |(preceding, given), weight| {
        *preceding += u128::from(weight);
        let portion = u64::try_from(u128::from(amount) * *preceding / total).unwrap_or(amount) - *given;
        *given += portion;
        Some(portion)
    })
}
