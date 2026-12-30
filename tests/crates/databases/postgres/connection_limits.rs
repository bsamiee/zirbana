use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use proptest::collection::vec;
use proptest::prelude::{Just, any, prop_assert, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use secrecy::SecretString;
use zirbana_postgres::installation::{Fraction, RoleNames};
use zirbana_postgres::roles::connection_limits::{Capacity, ConnectionLimits, Shortage};
use zirbana_postgres::roles::{Client, IssuedLogin, LoginSpec};
use zirbana_postgres::{DatabaseSpec, Demand, ServerSpec, schema::Desired};

use super::fixtures::{database_spec, role_names, server_spec};

// --- [VALUES] --------------------------------------------------------------------------

const RESERVED: u32 = 3;

const ONE: NonZero<usize> = NonZero::<usize>::MIN;

const LARGEST_TEMP_FILE_LIMIT: i32 = 1 << 30;

// --- [FIXTURES] ------------------------------------------------------------------------

const fn holding(max_connections: u32) -> Capacity { Capacity { max_connections, reserved_connections: RESERVED, free_bytes: None } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SERVER]

#[rstest]
#[case::room_for_a_release(100, Demand { replicas: 3, surge: 3, .. }, [76, 20], 69, None, 14)]
#[case::exactly_enough(10, Demand { replicas: 1, surge: 1, .. }, [4, 2], 1, None, 10)]
#[case::one_short_of_a_release(9, Demand { replicas: 1, surge: 1, .. }, [3, 2], 1, Some(Shortage { served: 1, copies: 1, surge: 1 }), 10)]
#[case::pools_alone(8, Demand { replicas: 1, surge: 1, .. }, [2, 2], 1, Some(Shortage { served: 0, copies: 1, surge: 1 }), 10)]
#[case::less_than_its_pools(7, Demand { replicas: 1, surge: 1, .. }, [1, 2], 0, Some(Shortage { served: 0, copies: 1, surge: 1 }), 10)]
#[case::many_machines(40, Demand { replicas: 6, surge: 2, poolers: 5, .. }, [25, 11], 3, None, 24)]
#[case::few_copies_on_many_machines(100, Demand { replicas: 4, surge: 1, poolers: 10, .. }, [60, 36], 9, None, 23)]
#[case::one_connection_short_on_many_machines(22, Demand { replicas: 4, surge: 1, poolers: 10, .. }, [11, 7], 1, Some(Shortage { served: 4, copies: 4, surge: 1 }), 23)]
#[case::without_a_pooler(25, Demand { replicas: 3, surge: 3, poolers: 0, .. }, [14, 7], 7, None, 19)]
#[case::readers_beside_a_pooler(25, Demand { replicas: 3, surge: 3, direct_readers: true, .. }, [14, 7], 7, None, 19)]
fn copies_get_their_sessions_after_every_pool_and_before_any_pool_grows(
    #[case] max_connections: u32,
    #[case] demand: Demand,
    #[case] roles: [i32; 2],
    #[case] pooled: u64,
    #[case] shortage: Option<Shortage>,
    #[case] required: u32,
) {
    let names = role_names("shop_db");
    let databases = [DatabaseSpec { demand, ..database_spec(&names) }];
    let limits = ConnectionLimits::divide(&server_spec(&databases), holding(max_connections), ONE);
    let held = ["shop_db", "shop_db_read"].map(|role| limits.roles.get(role).copied());
    assert_eq!((held, limits.pooled.get("shop_db"), limits.unserved.get("shop_db").copied(), limits.required), (roles.map(Some), Some(&pooled), shortage, required));
}

#[property_test]
fn the_required_number_serves_every_copy_and_one_less_does_not(
    #[strategy = vec((0_usize..30, 0_usize..30, 0_u32..4, 0_u32..5, any::<bool>()), 1..5)] apps: Vec<(usize, usize, u32, u32, bool)>,
    #[strategy = 0_u32..9] other_sessions: u32,
) {
    let names = (0..apps.len()).map(|index| role_names(&format!("app{index}_db"))).collect::<Vec<_>>();
    let demands = apps.iter().map(|&(replicas, surge, reserved_connections, poolers, direct_readers)| Demand { replicas, surge, reserved_connections, poolers, direct_readers });
    let databases = names.iter().zip(demands).map(|(names, demand)| DatabaseSpec { demand, ..database_spec(names) }).collect::<Vec<_>>();
    let spec = ServerSpec { other_sessions, ..server_spec(&databases) };
    let required = ConnectionLimits::divide(&spec, holding(100), ONE).required;
    let [enough, short] = [required, required - 1].map(|max_connections| ConnectionLimits::divide(&spec, holding(max_connections), ONE));
    prop_assert!(enough.unserved.is_empty() && enough.pooled.values().all(|&pool| pool > 0), "{enough:?}");
    prop_assert!(!short.unserved.is_empty() || short.pooled.values().any(|&pool| pool == 0), "{short:?} with {required} required");
    for (names, &(replicas, surge, ..)) in names.iter().zip(&apps) {
        for limits in [&enough, &short] {
            let is_served = names.runtime().into_iter().all(|login| !limits.unserved.contains_key(login));
            prop_assert_eq!(limits.copies.get(names.writer.as_str()).is_some_and(|&copies| copies >= (replicas + surge) as u64), is_served, "{:?} of {}", limits, names.writer);
        }
    }
}

#[property_test]
fn a_server_serves_as_many_copies_as_it_states(#[strategy = vec((0_usize..12, 0_usize..6, 0_u32..12), 1..4)] apps: Vec<(usize, usize, u32)>, #[strategy = 0_u32..150] beyond: u32) {
    let names = (0..apps.len()).map(|index| role_names(&format!("app{index}_db"))).collect::<Vec<_>>();
    let databases = names.iter().zip(&apps).map(|(names, &(replicas, surge, poolers))| DatabaseSpec { demand: Demand { replicas, surge, poolers, .. }, ..database_spec(names) }).collect::<Vec<_>>();
    let capacity = holding(ConnectionLimits::divide(&server_spec(&databases), holding(0), ONE).required + beyond);
    let limits = ConnectionLimits::divide(&server_spec(&databases), capacity, ONE);
    for (index, (names, &(replicas, surge, _))) in names.iter().zip(&apps).enumerate() {
        let copies = limits.copies.get(names.writer.as_str()).ok_or_else(|| TestCaseError::fail(format!("no copies of app {index} in {limits:?}")))?;
        let copies = usize::try_from(*copies)?;
        prop_assert!(copies >= replicas + surge, "{copies} copies of an app that has {replicas} and {surge} more in a release");
        let grown = databases
            .iter()
            .enumerate()
            .map(|(other, database)| DatabaseSpec { demand: Demand { replicas: if other == index { copies - surge } else { database.demand.replicas }, ..database.demand }, ..*database });
        let grown = grown.collect::<Vec<_>>();
        let limits = ConnectionLimits::divide(&server_spec(&grown), capacity, ONE);
        prop_assert!(limits.unserved.is_empty() && limits.pooled.values().all(|&pool| pool > 0), "{copies} copies of app {index} in {limits:?}");
    }
}

// --- [POOLERS]

#[test]
fn a_pooler_limits_the_writer_alone_where_readers_pass_it_by() {
    let (names, password) = (role_names("shop_db"), SecretString::from("drawn"));
    let demand = Demand { replicas: 3, surge: 3, direct_readers: true, .. };
    let login = |user, principal| IssuedLogin { user, principal, password: &password, database: "shop_db" };
    let clients = [Client { login: login("guest", "shop_db_write"), reader: Some(login("guest_read", "shop_db_read")), demand }];
    let databases = [DatabaseSpec { demand, ..database_spec(&names) }];
    let spec = ServerSpec { clients: &clients, ..server_spec(&databases) };
    let limits = ConnectionLimits::divide(&spec, holding(46), ONE);
    let poolers = limits.poolers(&BTreeMap::from([((), BTreeSet::from(["shop_db", "guest"]))]));
    let users = poolers.values().flat_map(|pooler| &pooler.users).map(|(user, limits)| (user.as_str(), limits.pool_size)).collect::<BTreeMap<_, _>>();
    let roles = ["shop_db", "guest", "shop_db_read", "guest_read"].map(|role| limits.roles.get(role).copied());
    assert_eq!((users, roles), (BTreeMap::from([("guest", 7), ("shop_db", 7)]), [Some(14), Some(14), Some(7), Some(7)]), "each pool beside a session for all six copies and one in reserve");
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
    let (own, few) = (Demand { replicas, surge, poolers: machines, .. }, Demand { replicas: 2, poolers: machines, .. });
    let databases = [(&names[0], own), (&names[1], few)].map(|(names, demand)| DatabaseSpec { demand, ..database_spec(names) });
    let login = |user, principal| IssuedLogin { user, principal, password: &password, database: "shop_db" };
    let clients = [Client { login: login("guest", "shop_db_write"), reader: Some(login("guest_read", "shop_db_read")), demand: own }];
    let issued = [login("shop_db_next", "shop_db")];
    let spec = ServerSpec { clients: &clients, issued: &issued, ..server_spec(&databases) };
    let max_connections = ConnectionLimits::divide(&spec, holding(0), ONE).required + beyond;
    let limits = ConnectionLimits::divide(&spec, holding(max_connections), ONE);
    let opened = limits.roles.values().map(|&connections| i64::from(connections)).sum::<i64>();
    prop_assert!(opened + i64::from(RESERVED) < i64::from(max_connections), "{:?} on a server that admits {max_connections}", limits.roles);

    let poolers = limits.poolers(&BTreeMap::from([("both", BTreeSet::from(["shop_db", "guest"])), ("blog", BTreeSet::from(["blog_db"])), ("none", BTreeSet::new())]));
    let [blog, both, none] = poolers.values().collect_array().ok_or_else(|| TestCaseError::fail(format!("a pooler without limits in {poolers:?}")))?;
    prop_assert!(none.users.is_empty(), "a machine without a program: {none:?}");
    prop_assert!(!blog.users.contains_key("shop_db"), "a machine without the app: {blog:?}");
    let copies = (replicas + surge) as u64;
    let occupied = places.iter().take(replicas + surge).map(|place| place % machines).unique().count() as u64;
    let left = u64::from(occupied < u64::from(machines));
    for (writer, reader) in [("shop_db", "shop_db_read"), ("guest", "guest_read")] {
        let limited = |login: &str| both.users.get(login).copied().ok_or_else(|| TestCaseError::fail(format!("no limits of {login} in {both:?}")));
        let admitted = |login: &str| limits.roles.get(login).and_then(|&connections| u64::try_from(connections).ok()).ok_or_else(|| TestCaseError::fail(format!("no connections of {login}")));
        let ([writing, reading], [write, read]) = ([limited(writer)?, limited(reader)?], [admitted(writer)?, admitted(reader)?]);
        prop_assert!(copies + (occupied + left) * writing.pool_size < write, "{writing:?} at {occupied} machines and one that copies left, for {copies} copies and a role that may open {write}");
        prop_assert!((occupied + left) * reading.connections < read, "{reading:?} at {occupied} machines for a role that may open {read}");
        prop_assert!(writing.pool_size > 0 && writing.connections >= copies + writing.pool_size, "{writing:?} where all {copies} copies stand on one machine");
        prop_assert!(writing.connections <= writing.clients && reading.connections <= reading.clients, "{writing:?} and {reading:?}");
    }
    prop_assert_eq!(both.users.get("shop_db_next"), both.users.get("shop_db"), "a login of a rotation without the limits of its principal");
}

// --- [DISK]

#[property_test]
fn temporary_files_of_all_sessions_fit_their_part_of_the_disk(
    #[strategy = vec((0_usize..4, prop_oneof![Just(0_u8), 1_u8..=100], any::<bool>()), 1..5)] apps: Vec<(usize, u8, bool)>,
    #[strategy = 1_u32..400] max_connections: u32,
    #[strategy = prop_oneof![Just(0), 0_u64..1 << 46, Just(u64::MAX)]] free: u64,
) {
    let part = |percent: u8| Fraction::try_from(f64::from(percent) / 100.0).ok();
    let names = (0..apps.len()).map(|index| role_names(&format!("app{index}_db"))).collect::<Vec<_>>();
    let databases = names.iter().zip(&apps).map(|(names, &(replicas, percent, is_structured))| DatabaseSpec {
        demand: Demand { replicas, .. },
        temp_files: part(percent),
        schema: is_structured.then_some(Desired::Unchanged),
        ..database_spec(names)
    });
    let databases = databases.collect::<Vec<_>>();
    let limits = ConnectionLimits::divide(&server_spec(&databases), Capacity { free_bytes: Some(free), ..holding(max_connections) }, ONE);
    let sessions = |names: &RoleNames| names.runtime().into_iter().filter_map(|role| u128::try_from(*limits.roles.get(role)?).ok()).sum::<u128>();
    let every = names.iter().map(sessions).sum::<u128>();
    for (names, &(_, percent, _)) in names.iter().zip(&apps) {
        let limit = limits.temp_files.get(names.writer.as_str()).copied().unwrap_or_default();
        let (percent, sharing) = if percent == 0 { (50, every) } else { (percent, sessions(names)) };
        let (kibibytes, budget) = (u128::try_from(limit)?, u128::from(free) * u128::from(percent) / 100);
        let taken = |each: u128| each * 1_024 * sharing;
        prop_assert!(taken(kibibytes) <= budget, "{sharing} sessions of {limit} kB each pass {percent}% of {free} bytes");
        prop_assert!(limit == LARGEST_TEMP_FILE_LIMIT || taken((2 * kibibytes).max(1)) >= budget, "{limit} kB each leaves over half of {percent}% of {free} bytes to nobody");
    }
}

#[test]
fn senders_and_owners_take_their_sessions_from_the_whole() {
    let names = role_names("shop_db");
    let databases = [DatabaseSpec { schema: Some(Desired::Unchanged), ..database_spec(&names) }];
    let logins = [LoginSpec { role: "sender", direct_connections: 2, pooled_clients: [("shop_db", 9)].into(), poolers: 2 }];
    let spec = ServerSpec { logins: &logins, other_sessions: 4, ..server_spec(&databases) };
    let limits = ConnectionLimits::divide(&spec, holding(100), ONE);
    let fixed = ["shop_db_owner", "sender"].map(|role| limits.roles.get(role).copied());
    assert_eq!(fixed, [Some(1), Some(4)], "one session of the owner, two of the sender and one for its transactions on each of two machines");
    assert_eq!(limits.roles.values().sum::<i32>(), 100 - 3 - 4 - 1, "all that the server admits beside its reserve, the other sessions and an administrator");
    let poolers = limits.poolers(&BTreeMap::from([("a", BTreeSet::from(["sender"])), ("b", BTreeSet::from(["sender", "shop_db"]))]));
    let of_sender = poolers.values().map(|pooler| pooler.users.get("sender").map(|user| (user.pool_size, user.connections))).collect::<Vec<_>>();
    assert_eq!(of_sender, [Some((1, 3)); 2], "one transaction at a time, and both sessions wherever they stand");
    assert!(poolers.values().all(|pooler| !pooler.users.contains_key("shop_db_owner")), "{poolers:?}");
    assert!(poolers.get("a").is_some_and(|pooler| !pooler.users.contains_key("shop_db")), "a machine without the app: {poolers:?}");
}
