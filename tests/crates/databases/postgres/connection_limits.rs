use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use proptest::prelude::{prop_assert, prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_postgres::databases::{Database, DatabaseRefusal, SchemaState};
use zirbana_postgres::pgbouncer::open_file_limit;
use zirbana_postgres::roles::{LoginSpec, Role, RoleState};
use zirbana_postgres::schema::definition::DeclaredSchema;
use zirbana_postgres::server::{Capacity, LiveState};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, ServerSpec};

use super::fixtures::{CAPACITY, FREE, requested, roles, server, spec};

// --- [VALUES] --------------------------------------------------------------------------

const LIMITS: &str = "max_client_conn = 985\n\n[users]\n\
                      blog_db = pool_size=1 max_user_connections=1 max_user_client_connections=327\n\
                      blog_db_read = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                      postgres = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                      shop_db = pool_size=1 max_user_connections=1 max_user_client_connections=654\n\
                      shop_db_read = pool_size=1 max_user_connections=1 max_user_client_connections=1\n";

fn role_limits(changes: &[DatabaseChange]) -> BTreeMap<&str, i32> {
    changes
        .iter()
        .filter_map(|change| match change {
            DatabaseChange::LimitConnections { role, connections } => Some((role.as_str(), *connections)),
            _ => None,
        })
        .collect()
}

// --- [CAPACITY] ------------------------------------------------------------------------

#[rstest]
#[case::one_byte_above_half(&[1], 11, Some(FREE), None, &[(Some(3), Some(1_048_576))])]
#[case::at_half(&[1], 11, Some(FREE - 1), None, &[(Some(3), Some(524_288))])]
#[case::above_postgresql_maximum(&[1], 11, Some(u64::MAX), None, &[(Some(3), Some(1_073_741_824))])]
#[case::full_disk(&[1], 11, Some(0), Some((3, 524_288)), &[(None, Some(0))])]
#[case::unobserved_disk_preserves_the_existing_limit(&[1], 11, None, Some((3, 524_288)), &[(None, None)])]
#[case::weighted_by_replicas(&[2, 0], 20, Some(FREE), None, &[(Some(6), Some(262_144)), (Some(2), Some(262_144))])]
#[case::enough_for_the_pool_and_four_direct_connections(&[4], 17, Some(FREE), None, &[(Some(6), Some(524_288))])]
#[case::already_bounded(&[1], 11, Some(FREE), Some((3, 1_048_576)), &[(None, None)])]
fn temporary_disk_limits_follow_the_connection_budget(
    #[case] replicas: &[usize],
    #[case] max_connections: u32,
    #[case] free: Option<u64>,
    #[case] previous: Option<(i32, i32)>,
    #[case] expected: &[(Option<i32>, Option<i32>)],
) -> Result<(), Box<dyn Error>> {
    let names = ["blog_db", "shop_db"].map(roles);
    let wanted = names.iter().zip(replicas).map(|(names, &replicas)| DatabaseSpec { replicas, ..requested(names) }).collect::<Vec<_>>();
    let active = |connection_limit| Role { state: RoleState::Active, connection_limit };
    let held_roles = wanted
        .iter()
        .flat_map(|database| [(database.name.to_owned(), active(previous.map(|(connections, _)| connections))), (database.roles.reader.clone(), active(i32::try_from(database.replicas + 2).ok()))]);
    let databases = wanted.iter().map(|database| {
        let held = Database {
            owner: database.name.to_owned(),
            schema: SchemaState::Unmanaged,
            is_marked: true,
            privileges_current: true,
            temp_file_limit: previous.map(|(_, limit)| limit),
            ..Database::default()
        };
        (database.name.to_owned(), held)
    });
    let observed = LiveState { free_bytes: free, roles: held_roles.collect(), databases: databases.collect(), ..server(Capacity { max_connections, ..CAPACITY }) };
    let got = spec(&wanted).plan(&observed, None, NonZero::<usize>::MIN).map_err(|refusals| refusals.first().clone())?;
    let limits = wanted.iter().zip(expected).filter_map(|(database, &(connections, _))| Some(DatabaseChange::LimitConnections { role: database.name.to_owned(), connections: connections? }));
    let bounds = wanted.iter().zip(expected).filter_map(|(database, &(_, limit))| {
        Some(DatabaseChange::SetTempFileLimit { database: database.name.to_owned(), roles: vec![database.roles.writer.clone(), database.roles.reader.clone()], kibibytes: limit? })
    });
    assert_eq!(got.changes, limits.chain(bounds).collect::<Vec<_>>(), "{replicas:?} replicas, {max_connections} server connections, {free:?} bytes free, existing limits {previous:?}");
    Ok(())
}

#[rstest]
#[case::direct_sessions_use_the_remainder(&[4], 16, 4)]
#[case::administration_and_readers_fill_the_server(&[6], 11, 0)]
#[case::independent_databases_each_report_the_shortfall(&[3, 3], 11, 0)]
fn a_database_with_no_pooled_session_reports_its_own_capacity_refusal(#[case] replicas: &[usize], #[case] max_connections: u32, #[case] available: i32) {
    let names = ["shop_db", "blog_db"].map(roles);
    let wanted = names.iter().zip(replicas).map(|(names, &replicas)| DatabaseSpec { replicas, ..requested(names) }).collect::<Vec<_>>();
    let expected = wanted.iter().map(|database| DatabaseRefusal::Connections { database: database.name.to_owned(), available });
    let observed = server(Capacity { max_connections, ..CAPACITY });
    assert_matches!(spec(&wanted).plan(&observed, None, NonZero::<usize>::MIN), Err(refusals) if refusals.iter().cloned().eq(expected));
}

proptest! {
    #[test]
    fn postgres_reserves_direct_and_pooled_connections_under_the_server_ceiling(
        shares in proptest::collection::vec((0_u8..4, proptest::bool::ANY, proptest::bool::ANY), 1..5),
        (max_connections, superuser_reserved_connections, reserved_connections) in (85_u32..400, 0_u32..6, 0_u32..4),
        concurrent in 1_usize..9,
    ) {
        let names = (0..shares.len()).map(|index| roles(&format!("app{index}_db"))).collect::<Vec<_>>();
        let files = BTreeMap::new();
        let databases = names.iter().zip(&shares).map(|(names, &(replicas, _, structured))| DatabaseSpec {
            replicas: usize::from(replicas),
            schema: structured.then_some(DeclaredSchema { files: &files, allowed_hazards: const { &BTreeSet::new() } }),
            ..requested(names)
        }).collect::<Vec<_>>();
        let relays = names.iter().zip(&shares).filter(|(_, (_, relayed, _))| *relayed).flat_map(|(names, _)| {
            names.additional.iter().map(|role| LoginSpec { role, direct_connections: 3, pooled_clients: [(names.writer.as_str(), 1)].into() })
        }).collect::<Vec<_>>();
        let wanted = ServerSpec { databases: &databases, logins: &relays, recorded: &BTreeMap::new() };
        let capacity = Capacity { max_connections, superuser_reserved_connections, reserved_connections, ..CAPACITY };
        let planned = wanted.plan(&server(capacity), None, NonZero::new(concurrent).ok_or_else(|| io::Error::other("zero concurrency"))?).map_err(|refusals| refusals.first().clone())?;
        let limits = role_limits(&planned.changes);
        let file = planned.pooler_limits.ok_or_else(|| io::Error::other("new PgBouncer configuration"))?;
        let text = str::from_utf8(&file)?;
        let (_, users) = text.split_once("\n\n[users]\n").ok_or_else(|| io::Error::other("PgBouncer user settings"))?;
        let pooled = users.lines().map(|row| {
            let (role, settings) = row.split_once(" = ").ok_or_else(|| io::Error::other("PgBouncer user row"))?;
            let limit = settings.split_ascii_whitespace().find_map(|value| value.strip_prefix("max_user_connections=")).ok_or_else(|| io::Error::other("explicit PgBouncer server cap"))?;
            Ok((role, limit.parse::<i32>().map_err(io::Error::other)?))
        }).collect::<io::Result<BTreeMap<_, _>>>()?;

        let admin_clients = i64::try_from(concurrent.min(shares.len()))?;
        let expected = names.iter().zip(&shares).flat_map(|(names, &(replicas, relayed, structured))| {
            let direct = i32::from(replicas) + 1;
            [(names.writer.clone(), direct), (names.reader.clone(), direct)].into_iter()
                .chain(relayed.then(|| (format!("{}_relay", names.writer), 3)))
                .chain(structured.then(|| (names.owner.clone(), 1)))
        }).collect::<BTreeMap<_, _>>();
        let actual = pooled.iter().filter_map(|(&role, &pool)| limits.get(role).map(|total| (role.to_owned(), total - pool))).collect::<BTreeMap<_, _>>();
        prop_assert_eq!(pooled.get("postgres"), Some(&1));
        prop_assert_eq!(limits.len(), actual.len());
        prop_assert_eq!(pooled.len(), expected.len() + 1);
        prop_assert_eq!(actual, expected, "shares {:?}, capacity {:?}", shares, capacity);
        let admitted = limits.values().copied().map(i64::from).sum::<i64>() + 1 + admin_clients;
        let ceiling = i64::from(max_connections - superuser_reserved_connections - reserved_connections);
        prop_assert!((ceiling - i64::try_from(shares.len())? + 1..=ceiling).contains(&admitted), "{admitted} sessions over {capacity:?}, for {shares:?}");
    }
}

#[test]
fn a_database_takes_its_stated_reserve_and_share_of_the_disk() -> Result<(), Box<dyn Error>> {
    let [shop, blog] = ["shop_db", "blog_db"].map(roles);
    let wanted = [DatabaseSpec { reserved_connections: 5, temp_file_percent: NonZero::new(10), ..requested(&shop) }, requested(&blog)];
    let planned = spec(&wanted).plan(&server(Capacity { max_connections: 40, ..CAPACITY }), None, NonZero::<usize>::MIN).map_err(|refusals| refusals.first().clone())?;
    let connections = role_limits(&planned.changes);
    let bounds = planned.changes.iter().filter_map(|change| match change {
        DatabaseChange::SetTempFileLimit { database, kibibytes, .. } => Some((database.as_str(), *kibibytes)),
        _ => None,
    });
    assert_eq!((connections.get("shop_db_read"), connections.get("blog_db_read")), (Some(&7), Some(&3)), "one pooled session, one for each replica and the reserve");
    assert_eq!(connections.get("shop_db").zip(connections.get("blog_db")).map(|(larger, smaller)| larger - smaller), Some(4));
    assert_eq!(bounds.collect::<BTreeMap<_, _>>(), [("shop_db", 32_768), ("blog_db", 131_072)].into());
    Ok(())
}

// --- [PGBOUNCER] -----------------------------------------------------------------------

#[rstest]
#[case::absent(None, Some(LIMITS))]
#[case::fully_loaded(Some(LIMITS.to_owned()), None)]
#[case::right_client_ceiling_but_wrong_role_limit(
    Some(LIMITS.replace("shop_db = pool_size=1 max_user_connections=1", "shop_db = pool_size=1 max_user_connections=2")), Some(LIMITS)
)]
fn pg_bouncer_configuration_changes_when_a_single_role_limit_differs(#[case] previous: Option<String>, #[case] expected: Option<&str>) -> Result<(), Box<dyn Error>> {
    let [shop, blog] = ["shop_db", "blog_db"].map(roles);
    let wanted = [requested(&shop), DatabaseSpec { replicas: 0, ..requested(&blog) }];
    let observed = server(Capacity { max_connections: 16, ..CAPACITY });
    let planned = spec(&wanted).plan(&observed, previous.as_deref().map(str::as_bytes), NonZero::<usize>::MIN).map_err(|refusals| refusals.first().clone())?;
    assert_eq!(planned.pooler_limits.as_deref(), expected.map(str::as_bytes), "previous include file {previous:?}");
    Ok(())
}

#[test]
fn login_admission_shares_the_remaining_descriptors_across_unequal_demands() -> Result<(), Box<dyn Error>> {
    let [studio, shop] = ["studio_db", "shop_db"].map(roles);
    let wanted = [requested(&studio), requested(&shop)];
    let login = |role, direct_connections, clients: &[(&'static str, u64)]| LoginSpec { role, direct_connections, pooled_clients: clients.iter().copied().collect() };
    let relays = [login("studio_db_relay", 3, &[("studio_db", 1)]), login("shop_db_relay", 3, &[("shop_db", 1)])];
    let observed = server(Capacity { max_connections: 80, open_files: Some(31), ..CAPACITY });
    let plan =
        |logins: &[LoginSpec<'_>]| ServerSpec { databases: &wanted, logins, recorded: &BTreeMap::new() }.plan(&observed, None, NonZero::<usize>::MIN).map_err(|refusals| refusals.first().clone());
    let independent = plan(&[relays.as_slice(), &[login("studio_publish", 1, &[("studio_db", 4)]), login("shop_upload", 1, &[("shop_db", 8)])]].concat())?;
    let expected = "max_client_conn = 12\n\n[users]\n\
                    postgres = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    shop_db = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    shop_db_read = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    shop_db_relay = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    shop_upload = pool_size=1 max_user_connections=1 max_user_client_connections=3\n\
                    studio_db = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    studio_db_read = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    studio_db_relay = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    studio_publish = pool_size=1 max_user_connections=1 max_user_client_connections=2\n";
    assert_eq!(independent.pooler_limits.as_deref(), Some(expected.as_bytes()), "21 descriptors after overhead, nine server connections and three waiting clients");
    assert_eq!(
        role_limits(&independent.changes),
        [("shop_db", 3), ("shop_db_relay", 4), ("shop_db_read", 3), ("shop_upload", 2), ("studio_db", 3), ("studio_db_relay", 4), ("studio_db_read", 3), ("studio_publish", 2),].into()
    );

    let shared = plan(&[relays.as_slice(), &[login("media_publish", 1, &[("studio_db", 8), ("shop_db", 8)])]].concat())?;
    let file = str::from_utf8(shared.pooler_limits.as_deref().ok_or("missing shared pooler limits")?)?;
    assert_eq!(
        file.lines().filter(|line| line.starts_with("media_publish = ")).collect::<Vec<_>>(),
        ["media_publish = pool_size=1 max_user_connections=2 max_user_client_connections=5"],
        "the login serves two databases and can use the three remaining client sockets"
    );
    let limits = role_limits(&shared.changes);
    assert_eq!(limits.get("media_publish"), Some(&3), "two pooled server connections and one direct session share a PostgreSQL role");
    assert_eq!(limits.len(), 7, "four app roles, two relay roles, and the shared login");
    Ok(())
}

#[rstest]
#[case::soft_limit("31", "4096", Ok(31))]
#[case::unlimited_soft_limit("unlimited", "unlimited", Ok(u64::MAX))]
#[case::fits_one_client_and_server("12", "4096", Ok(12))]
#[case::only_one_socket_left("11", "4096", Err("PgBouncer's open-file limit of 11 leaves no room for a client and server connection"))]
fn pooler_uses_the_running_process_soft_descriptor_limit(#[case] soft: &str, #[case] hard: &str, #[case] expected: Result<u64, &str>) {
    let limits = format!(
        "Limit                     Soft Limit           Hard Limit           Units\n\
                          Max processes             8192                 8192                 processes\n\
                          Max open files            {soft:<21}{hard:<21}files\n"
    );
    let found = open_file_limit(limits.as_bytes());
    assert_eq!(found.as_ref().copied().map_err(ToString::to_string), expected.map_err(str::to_owned));
    assert!(found.err().is_none_or(|failed| failed.kind() == io::ErrorKind::InvalidData));
}
