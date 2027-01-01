use core::iter;
use core::num::NonZero;

use itertools::Itertools;
use proptest::collection::vec;
use proptest::prelude::{Just, prop_assert, prop_assert_eq, prop_oneof};
use proptest::property_test;
use secrecy::SecretString;
use zirbana_postgres::databases::{Acquisition, Contents};
use zirbana_postgres::installation::{Fraction, RoleNames};
use zirbana_postgres::roles::connection_limits::{Capacity, ConnectionLimits};
use zirbana_postgres::roles::{Client, IssuedLogin, LoginSpec, Principal};
use zirbana_postgres::{DatabaseSpec, Demand, ServerSpec, schema::Desired};

// --- [VALUES] --------------------------------------------------------------------------

const RESERVED: u32 = 3;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn divided<'spec>(spec: &ServerSpec<'spec>, max_connections: u32) -> ConnectionLimits<'spec> {
    ConnectionLimits::divide(spec, Capacity { max_connections, reserved_connections: RESERVED, free_bytes: None }, NonZero::<usize>::MIN)
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn apps(count: usize) -> Vec<RoleNames> { (0..count).map(|index| RoleNames::derived(&format!("app{index}_db"))).collect() }

fn demanding(names: &[RoleNames], demands: impl IntoIterator<Item = Demand>) -> ServerSpec<'_> {
    let acquisition = Acquisition::Create(Contents { schema: Some(Desired::Unchanged), .. });
    ServerSpec { databases: iter::zip(names, demands).map(|(roles, demand)| DatabaseSpec { name: &roles.writer, roles, acquisition, demand, .. }).collect(), .. }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SERVER]

#[property_test]
fn every_pool_is_served_before_any_copy_and_every_copy_before_any_pool_grows(
    #[strategy = vec((0_usize..30, 0_usize..30, 0_u32..4, 0_u32..5), 1..5)] demands: Vec<(usize, usize, u32, u32)>,
    #[strategy = 0_u32..9] other_sessions: u32,
    #[strategy = 1_u32..90] missing: u32,
    #[strategy = 0_u32..150] beyond: u32,
) {
    let names = apps(demands.len());
    let demands = demands.into_iter().map(|(replicas, surge, reserved_connections, poolers)| Demand { replicas, surge, reserved_connections, poolers });
    let spec = ServerSpec { other_sessions, ..demanding(&names, demands.clone()) };
    let required = divided(&spec, 0).required;
    let is_pooled = |limits: &ConnectionLimits<'_>| limits.pooled.values().all(|&pool| pool > 0);

    let enough = divided(&spec, required + beyond);
    prop_assert!(enough.unserved.is_empty() && is_pooled(&enough), "{enough:?} with {required} required");
    let given = enough.roles.values().map(|sessions| sessions.cast_unsigned()).sum::<u32>();
    prop_assert_eq!(given, required + beyond - RESERVED - other_sessions - 1, "all that the server admits beside its reserve, the other sessions and one administrator");

    let short = divided(&spec, required.saturating_sub(missing));
    let sessions = demands.map(|demand| (demand.replicas + demand.surge) * (1 + usize::from(demand.poolers == 0))).sum::<usize>() as u64;
    let lacking = short.unserved.values().map(|shortage| shortage.copies + shortage.surge - shortage.served).sum::<u64>();
    prop_assert_eq!((lacking, is_pooled(&short)), (sessions.min(u64::from(missing)), sessions >= u64::from(missing)), "copies without a session, and whether every pool has one, in {:?}", short);
    let is_released = short.unserved.values().any(|shortage| shortage.served > shortage.copies);
    prop_assert!(!is_released || short.unserved.values().all(|shortage| shortage.served >= shortage.copies), "copies of a release before those that serve, in {short:?}");
}

#[property_test]
fn a_server_serves_as_many_copies_as_it_states(#[strategy = vec((0_usize..12, 0_usize..6, 0_u32..12), 1..4)] demands: Vec<(usize, usize, u32)>, #[strategy = 0_u32..150] beyond: u32) {
    let names = apps(demands.len());
    let demands = demands.into_iter().map(|(replicas, surge, poolers)| Demand { replicas, surge, poolers, .. }).collect::<Vec<_>>();
    let spec = demanding(&names, demands.iter().copied());
    let max_connections = divided(&spec, 0).required + beyond;
    let stated = divided(&spec, max_connections).copies;
    for (index, demand) in demands.iter().enumerate() {
        let copies = usize::try_from(stated[names[index].writer.as_str()])?;
        prop_assert!(copies >= demand.replicas + demand.surge, "{copies} copies of an app with {demand:?}");
        let grown = demands.iter().enumerate().map(|(other, demand)| if other == index { Demand { replicas: copies - demand.surge, ..*demand } } else { *demand });
        let grown = demanding(&names, grown);
        let limits = divided(&grown, max_connections);
        prop_assert!(limits.unserved.is_empty() && limits.pooled.values().all(|&pool| pool > 0), "{copies} copies of app {index} in {limits:?}");
    }
}

// --- [POOLERS]

#[property_test]
fn wherever_copies_stand_their_poolers_open_no_more_than_the_role_may(
    #[strategy = (0_usize..9, 0_usize..5)] demanded: (usize, usize),
    #[strategy = 1_u32..12] machines: u32,
    #[strategy = vec(0_u32..12, 13)] places: Vec<u32>,
    #[strategy = (1_u64..4, 0_usize..3)] sending: (u64, usize),
    #[strategy = 0_u32..150] beyond: u32,
) {
    let (names, password) = (["shop_db", "blog_db"].map(RoleNames::derived), SecretString::from("drawn"));
    let ((replicas, surge), (direct_connections, queues)) = (demanded, sending);
    let demand = Demand { replicas, surge, poolers: machines, .. };
    let login = |user, principal| IssuedLogin { user, principal, password: &password, database: "shop_db" };
    let spec = ServerSpec {
        clients: vec![Client { login: login("guest", Principal::Editor(&names[0])), reader: Some(login("guest_read", Principal::Viewer(&names[0]))), demand }],
        issued: vec![login("shop_db_next", Principal::Role("shop_db"))],
        logins: vec![LoginSpec { role: "sender", direct_connections, pooled_clients: ["shop_db", "blog_db"].into_iter().take(queues).map(|database| (database, 9)).collect(), poolers: machines }],
        ..demanding(&names, [demand, Demand { replicas: 2, poolers: machines, .. }])
    };
    let max_connections = divided(&spec, 0).required + beyond;
    let limits = divided(&spec, max_connections);
    let role = |login: &str| u64::try_from(limits.roles[login]);
    prop_assert!(limits.roles.keys().map(|login| role(login)).sum::<Result<u64, _>>()? + u64::from(RESERVED) < u64::from(max_connections), "{:?} of {max_connections}", limits.roles);
    prop_assert_eq!(role("blog_db_owner")?, 1, "sessions of the login that changes a declared schema");

    let [both, blog, none] = [&["shop_db", "guest", "sender"][..], &["blog_db"], &[]].map(|served| limits.pooler(|login| served.contains(&login)));
    prop_assert!(none.users.is_empty() && !blog.users.contains_key("shop_db"), "machines without a program and without the app: {none:?} and {blog:?}");
    let users = &both.users;
    prop_assert_eq!(users.get("shop_db_next"), users.get("shop_db"), "a login of a rotation without the limits of its principal");
    prop_assert!(users.values().all(|user| user.pool_size > 0 && user.connections <= user.clients), "PgBouncer reads 0 as no limit: {users:?}");
    let pools = |copies: usize| {
        let occupied = places.iter().take(copies).map(|place| place % machines).unique().count() as u64;
        occupied + u64::from(occupied < u64::from(machines))
    };
    let (copies, pools_of_app) = ((replicas + surge) as u64, pools(replicas + surge));
    for (writer, reader) in [("shop_db", "shop_db_read"), ("guest", "guest_read")] {
        let writing = users[writer];
        prop_assert!(copies + pools_of_app * writing.pool_size < role(writer)?, "{writing:?} at {pools_of_app} machines, one of which copies may have left, for {copies} copies");
        prop_assert!(writing.connections >= copies + writing.pool_size, "{writing:?} where all {copies} copies stand on one machine");
        let reading = users[reader].connections;
        prop_assert!(pools_of_app * reading < role(reader)?, "{reading} connections of a reader at {pools_of_app} machines");
    }
    let (pooled, transactions) = (users.get("sender").map(|user| (user.pool_size, user.connections)), queues as u64);
    prop_assert_eq!(pooled, (queues > 0).then_some((transactions, transactions + direct_connections)), "one transaction at a time in each database, and each session wherever it stands");
    let pools_of_sender = pools(usize::try_from(direct_connections)?);
    prop_assert!(direct_connections + pools_of_sender * transactions <= role("sender")?, "{transactions} transactions of a sender at {pools_of_sender} machines beside {direct_connections} sessions");
}

// --- [DISK]

#[property_test]
fn temporary_files_of_all_sessions_fit_their_part_of_the_disk(
    #[strategy = vec((0_usize..4, prop_oneof![Just(0_u8), 1_u8..=100]), 1..5)] shares: Vec<(usize, u8)>,
    #[strategy = 1_u32..400] max_connections: u32,
    #[strategy = prop_oneof![Just(0), 0_u64..1 << 46, Just(u64::MAX)]] free: u64,
) {
    const LARGEST: i32 = 1 << 30;
    let names = apps(shares.len());
    let spec = demanding(&names, shares.iter().map(|&(replicas, _)| Demand { replicas, .. }));
    let databases = iter::zip(spec.databases, &shares).map(|(database, &(_, percent))| DatabaseSpec { temp_files: Fraction::try_from(f64::from(percent) / 100.0).ok(), ..database }).collect();
    let limits = ConnectionLimits::divide(&ServerSpec { databases, .. }, Capacity { max_connections, reserved_connections: RESERVED, free_bytes: Some(free) }, NonZero::<usize>::MIN);
    let sessions = |names: &RoleNames| names.runtime().into_iter().map(|role| u128::from(limits.roles[role].cast_unsigned())).sum::<u128>();
    let every = names.iter().map(sessions).sum::<u128>();
    for (names, &(_, percent)) in names.iter().zip(&shares) {
        let limit = limits.temp_files[names.writer.as_str()];
        let (percent, sharing) = if percent == 0 { (50, every) } else { (percent, sessions(names)) };
        let (taken, budget) = (|kibibytes: i32| u128::from(kibibytes.cast_unsigned()) * 1_024 * sharing, u128::from(free) * u128::from(percent) / 100);
        prop_assert!(taken(limit) <= budget, "{sharing} sessions of {limit} kB each pass {percent}% of {free} bytes");
        prop_assert!(limit == LARGEST || taken((2 * limit).max(1)) >= budget, "{limit} kB each leaves over half of {percent}% of {free} bytes to nobody");
    }
}
