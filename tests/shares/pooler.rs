use core::assert_matches;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use core::error::Error;
use std::io;

use jiff::SignedDuration;
use proptest::prelude::{prop_assert, prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::identity::Kind;
use zirbana_shares::error::ShareFailure;
use zirbana_shares::postgres::structure::Declaration;
use zirbana_shares::postgres::{Capacity, Change, Database, DatabaseStructure, Desired, Home, Login, Observed, Plan, Role, Row, plan, pooler_nofile};

use super::postgres::{CAPACITY, FREE, owner, requested, server};

const LIMITS: &str = "max_client_conn = 985\n\n[users]\n\
                      blog_db = pool_size=1 max_user_connections=1 max_user_client_connections=327\n\
                      blog_db_read = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                      postgres = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                      shop_db = pool_size=1 max_user_connections=1 max_user_client_connections=654\n\
                      shop_db_read = pool_size=1 max_user_connections=1 max_user_client_connections=1\n";

fn role_limits(steps: &[Change]) -> BTreeMap<&str, i32> {
    steps
        .iter()
        .filter_map(|step| match step {
            Change::Limit { role, connections } => Some((role.as_str(), *connections)),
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
    let [blog, shop] = [owner("blog")?, owner("shop")?];
    let wanted = [(&blog, "blog_db"), (&shop, "shop_db")].into_iter().zip(replicas).map(|((owner, spelling), &replicas)| Desired { replicas, ..requested(owner, spelling) }).collect::<Vec<_>>();
    let shares = wanted
        .iter()
        .map(|entry| {
            let database =
                Database { owner: entry.spelling.to_owned(), claimed: true, granted: true, structure: DatabaseStructure::Existing, temp: previous.map(|(_, temp)| temp), ..Database::default() };
            let observed = Observed {
                roles: [
                    (entry.spelling.to_owned(), Role { login: Login::Passed, connections: previous.map(|(connections, _)| connections) }),
                    (format!("{}_read", entry.spelling), Role { login: Login::Passed, connections: i32::try_from(entry.replicas + 2).ok() }),
                ]
                .into(),
                database: Some(database),
            };
            (entry.spelling.to_owned(), observed)
        })
        .collect();
    let observed = zirbana_shares::postgres::Server { free, shares, ..server(Capacity { max_connections, ..CAPACITY }) };
    let got = plan(&wanted, &observed, None, NonZero::<usize>::MIN, &Subject::Local).map_err(ShareFailure::Refused)?;
    let limits = wanted.iter().zip(expected).filter_map(|(entry, &(connections, _))| Some(Change::Limit { role: entry.spelling.to_owned(), connections: connections? }));
    let bounds = wanted.iter().zip(expected).filter_map(|(entry, &(_, temp))| Some(Change::Bound { database: entry.spelling.to_owned(), temp: temp? }));
    assert_eq!(got.steps, limits.chain(bounds).collect::<Vec<_>>(), "{replicas:?} replicas, {max_connections} server connections, {free:?} bytes free, existing limits {previous:?}");
    Ok(())
}

#[rstest]
#[case::direct_sessions_use_the_remainder(&[4], 16, 4)]
#[case::administration_and_readers_fill_the_server(&[6], 11, 0)]
#[case::independent_shares_each_report_the_shortfall(&[3, 3], 11, 0)]
fn a_share_with_no_pooled_session_reports_its_own_capacity_refusal(#[case] replicas: &[usize], #[case] max_connections: u32, #[case] rest: i32) -> Result<(), Refusal> {
    let [shop, blog] = [owner("shop")?, owner("blog")?];
    let wanted = [(&shop, "shop_db"), (&blog, "blog_db")].into_iter().zip(replicas).map(|((owner, spelling), &replicas)| Desired { replicas, ..requested(owner, spelling) }).collect::<Vec<_>>();
    let instance = Subject::Thing { kind: Kind::Instance, name: "reporting".parse()? };
    let expected =
        wanted.iter().map(|entry| Refusal::Unhonored { subject: Subject::Owner(entry.owner.clone()).into(), field: Field::Replicas, by: By::Capacity(rest), within: instance.clone().into() });
    let observed = server(Capacity { max_connections, ..CAPACITY });
    assert_matches!(plan(&wanted, &observed, None, NonZero::<usize>::MIN, &instance), Err(refusals) if refusals.iter().cloned().eq(expected));
    Ok(())
}

proptest! {
    #[test]
    fn postgres_reserves_direct_and_pooled_connections_under_the_server_ceiling(
        shares in proptest::collection::vec((0_usize..4, proptest::bool::ANY, proptest::bool::ANY), 1..5),
        (max_connections, superuser_reserved_connections, reserved_connections) in (85_u32..400, 0_u32..6, 0_u32..4),
        concurrent in 1_usize..9,
    ) {
        let names = (0..shares.len()).map(|index| format!("app{index}")).collect::<Vec<_>>();
        let owners = names.iter().map(|name| owner(name)).collect::<Result<Vec<_>, _>>()?;
        let spellings = names.iter().map(|name| format!("{name}_db")).collect::<Vec<_>>();
        let work = [Row { name: "jobs".to_owned(), stream: false, home: Home::There { receiver: "worker".to_owned() } }];
        let files = BTreeMap::new();
        let wanted = owners.iter().zip(&spellings).zip(&shares).map(|((owner, spelling), &(replicas, worker, structured))| Desired {
            replicas,
            work: worker.then_some(work.as_slice()).unwrap_or_default(),
            folder: structured.then_some(Declaration { files: &files, allow: &[] }),
            ..requested(owner, spelling)
        }).collect::<Vec<_>>();
        let capacity = Capacity { max_connections, superuser_reserved_connections, reserved_connections, ..CAPACITY };
        let planned = plan(&wanted, &server(capacity), None, NonZero::new(concurrent).expect("positive concurrency"), &Subject::Local).map_err(ShareFailure::Refused)?;
        let limits = role_limits(&planned.steps);
        let file = planned.limits.expect("new PgBouncer configuration");
        let text = str::from_utf8(&file)?;
        let (_, users) = text.split_once("\n\n[users]\n").expect("PgBouncer user settings");
        let pooled = users.lines().map(|row| {
            let (role, settings) = row.split_once(" = ").expect("PgBouncer user row");
            let limit = settings.split_ascii_whitespace().find_map(|value| value.strip_prefix("max_user_connections=")).expect("explicit PgBouncer server cap");
            Ok((role, limit.parse::<i32>()?))
        }).collect::<Result<BTreeMap<_, _>, core::num::ParseIntError>>()?;

        let mut expected = vec![("postgres".to_owned(), i32::try_from(concurrent.min(shares.len()))?)];
        expected.extend(spellings.iter().zip(&shares).flat_map(|(spelling, &(replicas, worker, structured))| {
            let direct = i32::try_from(replicas).expect("generated replica range") + 1;
            [(spelling.clone(), direct), (format!("{spelling}_read"), direct)].into_iter()
                .chain(worker.then(|| (format!("{spelling}_mover"), 3)))
                .chain(structured.then(|| (format!("{spelling}_owner"), 1)))
        }));
        let actual = pooled.iter().filter_map(|(&role, &pool)| limits.get(role).map(|total| (role.to_owned(), total - pool))).collect::<BTreeMap<_, _>>();
        let admin = pooled.get("postgres").copied().expect("PgBouncer administration role");
        prop_assert_eq!(admin, 1);
        prop_assert_eq!(limits.len(), actual.len());
        prop_assert_eq!(actual, expected.iter().skip(1).cloned().collect::<BTreeMap<_, _>>(), "shares {:?}, capacity {:?}", shares, capacity);
        prop_assert_eq!(pooled.len(), expected.len());
        let admitted = limits.values().copied().map(i64::from).sum::<i64>() + i64::from(admin) + i64::from(expected[0].1);
        let ceiling = i64::from(max_connections - superuser_reserved_connections - reserved_connections);
        prop_assert!((ceiling - i64::try_from(shares.len())? + 1..=ceiling).contains(&admitted), "{admitted} sessions over {capacity:?}, for {shares:?}");
    }
}

// --- [PGBOUNCER] -----------------------------------------------------------------------

#[rstest]
#[case::absent(None, Some(LIMITS))]
#[case::fully_loaded(Some(LIMITS.to_owned()), None)]
#[case::right_client_ceiling_but_wrong_role_limit(
    Some(LIMITS.replace("shop_db = pool_size=1 max_user_connections=1", "shop_db = pool_size=1 max_user_connections=2")), Some(LIMITS)
)]
fn pg_bouncer_configuration_changes_when_a_single_role_limit_differs(#[case] previous: Option<String>, #[case] expected: Option<&str>) -> Result<(), Box<dyn Error>> {
    let [shop, blog] = [owner("shop")?, owner("blog")?];
    let wanted = [requested(&shop, "shop_db"), Desired { replicas: 0, ..requested(&blog, "blog_db") }];
    let observed = server(Capacity { max_connections: 16, ..CAPACITY });
    let Plan { limits, .. } = plan(&wanted, &observed, previous.as_deref().map(str::as_bytes), NonZero::<usize>::MIN, &Subject::Local).map_err(ShareFailure::Refused)?;
    assert_eq!(limits.as_deref(), expected.map(str::as_bytes), "previous include file {previous:?}");
    Ok(())
}

#[test]
fn sender_admission_shares_the_remaining_descriptors_across_unequal_demands() -> Result<(), Box<dyn Error>> {
    let [studio, shop] = [owner("studio")?, owner("shop")?];
    let [studio_work, shop_work] = ["studio_publish", "shop_upload"]
        .map(|sender| [Row { name: "jobs".to_owned(), stream: false, home: Home::Here { retention: SignedDuration::from_hours(24), senders: BTreeSet::from([sender.to_owned()]) } }]);
    let [studio_senders, shop_senders] = [BTreeMap::from([("studio_publish".to_owned(), 1)]), BTreeMap::from([("shop_upload".to_owned(), 2)])];
    let wanted = [
        Desired { work: &studio_work, sender_replicas: &studio_senders, ..requested(&studio, "studio_db") },
        Desired { work: &shop_work, sender_replicas: &shop_senders, ..requested(&shop, "shop_db") },
    ];
    let observed = server(Capacity { max_connections: 80, nofile: 31, ..CAPACITY });
    let Plan { steps, limits } = plan(&wanted, &observed, None, NonZero::<usize>::MIN, &Subject::Local).map_err(ShareFailure::Refused)?;
    let expected = "max_client_conn = 12\n\n[users]\n\
                    postgres = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    shop_db = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    shop_db_mover = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    shop_db_read = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    shop_upload = pool_size=1 max_user_connections=1 max_user_client_connections=3\n\
                    studio_db = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    studio_db_mover = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    studio_db_read = pool_size=1 max_user_connections=1 max_user_client_connections=1\n\
                    studio_publish = pool_size=1 max_user_connections=1 max_user_client_connections=2\n";
    assert_eq!(limits.as_deref(), Some(expected.as_bytes()), "21 descriptors after overhead, nine server connections and three waiting clients");
    assert_eq!(
        role_limits(&steps),
        [("shop_db", 3), ("shop_db_mover", 4), ("shop_db_read", 3), ("shop_upload", 2), ("studio_db", 3), ("studio_db_mover", 4), ("studio_db_read", 3), ("studio_publish", 2),].into()
    );

    let shared_work = [Row { name: "jobs".to_owned(), stream: false, home: Home::Here { retention: SignedDuration::from_hours(24), senders: ["media_publish".to_owned()].into() } }];
    let shared_sender = BTreeMap::from([("media_publish".to_owned(), 2)]);
    let wanted = wanted.map(|share| Desired { work: &shared_work, sender_replicas: &shared_sender, ..share });
    let Plan { steps, limits } = plan(&wanted, &observed, None, NonZero::<usize>::MIN, &Subject::Local).map_err(ShareFailure::Refused)?;
    let file = String::from_utf8(limits.expect("a new pooler include file"))?;
    assert_eq!(
        file.lines().filter(|line| line.starts_with("media_publish = ")).collect::<Vec<_>>(),
        ["media_publish = pool_size=1 max_user_connections=2 max_user_client_connections=5"],
        "the sender serves two databases and can use the three remaining client sockets"
    );
    let limits = role_limits(&steps);
    assert_eq!(limits.get("media_publish"), Some(&3), "two pooled server connections and one direct session share a PostgreSQL role");
    assert_eq!(limits.len(), 7, "four app roles, two mover roles, and the shared sender");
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
    let found = pooler_nofile(limits.as_bytes());
    assert_eq!(found.as_ref().copied().map_err(ToString::to_string), expected.map_err(str::to_owned));
    assert!(found.err().is_none_or(|failed| failed.kind() == io::ErrorKind::InvalidData));
}
