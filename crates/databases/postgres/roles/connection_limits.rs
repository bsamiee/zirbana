use core::{array, fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::databases::{DatabaseSpec, ServerSpec};
use crate::installation::Fraction;
use crate::pgbouncer::{OPEN_FILES, PoolerLimits, UserLimits};
use crate::roles::LoginSpec;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DEMAND]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Demand {
    pub replicas: usize = 1,
    pub surge: usize = 0,
    pub reserved_connections: u32 = 1,
    pub poolers: u32 = 1,
    pub direct_readers: bool = false,
}

impl Demand {
    const fn copies(&self) -> u64 { self.replicas.saturating_add(self.surge) as u64 }

    fn pools(&self) -> u64 { u64::from(self.poolers).min(self.copies() + 1).max(1) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sessions {
    PerCopy,
    Shared,
}

struct Claimant<'spec> {
    app: &'spec str,
    consumer: &'spec str,
    login: &'spec str,
    demand: Demand,
    sessions: Sessions,
}

impl<'spec> Claimant<'spec> {
    fn all(spec: &ServerSpec<'spec>) -> impl Iterator<Item = Self> {
        let databases = spec.databases.iter().map(|database| (database.roles.writer.as_str(), database.roles.writer.as_str(), Some(database.roles.reader.as_str()), database.demand));
        let clients = spec.clients.iter().map(|client| {
            let own = spec.databases.iter().find(|database| database.roles.iter().any(|role| role == client.login.principal));
            (own.map_or(client.login.user, |database| &database.roles.writer), client.login.user, client.reader.map(|reader| reader.user), client.demand)
        });
        databases.chain(clients).flat_map(|(app, writer, reader, demand)| {
            let reading = if demand.direct_readers || demand.poolers == 0 { Sessions::PerCopy } else { Sessions::Shared };
            let writing = Self { app, consumer: writer, login: writer, demand, sessions: Sessions::PerCopy };
            iter::once(writing).chain(reader.map(|login| Self { app, consumer: writer, login, demand, sessions: reading }))
        })
    }

    fn is_writer(&self) -> bool { self.login == self.consumer }

    fn claims(&self) -> [u64; 4] {
        let Demand { replicas, surge, .. } = self.demand;
        match (self.sessions, self.is_writer()) {
            (Sessions::PerCopy, true) => [self.demand.pools(), replicas as u64, surge as u64, 0],
            (Sessions::PerCopy, false) => [0, replicas as u64, 0, surge as u64],
            (Sessions::Shared, _) => [self.demand.pools(), 0, 0, 0],
        }
    }

    fn weight(&self) -> u64 {
        match self.claims() {
            [0, ..] => 0,
            [pools, copies, ..] => pools + copies,
        }
    }

    fn copies(&self, ([_, copies, surge, reading_surge], spare): &([u64; 4], u64)) -> u64 {
        let idle = u64::from(self.demand.poolers).saturating_sub(self.demand.pools());
        match self.sessions {
            Sessions::PerCopy => copies + surge + reading_surge + (spare / 2).max(spare.saturating_sub(idle)),
            Sessions::Shared if *spare < idle => self.demand.copies() + spare,
            Sessions::Shared => u64::MAX,
        }
    }
}

// --- [SHARES]

#[derive(Debug)]
struct Share<'spec> {
    login: &'spec str,
    consumer: &'spec str,
    connections: u64,
    pooled: Option<Pooled>,
}

#[derive(Debug, Clone, Copy)]
struct Pooled {
    transactions: u64,
    sessions: u64,
    copies: u64,
}

impl<'spec> Share<'spec> {
    fn owning(database: &DatabaseSpec<'spec>) -> Option<Self> { database.schema_owner().map(|owner| Self { login: owner, consumer: owner, connections: 1, pooled: None }) }

    fn declared(login: &LoginSpec<'spec>) -> Self {
        let (sessions, transactions) = (login.direct_connections, login.pooled_clients.len() as u64);
        let pools = u64::from(login.poolers).min(sessions + 1);
        let pooled = (login.poolers > 0).then_some(Pooled { transactions, sessions, copies: sessions });
        Self { login: login.role, consumer: login.role, connections: sessions + pools * transactions, pooled }
    }

    fn claimed(&Claimant { login, consumer, demand, .. }: &Claimant<'spec>, ([pools, sessions @ ..], spare): &([u64; 4], u64)) -> Self {
        let sessions = sessions.iter().sum::<u64>();
        let pooled = (demand.poolers > 0).then(|| Pooled { transactions: (pools + spare) / demand.pools(), sessions, copies: demand.copies() });
        Self { login, consumer, connections: pools + sessions + spare + u64::from(demand.reserved_connections), pooled }
    }
}

// --- [LIMITS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capacity {
    pub max_connections: u32,
    pub reserved_connections: u32,
    pub free_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortage {
    pub served: u64,
    pub copies: u64,
    pub surge: u64,
}

impl fmt::Display for Shortage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { served, copies, surge } = self;
        match served.checked_sub(*copies) {
            None => write!(out, "copies above {served} of {copies} find no session of their own"),
            Some(releasing) => write!(out, "{} of {surge} copies that a release starts find no session of their own", surge - releasing),
        }
    }
}

#[derive(Debug)]
pub struct ConnectionLimits<'spec> {
    pub roles: BTreeMap<&'spec str, i32>,
    pub temp_files: BTreeMap<&'spec str, i32>,
    pub pooled: BTreeMap<&'spec str, u64>,
    pub copies: BTreeMap<&'spec str, u64>,
    pub unserved: BTreeMap<&'spec str, Shortage>,
    pub available: i32,
    pub required: u32,
    shares: Vec<Share<'spec>>,
    issued: Vec<(&'spec str, &'spec str)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'spec> ConnectionLimits<'spec> {
    #[must_use]
    pub fn divide(spec: &ServerSpec<'spec>, capacity: Capacity, concurrency: NonZero<usize>) -> Self {
        let claimants = Claimant::all(spec).collect::<Vec<_>>();
        let declared = spec.databases.iter().filter_map(Share::owning).chain(spec.logins.iter().map(Share::declared)).collect::<Vec<_>>();
        let administrators = concurrency.get().min(spec.databases.iter().map(|database| database.name).unique().count().max(1)) as u64;
        let reserved = [capacity.reserved_connections, spec.other_sessions].into_iter().chain(claimants.iter().map(|claimant| claimant.demand.reserved_connections)).map(u64::from).sum::<u64>();
        let unshared = administrators + reserved + declared.iter().map(|share| share.connections).sum::<u64>();
        let available = u64::from(capacity.max_connections).saturating_sub(unshared);
        let required = unshared + claimants.iter().flat_map(Claimant::claims).sum::<u64>();

        let served = serve(available, &claimants.iter().map(Claimant::claims), claimants.iter().map(Claimant::weight));
        let served = iter::zip(&claimants, served).collect::<Vec<_>>();
        let pooled = served.iter().map(|(claimant, ([pools, ..], spare))| {
            let [needed, ..] = claimant.claims();
            (
                claimant.consumer,
                if *pools < needed {
                    0
                } else if claimant.is_writer() {
                    (pools + spare) / claimant.demand.pools()
                } else {
                    u64::MAX
                },
            )
        });
        let copies = served.iter().map(|(claimant, served)| (claimant.consumer, claimant.copies(served)));
        let unserved = served.iter().filter_map(|(claimant, ([_, copies, surge, reading_surge], _))| {
            let [_, claimed, surging, reading] = claimant.claims();
            let shortage = Shortage { served: copies + surge + reading_surge, copies: claimed, surge: surging + reading };
            (shortage.served < claimed + shortage.surge).then_some((claimant.login, shortage))
        });
        let shares = served.iter().map(|(claimant, served)| Share::claimed(claimant, served)).chain(declared).collect::<Vec<_>>();

        let sessions = shares.iter().map(|share| (share.login, share.connections)).into_grouping_map().sum();
        let apps = claimants.iter().map(|claimant| (claimant.app, sessions.get(claimant.login).copied().unwrap_or_default())).into_grouping_map().sum();
        let temp_files = |free: u64| spec.databases.iter().map(|database| (database.roles.writer.as_str(), temp_file_limit(free, database, &apps))).collect();
        let backends = |sessions: u64| i32::try_from(sessions.min(capacity.max_connections.into())).unwrap_or(i32::MAX);
        Self {
            roles: sessions.iter().map(|(role, sessions)| (*role, backends(*sessions))).collect(),
            temp_files: capacity.free_bytes.map_or_default(temp_files),
            pooled: pooled.into_grouping_map().min().into_iter().collect(),
            copies: copies.into_grouping_map().min().into_iter().collect(),
            unserved: unserved.collect(),
            available: backends(available),
            required: u32::try_from(required).unwrap_or(u32::MAX),
            shares,
            issued: spec.issued.iter().map(|login| (login.user, login.principal)).collect(),
        }
    }

    #[must_use]
    pub fn poolers<Id: Clone + Ord>(&self, consumers: &BTreeMap<Id, BTreeSet<&str>>) -> BTreeMap<Id, PoolerLimits> {
        consumers.iter().map(|(pooler, consumers)| (pooler.clone(), self.pooler(consumers))).collect()
    }

    fn pooler(&self, consumers: &BTreeSet<&str>) -> PoolerLimits {
        let present = self.shares.iter().filter(|share| consumers.contains(share.consumer));
        let pooled = present.filter_map(|share| Some((share.login, share.pooled.filter(|pooled| pooled.transactions > 0)?))).collect::<Vec<_>>();
        let clients = OPEN_FILES.saturating_sub(pooled.iter().map(|(_, pooled)| pooled.transactions + pooled.sessions).sum());
        let admitted = portions(clients, pooled.iter().map(|(_, pooled)| pooled.copies + 1));
        let limits = |Pooled { transactions, sessions, .. }: &Pooled, clients| UserLimits { pool_size: *transactions, connections: transactions + sessions, clients };
        let users = iter::zip(&pooled, admitted).map(|((login, pooled), clients)| (*login, limits(pooled, clients))).collect::<BTreeMap<_, _>>();
        let issued = self.issued.iter().filter_map(|(user, principal)| Some((*user, *users.get(principal)?)));
        PoolerLimits { clients, users: users.iter().map(|(user, limits)| (*user, *limits)).chain(issued).map(|(user, limits)| (user.to_owned(), limits)).collect() }
    }
}

fn temp_file_limit(free: u64, database: &DatabaseSpec<'_>, apps: &HashMap<&str, u64>) -> i32 {
    let own = database.temp_files.and_then(|part| Some((part, *apps.get(database.roles.writer.as_str())?)));
    let (part, sessions) = own.unwrap_or_else(|| (Fraction::HALF, apps.values().sum()));
    let kibibytes = part.of(free) / 1024 / sessions.max(1);
    i32::try_from(kibibytes).unwrap_or(i32::MAX).isolate_highest_one()
}

fn serve<const CLAIMS: usize>(amount: u64, claims: &(impl Iterator<Item = [u64; CLAIMS]> + Clone), weights: impl Iterator<Item = u64> + Clone) -> Vec<([u64; CLAIMS], u64)> {
    let mut left = amount;
    let mut served = array::from_fn::<_, CLAIMS, _>(|round| {
        let claims = claims.clone().filter_map(move |claims| claims.into_iter().nth(round));
        let portion = left.min(claims.clone().sum());
        left -= portion;
        portions(portion, claims).collect::<Vec<_>>().into_iter()
    });
    portions(left, weights).map(|spare| (served.each_mut().map(|round| round.next().unwrap_or_default()), spare)).collect()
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
