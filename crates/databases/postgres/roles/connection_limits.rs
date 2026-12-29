use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::databases::{DatabaseSpec, LiveState, ServerSpec};
use crate::installation::ADMINISTRATOR;
use crate::pgbouncer::{PoolerLimits, UserLimits};
use crate::roles::Budget;

// --- [VALUES] --------------------------------------------------------------------------

const POOLER_DESCRIPTORS: u64 = 10;

const PROBES: u64 = 1;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct ConnectionLimits<'spec> {
    pub roles: BTreeMap<&'spec str, i32>,
    pub(crate) pooler: PoolerLimits,
    pub(crate) temp_files: BTreeMap<&'spec str, i32>,
    pub pooled: BTreeMap<&'spec str, u64>,
    pub unserved: BTreeMap<&'spec str, u64>,
    pub(crate) available: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Demand {
    pub replicas: usize,
    pub surge: usize,
    pub reserved_connections: u32,
}

impl Default for Demand {
    fn default() -> Self { Self { replicas: 1, surge: 0, reserved_connections: 1 } }
}

impl Demand {
    fn copies(self) -> u64 { u32::try_from(self.replicas).unwrap_or(u32::MAX).into() }

    fn standing(self) -> u64 { self.copies() + u64::from(self.reserved_connections) }
}

struct Consumer<'spec> {
    app: &'spec str,
    writer: &'spec str,
    reader: Option<&'spec str>,
    demand: Demand,
}

struct Share<'spec> {
    role: &'spec str,
    direct: u64,
    pooled: UserLimits,
}

struct Grant<'spec> {
    writer: Share<'spec>,
    reader_surge: Option<(&'spec str, u64)>,
    unserved: Vec<(&'spec str, u64)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'spec> Consumer<'spec> {
    fn all(spec: &ServerSpec<'spec>) -> impl Iterator<Item = Self> {
        let databases = spec.databases.iter().map(|database| Self { app: &database.roles.writer, writer: &database.roles.writer, reader: Some(&database.roles.reader), demand: database.demand });
        let issued = spec.issued.iter().filter_map(|login| {
            let Budget::Own(demand) = login.budget else { return None };
            let app = spec.databases.iter().find(|database| database.roles.iter().any(|role| role == login.principal)).map_or(login.user, |database| &database.roles.writer);
            let reader = spec.issued.iter().find(|reader| reader.budget == Budget::Reader(login.user)).map(|reader| reader.user);
            Some(Self { app, writer: login.user, reader, demand })
        });
        databases.chain(issued)
    }

    fn sessions(&self, portion: u64) -> u64 { portion + u64::from(self.demand.reserved_connections) + self.reader.map_or(0, |_| self.demand.standing() + 1) }

    fn granted(&self, portion: u64) -> Grant<'spec> {
        let (copies, surge) = (self.demand.copies(), self.demand.surge as u64);
        let spare = portion.saturating_sub(copies + 1);
        let writer_surge = surge.min(spare);
        let reader_surge = self.reader.map(|reader| (reader, surge.min(spare - writer_surge)));
        let direct = copies.min(portion) + writer_surge;
        let pool_size = portion - direct - reader_surge.map_or(0, |(_, sessions)| sessions);
        let pooled = UserLimits { pool_size, connections: pool_size, clients: pool_size + copies + 1 };
        let served = iter::once((self.writer, writer_surge)).chain(reader_surge);
        Grant {
            writer: Share { role: self.writer, direct: direct + u64::from(self.demand.reserved_connections), pooled },
            reader_surge,
            unserved: served.map(|(login, sessions)| (login, surge - sessions)).filter(|(_, copies)| *copies > 0).collect(),
        }
    }
}

impl<'spec> ConnectionLimits<'spec> {
    #[must_use]
    pub fn divide(spec: &ServerSpec<'spec>, observed: &LiveState, concurrency: NonZero<usize>) -> Self {
        let administrator = observed.administrator.as_deref().unwrap_or(ADMINISTRATOR);
        let maximum = u64::from(observed.max_connections);
        let poolers = u64::from(observed.open_files.is_some());
        let sockets = observed.open_files.unwrap_or(u64::MAX).min(u64::from(i32::MAX.cast_unsigned())).saturating_sub(POOLER_DESCRIPTORS + PROBES);
        let consumers = Consumer::all(spec).collect::<Vec<_>>();

        let login = |role, direct| Share { role, direct, pooled: UserLimits { pool_size: 1, connections: poolers, clients: poolers } };
        let readers = consumers.iter().filter_map(|consumer| Some(login(consumer.reader?, consumer.demand.standing())));
        let owners = spec.databases.iter().filter_map(|database| Some(login(database.schema_owner()?, 1)));
        let logins = spec.logins.iter().map(|login| {
            let clients = login.pooled_clients.values().filter(|&&clients| clients > 0).map(|&clients| clients.min(sockets));
            let connections = (clients.clone().count() as u64).max(poolers);
            Share { role: login.role, direct: login.direct_connections.min(maximum), pooled: UserLimits { pool_size: 1, connections, clients: clients.sum() } }
        });
        let fixed = readers.chain(owners).chain(logins).filter(|share| share.role != administrator).sorted_by_key(|share| share.role).collect::<Vec<_>>();
        let fixed_pooled = poolers + fixed.iter().map(|share| share.pooled.connections).sum::<u64>();
        let waiting = |share: &Share<'_>| share.pooled.clients.saturating_sub(share.pooled.connections);
        let fixed_waiting = fixed.iter().map(waiting).sum::<u64>();

        let administrators = concurrency.get().min(spec.databases.iter().map(|database| database.name).unique().count().max(observed.databases.len()).max(1)) as u64;
        let reserved = consumers.iter().map(|consumer| u64::from(consumer.demand.reserved_connections)).sum::<u64>() + u64::from(observed.reserved_connections);
        let unallocated = maximum.saturating_sub(administrators + reserved + fixed_pooled + fixed.iter().map(|share| share.direct).sum::<u64>());
        let free_sockets = sockets.saturating_sub(2 * fixed_pooled);
        let poolable = (free_sockets - free_sockets.saturating_sub(2 * consumers.len() as u64).min(fixed_waiting)) / 2;
        let available = unallocated.min(consumers.iter().map(|consumer| consumer.demand.copies()).sum::<u64>() + poolable);
        let portioned = iter::zip(&consumers, portions(available, consumers.iter().map(|consumer| consumer.demand.copies() + 1)));
        let granted = portioned.clone().map(|(consumer, portion)| consumer.granted(portion)).collect::<Vec<_>>();
        let writers = granted.iter().map(|grant| &grant.writer);

        let pooled = fixed_pooled + writers.clone().map(|share| share.pooled.connections).sum::<u64>();
        let queue = sockets.saturating_sub(2 * pooled);
        let queues = portions(queue.min(fixed_waiting), fixed.iter().map(waiting)).chain(portions(queue.saturating_sub(fixed_waiting), writers.clone().map(waiting)));
        let users = iter::zip(fixed.iter().chain(writers.clone()), queues).map(|(share, queued)| (share.role, UserLimits { clients: share.pooled.connections + queued, ..share.pooled }));
        let users = users.chain([(administrator, UserLimits { pool_size: 1, connections: 1, clients: 1 + PROBES })]);

        let sessions_of_apps = portioned.map(|(consumer, portion)| (consumer.app, consumer.sessions(portion))).into_grouping_map().sum();
        let every_session = sessions_of_apps.values().sum::<u64>();
        let temp_file_limit = |free: u64, database: &'spec DatabaseSpec<'spec>| {
            let writer = database.roles.writer.as_str();
            let own_sessions = database.temp_file_percent.and_then(|percent| Some((u64::from(percent.get().min(100)), *sessions_of_apps.get(writer)?)));
            let (percent, sessions) = own_sessions.unwrap_or((50, every_session));
            let kibibytes = free.saturating_mul(percent).saturating_sub(1) / (100 * 1024) / sessions;
            (writer, i32::try_from(kibibytes).unwrap_or(i32::MAX).isolate_highest_one())
        };

        let backends = |sessions: u64| i32::try_from(sessions.min(maximum)).unwrap_or(i32::MAX);
        let roles = fixed.iter().chain(writers.clone()).map(|share| (share.role, share.direct + share.pooled.connections)).chain(granted.iter().filter_map(|grant| grant.reader_surge));
        let roles = roles.filter(|(role, _)| *role != administrator).into_grouping_map().sum();
        Self {
            roles: roles.into_iter().map(|(role, sessions)| (role, backends(sessions))).collect(),
            pooler: PoolerLimits { clients: sockets.saturating_sub(pooled) + PROBES, users: users.map(|(role, limits)| (role.to_owned(), limits)).collect() },
            temp_files: observed.free_bytes.map_or_default(|free| spec.databases.iter().map(|database| temp_file_limit(free, database)).collect()),
            pooled: writers.map(|share| (share.role, share.pooled.connections)).collect(),
            unserved: granted.iter().flat_map(|grant| grant.unserved.iter().copied()).collect(),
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
