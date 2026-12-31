use core::{array, fmt, iter, num::NonZero};
use std::collections::{BTreeMap, HashMap};

use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::databases::{DatabaseSpec, ServerSpec};
use crate::installation::Fraction;
use crate::pgbouncer::{OPEN_FILES, PoolerLimits, UserLimits};
use crate::roles::{Client, LoginSpec};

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

#[derive(Clone, Copy)]
struct Claimant<'spec> {
    app: &'spec str,
    consumer: &'spec str,
    login: &'spec str,
    demand: Demand,
    claims: [u64; 4],
    served: [u64; 4] = [0; 4],
    spare: u64 = 0,
}

impl<'spec> Claimant<'spec> {
    fn all(spec: &ServerSpec<'spec>) -> impl Iterator<Item = Self> {
        let databases = spec.databases.iter().map(|database| (database.roles.writer.as_str(), database.roles.writer.as_str(), Some(database.roles.reader.as_str()), database.demand));
        let clients = spec.clients.iter().map(|Client { login, reader, demand }| {
            let app = login.principal.group().map_or(login.user, |roles| &roles.writer);
            (app, login.user, reader.map(|reader| reader.user), *demand)
        });
        databases.chain(clients).flat_map(|(app, consumer, reader, demand)| {
            let (pools, copies, surge) = (demand.pools(), demand.replicas as u64, demand.surge as u64);
            let reads = if demand.direct_readers || demand.poolers == 0 { [0, copies, 0, surge] } else { [pools, 0, 0, 0] };
            let writer = Self { app, consumer, login: consumer, demand, claims: [pools, copies, surge, 0], .. };
            iter::once(writer).chain(reader.map(|login| Self { login, claims: reads, ..writer }))
        })
    }

    fn serve(claimants: Vec<Self>, available: u64) -> Vec<Self> {
        let mut left = available;
        let mut rounds = array::from_fn::<_, 4, _>(|round| {
            let claims = claimants.iter().filter_map(move |claimant| claimant.claims.into_iter().nth(round));
            let portion = left.min(claims.clone().sum());
            left -= portion;
            portions(portion, claims).collect::<Vec<_>>().into_iter()
        });
        let spares = portions(left, claimants.iter().map(Self::weight)).collect::<Vec<_>>();
        iter::zip(claimants, spares).map(|(claimant, spare)| Self { served: rounds.each_mut().map(|round| round.next().unwrap_or_default()), spare, ..claimant }).collect()
    }

    fn is_writer(&self) -> bool { self.login == self.consumer }

    const fn weight(&self) -> u64 {
        match self.claims {
            [0, ..] => 0,
            [pools, copies, ..] => pools + copies,
        }
    }

    fn sessions(&self) -> u64 {
        let [_, sessions @ ..] = self.served;
        sessions.iter().sum()
    }

    fn transactions(&self) -> u64 {
        let [pools, ..] = self.served;
        (pools + self.spare) / self.demand.pools()
    }

    fn pooled(&self) -> u64 {
        match (self.claims, self.served) {
            ([needed, ..], [pools, ..]) if pools < needed => 0,
            _ if self.is_writer() => self.transactions(),
            _ => u64::MAX,
        }
    }

    fn copies(&self) -> u64 {
        let (idle, spare) = (u64::from(self.demand.poolers).saturating_sub(self.demand.pools()), self.spare);
        match self.claims {
            [0, ..] => self.sessions(),
            _ if self.is_writer() => self.sessions() + (spare / 2).max(spare.saturating_sub(idle)),
            _ if spare < idle => self.demand.copies() + spare,
            _ => u64::MAX,
        }
    }

    fn shortage(&self) -> Option<Shortage> {
        let ([_, copies, writing, reading], served) = (self.claims, self.sessions());
        let surge = writing + reading;
        (served < copies + surge).then_some(Shortage { served, copies, surge })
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
}

impl<'spec> From<&Claimant<'spec>> for Share<'spec> {
    fn from(claimant: &Claimant<'spec>) -> Self {
        let (&Claimant { login, consumer, demand, served, spare, .. }, sessions) = (claimant, claimant.sessions());
        let pooled = (demand.poolers > 0).then(|| Pooled { transactions: claimant.transactions(), sessions, copies: demand.copies() });
        Self { login, consumer, connections: served.iter().sum::<u64>() + spare + u64::from(demand.reserved_connections), pooled }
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
    pub fn divide(spec: &ServerSpec<'spec>, capacity: Capacity, concurrency: NonZero<usize>) -> Self {
        let claimants = Claimant::all(spec).collect::<Vec<_>>();
        let declared = spec.databases.iter().filter_map(Share::owning).chain(spec.logins.iter().map(Share::declared)).collect::<Vec<_>>();
        let administrators = concurrency.get().min(spec.databases.iter().map(|database| database.name).unique().count().max(1)) as u64;
        let reserved = [capacity.reserved_connections, spec.other_sessions].into_iter().chain(claimants.iter().map(|claimant| claimant.demand.reserved_connections)).map(u64::from).sum::<u64>();
        let unshared = administrators + reserved + declared.iter().map(|share| share.connections).sum::<u64>();
        let available = u64::from(capacity.max_connections).saturating_sub(unshared);
        let required = unshared + claimants.iter().flat_map(|claimant| claimant.claims).sum::<u64>();

        let claimants = Claimant::serve(claimants, available);
        let pooled = claimants.iter().map(|claimant| (claimant.consumer, claimant.pooled())).into_grouping_map().min();
        let copies = claimants.iter().map(|claimant| (claimant.consumer, claimant.copies())).into_grouping_map().min();
        let shares = claimants.iter().map(Share::from).chain(declared).collect::<Vec<_>>();

        let sessions = shares.iter().map(|share| (share.login, share.connections)).into_grouping_map().sum();
        let apps = claimants.iter().map(|claimant| (claimant.app, sessions.get(claimant.login).copied().unwrap_or_default())).into_grouping_map().sum();
        let temp_files = |free: u64| spec.databases.iter().map(|database| (database.roles.writer.as_str(), temp_file_limit(free, database, &apps))).collect();
        let backends = |sessions: u64| i32::try_from(sessions.min(capacity.max_connections.into())).unwrap_or(i32::MAX);
        Self {
            roles: sessions.iter().map(|(role, sessions)| (*role, backends(*sessions))).collect(),
            temp_files: capacity.free_bytes.map_or_default(temp_files),
            pooled: pooled.into_iter().collect(),
            copies: copies.into_iter().collect(),
            unserved: claimants.iter().filter_map(|claimant| Some((claimant.login, claimant.shortage()?))).collect(),
            available: backends(available),
            required: u32::try_from(required).unwrap_or(u32::MAX),
            shares,
            issued: spec.issued.iter().map(|login| (login.user, login.principal.role())).collect(),
        }
    }

    pub fn pooler(&self, serves: impl Fn(&str) -> bool) -> PoolerLimits {
        let present = self.shares.iter().filter(|share| serves(share.consumer));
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

fn portions(amount: u64, weights: impl Iterator<Item = u64> + Clone) -> impl Iterator<Item = u64> + Clone {
    let total = u128::from(weights.clone().sum::<u64>().max(1));
    weights.scan((0, 0), move |(preceding, given), weight| {
        *preceding += u128::from(weight);
        let portion = u64::try_from(u128::from(amount) * *preceding / total).unwrap_or(amount) - *given;
        *given += portion;
        Some(portion)
    })
}
