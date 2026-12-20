use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use core::error::Error;

use jiff::SignedDuration;
use rstest::rstest;
use zirbana_deployment::shares::worked;
use zirbana_document::error::{Refusal, Subject};
use zirbana_document::identity::{Id, Owner};
use zirbana_document::names::Name;
use zirbana_plan::services;
use zirbana_shares::error::ShareFailure;
use zirbana_shares::postgres::{Capacity, Change, Database, DatabaseStructure, Desired, Home, Login, Observed, Role, Row, Server, Work, plan};

use super::postgres::{CAPACITY, owner, requested, server};

const DATABASE: &str = "api_db";
const MOVER: &str = "api_db_mover";
const SENDER: &str = "media_transcodejobs";

fn home(retention: i64, senders: impl IntoIterator<Item = &'static str>) -> Home {
    Home::Here { retention: SignedDuration::from_hours(retention), senders: senders.into_iter().map(str::to_owned).collect() }
}

fn rows() -> [Row; 3] {
    [
        Row { name: "transcoded".to_owned(), stream: false, home: home(24, [SENDER]) },
        Row { name: "uploads".to_owned(), stream: false, home: Home::There { receiver: "media".to_owned() } },
        Row { name: "api_events".to_owned(), stream: true, home: Home::There { receiver: "api".to_owned() } },
    ]
}

fn database_work(wanted: [Row; 3]) -> Vec<Change> {
    [Change::Install { database: DATABASE.to_owned(), mover: MOVER.to_owned() }]
        .into_iter()
        .chain(wanted.map(|row| Change::Queue { database: DATABASE.to_owned(), row }))
        .chain([Change::Use { database: DATABASE.to_owned(), role: DATABASE.to_owned() }, Change::Send { database: DATABASE.to_owned(), role: SENDER.to_owned() }])
        .collect()
}

fn declaration() -> Result<(Vec<Row>, BTreeMap<String, usize>), Refusal> {
    let [transcoded, uploads] = ["transcoded", "uploads"].map(Name::try_new);
    let queues = [
        services::Work {
            name: Owner::Backend { name: transcoded? },
            home: services::Home::Here { retention: "1d".parse()?, senders: BTreeMap::from([(Owner::App { app: Id::parse_name("media")?, key: "transcodeJobs".parse()? }, 2)]) },
        },
        services::Work { name: Owner::Backend { name: uploads? }, home: services::Home::There(Id::parse_name("media")?) },
    ];
    let streams = [services::Work { name: Owner::App { app: Id::parse_name("api")?, key: "events".parse()? }, home: services::Home::There(Id::parse_name("api")?) }];
    Ok(worked(&queues.into(), &streams.into()))
}

#[test]
fn a_fresh_database_installs_the_declared_queues_and_streams_before_granting_use() -> Result<(), Box<dyn Error>> {
    let owner = owner("api")?;
    let (work, sender_replicas) = declaration()?;
    assert_eq!(sender_replicas, [(SENDER.to_owned(), 2)].into(), "the sender's process demand travels with its database role");
    let wanted = Desired { work: &work, sender_replicas: &sender_replicas, ..requested(&owner, DATABASE) };
    let observed = server(Capacity { max_connections: 18, ..CAPACITY });
    let got = plan(&[wanted], &observed, None, NonZero::<usize>::MIN, &Subject::Local).map_err(ShareFailure::Refused)?;
    let roles = [(DATABASE, 4), (MOVER, 4), ("api_db_read", 3), (SENDER, 2)]
        .into_iter()
        .flat_map(|(role, connections)| [Change::CreateRole { role: role.to_owned() }, Change::Limit { role: role.to_owned(), connections }]);
    let database = [
        Change::CreateDatabase { name: DATABASE.to_owned(), owner: DATABASE.to_owned() },
        Change::Grant { database: DATABASE.to_owned(), structured: false },
        Change::Bound { database: DATABASE.to_owned(), temp: 524_288 },
    ];
    assert_eq!(got.steps, roles.chain(database).chain(database_work(rows())).collect::<Vec<_>>());
    Ok(())
}

#[rstest]
#[case::intact(Some, vec![])]
#[case::schema_removed(|_| None, database_work(rows()))]
#[case::row_removed(|work: Work| Some(Work { rows: work.rows.into_iter().filter(|row| row.name != "uploads").collect(), ..work }), vec![
    Change::Queue { database: DATABASE.to_owned(), row: rows()[1].clone() }
])]
#[case::retention_changed(|work: Work| Some(replace_home(work, "transcoded", home(48, [SENDER]))), vec![
    Change::Queue { database: DATABASE.to_owned(), row: rows()[0].clone() }
])]
#[case::sender_omitted_from_row(|work: Work| Some(replace_home(work, "transcoded", home(24, []))), vec![
    Change::Queue { database: DATABASE.to_owned(), row: rows()[0].clone() }
])]
#[case::receiver_changed(|work: Work| Some(replace_home(work, "uploads", Home::There { receiver: "old".to_owned() })), vec![
    Change::Queue { database: DATABASE.to_owned(), row: rows()[1].clone() }
])]
#[case::schema_behind_the_workers_version(|work: Work| Some(Work { current: false, ..work }), vec![Change::Install { database: DATABASE.to_owned(), mover: MOVER.to_owned() }])]
#[case::receiver_use_revoked(|work: Work| Some(Work { used: false, ..work }), vec![Change::Use { database: DATABASE.to_owned(), role: DATABASE.to_owned() }])]
#[case::sender_grant_revoked(|work: Work| Some(Work { senders: BTreeSet::new(), sender_grants: BTreeSet::new(), ..work }), vec![
    Change::Send { database: DATABASE.to_owned(), role: SENDER.to_owned() }
])]
#[case::an_old_sender_keeps_a_grant_while_the_current_sender_loses_its_grant(|work: Work| Some(Work {
    senders: ["media_legacy".to_owned()].into(), sender_grants: ["media_legacy".to_owned()].into(), ..work
}), vec![
    Change::RevokeSend { database: DATABASE.to_owned(), role: "media_legacy".to_owned() },
    Change::Send { database: DATABASE.to_owned(), role: SENDER.to_owned() }
])]
fn work_schema_drift_is_repaired_at_the_affected_row_or_grant(#[case] edit: fn(Work) -> Option<Work>, #[case] expected: Vec<Change>) -> Result<(), Box<dyn Error>> {
    let owner = owner("api")?;
    let (work, sender_replicas) = (rows(), BTreeMap::from([(SENDER.to_owned(), 2)]));
    let wanted = Desired { work: &work, sender_replicas: &sender_replicas, ..requested(&owner, DATABASE) };
    let held = Work { current: true, rows: work.iter().cloned().collect(), used: true, senders: BTreeSet::from([SENDER.to_owned()]), sender_grants: BTreeSet::from([SENDER.to_owned()]) };
    let passed = |connections| Role { login: Login::Passed, connections: Some(connections) };
    let observed = Server {
        shares: [
            (
                DATABASE.to_owned(),
                Observed {
                    roles: [(DATABASE.to_owned(), passed(4)), (MOVER.to_owned(), passed(4)), ("api_db_read".to_owned(), passed(3))].into(),
                    database: Some(Database {
                        owner: DATABASE.to_owned(),
                        claimed: true,
                        granted: true,
                        structure: DatabaseStructure::Existing,
                        temp: Some(524_288),
                        work: edit(held),
                        ..Database::default()
                    }),
                },
            ),
            (SENDER.to_owned(), Observed { roles: [(SENDER.to_owned(), passed(2))].into(), database: None }),
        ]
        .into(),
        ..server(Capacity { max_connections: 18, ..CAPACITY })
    };
    let got = plan(&[wanted], &observed, None, NonZero::<usize>::MIN, &Subject::Local).map_err(ShareFailure::Refused)?;
    assert_eq!(got.steps, expected, "{observed:?}");
    Ok(())
}

fn replace_home(work: Work, name: &str, replacement: Home) -> Work {
    let rows = work
        .rows
        .into_iter()
        .map(|row| if row.name == name { Row { home: replacement.clone(), ..row } } else { row })
        .collect();
    Work { rows, ..work }
}
