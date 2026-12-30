use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::ErrorKind;

use itertools::Itertools;
use rstest::rstest;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};
use zirbana_postgres::installation::{Fraction, LOCK_TIMEOUT, QualifiedName};
use zirbana_postgres::maintenance::{Action, Policy, Remainder, Repacking, Report, Step};
use zirbana_postgres::partitions::{Partitioning, Refusal, retire, retiring};
use zirbana_postgres::schema::installation::reconcile;
use zirbana_postgres::schema::versions::{LOCK, SCHEMA};
use zirbana_postgres::{PostgresError, Server};
use zirbana_postgres_tests::{PASSWORD, SharedServer, both, cut_at_each_statement};

use super::declared::Declared;

// --- [FIXTURES] ------------------------------------------------------------------------

const EVENTS: &str = "
    CREATE TABLE event (id bigint GENERATED ALWAYS AS IDENTITY, at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY (id, at)) PARTITION BY RANGE (at);
    CREATE TABLE event_old PARTITION OF event FOR VALUES FROM ('2020-01-01 00:00+00') TO ('2020-02-01 00:00+00');
    INSERT INTO event (at) VALUES ('2020-01-05 00:00+00');
    CREATE VIEW year AS SELECT extract(year FROM at)::int AS year FROM event;
    CREATE MATERIALIZED VIEW yearly AS SELECT year, count(*) AS events FROM year GROUP BY year;
    CREATE UNIQUE INDEX ON yearly (year);
    CREATE MATERIALIZED VIEW doubled AS SELECT year, events * 2 AS events FROM yearly;
    CREATE UNIQUE INDEX ON doubled (year);
    CREATE MATERIALIZED VIEW total AS SELECT count(*) AS events FROM event;";

const TWO_MONTHS_KEPT: &str = r#"{ "every": "1 month", "keep": "2 months" }"#;

fn table(name: &str) -> QualifiedName { QualifiedName { schema: "public".to_owned(), name: name.to_owned() } }

fn step(action: Action, relation: &str) -> Step { Step { action, relation: table(relation) } }

fn decoded(partitioning: &str) -> Result<Partitioning, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(partitioning)) }

fn declared(name: &str, partitioning: &str) -> Result<BTreeMap<QualifiedName, Partitioning>, serde_path_to_error::Error<serde_json::Error>> {
    Ok(BTreeMap::from([(table(name), decoded(partitioning)?)]))
}

fn steps(report: &Report) -> Vec<Step> { report.done.iter().filter(|step| step.action != Action::Analyze).cloned().collect() }

fn failures(report: &Report) -> Vec<(&Step, Option<&str>)> {
    report.left.iter().filter_map(|remainder| if let Remainder::Failed { step, source } = remainder { Some((step, source.code())) } else { None }).collect()
}

async fn finished(server: &Server<'_>, database: &str, policy: &Policy<'_>) -> Result<Report, PostgresError> { server.maintain(database, policy, async |_, _| true).await }

async fn rows_of_2020(pool: &PgPool) -> Result<(i64, i64, i64, bool), sqlx::Error> {
    const ROWS: &str = "SELECT (SELECT count(*) FROM event WHERE at < '2021-01-01'), (SELECT count(*) FROM yearly WHERE year = 2020), (SELECT count(*) FROM doubled WHERE year = 2020),
        to_regclass('event_old') IS NOT NULL";
    sqlx::query_as(ROWS).fetch_one(pool).await
}

async fn as_role(pool: &PgPool, role: &str, statements: &str) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(AssertSqlSafe(format!("SET ROLE {role}; {statements}; RESET ROLE"))).execute(pool).await.map(drop)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PARTITIONS]

#[tokio::test]
async fn a_caller_that_stops_after_each_step_reaches_the_end_of_a_retirement() -> Result<(), Box<dyn Error>> {
    let (shared, password, partitions) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), declared("event", TWO_MONTHS_KEPT)?);
    let policy = Policy { partitions: &partitions, .. };
    let run = async |database: &str| {
        let (pool, server) = (shared.connect(database), shared.server("tests", &password));
        sqlx::raw_sql(EVENTS).execute(&pool).await?;
        let mut done = Vec::new();
        for _ in 0..20 {
            let report = server.maintain(database, &policy, async |_, report| report.done.is_empty()).await?;
            assert!(report.done.len() <= 1, "more than one step in a call: {:?}", report.done);
            done.extend(steps(&report));
            let unidentified = report.left.iter().filter_map(|remainder| if let Remainder::UnidentifiedView { view, tables } = remainder { Some((view, tables.as_slice())) } else { None });
            assert_eq!(unidentified.collect_vec(), [(&table("total"), [table("event")].as_slice())], "views that cannot follow their table, before, during and after its retirement");
        }
        let created = done.iter().take_while(|step| step.action == Action::Create).count();
        let retired = [step(Action::Detach, "event_old"), step(Action::Refresh, "yearly"), step(Action::Refresh, "doubled"), step(Action::Drop, "event_old")];
        assert_eq!((created, done.iter().skip(created).collect_vec()), (7, retired.iter().collect_vec()), "two months kept, this one and four ahead, then each step of the retirement once");
        sqlx::raw_sql("INSERT INTO event (at) VALUES (now() - interval '2 months'), (now()), (now() + interval '4 months')").execute(&pool).await?;
        assert_eq!(rows_of_2020(&pool).await?, (0, 0, 0, false), "rows of 2020 in the table and both views, and their partition");
        Ok::<_, Box<dyn Error>>(())
    };
    shared.with_database("steps", run).await
}

#[rstest]
#[case::timestamptz("timestamptz", r#"{ "every": "1 month" }"#, "now()", "now() + interval '4 months'")]
#[case::timestamp("timestamp", r#"{ "every": "P1M" }"#, "now() AT TIME ZONE 'UTC'", "(now() + interval '4 months') AT TIME ZONE 'UTC'")]
#[case::date("date", r#"{ "every": "1 week", "ahead": "1 year" }"#, "(now() AT TIME ZONE 'UTC')::date", "((now() + interval '1 year') AT TIME ZONE 'UTC')::date")]
#[case::hours_reach_two_days("timestamptz", r#"{ "every": "6 hours" }"#, "now()", "now() + interval '2 days'")]
#[case::uuid("uuid", r#"{ "every": "1 day" }"#, "uuidv7()", "uuidv7(interval '4 days')")]
#[case::identity_that_starts_late("bigint GENERATED BY DEFAULT AS IDENTITY (START 5000000000)", r#"{ "every": 1000 }"#, "DEFAULT", "5000004000")]
#[case::identity_near_the_end_of_its_type("int GENERATED BY DEFAULT AS IDENTITY (START 2147000000)", r#"{ "every": 1000000 }"#, "DEFAULT", "2147483647")]
#[tokio::test]
async fn a_table_without_partitions_takes_rows_of_now_and_of_the_time_ahead_after_one_call(
    #[case] key: &str,
    #[case] partitioning: &str,
    #[case] now: &str,
    #[case] ahead: &str,
) -> Result<(), Box<dyn Error>> {
    let (shared, password, partitions) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), declared("sample", partitioning)?);
    let policy = Policy { partitions: &partitions, .. };
    let run = async |database: &str| {
        let (pool, server) = (shared.connect(database), shared.server("tests", &password));
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE TABLE sample (key {key} PRIMARY KEY) PARTITION BY RANGE (key)"))).execute(&pool).await?;
        finished(&server, database, &policy).await?;
        let written = sqlx::raw_sql(AssertSqlSafe(format!("INSERT INTO sample VALUES ({now}), ({ahead})"))).execute(&pool).await?;
        assert_eq!(written.rows_affected(), 2, "rows of `{key}`");
        Ok::<_, Box<dyn Error>>(())
    };
    shared.with_database("keys", run).await
}

#[rstest]
#[case::without_an_end(r#"{ "every": "1 hour" }"#, false)]
#[case::beyond_the_locks_of_the_server(r#"{ "every": "1 hour", "keep": "30 years" }"#, true)]
#[case::ahead_beyond_the_locks_of_the_server(r#"{ "every": "1 hour", "ahead": "30 years" }"#, true)]
#[tokio::test]
async fn years_without_partitions_get_one_and_the_present_comes_first(#[case] partitioning: &str, #[case] is_excessive: bool) -> Result<(), Box<dyn Error>> {
    const SAMPLE: &str = "CREATE TABLE sample (at timestamptz PRIMARY KEY) PARTITION BY RANGE (at);
        CREATE TABLE sample_old PARTITION OF sample FOR VALUES FROM ('2020-01-01 00:00+00') TO ('2020-02-01 00:00+00')";
    let (shared, password, partitions) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), declared("sample", partitioning)?);
    let policy = Policy { partitions: &partitions, .. };
    let run = async |database: &str| {
        let (pool, server) = (shared.connect(database), shared.server("tests", &password));
        sqlx::raw_sql(SAMPLE).execute(&pool).await?;
        let first = server.maintain(database, &policy, async |_, report| report.done.is_empty()).await?;
        assert_eq!(steps(&first).len(), 1, "steps of a call that ends after one");
        sqlx::raw_sql("INSERT INTO sample VALUES (now())").execute(&pool).await?;
        let report = finished(&server, database, &policy).await?;
        let refused = report.left.iter().any(|remainder| matches!(remainder, Remainder::UnfitTable { refusal: Refusal::Locks { .. }, .. }));
        assert_eq!((failures(&report), refused), (vec![], is_excessive), "steps that failed, and whether the declaration is named");
        sqlx::raw_sql("INSERT INTO sample VALUES ('2020-06-01'), ('2025-06-01'), (now() - interval '1 day'), (now() + interval '47 hours')").execute(&pool).await?;
        let created = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_inherits WHERE inhparent = 'sample'::regclass").fetch_one(&pool).await?;
        assert!(created < 110, "{created} partitions for two days in either direction and the years before");
        Ok::<_, Box<dyn Error>>(())
    };
    shared.with_database("gap", run).await
}

#[tokio::test]
async fn two_callers_that_create_the_same_partitions_at_once_both_succeed() -> Result<(), Box<dyn Error>> {
    let (shared, password, partitions) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), declared("visit", r#"{ "every": "1 day", "ahead": "20 days" }"#)?);
    let run = async |database: &str| {
        let (pool, server) = (shared.connect(database), shared.server("tests", &password));
        sqlx::raw_sql("CREATE TABLE visit (at timestamptz PRIMARY KEY) PARTITION BY RANGE (at)").execute(&pool).await?;
        let creating = async || server.create_partitions(database, &partitions, Duration::from_secs(30)).await;
        let (one, other) = both(creating(), creating()).await?;
        assert_eq!((failures(&one), failures(&other)), (vec![], vec![]), "steps that failed");
        let written = sqlx::raw_sql("INSERT INTO visit SELECT now() + n * interval '1 day' FROM generate_series(0, 20) n").execute(&pool).await?;
        assert_eq!(written.rows_affected(), 21, "rows of today and of each day ahead");
        Ok::<_, Box<dyn Error>>(())
    };
    shared.with_database("creators", run).await
}

#[tokio::test]
async fn a_table_partitioned_by_its_ids_keeps_what_is_near_its_highest_one() -> Result<(), Box<dyn Error>> {
    let (shared, password, partitions) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), declared("reading", r#"{ "every": 100, "keep": 250 }"#)?);
    let policy = Policy { partitions: &partitions, .. };
    let run = async |database: &str| {
        let (pool, server) = (shared.connect(database), shared.server("tests", &password));
        sqlx::raw_sql("CREATE TABLE reading (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY) PARTITION BY RANGE (id)").execute(&pool).await?;
        for rows in [300, 300, 250] {
            finished(&server, database, &policy).await?;
            sqlx::raw_sql(AssertSqlSafe(format!("INSERT INTO reading SELECT FROM generate_series(1, {rows})"))).execute(&pool).await?;
        }
        finished(&server, database, &policy).await?;
        let kept = sqlx::query_as::<_, (i64, i64)>("SELECT min(id), max(id) FROM reading").fetch_one(&pool).await?;
        assert_eq!(kept, (600, 850), "first and last row, where a partition goes once its end is 250 below the highest ID");
        Ok::<_, Box<dyn Error>>(())
    };
    shared.with_database("counts", run).await
}

#[tokio::test]
async fn a_new_partition_belongs_to_the_owner_of_its_table_and_hides_the_rows_that_the_table_hides() -> Result<(), Box<dyn Error>> {
    const LETTERS: &str = "CREATE TABLE letter (at timestamptz NOT NULL, addressee text) PARTITION BY RANGE (at); ALTER TABLE letter REPLICA IDENTITY FULL;
        ALTER TABLE letter ENABLE ROW LEVEL SECURITY; CREATE POLICY own ON letter FOR SELECT USING (addressee = 'reader')";
    const PUBLISHED: &str =
        "INSERT INTO letter VALUES (now(), 'reader'), (now(), 'nobody'); CREATE PUBLICATION letters FOR TABLE letter; UPDATE letter SET addressee = 'somebody' WHERE addressee = 'nobody'";
    let (shared, password, partitions) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), declared("letter", r#"{ "every": "1 month" }"#)?);
    let database = Declared::new(&shared, "tests", &password);
    database.reconcile(database.spec()).await?;
    let pool = shared.connect(&database.name);
    as_role(&pool, &database.roles.writer, LETTERS).await?;
    finished(&database.server, &database.name, &Policy { partitions: &partitions, .. }).await?;
    sqlx::raw_sql(PUBLISHED).execute(&pool).await?;
    let partition = "SELECT letter.tableoid::regclass::text, pg_get_userbyid(relowner)::text FROM letter JOIN pg_class c ON c.oid = letter.tableoid LIMIT 1";
    let (partition, owner) = sqlx::query_as::<_, (String, String)>(partition).fetch_one(&pool).await?;
    assert_eq!(owner, database.roles.writer, "owner of {partition}");
    let mut reader = PgConnection::connect_with(&shared.login(&database.name)).await?;
    sqlx::raw_sql(AssertSqlSafe(format!("SET ROLE {}", database.roles.reader))).execute(&mut reader).await?;
    let counting = format!("SELECT (SELECT count(*) FROM letter), (SELECT count(*) FROM {partition})");
    assert_eq!(sqlx::query_as::<_, (i64, i64)>(AssertSqlSafe(counting)).fetch_one(&mut reader).await?, (1, 0), "rows a reader sees in the table and in its partition alone");
    reader.close().await?;
    Ok(database.dropped().await?)
}

#[rstest]
#[case::absent("SELECT 1", r#"{ "every": "1 month" }"#, Refusal::Absent)]
#[case::unpartitioned("CREATE TABLE sample (at date)", r#"{ "every": "1 month" }"#, Refusal::Unpartitioned)]
#[case::by_list("CREATE TABLE sample (at date) PARTITION BY LIST (at)", r#"{ "every": "1 month" }"#, Refusal::Unpartitioned)]
#[case::by_two_columns("CREATE TABLE sample (at date, id int) PARTITION BY RANGE (at, id)", r#"{ "every": "1 month" }"#, Refusal::Unpartitioned)]
#[case::number_by_time("CREATE TABLE sample (id int) PARTITION BY RANGE (id)", r#"{ "every": "1 month" }"#, Refusal::Key { data_type: "int4".to_owned() })]
#[case::time_by_count("CREATE TABLE sample (at date) PARTITION BY RANGE (at)", r#"{ "every": 1000 }"#, Refusal::Key { data_type: "date".to_owned() })]
#[case::date_by_hours("CREATE TABLE sample (at date) PARTITION BY RANGE (at)", r#"{ "every": "6 hours" }"#, Refusal::Key { data_type: "date".to_owned() })]
#[case::default_beside_retention("CREATE TABLE sample (at date) PARTITION BY RANGE (at); CREATE TABLE rest PARTITION OF sample DEFAULT", TWO_MONTHS_KEPT, Refusal::DefaultPartition)]
#[tokio::test]
async fn a_table_that_its_declaration_does_not_fit_is_named_and_left_alone(#[case] sql: &str, #[case] partitioning: &str, #[case] expected: Refusal) -> Result<(), Box<dyn Error>> {
    let (shared, password, partitions) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), declared("sample", partitioning)?);
    let run = async |database: &str| {
        sqlx::raw_sql(AssertSqlSafe(sql.to_owned())).execute(&shared.connect(database)).await?;
        let report = finished(&shared.server("tests", &password), database, &Policy { partitions: &partitions, .. }).await?;
        let refused = report.left.into_iter().filter_map(|remainder| if let Remainder::UnfitTable { refusal, .. } = remainder { Some(refusal) } else { None }).collect::<Vec<_>>();
        assert_eq!((refused, report.done), (vec![expected], vec![]), "`{sql}` with `{partitioning}`");
        Ok::<_, Box<dyn Error>>(())
    };
    shared.with_database("unfit", run).await
}

#[rstest]
#[case::hours_and_months(r#"{ "every": "1 month 3 days" }"#)]
#[case::minutes(r#"{ "every": "90 minutes" }"#)]
#[case::nothing(r#"{ "every": "0 days" }"#)]
#[case::time_and_count(r#"{ "every": "1 month", "keep": 12 }"#)]
#[case::unknown_field(r#"{ "every": "1 month", "retain": "1 year" }"#)]
fn a_partitioning_without_one_unit_is_no_declaration(#[case] partitioning: &str) {
    assert_matches!(decoded(partitioning), Err(_), "`{partitioning}`");
}

// --- [RETIREMENT]

#[tokio::test]
async fn a_retirement_held_up_by_a_long_query_blocks_nobody_and_ends_in_a_later_call() -> Result<(), Box<dyn Error>> {
    let (shared, password, partitions) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), declared("event", TWO_MONTHS_KEPT)?);
    let policy = Policy { partitions: &partitions, lock_timeout: Duration::from_millis(500), .. };
    let run = async |database: &str| {
        let (pool, server) = (shared.connect(database), shared.server("tests", &password));
        sqlx::raw_sql(EVENTS).execute(&pool).await?;
        let mut reading = PgConnection::connect_with(&shared.login(database)).await?;
        sqlx::raw_sql("BEGIN; SELECT count(*) FROM event").execute(&mut reading).await?;
        let held_up = finished(&server, database, &policy).await?;
        assert_eq!((steps(&held_up).len(), failures(&held_up)), (7, vec![(&step(Action::Detach, "event_old"), Some("55P03"))]), "partitions created beside an open query, and what it holds up");
        sqlx::raw_sql("BEGIN; SET LOCAL statement_timeout = '2s'; INSERT INTO event DEFAULT VALUES; SELECT count(*) FROM event; COMMIT").execute(&pool).await?;
        sqlx::raw_sql("COMMIT").execute(&mut reading).await?;
        let resumed = finished(&server, database, &policy).await?;
        let expected = [step(Action::Detach, "event_old"), step(Action::Refresh, "yearly"), step(Action::Refresh, "doubled"), step(Action::Drop, "event_old")];
        assert_eq!(steps(&resumed), expected, "steps after the query ended");
        assert_eq!(rows_of_2020(&pool).await?, (0, 0, 0, false), "rows of 2020 in the table and both views, and their partition");
        Ok::<_, Box<dyn Error>>(())
    };
    shared.with_database("held_up", run).await
}

#[tokio::test]
async fn a_partition_whose_rows_another_table_refers_to_stays_and_holds_up_no_other_table() -> Result<(), Box<dyn Error>> {
    const FURTHER: &str = "CREATE TABLE receipt (event bigint, at timestamptz, FOREIGN KEY (event, at) REFERENCES event); INSERT INTO receipt SELECT id, at FROM event;
        CREATE TABLE visit (at timestamptz) PARTITION BY RANGE (at); CREATE TABLE visit_old PARTITION OF visit FOR VALUES FROM ('2020-01-01') TO ('2020-02-01');";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let partitions = declared("event", TWO_MONTHS_KEPT)?.into_iter().chain(declared("visit", TWO_MONTHS_KEPT)?).collect::<BTreeMap<_, _>>();
    let run = async |database: &str| {
        let pool = shared.connect(database);
        sqlx::raw_sql(AssertSqlSafe(format!("{EVENTS}{FURTHER}"))).execute(&pool).await?;
        let report = finished(&shared.server("tests", &password), database, &Policy { partitions: &partitions, .. }).await?;
        assert_eq!(failures(&report), [(&step(Action::Detach, "event_old"), Some("23503"))], "steps that failed");
        assert_eq!(steps(&report).last(), Some(&step(Action::Drop, "visit_old")), "last step");
        assert_eq!(rows_of_2020(&pool).await?, (1, 1, 1, true), "rows of 2020 in the table and both views, and their partition");
        Ok::<_, Box<dyn Error>>(())
    };
    shared.with_database("referred", run).await
}

#[tokio::test]
async fn the_owner_of_a_table_finds_a_partition_again_whose_retirement_was_interrupted_anywhere() -> Result<(), Box<dyn Error>> {
    const RECORDS: &str = "CREATE TABLE record (stream text, position bigint) PARTITION BY RANGE (stream, position); CREATE TABLE record_a PARTITION OF record FOR VALUES FROM ('a', 0) TO ('a', 10);
        CREATE TABLE record_b PARTITION OF record FOR VALUES FROM ('b', 0) TO ('b', 10); INSERT INTO record VALUES ('a', 1), ('b', 1)";
    const STATE: &str = "SELECT (SELECT count(*) FROM record), to_regclass('record_a') IS NOT NULL";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let database = Declared::new(&shared, "tests", &password);
    database.reconcile(database.spec()).await?;
    let pool = shared.connect(&database.name);
    as_role(&pool, &database.roles.writer, RECORDS).await?;
    let (record, leaving) = (table("record"), table("record_a"));
    let retire_as = async |role: &str, partition: &QualifiedName| {
        let mut session = PgConnection::connect_with(&shared.login(&database.name)).await?;
        sqlx::raw_sql(AssertSqlSafe(format!("SET ROLE {role}"))).execute(&mut session).await?;
        retire(&mut session, &record, partition).await
    };
    assert_eq!(retire_as(&database.roles.reader, &leaving).await.err().as_ref().map(PostgresError::kind), Some(ErrorKind::PermissionDenied), "a login that may not change the table");
    assert_eq!(retire_as(&database.roles.writer, &record).await.err().as_ref().map(PostgresError::kind), Some(ErrorKind::InvalidInput), "a table that is no partition of the other");
    let stands = async |cut: &str| {
        let (rows, exists) = sqlx::query_as::<_, (i64, bool)>(STATE).fetch_one(&pool).await?;
        let pending = retiring(&mut *pool.acquire().await?, &record).await?;
        assert!(rows == 2 || !exists || pending == [leaving.clone()], "{rows} rows are left after `{cut}`, and nothing names the partition that leaves");
        Ok::<_, Box<dyn Error>>(())
    };
    cut_at_each_statement(&pool, async || retire_as(&database.roles.writer, &leaving).await, &stands).await?;
    let state = sqlx::query_as::<_, (i64, bool)>(STATE).fetch_one(&pool).await?;
    assert_eq!((state, retiring(&mut *pool.acquire().await?, &record).await?), ((1, false), vec![]), "rows, the partition and what is still leaving");
    retire_as(&database.roles.writer, &leaving).await?;
    Ok(database.dropped().await?)
}

// --- [LOCK]

#[tokio::test]
async fn whoever_changes_a_database_waits_for_no_long_step_and_keeps_no_partition_from_being_created() -> Result<(), Box<dyn Error>> {
    const SLOW: &str = "
        CREATE TABLE delay (seconds int);
        CREATE FUNCTION pause() RETURNS int LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_sleep((SELECT coalesce(max(seconds), 0) FROM public.delay)); RETURN 1; END $$;
        CREATE MATERIALIZED VIEW slow AS SELECT count(*) AS events, public.pause() AS paused FROM event;
        CREATE UNIQUE INDEX ON slow (events);
        INSERT INTO delay VALUES (600)";
    const INTERRUPTED_WATCH: &str = r"
        SELECT coalesce(bool_or(pg_terminate_backend(pid)), false) FROM pg_stat_activity WHERE datname = current_database() AND query ~ '^\s*SELECT EXISTS \(SELECT FROM pg_catalog.pg_locks'
          AND EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND state = 'active' AND query ~ '^REFRESH .*slow')";
    let (shared, password, partitions) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), declared("event", TWO_MONTHS_KEPT)?);
    let policy = Policy { partitions: &partitions, .. };
    let run = async |database: &str| {
        let (pool, server) = (shared.connect(database), shared.server("tests", &password));
        sqlx::raw_sql(AssertSqlSafe(format!("{EVENTS}{SLOW}"))).execute(&pool).await?;
        let mut changing = PgConnection::connect_with(&shared.login(database)).await?;

        let held = LOCK.acquire(&mut changing).await?;
        let beside = finished(&server, database, &policy).await?;
        assert_eq!(beside.done.iter().map(|step| step.action).dedup_with_count().collect_vec(), [(7, Action::Create)], "steps beside a change of the schema");
        assert_matches!(beside.left.as_slice(), [Remainder::Locked], "what is left beside it");
        held.release_now().await?;

        let refreshing = Notify::new();
        let announced = async |step: &Step, _: &Report| {
            if *step == self::step(Action::Refresh, "slow") {
                refreshing.notify_one();
            }
            true
        };
        let waiting = async {
            refreshing.notified().await;
            while !sqlx::query_scalar::<_, bool>(INTERRUPTED_WATCH).fetch_one(&pool).await? {
                sleep(Duration::from_millis(20)).await;
            }
            Ok(LOCK.acquire(&mut changing).await?.release_now().await.map(drop)?)
        };
        let (report, ()) = timeout(Duration::from_secs(60), both(server.maintain(database, &policy, announced), waiting)).await??;
        assert_matches!(report.left.last(), Some(Remainder::Locked), "end of a call that somebody waits for");
        assert_eq!((failures(&report), report.done.contains(&step(Action::Drop, "event_old"))), (vec![], false), "steps that failed, and a partition whose view is out of date");
        Ok::<_, Box<dyn Error>>(())
    };
    shared.with_database("gives_way", run).await
}

// --- [SPACE]

#[tokio::test]
async fn an_open_backfill_goes_on_between_two_changes_and_never_beside_one() -> Result<(), Box<dyn Error>> {
    const OPENED: &str = r#"
        CREATE TABLE orders (id int PRIMARY KEY, amount int, cents int); INSERT INTO orders SELECT n, n FROM generate_series(1, 5000) n;
        CREATE FUNCTION schema_versions.columns_orders() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN new.cents := new.amount * 100; RETURN new; END';
        CREATE TRIGGER "~ renamed columns" BEFORE INSERT OR UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION schema_versions.columns_orders();
        ALTER TABLE orders ENABLE ALWAYS TRIGGER "~ renamed columns";
        INSERT INTO schema_versions.column_rename (relation, former, current, up, down) VALUES ('orders'::regclass, 'amount', 'cents', 'amount * 100', 'cents / 100')"#;
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let run = async |database: &str| {
        let (pool, server) = (shared.connect(database), shared.server("tests", &password));
        let unfilled = async || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM orders WHERE cents IS DISTINCT FROM amount * 100").fetch_one(&pool).await;
        reconcile(&mut *pool.acquire().await?, &SCHEMA).await?;
        sqlx::raw_sql(OPENED).execute(&pool).await?;

        let applying = LOCK.acquire(pool.acquire().await?).await?;
        let beside = server.fill_columns(database, LOCK_TIMEOUT).await?;
        assert_matches!((beside.done.as_slice(), beside.left.as_slice()), ([], [Remainder::Locked]), "beside a change of the schema");
        assert_eq!(unfilled().await?, 5_000, "rows beside a change of the schema");
        applying.release_now().await?;

        for (turn, expected) in [("the next turn", vec![step(Action::Fill, "orders")]), ("a turn with nothing left to fill", Vec::new())] {
            let report = server.fill_columns(database, LOCK_TIMEOUT).await?;
            assert_eq!((report.done, report.left.len(), unfilled().await?), (expected, 0, 0), "steps, remainders and open rows after {turn}");
        }
        Ok::<_, Box<dyn Error>>(())
    };
    shared.with_database("filling", run).await
}

#[tokio::test]
async fn unused_space_is_given_back_once_a_table_can_be_repacked_and_nobody_else_maintains_the_database() -> Result<(), Box<dyn Error>> {
    const TABLES: &str = "
        CREATE TABLE bulky (id int PRIMARY KEY, note text); INSERT INTO bulky SELECT n, repeat('x', 1000) FROM generate_series(1, 30000) n; DELETE FROM bulky WHERE id % 10 <> 0;
        CREATE TABLE sparse (id int PRIMARY KEY, note text) WITH (fillfactor = 10); INSERT INTO sparse SELECT n, repeat('x', 700) FROM generate_series(1, 3000) n;
        CREATE TABLE wide (id int PRIMARY KEY, note text); ALTER TABLE wide ALTER note SET STORAGE PLAIN; INSERT INTO wide SELECT n, repeat('x', 4500) FROM generate_series(1, 3000) n;
        ALTER TABLE bulky REPLICA IDENTITY FULL";
    const FILLING: &str = "
        ALTER TABLE bulky REPLICA IDENTITY DEFAULT;
        INSERT INTO schema_versions.backfill (relation, file, blocks, position, filled) SELECT oid, relfilenode, relpages, 0, 0 FROM pg_class WHERE relname = 'bulky'";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let repacking = Repacking { unused_space: Fraction::try_from(0.3)?, free_bytes: Some(1 << 30) };
    let policy = Policy { repacking: Some(repacking), lock_timeout: Duration::from_secs(30), .. };
    let run = async |database: &str| {
        let (pool, server) = (shared.connect(database), shared.server("tests", &password));
        let bytes = async || sqlx::query_scalar::<_, i64>("SELECT pg_relation_size('bulky')").fetch_one(&pool).await;
        let left = async |policy: &Policy<'_>| finished(&server, database, policy).await.map(|report| (report.done, report.left.into_iter().next()));
        sqlx::raw_sql(TABLES).execute(&pool).await?;
        sqlx::raw_sql("VACUUM bulky, sparse, wide").execute(&pool).await?;
        let before = bytes().await?;

        assert_matches!(left(&policy).await?, (done, Some(Remainder::MissingIndex { step })) if done.is_empty() && step.relation == table("bulky"), "with the whole row as its identity");
        sqlx::raw_sql(FILLING).execute(&pool).await?;
        assert_matches!(left(&policy).await?, (done, Some(Remainder::OpenBackfill { step })) if done.is_empty() && step.relation == table("bulky"), "while a backfill is open");
        sqlx::raw_sql("DELETE FROM schema_versions.backfill").execute(&pool).await?;
        let duplicated = sqlx::raw_sql("CREATE UNIQUE INDEX CONCURRENTLY broken ON bulky (note)").execute(&pool).await;
        assert_eq!(duplicated.map_err(PostgresError::from).err().as_ref().and_then(PostgresError::code), Some("23505"), "a concurrent build over equal rows");
        assert_matches!(left(&policy).await?, (done, Some(Remainder::InvalidIndex { index, is_building: false, .. })) if done.is_empty() && index == "public.broken", "beside what a failed build left");
        sqlx::raw_sql("DROP INDEX broken").execute(&pool).await?;
        let (unknown, outside) = (Policy { repacking: Some(Repacking { free_bytes: None, ..repacking }), ..policy }, Server { container: None, ..*server });
        let report = finished(&outside, database, &unknown).await?;
        assert_eq!(report.done, [], "steps without a word on the free disk of a server outside of a container");
        assert_matches!(report.left.first(), Some(Remainder::InsufficientDisk { free_bytes: None, .. }), "what is left without it");
        assert_eq!(bytes().await?, before, "bytes of the table before it could be repacked");

        let beside = async |_: &Step, _: &Report| finished(&server, database, &policy).await.is_ok_and(|report| matches!(report.left.as_slice(), [Remainder::Locked]));
        let repacked = server.maintain(database, &policy, beside).await?;
        assert_matches!(repacked.done.as_slice(), [Step { action: Action::Repack { .. }, relation }] if *relation == table("bulky"), "beside a second call, which finds the database locked");
        let after = bytes().await?;
        assert!(after < before / 5, "{after} of {before} bytes are left for a tenth of the rows");
        assert_eq!(finished(&server, database, &policy).await?.done, [], "steps of a call right after it");
        Ok::<_, Box<dyn Error>>(())
    };
    shared.with_database("space", run).await
}
