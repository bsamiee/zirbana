use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use proptest::collection::vec;
use proptest::prelude::{Just, any, prop_assert, prop_assert_eq, prop_oneof};
use proptest::property_test;
use secrecy::SecretString;
use zirbana_postgres::installation::{Fraction, RoleNames};
use zirbana_postgres::pgbouncer::UserLimits;
use zirbana_postgres::roles::connection_limits::{Capacity, ConnectionLimits};
use zirbana_postgres::roles::{Client, IssuedLogin, LoginSpec, Principal};
use zirbana_postgres::{DatabaseSpec, Demand, ServerSpec, schema::Desired};

use super::fixtures::{database_spec, role_names, server_spec};

// --- [VALUES] --------------------------------------------------------------------------

const RESERVED: u32 = 3;

// --- [FIXTURES] ------------------------------------------------------------------------

fn apps(count: usize) -> Vec<RoleNames> { (0..count).map(|index| role_names(&format!("app{index}_db"))).collect() }

fn demanding(names: &[RoleNames], demands: impl IntoIterator<Item = Demand>) -> Vec<DatabaseSpec<'_>> {
    names.iter().zip(demands).map(|(names, demand)| DatabaseSpec { demand, ..database_spec(names) }).collect()
}

fn divided<'spec>(spec: &ServerSpec<'spec>, max_connections: u32) -> ConnectionLimits<'spec> {
    ConnectionLimits::divide(spec, Capacity { max_connections, reserved_connections: RESERVED, free_bytes: None }, NonZero::<usize>::MIN)
}

const fn login<'login>(user: &'login str, principal: Principal<'login>, password: &'login SecretString) -> IssuedLogin<'login> { IssuedLogin { user, principal, password, database: "shop_db" } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SERVER]

#[property_test]
fn every_pool_is_served_before_any_copy_and_every_copy_before_any_pool_grows(
    #[strategy = vec((0_usize..30, 0_usize..30, 0_u32..4, 0_u32..5, any::<bool>()), 1..5)] demands: Vec<(usize, usize, u32, u32, bool)>,
    #[strategy = 0_u32..9] other_sessions: u32,
    #[strategy = 1_u32..90] missing: u32,
    #[strategy = 0_u32..150] beyond: u32,
) {
    let names = apps(demands.len());
    let demands = demands.into_iter().map(|(replicas, surge, reserved_connections, poolers, direct_readers)| Demand { replicas, surge, reserved_connections, poolers, direct_readers });
    let databases = demanding(&names, demands.clone());
    let spec = ServerSpec { other_sessions, ..server_spec(&databases) };
    let required = divided(&spec, 0).required;
    let is_pooled = |limits: &ConnectionLimits<'_>| limits.pooled.values().all(|&pool| pool > 0);

    let enough = divided(&spec, required + beyond);
    prop_assert!(enough.unserved.is_empty() && is_pooled(&enough), "{enough:?} with {required} required");
    let given = enough.roles.values().map(|sessions| sessions.cast_unsigned()).sum::<u32>();
    prop_assert_eq!(given, required + beyond - RESERVED - other_sessions - 1, "all that the server admits beside its reserve, the other sessions and one administrator");

    let short = divided(&spec, required.saturating_sub(missing));
    let sessions = demands.map(|demand| (demand.replicas + demand.surge) * (1 + usize::from(demand.direct_readers || demand.poolers == 0))).sum::<usize>() as u64;
    let lacking = short.unserved.values().map(|shortage| shortage.copies + shortage.surge - shortage.served).sum::<u64>();
    prop_assert_eq!((lacking, is_pooled(&short)), (sessions.min(u64::from(missing)), sessions >= u64::from(missing)), "copies without a session, and whether every pool has one, in {:?}", short);
    let is_released = short.unserved.values().any(|shortage| shortage.served > shortage.copies);
    prop_assert!(!is_released || short.unserved.values().all(|shortage| shortage.served >= shortage.copies), "copies of a release before those that serve, in {short:?}");
}

#[property_test]
fn a_server_serves_as_many_copies_as_it_states(#[strategy = vec((0_usize..12, 0_usize..6, 0_u32..12), 1..4)] demands: Vec<(usize, usize, u32)>, #[strategy = 0_u32..150] beyond: u32) {
    let names = apps(demands.len());
    let demands = demands.into_iter().map(|(replicas, surge, poolers)| Demand { replicas, surge, poolers, .. }).collect::<Vec<_>>();
    let databases = demanding(&names, demands.iter().copied());
    let max_connections = divided(&server_spec(&databases), 0).required + beyond;
    let stated = divided(&server_spec(&databases), max_connections).copies;
    for (index, demand) in demands.iter().enumerate() {
        let copies = usize::try_from(stated[names[index].writer.as_str()])?;
        prop_assert!(copies >= demand.replicas + demand.surge, "{copies} copies of an app with {demand:?}");
        let grown = demands.iter().enumerate().map(|(other, demand)| if other == index { Demand { replicas: copies - demand.surge, ..*demand } } else { *demand });
        let grown = demanding(&names, grown);
        let limits = divided(&server_spec(&grown), max_connections);
        prop_assert!(limits.unserved.is_empty() && limits.pooled.values().all(|&pool| pool > 0), "{copies} copies of app {index} in {limits:?}");
    }
}

// --- [POOLERS]

#[test]
fn a_pooler_limits_the_writer_alone_where_readers_pass_it_by() {
    let (names, password, demand) = ([role_names("shop_db")], SecretString::from("drawn"), Demand { replicas: 3, surge: 3, direct_readers: true, .. });
    let databases = demanding(&names, [demand]);
    let clients = vec![Client { login: login("guest", Principal::Editor(&names[0]), &password), reader: Some(login("guest_read", Principal::Viewer(&names[0]), &password)), demand }];
    let limits = divided(&ServerSpec { clients, ..server_spec(&databases) }, 46);
    let users = limits.pooler(|login| ["shop_db", "guest"].contains(&login)).users.into_iter().map(|(user, limits)| (user, limits.pool_size)).collect::<Vec<_>>();
    assert_eq!(users, [("guest".to_owned(), 7), ("shop_db".to_owned(), 7)]);
    assert_eq!(limits.roles, BTreeMap::from([("guest", 14), ("guest_read", 7), ("shop_db", 14), ("shop_db_read", 7)]), "each pool beside a session for all six copies and one in reserve");
}

#[property_test]
fn wherever_copies_stand_their_poolers_open_no_more_than_the_role_may(
    #[strategy = 0_usize..9] replicas: usize,
    #[strategy = 0_usize..5] surge: usize,
    #[strategy = 1_u32..12] machines: u32,
    #[strategy = vec(0_u32..12, 13)] places: Vec<u32>,
    #[strategy = 0_u32..150] beyond: u32,
) {
    let (names, password) = (["shop_db", "blog_db"].map(role_names), SecretString::from("drawn"));
    let demand = Demand { replicas, surge, poolers: machines, .. };
    let databases = demanding(&names, [demand, Demand { replicas: 2, poolers: machines, .. }]);
    let clients = vec![Client { login: login("guest", Principal::Editor(&names[0]), &password), reader: Some(login("guest_read", Principal::Viewer(&names[0]), &password)), demand }];
    let issued = vec![login("shop_db_next", Principal::Role("shop_db"), &password)];
    let spec = ServerSpec { clients, issued, ..server_spec(&databases) };
    let max_connections = divided(&spec, 0).required + beyond;
    let limits = divided(&spec, max_connections);
    let role = |login: &str| u64::try_from(limits.roles[login]);
    prop_assert!(limits.roles.keys().map(|login| role(login)).sum::<Result<u64, _>>()? + u64::from(RESERVED) < u64::from(max_connections), "{:?} of {max_connections}", limits.roles);

    let [both, blog, none] = [&["shop_db", "guest"][..], &["blog_db"], &[]].map(|served| limits.pooler(|login| served.contains(&login)));
    prop_assert!(none.users.is_empty() && !blog.users.contains_key("shop_db"), "machines without a program and without the app: {none:?} and {blog:?}");
    let users = &both.users;
    prop_assert_eq!(users.get("shop_db_next"), users.get("shop_db"), "a login of a rotation without the limits of its principal");
    let copies = (replicas + surge) as u64;
    let occupied = places.iter().take(replicas + surge).map(|place| place % machines).unique().count() as u64;
    let pools = occupied + u64::from(occupied < u64::from(machines));
    for (writer, reader) in [("shop_db", "shop_db_read"), ("guest", "guest_read")] {
        let [writing, reading]: [UserLimits; 2] = [users[writer], users[reader]];
        prop_assert!(copies + pools * writing.pool_size < role(writer)?, "{writing:?} at {pools} machines, one of which copies may have left, for {copies} copies");
        prop_assert!(pools * reading.connections < role(reader)?, "{reading:?} at {pools} machines");
        prop_assert!(writing.pool_size > 0 && writing.connections >= copies + writing.pool_size, "{writing:?} where all {copies} copies stand on one machine");
        prop_assert!(writing.connections <= writing.clients && reading.connections <= reading.clients, "{writing:?} and {reading:?}");
    }
}

#[test]
fn senders_and_owners_take_their_sessions_from_the_whole() {
    let names = role_names("shop_db");
    let databases = [DatabaseSpec { schema: Some(Desired::Unchanged), ..database_spec(&names) }];
    let logins = vec![LoginSpec { role: "sender", direct_connections: 2, pooled_clients: [("shop_db", 9)].into(), poolers: 2 }];
    let limits = divided(&ServerSpec { logins, other_sessions: 4, ..server_spec(&databases) }, 100);
    let shares = [("sender", 4), ("shop_db", 57), ("shop_db_owner", 1), ("shop_db_read", 30)];
    assert_eq!(
        limits.roles,
        BTreeMap::from(shares),
        "two sessions of the sender and one for its transactions on each of two machines, and two thirds of the rest to the login that has a copy beside its pool"
    );
    let of_sender = [&["sender"][..], &["sender", "shop_db"]].map(|served| limits.pooler(|login| served.contains(&login)).users["sender"]).map(|user| (user.pool_size, user.connections));
    assert_eq!(of_sender, [(1, 3); 2], "one transaction at a time, and both sessions wherever they stand");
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
    let databases = demanding(&names, shares.iter().map(|&(replicas, _)| Demand { replicas, .. }));
    let databases =
        databases.into_iter().zip(&shares).map(|(database, &(_, percent))| DatabaseSpec { temp_files: Fraction::try_from(f64::from(percent) / 100.0).ok(), ..database }).collect::<Vec<_>>();
    let limits = ConnectionLimits::divide(&server_spec(&databases), Capacity { max_connections, reserved_connections: RESERVED, free_bytes: Some(free) }, NonZero::<usize>::MIN);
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
