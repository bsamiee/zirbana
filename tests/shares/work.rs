use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::SignedDuration;
use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_document::{Id, Name, Owner, Refusal};
use zirbana_shares::Wanted;
use zirbana_shares::postgres::{Capacity, Database, DatabaseStructure, Home, Login, Observed, Role, Row, Server, Step, Work, planned, worked};

// --- [CONSTANTS] -----------------------------------------------------------------------

const TEMP: i32 = 524_288;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn transcoded<const S: usize>(hours: i64, senders: [&str; S]) -> Row {
    Row { name: "transcoded".to_owned(), stream: false, home: Home::Here { retention: SignedDuration::from_hours(hours), senders: senders.map(str::to_owned).into() } }
}

fn rows() -> [Row; 3] {
    [
        Row { name: "api_events".to_owned(), stream: true, home: Home::There { receiver: "api".to_owned() } },
        transcoded(24, ["media_transcoded"]),
        Row { name: "uploads".to_owned(), stream: false, home: Home::There { receiver: "media".to_owned() } },
    ]
}

fn plan(shares: BTreeMap<String, Observed>) -> Result<Result<Vec<Step>, NEVec<Refusal>>, Refusal> {
    const FREE: u64 = 12_884_901_889;
    const CAPACITY: Capacity = Capacity { max_connections: 18, superuser_reserved_connections: 2, reserved_connections: 1, nofile: 1_000 };
    let (owner, extensions, work) = (Owner::App { app: Id::try_from(Name::try_new("api")?)?, key: "db".parse()? }, BTreeSet::new(), rows());
    let sender_replicas = BTreeMap::from([("media_transcoded".to_owned(), 1)]);
    let wanted =
        [Wanted { owner: &owner, spelling: "api_db", extensions: &extensions, settings: &BTreeMap::new(), folder: None, replicas: 1, work: &work, sender_replicas: &sender_replicas, bucket: None }];
    let steps = planned(&wanted, &Server { free: FREE, capacity: CAPACITY, extension_changes: BTreeMap::new(), shares }, None, NonZero::<usize>::MIN);
    Ok(steps.map(|planned_steps| planned_steps.steps))
}

// --- [WORK]

#[test]
fn a_fresh_database_naming_queues_takes_its_mover_its_schema_its_rows_and_its_grants() -> Result<(), Refusal> {
    let database = || "api_db".to_owned();
    let roles = [("api_db", 4), ("api_db_mover", 4), ("api_db_read", 3), ("media_transcoded", 2)];
    let mut want = roles.into_iter().flat_map(|(role, connections)| [Step::CreateRole { role: role.to_owned() }, Step::Limit { role: role.to_owned(), connections }]).collect::<Vec<_>>();
    want.extend([
        Step::CreateDatabase { name: database(), owner: database() },
        Step::Grant { database: database(), structured: false },
        Step::Bound { database: database(), temp: TEMP },
        Step::Install { database: database(), mover: "api_db_mover".to_owned() },
    ]);
    want.extend(rows().map(|row| Step::Queue { database: database(), row }));
    want.extend([Step::Use { database: database(), role: database() }, Step::Send { database: database(), role: "media_transcoded".to_owned() }]);
    assert_eq!(plan(BTreeMap::new())?, Ok(want), "the writer, mover, reader and sender have separate limits before the database, schema and grants");
    Ok(())
}

#[rstest]
#[case::nothing(|_: &mut Work| {}, vec![])]
#[case::row_deleted(
    |work: &mut Work| work.rows.retain(|row| row.name != "uploads"),
    vec![Step::Queue { database: "api_db".to_owned(), row: Row { name: "uploads".to_owned(), stream: false, home: Home::There { receiver: "media".to_owned() } } }]
)]
#[case::retention_edited(
    |work: &mut Work| {
        work.rows.retain(|row| row.name != "transcoded");
        work.rows.insert(transcoded(48, ["media_transcoded"]));
    },
    vec![Step::Queue { database: "api_db".to_owned(), row: transcoded(24, ["media_transcoded"]) }]
)]
#[case::row_admitting_no_sender(
    |work: &mut Work| {
        work.rows.retain(|row| row.name != "transcoded");
        work.rows.insert(transcoded(24, []));
    },
    vec![Step::Queue { database: "api_db".to_owned(), row: transcoded(24, ["media_transcoded"]) }]
)]
#[case::schema_behind_the_workers_version(|work: &mut Work| work.current = false, vec![Step::Install { database: "api_db".to_owned(), mover: "api_db_mover".to_owned() }])]
#[case::use_revoked(|work: &mut Work| work.used = false, vec![Step::Use { database: "api_db".to_owned(), role: "api_db".to_owned() }])]
#[case::sender_revoked(|work: &mut Work| work.senders.clear(), vec![Step::Send { database: "api_db".to_owned(), role: "media_transcoded".to_owned() }])]
fn a_piece_of_the_work_schema_left_out_takes_its_step_alone(#[case] edit: fn(&mut Work), #[case] want: Vec<Step>) -> Result<(), Refusal> {
    let mut work = Work { current: true, rows: rows().into(), used: true, senders: BTreeSet::from(["media_transcoded".to_owned()]) };
    edit(&mut work);
    let context = format!("over {work:?}");
    let passed = |connections: Option<i32>| Role { login: Login::Passed, connections };
    let roles = BTreeMap::from([("api_db".to_owned(), passed(Some(4))), ("api_db_mover".to_owned(), passed(Some(4))), ("api_db_read".to_owned(), passed(Some(3)))]);
    let database = Database { owner: "api_db".to_owned(), claimed: true, granted: true, structure: DatabaseStructure::Existing, temp: Some(TEMP), work: Some(work), ..Database::default() };
    let shares = BTreeMap::from([
        ("api_db".to_owned(), Observed { roles, database: Some(database) }),
        ("media_transcoded".to_owned(), Observed { roles: BTreeMap::from([("media_transcoded".to_owned(), passed(Some(2)))]), database: None }),
    ]);
    assert_eq!(plan(shares)?, Ok(want), "{context}");
    Ok(())
}

#[test]
fn work_is_spelled_as_its_database_holds_it() -> Result<(), Refusal> {
    let sender = Owner::App { app: Id::try_from(Name::try_new("shop")?)?, key: "uploadQueue".parse()? };
    let home = zirbana_plan::Home::Here { retention: "7d".parse()?, senders: BTreeMap::from([(sender, 2)]) };
    let queue = zirbana_plan::Work { name: Owner::App { app: Id::try_from(Name::try_new("portfolio")?)?, key: "uploadQueue".parse()? }, home };
    let stream = zirbana_plan::Work { name: Owner::Backend { name: Name::try_new("events")? }, home: zirbana_plan::Home::There(Id::try_from(Name::try_new("media")?)?) };
    let want = vec![
        Row { name: "portfolio_uploadqueue".to_owned(), stream: false, home: Home::Here { retention: SignedDuration::from_hours(168), senders: BTreeSet::from(["shop_uploadqueue".to_owned()]) } },
        Row { name: "events".to_owned(), stream: true, home: Home::There { receiver: "media".to_owned() } },
    ];
    let replicas = BTreeMap::from([("shop_uploadqueue".to_owned(), 2)]);
    assert_eq!(worked(&BTreeSet::from([queue]), &BTreeSet::from([stream])), (want, replicas), "a queue of `portfolio.uploadQueue` admitting `shop.uploadQueue`, and a stream of `events`");
    Ok(())
}
