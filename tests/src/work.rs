//! The work schema of a database share (slice S9 of `docs/research/phase-06-plan.md`): the steps a plan takes for a database whose app names a
//! queue or a stream, over what a driver observed of its schema, its rows, and its grants, written from decisions 283, 559, 560, 562, and 572
//! of `DESIGN.md` section 16 and `docs/research/work-model.md` section 03.1 rows 03, 04, and 06.
//!
//! Interface these tests are written against:
//! - `zirbana_planner::share::Wanted { .., work: &[Row], senders: &[String] }`: the rows of the database's work schema, none where its app names
//!   no queue and no stream, and the login role of each sender holding no PostgreSQL request it admits
//! - `zirbana_planner::share::Row { name: String, stream: bool, home: Home }` and `Home::{Here(SignedDuration), There { receiver: String }}`
//! - `zirbana_planner::share::Database { .., work: Option<Work> }` and `Work { rows: BTreeSet<Row>, used: bool, senders: BTreeSet<String> }`
//! - `zirbana_planner::share::Step::{Install { database, mover }, Queue { database, row }, Use { database, role }, Send { database, role }}`,
//!   and `mover(spelling)`, `<spelling>_mover`
//!
//! A worked database's roles are its runtime role, its migrator where it states `structure`, its mover, and each sender, in byte order; its
//! schema follows its extensions, then each row it lacks, its runtime role's use, and each sender's grant.

use std::collections::{BTreeMap, BTreeSet};

use jiff::SignedDuration;
use rstest::rstest;
use zirbana_planner::share::{Bound, Database, Home, Login, Observed, Row, Server, Step, Wanted, Work, mover, planned};
use zirbana_types::{Id, Name, Owner, Refusal};

/// The free bytes of every plan's volume: 12 GiB and one byte.
const FREE: u64 = 12_884_901_889;

/// The bound of one share's runtime role of one replica alone under `FREE`: 1 × 4 + 2 connections, and 2^20 kB, as `tests/src/shares.rs` holds it.
const ALONE: Bound = Bound { connections: 6, temp: 1_048_576 };

/// The owner `api.db`.
fn owner() -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new("api")? }, key: "db".parse()? }) }

/// The rows of `api_db`, in byte order of their names: the stream `api_events` homed in its own database, `transcoded` homed here for a day, and
/// `uploads` homed in `media`'s.
fn rows() -> [Row; 3] {
    [
        Row { name: "api_events".to_owned(), stream: true, home: Home::There { receiver: "api".to_owned() } },
        Row { name: "transcoded".to_owned(), stream: false, home: Home::Here(SignedDuration::from_hours(24)) },
        Row { name: "uploads".to_owned(), stream: false, home: Home::There { receiver: "media".to_owned() } },
    ]
}

/// What a plan of `api_db`, holding `rows()` and admitting the sender `media_transcoded`, takes over `shares`.
fn plan(shares: BTreeMap<String, Observed>) -> Result<Result<Vec<Step>, nonempty_collections::NEVec<Refusal>>, Refusal> {
    let (owner, extensions, work, senders) = (owner()?, BTreeSet::new(), rows(), ["media_transcoded".to_owned()]);
    let wanted = [Wanted { owner: &owner, spelling: "api_db", extensions: &extensions, folder: None, replicas: 1, work: &work, senders: &senders }];
    Ok(planned(&wanted, &Server { free: FREE, shares }))
}

/// What a driver reads of `api_db` once a plan carried it out whole, and of its sender's login.
fn whole() -> BTreeMap<String, Observed> {
    let roles = BTreeMap::from([("api_db".to_owned(), Login::Passed), ("api_db_mover".to_owned(), Login::Passed)]);
    let work = Work { rows: rows().into(), used: true, senders: BTreeSet::from(["media_transcoded".to_owned()]) };
    let database = Database { owner: "api_db".to_owned(), bound: Some(ALONE), work: Some(work), ..Database::default() };
    BTreeMap::from([
        ("api_db".to_owned(), Observed { roles, database: Some(database) }),
        ("media_transcoded".to_owned(), Observed { roles: BTreeMap::from([("media_transcoded".to_owned(), Login::Passed)]), database: None }),
    ])
}

/// The work schema's step of `api_db` by its word in a case, a row's by its name: none for a word that names nothing.
fn step(word: &str) -> Option<Step> {
    let database = "api_db".to_owned();
    match word {
        "install" => Some(Step::Install { database, mover: "api_db_mover".to_owned() }),
        "use" => Some(Step::Use { database, role: "api_db".to_owned() }),
        "send" => Some(Step::Send { database, role: "media_transcoded".to_owned() }),
        "enable" => Some(Step::EnableLogin { role: "api_db_mover".to_owned() }),
        name => rows().into_iter().find(|row| row.name == name).map(|row| Step::Queue { database, row }),
    }
}

/// Decisions 283, 560, and 562: a fresh database whose app names queues and a stream takes its mover's role and the sender's beside its own, then
/// its database, its grant, and its bound, then the work schema run by its mover, each row, its runtime role's use, and the sender's grant.
#[test]
fn fresh_database_naming_queues_takes_its_mover_its_schema_its_rows_and_its_grants() -> Result<(), Refusal> {
    let role = |role: &str| Step::CreateRole { role: role.to_owned() };
    let database = "api_db".to_owned();
    let mut want = vec![role("api_db"), role("api_db_mover"), role("media_transcoded")];
    want.extend([
        Step::CreateDatabase { name: database.clone(), owner: database.clone() },
        Step::Grant { database: database.clone(), owner: database.clone() },
        Step::Bound { database: database.clone(), bound: ALONE },
        Step::Install { database: database.clone(), mover: "api_db_mover".to_owned() },
    ]);
    want.extend(rows().into_iter().map(|row| Step::Queue { database: database.clone(), row }));
    want.extend(["use", "send"].into_iter().filter_map(step));
    assert_eq!(plan(BTreeMap::new())?, Ok(want), "decisions 283, 560, and 562 over nothing observed");
    assert_eq!(mover("api_db"), "api_db_mover", "the mover's role of `api_db`");
    Ok(())
}

/// Decision 560: a second plan over what the first left takes nothing.
#[test]
fn second_plan_over_a_whole_work_schema_takes_nothing() -> Result<(), Refusal> {
    assert_eq!(plan(whole())?, Ok(Vec::new()), "what a whole plan left");
    Ok(())
}

/// Decisions 283, 560, and 562: each piece a hand edit or an older plan left out takes the step that brings it back and no other.
#[rstest]
#[case::schema_dropped(|work: &mut Option<Work>, _: &mut BTreeMap<String, Login>| *work = None, &["install", "api_events", "transcoded", "uploads", "use", "send"])]
#[case::row_deleted(|work: &mut Option<Work>, _: &mut BTreeMap<String, Login>| {
        if let Some(work) = work {
            work.rows.retain(|row| row.name != "uploads");
        }
    }, &["uploads"])]
#[case::retention_edited(
    |work: &mut Option<Work>, _: &mut BTreeMap<String, Login>| {
        if let Some(work) = work {
            work.rows.retain(|row| row.name != "transcoded");
            work.rows.insert(Row { name: "transcoded".to_owned(), stream: false, home: Home::Here(SignedDuration::from_hours(48)) });
        }
    },
    &["transcoded"]
)]
#[case::receiver_edited(
    |work: &mut Option<Work>, _: &mut BTreeMap<String, Login>| {
        if let Some(work) = work {
            work.rows.retain(|row| row.name != "uploads");
            work.rows.insert(Row { name: "uploads".to_owned(), stream: false, home: Home::There { receiver: "resize".to_owned() } });
        }
    },
    &["uploads"]
)]
#[case::use_revoked(|work: &mut Option<Work>, _: &mut BTreeMap<String, Login>| {
        if let Some(work) = work {
            work.used = false;
        }
    }, &["use"])]
#[case::sender_revoked(|work: &mut Option<Work>, _: &mut BTreeMap<String, Login>| {
        if let Some(work) = work {
            work.senders.clear();
        }
    }, &["send"])]
#[case::mover_retired(|_: &mut Option<Work>, roles: &mut BTreeMap<String, Login>| {
        roles.insert("api_db_mover".to_owned(), Login::Retired);
    }, &["enable"])]
fn piece_of_the_work_schema_left_out_takes_its_step_alone(#[case] edit: fn(&mut Option<Work>, &mut BTreeMap<String, Login>), #[case] want: &[&str]) -> Result<(), Refusal> {
    let mut shares = whole();
    if let Some(Observed { roles, database: Some(database) }) = shares.get_mut("api_db") {
        edit(&mut database.work, roles);
    }
    assert_eq!(plan(shares)?.map(Some), Ok(want.iter().map(|word| step(word)).collect()), "steps of {want:?}");
    Ok(())
}

/// Decisions 278 and 283: a database whose app names no queue keeps no mover's login, and a sender's login no database admits is retired.
#[test]
fn mover_and_sender_no_database_takes_are_retired() -> Result<(), Refusal> {
    let (owner, extensions) = (owner()?, BTreeSet::new());
    let mut shares = whole();
    if let Some(Observed { roles: _, database: Some(database) }) = shares.get_mut("api_db") {
        database.work = None;
    }
    let wanted = [Wanted { owner: &owner, spelling: "api_db", extensions: &extensions, folder: None, replicas: 1, work: &[], senders: &[] }];
    let want = vec![Step::Retire { role: "api_db_mover".to_owned() }, Step::Retire { role: "media_transcoded".to_owned() }];
    assert_eq!(planned(&wanted, &Server { free: FREE, shares }), Ok(want), "a database naming no queue, and an unasked sender");
    Ok(())
}
