use core::{array, fmt, iter, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::databases::{Acquisition, Refusal, ServerSpec};
use crate::installation::Fraction;
use crate::pgbouncer::{OPEN_FILES, PoolerLimits, UserLimits};
use crate::roles::{Client, LoginSpec};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Demand {
    pub replicas: usize = 1,
    pub surge: usize = 0,
    pub reserved_connections: u32 = 1,
    pub poolers: u32 = 1,
}

impl Demand {
    const fn copies(&self) -> u64 { self.replicas.saturating_add(self.surge) as u64 }
    fn pools(&self) -> u64 { u64::from(self.poolers).min(self.copies() + 1).max(1) }
}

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

impl<'spec> ConnectionLimits<'spec> {
    pub fn divide(spec: &ServerSpec<'spec>, capacity: Capacity, concurrency: NonZero<usize>) -> Self {
        let demanded = Share::demanded(spec).collect::<Vec<_>>();
        let owners = spec.databases.iter().filter(|database| match database.acquisition {
            Acquisition::Create(contents) | Acquisition::Adopt(contents) => contents.schema.is_some(),
            Acquisition::Retain { schema } => schema,
            Acquisition::Contents(_) | Acquisition::Read => false,
        });
        let owners = owners.map(|database| LoginSpec { role: &database.roles.owner, poolers: 0, .. });
        let fixed = owners.chain(spec.logins.iter().cloned()).map(Share::fixed).collect::<Vec<_>>();
        let administrators = concurrency.get().min(spec.databases.iter().map(|database| database.name).unique().count().max(1)) as u64;
        let reserved = u64::from(capacity.reserved_connections) + u64::from(spec.other_sessions);
        let unshared = administrators + reserved + demanded.iter().map(|share| share.reserved).chain(fixed.iter().map(Share::connections)).sum::<u64>();
        let available = u64::from(capacity.max_connections).saturating_sub(unshared);
        let required = unshared + demanded.iter().flat_map(|share| share.claims).sum::<u64>();

        let served = Share::serve(demanded, available);
        let pooled = served.iter().map(|share| (share.consumer, share.pooled())).into_grouping_map().min();
        let copies = served.iter().map(|share| (share.consumer, share.served_copies())).into_grouping_map().min();
        let sessions = served.iter().chain(&fixed).map(|share| (share.login, share.connections())).into_grouping_map().sum();
        let apps = served.iter().map(|share| (share.app, sessions.get(share.login).copied().unwrap_or_default())).into_grouping_map().sum();
        let temp_files = |free: u64| {
            let limited = spec.databases.iter().map(|database| {
                let writer = database.roles.writer.as_str();
                let own = database.temp_files.and_then(|part| Some((part, *apps.get(writer)?)));
                let (part, sessions) = own.unwrap_or_else(|| (Fraction::HALF, apps.values().sum()));
                let kibibytes = part.of(free) / 1024 / sessions.max(1);
                (writer, i32::try_from(kibibytes).unwrap_or(i32::MAX).isolate_highest_one())
            });
            limited.collect()
        };
        let backends = |sessions: u64| i32::try_from(sessions.min(capacity.max_connections.into())).unwrap_or(i32::MAX);
        Self {
            roles: sessions.iter().map(|(role, sessions)| (*role, backends(*sessions))).collect(),
            temp_files: capacity.free_bytes.map_or_default(temp_files),
            pooled: pooled.into_iter().collect(),
            copies: copies.into_iter().collect(),
            unserved: served.iter().filter_map(|share| Some((share.login, share.shortage()?))).collect(),
            available: backends(available),
            required: u32::try_from(required).unwrap_or(u32::MAX),
            shares: served.into_iter().chain(fixed).collect(),
            issued: spec.issued.iter().map(|login| (login.user, login.principal.role())).collect(),
        }
    }

    pub(crate) fn admits(&self, login: &str) -> Result<(), Refusal> {
        let is_crowded = self.shares.iter().any(|share| share.login == login && self.pooled.get(share.consumer) == Some(&0));
        (!is_crowded).ok_or(Refusal::Connections { available: self.available })
    }

    pub fn pooler(&self, serves: impl Fn(&str) -> bool) -> PoolerLimits {
        let pooled = self.shares.iter().filter(|share| share.poolers > 0 && share.transactions() > 0 && serves(share.consumer)).collect::<Vec<_>>();
        let clients = OPEN_FILES.saturating_sub(pooled.iter().map(|share| share.transactions() + share.sessions()).sum());
        let admitted = portions(clients, pooled.iter().map(|share| share.copies + 1));
        let users = iter::zip(&pooled, admitted).map(|(share, clients)| (share.login, share.limits(clients))).collect::<BTreeMap<_, _>>();
        let issued = self.issued.iter().filter_map(|(user, principal)| Some((*user, *users.get(principal)?)));
        PoolerLimits { clients, users: users.iter().map(|(user, limits)| (*user, *limits)).chain(issued).map(|(user, limits)| (user.to_owned(), limits)).collect() }
    }
}

#[derive(Debug, Clone, Copy)]
struct Share<'spec> {
    app: &'spec str,
    consumer: &'spec str,
    login: &'spec str,
    copies: u64,
    poolers: u64,
    pools: u64,
    claims: [u64; 4],
    served: [u64; 4],
    reserved: u64 = 0,
    spare: u64 = 0,
}

impl<'spec> Share<'spec> {
    fn fixed(LoginSpec { role, direct_connections, databases, poolers }: LoginSpec<'spec>) -> Self {
        let pools = u64::from(poolers).min(direct_connections + 1);
        let served = [pools * databases.len() as u64, direct_connections, 0, 0];
        Self { app: role, consumer: role, login: role, copies: direct_connections, poolers: poolers.into(), pools, claims: served, served, .. }
    }

    fn demanded(spec: &ServerSpec<'spec>) -> impl Iterator<Item = Self> {
        let databases = spec.databases.iter().filter_map(|database| database.app().map(|roles| (roles.writer.as_str(), roles.writer.as_str(), Some(roles.reader.as_str()), database.demand)));
        let clients = spec.clients.iter().map(|Client { login, reader, demand }| {
            let app = login.principal.group().map_or(login.user, |roles| &roles.writer);
            (app, login.user, reader.map(|reader| reader.user), *demand)
        });
        databases.chain(clients).flat_map(|(app, consumer, reader, demand)| {
            let (pools, running, surge) = (demand.pools(), demand.replicas as u64, demand.surge as u64);
            let (poolers, reserved) = (u64::from(demand.poolers), u64::from(demand.reserved_connections));
            let reads = if poolers == 0 { [0, running, 0, surge] } else { [pools, 0, 0, 0] };
            let writer = Self { app, consumer, login: consumer, copies: demand.copies(), poolers, pools, claims: [pools, running, surge, 0], served: [0; 4], reserved, .. };
            iter::once(writer).chain(reader.map(|login| Self { login, claims: reads, ..writer }))
        })
    }

    fn serve(shares: Vec<Self>, available: u64) -> Vec<Self> {
        let mut left = available;
        let mut rounds = array::from_fn::<_, 4, _>(|round| {
            let claims = shares.iter().filter_map(move |share| share.claims.into_iter().nth(round));
            let portion = left.min(claims.clone().sum());
            left -= portion;
            portions(portion, claims).collect::<Vec<_>>().into_iter()
        });
        let spares = portions(left, shares.iter().map(Self::weight)).collect::<Vec<_>>();
        iter::zip(shares, spares).map(|(share, spare)| Self { served: rounds.each_mut().map(|round| round.next().unwrap_or_default()), spare, ..share }).collect()
    }

    fn is_writer(&self) -> bool { self.login == self.consumer }

    const fn weight(&self) -> u64 {
        match self.claims {
            [0, ..] => 0,
            [pools, copies, ..] => pools + copies,
        }
    }

    fn connections(&self) -> u64 { self.served.iter().sum::<u64>() + self.spare + self.reserved }

    fn sessions(&self) -> u64 {
        let [_, sessions @ ..] = self.served;
        sessions.iter().sum()
    }

    fn transactions(&self) -> u64 {
        let [pools, ..] = self.served;
        (pools + self.spare) / self.pools.max(1)
    }

    fn pooled(&self) -> u64 {
        match (self.claims, self.served) {
            ([needed, ..], [pools, ..]) if pools < needed => 0,
            _ if self.is_writer() => self.transactions(),
            _ => u64::MAX,
        }
    }

    fn served_copies(&self) -> u64 {
        let (idle, spare) = (self.poolers.saturating_sub(self.pools), self.spare);
        match self.claims {
            [0, ..] => self.sessions(),
            _ if self.is_writer() => self.sessions() + (spare / 2).max(spare.saturating_sub(idle)),
            _ if spare < idle => self.copies + spare,
            _ => u64::MAX,
        }
    }

    fn shortage(&self) -> Option<Shortage> {
        let ([_, copies, writing, reading], served) = (self.claims, self.sessions());
        let surge = writing + reading;
        (served < copies + surge).then_some(Shortage { served, copies, surge })
    }

    fn limits(&self, clients: u64) -> UserLimits { UserLimits { pool_size: self.transactions(), connections: self.transactions() + self.sessions(), clients } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn portions(amount: u64, weights: impl Iterator<Item = u64> + Clone) -> impl Iterator<Item = u64> + Clone {
    let total = u128::from(weights.clone().sum::<u64>().max(1));
    weights.scan((0, 0), move |(preceding, given), weight| {
        *preceding += u128::from(weight);
        let portion = u64::try_from(u128::from(amount) * *preceding / total).unwrap_or(amount) - *given;
        *given += portion;
        Some(portion)
    })
}
