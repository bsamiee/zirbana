use core::{assert_matches, error::Error, time::Duration};
use std::collections::BTreeMap;
use std::io::ErrorKind;

use itertools::Itertools;
use rstest::rstest;
use sqlx::AssertSqlSafe;
use tokio::sync::Notify;
use tokio::time::timeout;
use zirbana_postgres::installation::{Fraction, QualifiedName};
use zirbana_postgres::maintenance::{Action, Policy, Remainder, Repacking, Report, Step};
use zirbana_postgres::partitions::{Partitioning, Refusal, retire, retiring};
use zirbana_postgres::schema::versions::LOCK;
use zirbana_postgres::{PostgresError, Server};
use zirbana_postgres_tests::{Database, PASSWORD, SharedServer, both, sqlstate, until};

use super::App;

// --- [FIXTURES] ------------------------------------------------------------------------

const EVENTS: &str = "
    CREATE TABLE event (id bigint GENERATED ALWAYS AS IDENTITY, at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY (id, at)) PARTITION BY RANGE (at);
    CREATE TABLE event_old PARTITION OF event FOR VALUES FROM ('2020-01-01 00:00+00') TO ('2020-02-01 00:00+00');
    INSERT INTO event (at) VALUES ('2020-01-05 00:00+00');
    CREATE VIEW year AS SELECT extract(year FROM at)::int AS year FROM event;
    CREATE MATERIALIZED VIEW yearly AS SELECT year, count(*) AS events FROM year GROUP BY year; CREATE UNIQUE INDEX ON yearly (year);
    CREATE MATERIALIZED VIEW doubled AS SELECT year, events * 2 AS events FROM yearly; CREATE UNIQUE INDEX ON doubled (year);
    CREATE MATERIALIZED VIEW total AS SELECT count(*) AS events FROM event;";

const TWO_MONTHS_KEPT: &str = r#"{ "every": "1 month", "keep": "2 months" }"#;

fn table(name: &str) -> QualifiedName { QualifiedName { schema: "public".to_owned(), name: name.to_owned() } }

fn step(action: Action, relation: &str) -> Step { Step { action, relation: table(relation) } }

fn retirement() -> [Step; 4] { [step(Action::Detach, "event_old"), step(Action::Refresh, "yearly"), step(Action::Refresh, "doubled"), step(Action::Drop, "event_old")] }

fn decoded(text: &str) -> Result<Partitioning, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text)) }

fn steps(report: &Report) -> Vec<Step> { report.done.iter().filter(|step| step.action != Action::Analyze).cloned().collect() }

fn failures(report: &Report) -> Vec<(&Step, Option<&str>)> {
    report.left.iter().filter_map(|remainder| if let Remainder::Failed { step, source } = remainder { Some((step, source.code())) } else { None }).collect()
}

struct Maintained {
    database: Database,
    partitions: BTreeMap<QualifiedName, Partitioning>,
}

impl Maintained {
    async fn new(sql: &str, partitions: &[(&str, &str)]) -> Result<Self, Box<dyn Error>> {
        let partitions = partitions.iter().map(|(name, text)| decoded(text).map(|partitioning| (table(name), partitioning))).collect::<Result<_, _>>()?;
        let database = SharedServer::of_this_run()?.database("maintained").await?;
        database.execute(sql).await?;
        Ok(Self { database, partitions })
    }

    fn server(&self) -> Server<'_> { *self.database.server.server("tests") }

    const fn policy(&self) -> Policy<'_> { Policy { partitions: &self.partitions, .. } }

    async fn maintain(&self, policy: &Policy<'_>) -> Result<Report, PostgresError> { self.server().maintain(&self.database.name, policy, async |_, _| true).await }

    async fn settle(&self) -> Result<Report, Box<dyn Error>> {
        let report = self.maintain(&self.policy()).await?;
        failures(&report).is_empty().ok_or_else(|| format!("steps that failed: {:?}", report.left))?;
        Ok(report)
    }

    async fn has_2020(&self) -> Result<String, sqlx::Error> {
        const ROWS: &str =
            "SELECT concat_ws(' ', (SELECT count(*) FROM event WHERE at < '2021-01-01'), (SELECT count(*) FROM yearly WHERE year = 2020), (SELECT count(*) FROM doubled WHERE year = 2020),
            to_regclass('event_old'))";
        self.database.value(ROWS).await
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PARTITIONS]

#[tokio::test]
async fn a_caller_that_stops_after_each_step_reaches_the_end_of_a_retirement() -> Result<(), Box<dyn Error>> {
    let held = Maintained::new(EVENTS, &[("event", TWO_MONTHS_KEPT)]).await?;
    let mut done = Vec::new();
    for _ in 0..20 {
        let report = held.server().maintain(&held.database.name, &held.policy(), async |_, report| report.done.is_empty()).await?;
        assert!(report.done.len() <= 1, "more than one step in a call: {:?}", report.done);
        done.extend(steps(&report));
        let is_told = report.left.iter().any(|remainder| matches!(remainder, Remainder::UnidentifiedView { view, .. } if *view == table("total")));
        assert!(is_told, "{:?} for a view that cannot follow its table, before, during and after a retirement", report.left);
    }
    let created = done.iter().take_while(|step| step.action == Action::Create).count();
    assert_eq!((created, done.split_off(created)), (7, retirement().into()), "two months kept, this one and four ahead, then each step of the retirement once");
    held.database.execute("INSERT INTO event (at) VALUES (now() - interval '2 months'), (now()), (now() + interval '4 months')").await?;
    assert_eq!(held.has_2020().await?, "0 0 0", "rows of 2020 in the table and both views, and their partition");
    Ok(())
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
async fn a_table_takes_rows_of_now_and_of_the_time_ahead_after_one_call(#[case] key: &str, #[case] every: &str, #[case] now: &str, #[case] ahead: &str) -> Result<(), Box<dyn Error>> {
    let held = Maintained::new(&format!("CREATE TABLE sample (key {key} PRIMARY KEY) PARTITION BY RANGE (key)"), &[("sample", every)]).await?;
    held.settle().await?;
    Ok(held.database.execute(format!("INSERT INTO sample VALUES ({now}), ({ahead})")).await?)
}

#[rstest]
#[case::without_an_end(r#"{ "every": "1 hour" }"#, false)]
#[case::beyond_the_locks_of_the_server(r#"{ "every": "1 hour", "keep": "30 years" }"#, true)]
#[case::ahead_beyond_the_locks_of_the_server(r#"{ "every": "1 hour", "ahead": "30 years" }"#, true)]
#[tokio::test]
async fn years_without_partitions_get_one_and_the_present_comes_first(#[case] partitioning: &str, #[case] is_excessive: bool) -> Result<(), Box<dyn Error>> {
    const SAMPLE: &str = "CREATE TABLE sample (at timestamptz PRIMARY KEY) PARTITION BY RANGE (at);
        CREATE TABLE sample_old PARTITION OF sample FOR VALUES FROM ('2020-01-01 00:00+00') TO ('2020-02-01 00:00+00')";
    let held = Maintained::new(SAMPLE, &[("sample", partitioning)]).await?;
    let first = held.server().maintain(&held.database.name, &held.policy(), async |_, report| report.done.is_empty()).await?;
    assert_eq!(steps(&first).len(), 1, "steps of a call that ends after one");
    held.database.execute("INSERT INTO sample VALUES (now())").await?;
    let report = held.settle().await?;
    let refused = report.left.iter().any(|remainder| matches!(remainder, Remainder::UnfitTable { refusal: Refusal::Locks { .. }, .. }));
    assert_eq!(refused, is_excessive, "whether the declaration is named");
    held.database.execute("INSERT INTO sample VALUES ('2020-06-01'), ('2025-06-01'), (now() - interval '1 day'), (now() + interval '47 hours')").await?;
    let created = held.database.value::<i64>("SELECT count(*) FROM pg_inherits WHERE inhparent = 'sample'::regclass").await?;
    assert!(created < 110, "{created} partitions for two days in either direction and the years before");
    Ok(())
}

#[tokio::test]
async fn two_callers_that_create_the_same_partitions_at_once_both_succeed() -> Result<(), Box<dyn Error>> {
    let held = Maintained::new("CREATE TABLE visit (at timestamptz PRIMARY KEY) PARTITION BY RANGE (at)", &[("visit", r#"{ "every": "1 day", "ahead": "20 days" }"#)]).await?;
    let server = held.server();
    let creating = async || server.create_partitions(&held.database.name, &held.partitions, Duration::from_secs(30)).await;
    let (one, other) = both(creating(), creating()).await?;
    assert_eq!((failures(&one), failures(&other)), (vec![], vec![]), "steps that failed");
    Ok(held.database.execute("INSERT INTO visit SELECT now() + n * interval '1 day' FROM generate_series(0, 20) n").await?)
}

#[tokio::test]
async fn a_table_partitioned_by_its_ids_keeps_what_is_near_its_highest_one() -> Result<(), Box<dyn Error>> {
    const READINGS: &str = "CREATE TABLE reading (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY) PARTITION BY RANGE (id)";
    let held = Maintained::new(READINGS, &[("reading", r#"{ "every": 100, "keep": 250 }"#)]).await?;
    for rows in [300, 300, 250, 0] {
        held.settle().await?;
        held.database.execute(format!("INSERT INTO reading SELECT FROM generate_series(1, {rows})")).await?;
    }
    let kept = held.database.value::<Vec<i64>>("SELECT ARRAY[min(id), max(id)] FROM reading").await?;
    assert_eq!(kept, [600, 850], "first and last row, where a partition goes once its end is 250 below the highest ID");
    Ok(())
}

#[tokio::test]
async fn a_new_partition_belongs_to_the_owner_of_its_table_and_hides_the_rows_that_the_table_hides() -> Result<(), Box<dyn Error>> {
    const PARTITION: &str = "SELECT DISTINCT tableoid::regclass::text FROM letter";
    let held = Maintained::new("CREATE TABLE letter (at timestamptz NOT NULL, addressee text) PARTITION BY RANGE (at)", &[("letter", r#"{ "every": "1 month" }"#)]).await?;
    let [owner, reader] = ["owner", "reader"].map(|role| format!("{}_{role}", held.database.name));
    let guarded = format!(
        "CREATE ROLE {owner}; CREATE ROLE {reader} LOGIN PASSWORD '{PASSWORD}'; GRANT CREATE ON SCHEMA public TO {owner}; ALTER TABLE letter OWNER TO {owner};
         ALTER TABLE letter REPLICA IDENTITY FULL;
         ALTER TABLE letter ENABLE ROW LEVEL SECURITY; CREATE POLICY own ON letter FOR SELECT USING (addressee = 'reader')"
    );
    held.database.execute(guarded).await?;
    held.settle().await?;
    let updated = "UPDATE letter SET addressee = 'somebody' WHERE addressee = 'nobody'";
    held.database.execute(format!("INSERT INTO letter VALUES (now(), 'reader'), (now(), 'nobody'); CREATE PUBLICATION letters FOR TABLE letter; {updated}")).await?;
    let partition = held.database.value::<String>(PARTITION).await?;
    assert_eq!(held.database.value::<String>(format!("SELECT pg_get_userbyid(relowner)::text FROM pg_class WHERE oid = '{partition}'::regclass")).await?, owner, "owner of {partition}");
    held.database.execute(format!("GRANT SELECT ON letter, {partition} TO {reader}")).await?;
    let counting = AssertSqlSafe(format!("SELECT ARRAY[(SELECT count(*) FROM letter), (SELECT count(*) FROM {partition})]"));
    let counted = sqlx::query_scalar::<_, Vec<i64>>(counting).fetch_one(&mut held.database.login(&reader).await?).await?;
    assert_eq!(counted, [1, 0], "rows a reader sees in the table and in its partition alone");
    Ok(())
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
    let held = Maintained::new(sql, &[("sample", partitioning)]).await?;
    let report = held.maintain(&held.policy()).await?;
    let refused = report.left.into_iter().filter_map(|remainder| if let Remainder::UnfitTable { refusal, .. } = remainder { Some(refusal) } else { None }).collect_vec();
    assert_eq!((refused, report.done), (vec![expected], vec![]), "`{sql}` with `{partitioning}`");
    Ok(())
}

#[rstest]
#[case::hours_and_months(r#"{ "every": "1 month 3 days" }"#)]
#[case::minutes(r#"{ "every": "90 minutes" }"#)]
#[case::nothing(r#"{ "every": "0 days" }"#)]
#[case::time_and_count(r#"{ "every": "1 month", "keep": 12 }"#)]
#[case::unknown_field(r#"{ "every": "1 month", "retain": "1 year" }"#)]
fn a_partitioning_without_one_unit_is_no_declaration(#[case] text: &str) {
    assert_matches!(decoded(text), Err(_), "`{text}`");
}

// --- [RETIREMENT]

#[tokio::test]
async fn a_retirement_held_up_by_a_long_query_blocks_nobody_and_ends_in_a_later_call() -> Result<(), Box<dyn Error>> {
    let held = Maintained::new(EVENTS, &[("event", TWO_MONTHS_KEPT)]).await?;
    let policy = Policy { lock_timeout: Duration::from_millis(500), ..held.policy() };
    let mut reading = held.database.pool.begin().await?;
    sqlx::raw_sql("SELECT count(*) FROM event").execute(&mut *reading).await?;
    let held_up = held.maintain(&policy).await?;
    assert_eq!((steps(&held_up).len(), failures(&held_up)), (7, vec![(&step(Action::Detach, "event_old"), Some("55P03"))]), "partitions created beside an open query, and what it holds up");
    held.database.execute("SET LOCAL statement_timeout = '2s'; INSERT INTO event DEFAULT VALUES; SELECT count(*) FROM event").await?;
    reading.commit().await?;
    assert_eq!((steps(&held.maintain(&policy).await?), held.has_2020().await?), (retirement().into(), "0 0 0".to_owned()), "steps after the query ended, and what is left of 2020");
    Ok(())
}

#[tokio::test]
async fn a_partition_whose_rows_another_table_refers_to_stays_and_holds_up_no_other_table() -> Result<(), Box<dyn Error>> {
    const FURTHER: &str = "CREATE TABLE receipt (event bigint, at timestamptz, FOREIGN KEY (event, at) REFERENCES event); INSERT INTO receipt SELECT id, at FROM event;
        CREATE TABLE visit (at timestamptz) PARTITION BY RANGE (at); CREATE TABLE visit_old PARTITION OF visit FOR VALUES FROM ('2020-01-01') TO ('2020-02-01');";
    let held = Maintained::new(&format!("{EVENTS}{FURTHER}"), &[("event", TWO_MONTHS_KEPT), ("visit", TWO_MONTHS_KEPT)]).await?;
    let report = held.maintain(&held.policy()).await?;
    assert_eq!(failures(&report), [(&step(Action::Detach, "event_old"), Some("23503"))], "steps that failed");
    assert_eq!((steps(&report).last(), held.has_2020().await?), (Some(&step(Action::Drop, "visit_old")), "1 1 1 event_old".to_owned()), "last step, and what is left of 2020");
    Ok(())
}

#[tokio::test]
async fn the_owner_of_a_table_finds_a_partition_again_whose_retirement_was_interrupted_anywhere() -> Result<(), Box<dyn Error>> {
    const RECORDS: &str = "CREATE TABLE record (stream text, position bigint) PARTITION BY RANGE (stream, position); CREATE TABLE record_a PARTITION OF record FOR VALUES FROM ('a', 0) TO ('a', 10);
        CREATE TABLE record_b PARTITION OF record FOR VALUES FROM ('b', 0) TO ('b', 10); INSERT INTO record VALUES ('a', 1), ('b', 1)";
    const STATE: &str = "SELECT concat_ws(' ', (SELECT count(*) FROM record), to_regclass('record_a'))";
    let database = SharedServer::of_this_run()?.database("retiring").await?;
    let [owner, reader] = ["owner", "reader"].map(|role| format!("{}_{role}", database.name));
    let owned = ["record", "record_a", "record_b"].map(|table| format!("ALTER TABLE {table} OWNER TO {owner}")).join("; ");
    database.execute(format!("CREATE ROLE {owner} LOGIN PASSWORD '{PASSWORD}'; CREATE ROLE {reader} LOGIN PASSWORD '{PASSWORD}'; {RECORDS}; {owned}")).await?;
    let (record, leaving) = (table("record"), table("record_a"));
    let retire_as = async |role: &str, partition: &QualifiedName| retire(&mut database.login(role).await?, &record, partition).await;
    assert_matches!(retire_as(&reader, &leaving).await, Err(refused) if refused.kind() == ErrorKind::PermissionDenied, "a login that may not change the table");
    assert_matches!(retire_as(&owner, &record).await, Err(refused) if refused.kind() == ErrorKind::InvalidInput, "a table that is no partition of the other");
    let pending = async || retiring(&mut *database.pool.acquire().await?, &record).await;
    let stands = async |cut: &str| {
        let (state, pending) = (database.value::<String>(STATE).await?, pending().await?);
        assert!(state != "1 record_a" || pending == [leaving.clone()], "rows are gone after `{cut}`, and nothing names the partition that leaves");
        Ok(())
    };
    database.cut_at_each_statement(async || retire_as(&owner, &leaving).await, stands).await?;
    assert_eq!((database.value::<String>(STATE).await?, pending().await?), ("1".to_owned(), vec![]), "rows, the partition and what is still leaving");
    Ok(retire_as(&owner, &leaving).await?)
}

// --- [LOCK]

#[tokio::test]
async fn whoever_changes_a_database_waits_for_no_long_step_and_keeps_no_partition_from_being_created() -> Result<(), Box<dyn Error>> {
    const SLOW: &str = "CREATE FUNCTION pause() RETURNS int LANGUAGE sql AS 'SELECT 1'; CREATE MATERIALIZED VIEW slow AS SELECT count(*) AS events, public.pause() AS paused FROM event;
        CREATE UNIQUE INDEX ON slow (events); CREATE OR REPLACE FUNCTION pause() RETURNS int LANGUAGE sql AS 'SELECT 1 FROM pg_sleep(600)'";
    const LOST_WATCH: &str =
        r"coalesce(bool_or(pg_terminate_backend(pid)), false) FROM pg_stat_activity WHERE datname = current_database() AND query ~ '^\s*SELECT EXISTS \(SELECT FROM pg_catalog.pg_locks'";
    let held = Maintained::new(&format!("{EVENTS}{SLOW}"), &[("event", TWO_MONTHS_KEPT)]).await?;
    let mut changing = held.database.pool.acquire().await?;
    let guard = LOCK.acquire(&mut *changing).await?;
    let beside = held.maintain(&held.policy()).await?;
    assert_eq!(beside.done.iter().map(|step| step.action).dedup_with_count().collect_vec(), [(7, Action::Create)], "steps beside a change of the schema");
    assert_matches!(beside.left.as_slice(), [Remainder::Locked], "what is left beside it");
    guard.release_now().await?;

    let refreshing = Notify::new();
    let slow = step(Action::Refresh, "slow");
    let announced = async |step: &Step, _: &Report| {
        (*step == slow).then(|| refreshing.notify_one());
        true
    };
    let waiting = async {
        refreshing.notified().await;
        until(&held.database.pool, "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND query ~ '^REFRESH .*slow' AND wait_event = 'PgSleep')").await?;
        until(&held.database.pool, LOST_WATCH).await?;
        Ok(LOCK.acquire(&mut *changing).await?.release_now().await.map(drop)?)
    };
    let (server, policy) = (held.server(), held.policy());
    let maintaining = async { Ok::<_, Box<dyn Error>>(server.maintain(&held.database.name, &policy, announced).await?) };
    let (report, ()) = timeout(Duration::from_secs(60), both(maintaining, waiting)).await??;
    assert_matches!(report.left.last(), Some(Remainder::Locked), "end of a call that somebody waits for");
    assert_eq!((failures(&report), report.done.contains(&step(Action::Drop, "event_old"))), (vec![], false), "steps that failed, and a partition whose view is out of date");
    Ok(())
}

// --- [SPACE]

#[tokio::test]
async fn unused_space_is_given_back_once_a_table_can_be_repacked_and_nobody_else_maintains_the_database() -> Result<(), Box<dyn Error>> {
    const TABLES: &str = "
        CREATE TABLE bulky (id int PRIMARY KEY, note text); INSERT INTO bulky SELECT n, repeat('x', 1000) FROM generate_series(1, 30000) n; DELETE FROM bulky WHERE id % 10 <> 0;
        CREATE TABLE sparse (id int PRIMARY KEY, note text) WITH (fillfactor = 10); INSERT INTO sparse SELECT n, repeat('x', 700) FROM generate_series(1, 3000) n;
        CREATE TABLE wide (id int PRIMARY KEY, note text); ALTER TABLE wide ALTER note SET STORAGE PLAIN; INSERT INTO wide SELECT n, repeat('x', 4500) FROM generate_series(1, 3000) n;
        ALTER TABLE bulky REPLICA IDENTITY FULL";
    let (held, bulky) = (Maintained::new(TABLES, &[]).await?, table("bulky"));
    let repacking = Repacking { unused_space: Fraction::try_from(0.3)?, free_bytes: Some(1 << 30) };
    let policy = Policy { repacking: Some(repacking), lock_timeout: Duration::from_secs(30), .. };
    let bytes = async || held.database.value::<i64>("SELECT pg_relation_size('bulky')").await;
    held.database.execute("VACUUM bulky, sparse, wide").await?;
    let before = bytes().await?;

    assert_matches!(held.maintain(&policy).await?.left.first(), Some(Remainder::MissingIndex { step }) if step.relation == bulky, "with the whole row as its identity");
    held.database.execute("ALTER TABLE bulky REPLICA IDENTITY DEFAULT").await?;
    assert_eq!(sqlstate(held.database.execute("CREATE UNIQUE INDEX CONCURRENTLY broken ON bulky (note)").await)?.as_deref(), Some("23505"), "a concurrent build over equal rows");
    assert_matches!(held.maintain(&policy).await?.left.first(), Some(Remainder::InvalidIndex { index, is_building: false, .. }) if index == "public.broken", "beside what a failed build left");
    held.database.execute("DROP INDEX broken").await?;
    let unknown = Policy { repacking: Some(Repacking { free_bytes: None, ..repacking }), ..policy };
    let outside = Server { container: None, ..held.server() }.maintain(&held.database.name, &unknown, async |_, _| true).await?;
    assert_matches!(outside.left.first(), Some(Remainder::InsufficientDisk { free_bytes: None, .. }), "without a word on the free disk of a server outside of a container");
    assert_eq!(bytes().await?, before, "bytes of the table before it could be repacked");

    let beside = async |_: &Step, _: &Report| held.maintain(&policy).await.is_ok_and(|report| matches!(report.left.as_slice(), [Remainder::Locked]));
    let repacked = held.server().maintain(&held.database.name, &policy, beside).await?;
    assert_matches!(repacked.done.as_slice(), [Step { action: Action::Repack { .. }, relation }] if *relation == bulky, "beside a second call, which finds the database locked");
    let after = bytes().await?;
    assert!(after < before / 5, "{after} of {before} bytes are left for a tenth of the rows");
    assert_eq!(held.maintain(&policy).await?.done, [], "steps of a call right after it");
    Ok(())
}

#[tokio::test]
async fn a_partitioned_table_is_repacked_in_each_partition_by_the_order_of_its_index() -> Result<(), Box<dyn Error>> {
    const SALES: &str = "CREATE TABLE sale (id int, sold date, PRIMARY KEY (id, sold)) PARTITION BY RANGE (sold);
        CREATE TABLE sale_25 PARTITION OF sale FOR VALUES FROM ('2025-01-01') TO ('2026-01-01'); CREATE TABLE sale_26 PARTITION OF sale FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
        CREATE INDEX sale_by_day ON sale (sold); INSERT INTO sale SELECT n, date '2025-12-31' - n FROM generate_series(1, 300) n; INSERT INTO sale VALUES (1, '2026-05-01');";
    const FILES: &str = "SELECT array_agg(pg_relation_filenode(relid)::bigint) FROM pg_partition_tree('sale') WHERE isleaf";
    let held = Maintained::new(SALES, &[]).await?;
    let before = held.database.value::<Vec<i64>>(FILES).await?;
    held.server().repack(&held.database.name, "sale", Some("sale_by_day"), Duration::from_secs(30)).await?;
    let after = held.database.value::<Vec<i64>>(FILES).await?;
    assert_eq!((after.len(), after.iter().filter(|file| before.contains(file)).count()), (2, 0), "partitions, and those still in the file they had");
    assert_eq!(held.database.value::<i32>("SELECT id FROM sale_25 ORDER BY ctid LIMIT 1").await?, 300, "the row that lies first");
    Ok(())
}

// --- [COLLATIONS]

#[tokio::test]
async fn text_sorted_by_an_older_locale_is_found_again_after_a_refresh_that_was_cut_and_repeated() -> Result<(), Box<dyn Error>> {
    const ITEMS: &str = "
        CREATE COLLATION house (provider = icu, locale = 'und');
        CREATE TYPE span AS RANGE (SUBTYPE = text, COLLATION = house);
        CREATE TABLE item (id int PRIMARY KEY, name text COLLATE house, label text, code text COLLATE house, spans span[], CONSTRAINT item_code EXCLUDE USING btree (code WITH =));
        CREATE INDEX item_name ON item (name);
        CREATE INDEX item_label ON item (label);
        CREATE INDEX item_spans ON item (spans);
        INSERT INTO item SELECT n, 'item' || n, 'label' || n, 'code' || n, ARRAY[span('item' || n, NULL)] FROM generate_series(1, 2000) n;";
    const UPGRADED: &str = "
        UPDATE pg_collation SET colllocale = 'und-u-kn-true', collversion = '1' WHERE collname = 'house';
        UPDATE pg_database SET datcollversion = '1' WHERE datname = current_database();";
    const FILES: &str = "SELECT relname::text, pg_relation_filenode(oid)::bigint FROM pg_class WHERE relkind = 'i' AND relnamespace = 'public'::regnamespace";
    let app = App::open().await?;
    sqlx::raw_sql(ITEMS).execute(&mut app.login(&app.roles.writer).await?).await?;
    let matches = async || {
        let mut session = app.login(&app.roles.writer).await?;
        sqlx::raw_sql("SET enable_seqscan = off").execute(&mut session).await?;
        let found = "SELECT sum((SELECT count(*) FROM item WHERE name = 'item' || n))::bigint FROM generate_series(1, 2000) n";
        sqlx::query_scalar::<_, i64>(found).fetch_one(&mut session).await
    };
    let files = async || sqlx::query_as::<_, (String, i64)>(FILES).fetch_all(&app.pool).await.map(BTreeMap::from_iter);
    let before = files().await?;
    app.execute(UPGRADED).await?;
    assert_ne!(matches().await?, 2_000, "rows the older order still finds");
    let mut holder = app.pool.begin().await?;
    sqlx::raw_sql("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; SELECT FROM pg_class").execute(&mut *holder).await?;
    let cutting = async {
        until(&app.pool, "EXISTS (SELECT FROM pg_index WHERE NOT indisvalid)").await?;
        app.execute("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND query LIKE 'REINDEX%'").await?;
        Ok::<_, Box<dyn Error>>(holder.rollback().await?)
    };
    let (interrupted, cut) = tokio::join!(app.reconcile(app.spec()), cutting);
    cut.map_err(|late| format!("{late}, {interrupted:?}"))?;
    assert!(interrupted.is_err(), "a refresh whose session ended reports it");
    app.reconcile(app.spec()).await?;
    let after = files().await?;
    let kept = before.iter().filter(|(index, file)| after.get(*index) == Some(file)).map(|(index, _)| index.as_str()).collect::<Vec<_>>();
    assert_eq!((after.keys().collect::<Vec<_>>(), kept), (before.keys().collect::<Vec<_>>(), vec!["item_pkey"]), "every index is there once, and those over text are new");
    assert_eq!((matches().await?, app.left(app.spec()).await?), (2_000, None), "rows found through the index, and the next plan");
    Ok(())
}
