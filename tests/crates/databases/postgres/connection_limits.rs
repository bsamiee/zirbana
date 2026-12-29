use core::{iter::once, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use proptest::collection::vec;
use proptest::prelude::{Just, TestCaseError, any, prop_assert, prop_assert_eq, prop_oneof};
use proptest::{property_test, sample::Index};
use rstest::rstest;
use secrecy::SecretString;
use zirbana_postgres::databases::{Claim, Database, DatabaseRefusal, LiveState, Retirement, SchemaState, ServerPlan};
use zirbana_postgres::pgbouncer::{PoolerLimits, UserLimits};
use zirbana_postgres::roles::connection_limits::ConnectionLimits;
use zirbana_postgres::roles::{Budget, IssuedLogin, LoginSpec, Role, RoleChange, RoleState};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, Demand, ServerSpec, schema::Declaration};

use super::fixtures::{database_spec, observed_server, role_names, server_spec};

// --- [VALUES] --------------------------------------------------------------------------

const AMPLE: u64 = 10_000;

const LARGEST_TEMP_FILE_LIMIT: i32 = 1 << 30;

// --- [FIXTURES] ------------------------------------------------------------------------

fn destinations(login: &LoginSpec<'_>) -> u64 { login.pooled_clients.values().map(|&clients| clients.min(1)).sum::<u64>().max(1) }

fn consumers<'wanted>(wanted: &ServerSpec<'wanted>) -> impl Iterator<Item = (&'wanted str, Option<&'wanted str>, Demand)> {
    let databases = wanted.databases.iter().map(|database| (database.roles.writer.as_str(), Some(database.roles.reader.as_str()), database.demand));
    databases.chain(wanted.issued.iter().filter_map(|login| {
        let Budget::Own(demand) = login.budget else { return None };
        Some((login.user, wanted.issued.iter().find(|reader| reader.budget == Budget::Reader(login.user)).map(|reader| reader.user), demand))
    }))
}

fn sessions_asked<'wanted>(wanted: &ServerSpec<'wanted>) -> (BTreeMap<&'wanted str, u64>, u64) {
    let own = consumers(wanted).flat_map(|(writer, reader, Demand { replicas, reserved_connections, .. })| {
        let sessions = replicas as u64 + u64::from(reserved_connections);
        once(writer).chain(reader).map(move |login| (login, sessions))
    });
    let owners = wanted.databases.iter().filter_map(|database| database.schema.map(|_| (database.roles.owner.as_str(), 1)));
    let own = own.chain(owners).collect::<BTreeMap<_, _>>();
    let pooled = 1 + own.len() as u64 + wanted.logins.iter().map(destinations).sum::<u64>();
    (own.into_iter().chain(wanted.logins.iter().map(|login| (login.role, login.direct_connections))).collect(), pooled)
}

fn limits(plan: &ServerPlan) -> (BTreeMap<&str, i32>, BTreeMap<&str, i32>) {
    let seats =
        plan.roles.iter().flat_map(|(role, changes)| changes.iter().filter_map(move |change| if let RoleChange::LimitConnections(limit) = change { Some((role.as_str(), *limit)) } else { None }));
    let disk = plan.databases.iter().flat_map(|(database, changes)| {
        changes.iter().filter_map(move |change| if let DatabaseChange::SetTempFileLimit { kibibytes, .. } = change { Some((database.as_str(), (*kibibytes)?)) } else { None })
    });
    let granted = plan.logins.iter().filter_map(|(user, connections)| Some((user.as_str(), (*connections)?)));
    (seats.chain(granted).collect(), disk.collect())
}

fn sessions_fit(wanted: &ServerSpec<'_>, plan: &ServerPlan, observed: &LiveState, administrators: u64) -> Result<(), TestCaseError> {
    let ((seats, _), (direct, through_pool)) = (limits(plan), sessions_asked(wanted));
    let pooler = plan.pooler_limits.as_ref().ok_or_else(|| io::Error::other("no limits for a new PgBouncer"))?;
    let through = |role: &str| pooler.users.get(role).map_or(0, |user| user.connections);
    let beside = seats.iter().map(|(&role, &total)| Ok((role, u64::try_from(total)?.saturating_sub(through(role))))).collect::<Result<BTreeMap<_, _>, TestCaseError>>()?;
    prop_assert_eq!(&beside, &direct, "sessions each role keeps beside PgBouncer");

    let files = observed.open_files.unwrap_or_default();
    let admitted = seats.values().copied().map(i64::from).sum::<i64>().cast_unsigned() + through("postgres") + administrators;
    let ceiling = u64::from(observed.max_connections - observed.reserved_connections);
    prop_assert_eq!(admitted, if files > AMPLE { ceiling } else { admitted.min(ceiling) }, "sessions admitted where the server holds {}", ceiling);

    let [servers, clients] = [|user: &UserLimits| user.connections, |user: &UserLimits| user.clients].map(|read| pooler.users.values().map(read).sum::<u64>());
    prop_assert!(servers >= through_pool && servers + pooler.clients < files && clients <= pooler.clients, "{servers} connections and {clients} clients on {files} descriptors: {pooler:?}");
    prop_assert!(pooler.users.values().all(|user| user.connections <= user.clients), "a role has connections no client can use: {pooler:?}");
    for login in wanted.logins {
        let (asked, user) = (login.pooled_clients.values().sum::<u64>().max(1), pooler.users.get(login.role).copied());
        let expected = user.map(|user| (user.pool_size * destinations(login), if files > AMPLE { asked } else { user.clients.min(asked) }));
        prop_assert_eq!(user.map(|user| (user.connections, user.clients)), expected, "connections and clients of {}, which asks for {}", login.role, asked);
    }
    let shared = consumers(wanted).map(|(writer, _, Demand { replicas, .. })| (replicas as u64 + 1, through(writer) + replicas as u64)).collect::<Vec<_>>();
    let (weights, total) = shared.iter().fold((0, 0), |(weights, total), (weight, held)| (weights + weight, total + held));
    prop_assert!(shared.iter().all(|(weight, held)| (held * weights).abs_diff(total * weight) < weights), "{shared:?} is no division by replicas");
    Ok(())
}

fn disk_fits(wanted: &ServerSpec<'_>, plan: &ServerPlan, free: u64) -> Result<(), TestCaseError> {
    let (seats, disk) = limits(plan);
    let sessions = |database: &DatabaseSpec<'_>| {
        let guests = wanted.issued.iter().filter(|login| login.database == database.name).map(|login| login.user);
        database.roles.runtime().into_iter().chain(guests).filter_map(|role| u128::try_from(*seats.get(role)?).ok()).sum::<u128>()
    };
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
    let ((seats, disk), planned) = (limits(plan), plan.pooler_limits.clone().unwrap_or_default());
    let databases = wanted.databases.iter().map(|database| {
        let (owner, schema) = if database.schema.is_some() { (&database.roles.owner, SchemaState::Applied(String::new())) } else { (&database.roles.writer, SchemaState::Unmanaged) };
        let temp_file_limits = vec![disk.get(database.name).map(ToString::to_string)];
        (database.name.to_owned(), Database { owner: owner.clone(), schema, claim: Claim::Own, granted_writers: [database.name.to_owned()].into(), temp_file_limits, ..Database::default() })
    });
    let active = seats.into_iter().map(|(role, limit)| (role.to_owned(), Role { state: RoleState::Active, connection_limit: Some(limit), .. }));
    let settled = LiveState { databases: databases.collect(), roles: active.collect(), ..observed.clone() };
    let with = |role: &str, user: UserLimits| PoolerLimits { users: planned.users.clone().into_iter().chain(once((role.to_owned(), user))).collect(), ..planned.clone() };
    let users = planned.users.iter().collect::<Vec<_>>();
    let &(role, &held) = drifted.get(&users);
    let retired = with("retired_db", UserLimits { pool_size: 1, connections: 1, clients: 9 });
    let widened = with(role, UserLimits { clients: held.clients + 1, ..held });
    for (free_bytes, pooler, repair) in [(observed.free_bytes, &planned, None), (None, &retired, None), (observed.free_bytes, &widened, Some(&planned))] {
        let (again, _) = wanted.plan(&LiveState { free_bytes, pooler: Some(pooler.clone()), ..settled.clone() }, concurrency);
        let left = again.databases.values().flatten().filter(|change| !matches!(change, DatabaseChange::ApplySchema(_))).collect::<Vec<_>>();
        prop_assert_eq!((left, again.roles, again.pooler_limits.as_ref()), (Vec::new(), BTreeMap::new(), repair), "a plan of the applied limits beside {:?}", pooler);
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::due(Retirement::Due)]
#[case::deferred(Retirement::Deferred)]
fn retiring_a_sender_takes_its_logins_once_it_is_due_and_leaves_active_and_unselected_ones(#[case] retirement: Retirement) {
    let ([retired, serving, unrelated], password) = (["old", "current", "other"], SecretString::from("drawn"));
    let logins = [LoginSpec { role: serving, direct_connections: 1, pooled_clients: BTreeMap::new() }];
    let own = Budget::Own(Demand::default());
    let issued = [("login_old", retired, Budget::Principal), ("login_current", serving, Budget::Principal), ("login_elsewhere", retired, own)];
    let issued = issued.map(|(user, principal, budget)| IssuedLogin { user, principal, password: &password, database: "shop_db", budget });
    let wanted = ServerSpec { logins: &logins, issued: &issued, recorded_logins: &[retired, serving], retirement, .. };
    let active = |name: &str| (name.to_owned(), Role { state: RoleState::Active, connection_limit: Some(1), .. });
    let observed = LiveState { roles: [retired, serving, unrelated].map(active).into(), issued: issued.map(|login| active(login.user)).into(), open_files: None, ..observed_server(100) };
    let (plan, _) = wanted.plan(&observed, NonZero::<usize>::MIN);
    let expected = match retirement {
        Retirement::Due => (BTreeMap::from([(retired.to_owned(), vec![RoleChange::Disable])]), BTreeMap::from([("shop_db".to_owned(), vec!["login_old".to_owned()])]), false),
        Retirement::Deferred => (BTreeMap::new(), BTreeMap::new(), true),
    };
    assert_eq!((plan.roles, plan.retired_logins, plan.defers), expected, "roles and logins that go, and whether some are left");
}

#[rstest]
#[case::own_server(Some(1_000), 100, 1, 3, (87, 8, 80), [0, 0])]
#[case::last_pooled_connection_stays(Some(1_000), 11, 1, 1, (3, 3, 1), [1, 1])]
#[case::hosted_with_room_for_both(None, 25, 3, 1, (4, 3, 1), [0, 0])]
#[case::hosted_with_room_for_the_writer(None, 22, 3, 1, (4, 2, 1), [0, 1])]
fn a_release_takes_its_direct_sessions_from_the_pool(
    #[case] open_files: Option<u64>,
    #[case] max_connections: u32,
    #[case] apps: usize,
    #[case] replicas: usize,
    #[case] expected: (i32, i32, u64),
    #[case] unserved: [u64; 2],
) {
    let names = ["shop_db", "blog_db", "desk_db"].map(role_names);
    let wanted = names.iter().take(apps).map(|names| DatabaseSpec { demand: Demand { replicas, surge: replicas, ..Demand::default() }, ..database_spec(names) }).collect::<Vec<_>>();
    let observed = LiveState { open_files, ..observed_server(max_connections) };
    let ConnectionLimits { pooled, unserved: left, .. } = ConnectionLimits::divide(&server_spec(&wanted), &observed, NonZero::<usize>::MIN);
    let (plan, refusals) = server_spec(&wanted).plan(&observed, NonZero::<usize>::MIN);
    let (seats, _) = limits(&plan);
    assert_eq!((refusals, seats.get("shop_db"), seats.get("shop_db_read"), pooled.get("shop_db")), (Vec::new(), Some(&expected.0), Some(&expected.1), Some(&expected.2)));
    assert_eq!(["shop_db", "shop_db_read"].map(|login| left.get(login).copied().unwrap_or_default()), unserved, "copies of the writer and the reader without a connection");
    let is_served = |raised| ConnectionLimits::divide(&server_spec(&wanted), &LiveState { max_connections: raised, ..observed.clone() }, NonZero::<usize>::MIN).unserved.is_empty();
    let enough = server_spec(&wanted).connections_for_release(&observed, NonZero::<usize>::MIN);
    assert_eq!(enough.map(|enough| (is_served(enough), enough == max_connections || !is_served(enough - 1))), Some((true, true)), "the least `max_connections` that serves every copy: {enough:?}");
}

#[property_test]
fn a_server_admits_no_more_than_it_holds_and_names_each_database_left_without_a_connection(
    #[strategy = vec((0_usize..4, 0_u32..4, prop_oneof![Just(0_u8), 1_u8..=100], any::<bool>()), 1..5)] shares: Vec<(usize, u32, u8, bool)>,
    #[strategy = vec((0_u64..4, vec(0_u64..20, 4)), 0..3)] senders: Vec<(u64, Vec<u64>)>,
    #[strategy = vec((0_usize..4, 0_u32..4, any::<bool>()), 0..3)] guests: Vec<(usize, u32, bool)>,
    #[strategy = 0_u32..10] reserved_connections: u32,
    #[strategy = prop_oneof![Just(0_u32), Just(1), 2_u32..80]] connections: u32,
    #[strategy = prop_oneof![Just(0_u64), 64_u64..1_000, Just(AMPLE)]] files: u64,
    #[strategy = prop_oneof![Just(None), Just(Some(0)), (0_u64..1 << 46).prop_map(Some), Just(Some(u64::MAX))]] free_bytes: Option<u64>,
    #[strategy = 1_usize..9] concurrent: usize,
    drifted: Index,
) {
    let (names, folder) = ((0..shares.len()).map(|index| role_names(&format!("app{index}_db"))).collect::<Vec<_>>(), BTreeMap::new());
    let databases = names.iter().zip(&shares).map(|(held, &(replicas, reserved, percent, is_structured))| DatabaseSpec {
        demand: Demand { replicas, surge: 0, reserved_connections: reserved },
        temp_file_percent: NonZero::new(percent),
        schema: is_structured.then_some(Declaration { files: &folder, allowed_hazards: const { &BTreeSet::new() }, .. }.into()),
        ..database_spec(held)
    });
    let databases = databases.collect::<Vec<_>>();
    let senders = senders.into_iter().enumerate().map(|(index, sender)| (format!("sender{index}"), sender)).collect::<Vec<_>>();
    let logins = senders.iter().map(|(role, (direct_connections, clients))| LoginSpec {
        role,
        direct_connections: *direct_connections,
        pooled_clients: databases.iter().map(|database| database.name).zip(clients.iter().copied()).collect(),
    });
    let logins = logins.collect::<Vec<_>>();
    let (users, password) = ((0..guests.len()).map(|index| [format!("guest{index}"), format!("guest{index}_read")]).collect::<Vec<_>>(), SecretString::from("drawn"));
    let issued = users.iter().zip(&guests).flat_map(|([user, reader], &(replicas, reserved_connections, is_read))| {
        let login = |user, principal, budget| IssuedLogin { user, principal, password: &password, database: "app0_db", budget };
        let own = login(user.as_str(), "app0_db_write", Budget::Own(Demand { replicas, surge: 0, reserved_connections }));
        once(own).chain(is_read.then(|| login(reader, "app0_db_read", Budget::Reader(user))))
    });
    let issued = issued.collect::<Vec<_>>();
    let wanted = ServerSpec { logins: &logins, issued: &issued, ..server_spec(&databases) };
    let (concurrency, administrators) = (NonZero::new(concurrent).unwrap_or(NonZero::<usize>::MIN), concurrent.min(databases.len()) as u64);
    let (direct, pooled) = sessions_asked(&wanted);
    let max_connections = u32::try_from(direct.values().sum::<u64>() + pooled + administrators)? + reserved_connections + connections - 1;
    let observed = LiveState { reserved_connections, open_files: Some(2 * pooled + files - 1), free_bytes, ..observed_server(max_connections) };

    let (plan, refusals) = wanted.plan(&observed, concurrency);
    let left_out = plan.logins.iter().filter(|(_, connections)| connections.is_none()).map(|(user, _)| user.as_str());
    let refused = refusals.iter().map(|DatabaseRefusal { database, .. }| database.as_str()).chain(left_out).collect::<BTreeSet<_>>();
    let unserved = ConnectionLimits::divide(&wanted, &observed, concurrency).pooled.into_iter().filter_map(|(database, held)| (held == 0).then_some(database)).collect::<BTreeSet<_>>();
    prop_assert_eq!(&refused, &unserved, "databases and guests without a pooled connection");
    prop_assert_eq!(refused.is_empty(), connections > 0 && files > 0, "{} connections and {} descriptors past one short of the demand", connections, files);
    if refused.is_empty() {
        sessions_fit(&wanted, &plan, &observed, administrators)?;
        free_bytes.map_or(Ok(()), |free| disk_fits(&wanted, &plan, free))?;
        settles(&wanted, &plan, &observed, (concurrency, drifted))?;
    }
}
