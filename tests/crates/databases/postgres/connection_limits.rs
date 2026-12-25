use core::iter::once;
use core::num::{NonZero, TryFromIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, TestCaseError, any, prop_assert, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::Index;
use zirbana_postgres::databases::{Claim, Database, DatabaseRefusal, SchemaState, ServerPlan};
use zirbana_postgres::pgbouncer::{PoolerLimits, UserLimits};
use zirbana_postgres::roles::{LoginSpec, Role, RoleState};
use zirbana_postgres::schema::Declaration;
use zirbana_postgres::server::LiveState;
use zirbana_postgres::{DatabaseChange, DatabaseSpec, ServerSpec};

use super::fixtures::{requested, roles, server, spec};

// --- [VALUES] --------------------------------------------------------------------------

const AMPLE: u64 = 10_000;

const LARGEST_TEMP_FILE_LIMIT: i32 = 1 << 30;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Share {
    replicas: usize,
    reserved: u32,
    percent: Option<NonZero<u8>>,
    is_structured: bool,
}

struct Demand {
    direct: BTreeMap<String, u64>,
    pooled: u64,
    administrators: u64,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn shares() -> impl Strategy<Value = Vec<Share>> {
    let part = prop_oneof![Just(None), (1_u8..=100).prop_map(NonZero::new)];
    let share = (0_usize..4, 0_u32..4, part, any::<bool>());
    vec(share.prop_map(|(replicas, reserved, percent, is_structured)| Share { replicas, reserved, percent, is_structured }), 1..5)
}

fn destinations(login: &LoginSpec<'_>) -> u64 { login.pooled_clients.values().map(|&clients| clients.min(1)).sum() }

impl Demand {
    fn new(wanted: &ServerSpec<'_>, concurrency: NonZero<usize>) -> Self {
        let own = wanted.databases.iter().flat_map(|database| {
            let sessions = database.replicas as u64 + u64::from(database.reserved_connections);
            [(database.roles.writer.clone(), sessions), (database.roles.reader.clone(), sessions)].into_iter().chain(database.schema.map(|_| (database.roles.owner.clone(), 1)))
        });
        let own = own.collect::<BTreeMap<_, _>>();
        let pooled = 1 + own.len() as u64 + wanted.logins.iter().map(destinations).sum::<u64>();
        let direct = own.into_iter().chain(wanted.logins.iter().map(|login| (login.role.to_owned(), login.direct_connections))).collect();
        Self { direct, pooled, administrators: concurrency.get().min(wanted.databases.len()) as u64 }
    }

    fn connections(&self) -> u64 { self.direct.values().sum::<u64>() + self.pooled + self.administrators }
}

fn role_limits(plan: &ServerPlan) -> BTreeMap<&str, i32> {
    let limited = plan.changes.iter().filter_map(|change| if let DatabaseChange::LimitConnections { role, connections } = change { Some((role.as_str(), *connections)) } else { None });
    limited.collect()
}

fn disk_limits(plan: &ServerPlan) -> BTreeMap<&str, i32> {
    let limited = plan.changes.iter().filter_map(|change| if let DatabaseChange::SetTempFileLimit { database, kibibytes, .. } = change { Some((database.as_str(), (*kibibytes)?)) } else { None });
    limited.collect()
}

fn seats(plan: &ServerPlan) -> Result<BTreeMap<&str, u64>, TryFromIntError> { role_limits(plan).into_iter().map(|(role, connections)| Ok((role, u64::try_from(connections)?))).collect() }

fn applied(wanted: &ServerSpec<'_>, plan: &ServerPlan, observed: &LiveState) -> LiveState {
    let disk = disk_limits(plan);
    let held = wanted.databases.iter().map(|database| {
        let (owner, schema) = if database.schema.is_some() { (&database.roles.owner, SchemaState::Applied(String::new())) } else { (&database.roles.writer, SchemaState::Unmanaged) };
        let limits = vec![disk.get(database.name).copied()];
        (database.name.to_owned(), Database { owner: owner.clone(), schema, claim: Claim::Own, privileges_current: true, temp_file_limits: limits, ..Database::default() })
    });
    let active = role_limits(plan).into_iter().map(|(role, connections)| (role.to_owned(), Role { state: RoleState::Active, connection_limit: Some(connections) }));
    LiveState { databases: held.collect(), roles: active.collect(), pooler: plan.pooler_limits.clone(), ..observed.clone() }
}

// --- [LAWS] ----------------------------------------------------------------------------

fn sessions_fit(wanted: &ServerSpec<'_>, plan: &ServerPlan, observed: &LiveState, demand: &Demand) -> Result<(), TestCaseError> {
    let (seats, pooler) = (seats(plan)?, plan.pooler_limits.as_ref().ok_or_else(|| io::Error::other("no limits for a new PgBouncer"))?);
    let through = |role: &str| pooler.users.get(role).map_or(0, |user| user.connections);
    let beside = seats.iter().map(|(&role, &total)| (role.to_owned(), total.saturating_sub(through(role)))).collect::<BTreeMap<_, _>>();
    prop_assert_eq!(&beside, &demand.direct, "sessions each role keeps beside PgBouncer");

    let files = observed.open_files.unwrap_or_default();
    let admitted = seats.values().sum::<u64>() + through("postgres") + demand.administrators;
    let ceiling = u64::from(observed.max_connections - observed.reserved_connections);
    prop_assert_eq!(admitted, if files > AMPLE { ceiling } else { admitted.min(ceiling) }, "sessions admitted where the server holds {}", ceiling);

    let [servers, clients] = [|user: &UserLimits| user.connections, |user: &UserLimits| user.clients].map(|read| pooler.users.values().map(read).sum::<u64>());
    prop_assert!(servers >= demand.pooled && servers + pooler.clients < files && clients <= pooler.clients, "{servers} connections and {clients} clients on {files} descriptors: {pooler:?}");
    for (role, user) in &pooler.users {
        let login = wanted.logins.iter().find(|login| login.role == role);
        prop_assert_eq!(user.pool_size * login.map_or(1, destinations), user.connections, "the pools of {} share its connections", role);
        prop_assert!(user.connections <= user.clients, "{role} has connections no client can use: {user:?}");
        if let Some(login) = login {
            let asked = login.pooled_clients.values().sum::<u64>();
            prop_assert_eq!(user.clients, if files > AMPLE { asked } else { user.clients.min(asked) }, "clients of {}, which asks for {}", role, asked);
        }
    }

    let shared = wanted.databases.iter().map(|database| (database.replicas as u64 + 1, through(database.name) + database.replicas as u64)).collect::<Vec<_>>();
    let (weights, total) = shared.iter().fold((0, 0), |(weights, total), (weight, held)| (weights + weight, total + held));
    prop_assert!(shared.iter().all(|(weight, held)| (held * weights).abs_diff(total * weight) < weights), "{shared:?} is no division by replicas");
    Ok(())
}

fn disk_fits(wanted: &ServerSpec<'_>, plan: &ServerPlan, free: u64) -> Result<(), TestCaseError> {
    let (seats, disk) = (seats(plan)?, disk_limits(plan));
    let sessions = |database: &DatabaseSpec<'_>| [&database.roles.writer, &database.roles.reader].into_iter().filter_map(|role| seats.get(role.as_str())).map(|&held| u128::from(held)).sum::<u128>();
    let every = wanted.databases.iter().map(sessions).sum::<u128>();
    for database in wanted.databases {
        let limit = *disk.get(database.name).ok_or_else(|| io::Error::other(format!("no disk limit of {}", database.name)))?;
        let (percent, sharing) = database.temp_file_percent.map_or((50, every), |percent| (NonZero::<u128>::from(percent).get(), sessions(database)));
        let (kibibytes, budget) = (u128::try_from(limit)?, u128::from(free) * percent);
        let taken = |each: u128| each * 1_024 * 100 * sharing;
        prop_assert!(taken(kibibytes) <= budget, "{sharing} sessions of {limit} kB each pass {percent}% of {free} bytes");
        prop_assert!(limit == LARGEST_TEMP_FILE_LIMIT || taken((2 * kibibytes).max(1)) >= budget, "{limit} kB each leaves over half of {percent}% of {free} bytes to nobody");
    }
    Ok(())
}

fn settles(wanted: &ServerSpec<'_>, plan: &ServerPlan, observed: &LiveState, (concurrency, drifted): (NonZero<usize>, Index)) -> Result<(), TestCaseError> {
    let settled = applied(wanted, plan, observed);
    let limits = plan.pooler_limits.clone().unwrap_or_default();
    let changed = |change: UserLimits, role: &str| Some(PoolerLimits { users: limits.users.clone().into_iter().chain(once((role.to_owned(), change))).collect(), ..limits.clone() });
    let retired = changed(UserLimits { pool_size: 1, connections: 1, clients: 9 }, "retired_db");
    for (free_bytes, pooler) in [(settled.free_bytes, settled.pooler.clone()), (None, settled.pooler.clone()), (settled.free_bytes, retired)] {
        let (again, _) = wanted.plan(&LiveState { free_bytes, pooler, ..settled.clone() }, concurrency);
        let left = again.changes.iter().filter(|change| !matches!(change, DatabaseChange::ApplySchema { .. })).collect::<Vec<_>>();
        prop_assert_eq!((left, again.pooler_limits), (Vec::new(), None), "a plan of the applied limits where {:?} bytes are free", free_bytes);
    }
    let users = limits.users.iter().collect::<Vec<_>>();
    let &(role, &held) = drifted.get(&users);
    let (repair, _) = wanted.plan(&LiveState { pooler: changed(UserLimits { clients: held.clients + 1, ..held }, role), ..settled }, concurrency);
    prop_assert_eq!(repair.pooler_limits.as_ref(), Some(&limits), "after {} took one more client", role);
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_server_admits_no_more_than_it_holds_and_names_each_database_left_without_a_connection(
    #[strategy = shares()] shares: Vec<Share>,
    #[strategy = vec((0_u64..4, vec(0_u64..20, 4)), 0..3)] senders: Vec<(u64, Vec<u64>)>,
    #[strategy = 0_u32..10] reserved_connections: u32,
    #[strategy = prop_oneof![Just(0_u32), Just(1), 2_u32..80]] connections: u32,
    #[strategy = prop_oneof![Just(0_u64), 64_u64..1_000, Just(AMPLE)]] files: u64,
    #[strategy = prop_oneof![Just(None), Just(Some(0)), (0_u64..1 << 46).prop_map(Some), Just(Some(u64::MAX))]] free_bytes: Option<u64>,
    #[strategy = 0_usize..8] concurrent: usize,
    drifted: Index,
) {
    let names = (0..shares.len()).map(|index| roles(&format!("app{index}_db"))).collect::<Vec<_>>();
    let folder = BTreeMap::new();
    let databases = names.iter().zip(&shares).map(|(names, share)| DatabaseSpec {
        replicas: share.replicas,
        reserved_connections: share.reserved,
        temp_file_percent: share.percent,
        schema: share.is_structured.then_some(Declaration { files: &folder, allowed_hazards: const { &BTreeSet::new() }, .. }),
        ..requested(names)
    });
    let databases = databases.collect::<Vec<_>>();
    let senders = senders.into_iter().enumerate().map(|(index, sender)| (format!("sender{index}"), sender)).collect::<Vec<_>>();
    let logins = senders.iter().map(|(role, (direct_connections, clients))| LoginSpec {
        role,
        direct_connections: *direct_connections,
        pooled_clients: databases.iter().map(|database| database.name).zip(clients.iter().copied()).collect(),
    });
    let logins = logins.collect::<Vec<_>>();
    let wanted = ServerSpec { logins: &logins, ..spec(&databases) };
    let concurrency = NonZero::<usize>::MIN.saturating_add(concurrent);
    let demand = Demand::new(&wanted, concurrency);
    let max_connections = u32::try_from(demand.connections())? + reserved_connections + connections - 1;
    let observed = LiveState { reserved_connections, open_files: Some(2 * demand.pooled + files - 1), free_bytes, ..server(max_connections) };

    let (plan, refusals) = wanted.plan(&observed, concurrency);
    let refused = refusals.iter().map(DatabaseRefusal::database).collect::<BTreeSet<_>>();
    let unserved = wanted.pooled_connections(&observed, concurrency).into_iter().filter_map(|(database, pooled)| (pooled == 0).then_some(database)).collect::<BTreeSet<_>>();
    prop_assert_eq!(&refused, &unserved, "databases without a pooled connection");
    prop_assert_eq!(refused.is_empty(), connections > 0 && files > 0, "{} connections and {} descriptors past one short of the demand", connections, files);
    if refused.is_empty() {
        sessions_fit(&wanted, &plan, &observed, &demand)?;
        free_bytes.map_or(Ok(()), |free| disk_fits(&wanted, &plan, free))?;
        settles(&wanted, &plan, &observed, (concurrency, drifted))?;
    }
}
