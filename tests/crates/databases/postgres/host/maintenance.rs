use core::{assert_matches, error::Error, time::Duration};
use std::collections::BTreeMap;

use itertools::Itertools;
use rstest::rstest;
use tokio::sync::Notify;
use tokio::time::timeout;
use zirbana_postgres::installation::{Fraction, QualifiedName};
use zirbana_postgres::maintenance::{Action, Obstacle, Policy, Remainder, Repacking, Report, Step};
use zirbana_postgres::partitions::{Partitioning, Refusal};
use zirbana_postgres::schema::versions::LOCK;
use zirbana_postgres::{Connection, Hosting, PostgresError, Server};
use zirbana_postgres_tests::{Database, PASSWORD, SharedServer, both, sqlstate, until};

use super::App;

// --- [VALUES] --------------------------------------------------------------------------

const EVENTS: &str = "
    CREATE TABLE event (id bigint GENERATED ALWAYS AS IDENTITY, at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY (id, at)) PARTITION BY RANGE (at);
    CREATE TABLE event_old PARTITION OF event FOR VALUES FROM ('2020-01-01 00:00+00') TO ('2020-02-01 00:00+00');
    INSERT INTO event (at) VALUES ('2020-01-05 00:00+00');
    CREATE VIEW year AS SELECT extract(year FROM at)::int AS year FROM event;
    CREATE MATERIALIZED VIEW yearly AS SELECT year, count(*) AS events FROM year GROUP BY year; CREATE UNIQUE INDEX ON yearly (year);
    CREATE MATERIALIZED VIEW doubled AS SELECT year, events * 2 AS events FROM yearly; CREATE UNIQUE INDEX ON doubled (year);
    CREATE MATERIALIZED VIEW total AS SELECT count(*) AS events FROM event;";

const VISITS: &str = "CREATE TABLE visit (at timestamptz) PARTITION BY RANGE (at); CREATE TABLE visit_old PARTITION OF visit FOR VALUES FROM ('2020-01-01') TO ('2020-02-01');";
const SINCE_2020: &str = "CREATE TABLE sample_old PARTITION OF sample FOR VALUES FROM ('2020-01-01 00:00+00') TO ('2020-02-01 00:00+00')";
const YEARS_APART: &str = "('2020-06-01'), ('2025-06-01'), (now() - interval '1 day'), (now() + interval '47 hours')";
const TWO_MONTHS_KEPT: &str = r#"{ "every": "1 month", "keep": "2 months" }"#;

// --- [TYPES] ---------------------------------------------------------------------------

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
    async fn step(&self) -> Result<Report, PostgresError> { self.server().maintain(&self.database.name, &self.policy(), async |_, report| report.done.is_empty()).await }

    async fn settle(&self) -> Result<Report, PostgresError> {
        let report = self.maintain(&self.policy()).await?;
        assert_eq!(failures(&report), [], "steps that failed");
        Ok(report)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decoded(text: &str) -> Result<Partitioning, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text)) }
fn steps(report: &Report) -> Vec<Step> { report.done.iter().filter(|step| step.action != Action::Analyze).cloned().collect() }

fn failures(report: &Report) -> Vec<(&Step, Option<&str>)> {
    report.left.iter().filter_map(|remainder| if let Remainder::Failed { step, source } = remainder { Some((step, source.code())) } else { None }).collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn table(name: &str) -> QualifiedName { QualifiedName { schema: "public".to_owned(), name: name.to_owned() } }
fn step(action: Action, relation: &str) -> Step { Step { action, relation: table(relation) } }
fn retirement() -> [Step; 4] { [step(Action::Detach, "event_old"), step(Action::Refresh, "yearly"), step(Action::Refresh, "doubled"), step(Action::Drop, "event_old")] }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PARTITIONS]

#[rstest]
#[case::timestamptz("timestamptz", r#"{ "every": "1 month" }"#, "now()", "(now() + interval '4 months')")]
#[case::timestamp("timestamp", r#"{ "every": "P1M" }"#, "now() AT TIME ZONE 'UTC'", "((now() + interval '4 months') AT TIME ZONE 'UTC')")]
#[case::date("date", r#"{ "every": "1 week", "ahead": "1 year" }"#, "(now() AT TIME ZONE 'UTC')::date", "(((now() + interval '1 year') AT TIME ZONE 'UTC')::date)")]
#[case::hours_reach_two_days("timestamptz", r#"{ "every": "6 hours" }"#, "now()", "(now() + interval '2 days')")]
#[case::uuid("uuid", r#"{ "every": "1 day" }"#, "uuidv7()", "(uuidv7(interval '4 days'))")]
#[case::identity_that_starts_late("bigint GENERATED BY DEFAULT AS IDENTITY (START 5000000000)", r#"{ "every": 1000 }"#, "DEFAULT", "(5000004000)")]
#[case::identity_near_the_end_of_its_type("int GENERATED BY DEFAULT AS IDENTITY (START 2147000000)", r#"{ "every": 1000000 }"#, "DEFAULT", "(2147483647)")]
#[case::ids_kept_as_far_as_250_below_the_highest("bigint GENERATED BY DEFAULT AS IDENTITY", r#"{ "every": 100, "keep": 250 }"#, "DEFAULT", "(150), (250), (450)", _, _, 2)]
#[case::ids_below_a_partition_that_ends_at_the_last_number(
    "bigint GENERATED BY DEFAULT AS IDENTITY",
    r#"{ "every": 1000 }"#,
    "DEFAULT",
    "(2500), (3500)",
    "CREATE TABLE sample_old PARTITION OF sample FOR VALUES FROM (3000) TO (9223372036854775807)"
)]
#[case::months_that_are_kept("timestamptz", TWO_MONTHS_KEPT, "now()", "(now() - interval '2 months'), (now() + interval '4 months')", SINCE_2020)]
#[case::years_without_partitions("timestamptz", r#"{ "every": "1 hour" }"#, "now()", YEARS_APART, SINCE_2020)]
#[case::kept_beyond_the_locks_of_the_server("timestamptz", r#"{ "every": "1 hour", "keep": "30 years" }"#, "now()", YEARS_APART, SINCE_2020, true)]
#[case::ahead_beyond_the_locks_of_the_server("timestamptz", r#"{ "every": "1 hour", "ahead": "30 years" }"#, "now()", YEARS_APART, SINCE_2020, true)]
#[tokio::test]
async fn a_table_takes_rows_of_now_after_one_step_then_of_its_whole_window_in_partitions_that_are_guarded_as_itself(
    #[case] key: &str,
    #[case] partitioning: &str,
    #[case] now: &str,
    #[case] window: &str,
    #[case(default("SELECT 1"))] existing: &str,
    #[case(default(false))] is_excessive: bool,
    #[case(default(0))] retired: i64,
) -> Result<(), Box<dyn Error>> {
    const GUARDED: &str = "ALTER TABLE sample ENABLE ROW LEVEL SECURITY; ALTER TABLE sample REPLICA IDENTITY FULL;
        DO $$ BEGIN EXECUTE format('CREATE ROLE %1$I; GRANT CREATE ON SCHEMA public TO %1$I; ALTER TABLE sample OWNER TO %1$I', current_database() || '_owner'); END $$";
    const PARTITIONS: &str = "
        SELECT ARRAY[count(*), count(*) FILTER (WHERE (made.relowner, made.relrowsecurity, made.relreplident) <> (parent.relowner, parent.relrowsecurity, parent.relreplident))]
        FROM pg_inherits JOIN pg_class made ON made.oid = inhrelid JOIN pg_class parent ON parent.oid = inhparent WHERE parent.relname = 'sample' AND made.relname <> 'sample_old'";
    let held = Maintained::new(&format!("CREATE TABLE sample (key {key} PRIMARY KEY) PARTITION BY RANGE (key); {existing}; {GUARDED}"), &[("sample", partitioning)]).await?;
    let first = held.step().await?;
    let is_named = first.left.iter().any(|remainder| matches!(remainder, Remainder::UnfitTable { refusal: Refusal::Locks { .. }, .. }));
    assert_eq!((first.done.len(), is_named), (1, is_excessive), "steps of a call that ends after one, and whether it names a declaration of too many partitions");
    held.database.execute(format!("INSERT INTO sample VALUES ({now})")).await?;
    both(held.settle(), held.settle()).await?;
    held.database.execute(format!("INSERT INTO sample VALUES {window}")).await?;
    let rows = async || held.database.value::<i64>("SELECT count(*) FROM sample").await;
    let before = rows().await?;
    held.settle().await?;
    assert_eq!(before - rows().await?, retired, "rows that went with their partitions");
    let partitions = held.database.value::<Vec<i64>>(PARTITIONS).await?;
    assert_matches!(partitions.as_slice(), [..110, 0], "partitions, where the years before the last days need one, and how many have another owner, row security or replica identity than the table");
    Ok(())
}

#[rstest]
#[case::absent("SELECT 1", r#"{ "every": "1 month" }"#, Refusal::Absent)]
#[case::by_list("CREATE TABLE sample (at date) PARTITION BY LIST (at)", r#"{ "every": "1 month" }"#, Refusal::Unpartitioned)]
#[case::by_two_columns("CREATE TABLE sample (at date, id int) PARTITION BY RANGE (at, id)", r#"{ "every": "1 month" }"#, Refusal::Unpartitioned)]
#[case::number_by_time("CREATE TABLE sample (id int) PARTITION BY RANGE (id)", r#"{ "every": "1 month" }"#, Refusal::Key { data_type: "int4".to_owned() })]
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
fn a_partitioning_without_one_unit_is_no_declaration(#[case] text: &str) {
    assert_matches!(decoded(text), Err(_), "`{text}`");
}

// --- [RETIREMENT]

#[rstest]
#[case::by_a_long_query("BEGIN; SELECT count(*) FROM event", "COMMIT", "55P03")]
#[case::by_a_table_that_refers_to_its_rows(
    "CREATE TABLE receipt (event bigint, at timestamptz, FOREIGN KEY (event, at) REFERENCES event); INSERT INTO receipt SELECT id, at FROM event",
    "DROP TABLE receipt",
    "23503"
)]
#[tokio::test]
async fn a_retirement_that_is_held_up_blocks_nobody_and_ends_step_by_step_once_that_is_over(
    #[case] hold: &'static str,
    #[case] release: &'static str,
    #[case] code: &str,
) -> Result<(), Box<dyn Error>> {
    const REST: &str = "SELECT concat_ws(' ', (SELECT count(*) FROM event WHERE at < '2021-01-01'), (SELECT count(*) FROM yearly WHERE year = 2020), (SELECT count(*) FROM doubled WHERE year = 2020),
        to_regclass('event_old'))";
    let held = Maintained::new(&format!("{EVENTS}{VISITS}"), &[("event", TWO_MONTHS_KEPT), ("visit", TWO_MONTHS_KEPT)]).await?;
    let mut holder = held.database.pool.acquire().await?;
    sqlx::raw_sql(hold).execute(&mut *holder).await?;
    let report = held.maintain(&Policy { lock_timeout: Duration::from_millis(500), ..held.policy() }).await?;
    let (created, retired): (Vec<_>, Vec<_>) = steps(&report).into_iter().partition(|step| step.action == Action::Create);
    let of_visits = [step(Action::Detach, "visit_old"), step(Action::Drop, "visit_old")];
    assert_eq!((created.len(), retired.as_slice()), (14, of_visits.as_slice()), "partitions of two months kept, this one and four ahead in both tables, and what else is done meanwhile");
    assert_eq!(failures(&report), [(&step(Action::Detach, "event_old"), Some(code))], "what is held up");
    held.database.execute("SET LOCAL statement_timeout = '2s'; INSERT INTO event DEFAULT VALUES; SELECT count(*) FROM event").await?;

    sqlx::raw_sql(release).execute(&mut *holder).await?;
    let mut retired = Vec::new();
    loop {
        let report = held.step().await?;
        let is_told = report.left.iter().any(|remainder| matches!(remainder, Remainder::Obstructed { step: left, obstacle: Obstacle::MissingIndex } if *left == step(Action::Refresh, "total")));
        assert!(is_told, "{:?} for a view that cannot follow its table, during and after a retirement", report.left);
        if report.done.is_empty() {
            break;
        }
        retired.extend(steps(&report));
    }
    assert_eq!((retired, held.database.value::<String>(REST).await?), (retirement().into(), "0 0 0".to_owned()), "each step once, then rows of 2020 in the table and both views, and their partition");
    Ok(())
}

#[tokio::test]
async fn a_view_waits_for_the_view_it_reads_whose_refresh_failed() -> Result<(), Box<dyn Error>> {
    const FRAGILE: &str = "CREATE FUNCTION checked(int) RETURNS int LANGUAGE sql AS 'SELECT $1'; CREATE MATERIALIZED VIEW read AS SELECT public.checked(count(*)::int) AS events FROM year;
        CREATE UNIQUE INDEX ON read (events); CREATE MATERIALIZED VIEW reader AS SELECT events FROM read; CREATE UNIQUE INDEX ON reader (events);
        CREATE OR REPLACE FUNCTION checked(int) RETURNS int LANGUAGE sql AS 'SELECT $1 / 0'";
    let held = Maintained::new(&format!("{EVENTS}{FRAGILE}"), &[("event", TWO_MONTHS_KEPT)]).await?;
    let report = held.maintain(&held.policy()).await?;
    assert_eq!(failures(&report), [(&step(Action::Refresh, "read"), Some("22012"))], "what failed");
    assert_eq!([step(Action::Refresh, "reader"), step(Action::Drop, "event_old")].map(|later| report.done.contains(&later)), [false; 2], "whether what needs the view went on without it");
    held.database.execute("CREATE OR REPLACE FUNCTION checked(int) RETURNS int LANGUAGE sql AS 'SELECT $1'").await?;
    held.settle().await?;
    assert_eq!(held.database.value::<String>("SELECT concat_ws(' ', (SELECT events FROM reader), to_regclass('event_old'))").await?, "0", "rows of the dropped partition in the later view");
    Ok(())
}

#[tokio::test]
async fn a_cut_detachment_ends_as_its_table_is_declared_now_also_for_an_administrator_who_is_no_superuser() -> Result<(), Box<dyn Error>> {
    let mut held = Maintained::new(&format!("{VISITS}; INSERT INTO visit VALUES ('2020-01-05')"), &[("visit", TWO_MONTHS_KEPT)]).await?;
    let (name, [administrator, owner]) = (&held.database.name, ["administrator", "tables"].map(|role| format!("{}_{role}", held.database.name)));
    let owned = ["DATABASE", "TABLE", "TABLE"].iter().zip([name, "visit", "visit_old"]).map(|(kind, object)| format!("ALTER {kind} {object} OWNER TO {owner}")).join("; ");
    let roles = format!("CREATE ROLE {administrator} LOGIN CREATEROLE PASSWORD '{PASSWORD}'; SET ROLE {administrator}; CREATE ROLE {owner}; RESET ROLE");
    held.database.execute(format!("{roles}; GRANT CREATE ON SCHEMA public TO {owner}; {owned}")).await?;
    let maintain = async |held: &Maintained| {
        let server = held.server();
        let hosted = Server { administrator: Connection { user: &administrator, ..server.administrator }, hosting: Hosting::Managed, container: None, ..server };
        hosted.maintain(&held.database.name, &Policy { lock_timeout: Duration::from_millis(500), ..held.policy() }, async |_, _| true).await
    };
    let mut reader = held.database.pool.begin().await?;
    sqlx::raw_sql("SELECT count(*) FROM visit").execute(&mut *reader).await?;
    assert_eq!(failures(&maintain(&held).await?), [(&step(Action::Detach, "visit_old"), Some("55P03"))], "a detachment that waits for a reader");
    reader.rollback().await?;

    let declared = held.partitions.insert(table("visit"), decoded(r#"{ "every": "1 year", "keep": "100 years" }"#)?);
    let kept = maintain(&held).await?;
    let rows = async || held.database.value::<i64>("SELECT count(*) FROM visit").await;
    assert_eq!((failures(&kept), kept.done.contains(&step(Action::Retain, "visit_old")), rows().await?), (vec![], true, 1), "a table that keeps its rows from now on");
    held.partitions.extend(declared.map(|former| (table("visit"), former)));
    let retired = maintain(&held).await?;
    let steps = [step(Action::Detach, "visit_old"), step(Action::Drop, "visit_old")].map(|step| retired.done.contains(&step));
    assert_eq!((failures(&retired), steps, held.database.value::<i64>("SELECT count(*) FROM visit").await?), (vec![], [true; 2], 0), "the same table with its former declaration");
    Ok(())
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
        CREATE SCHEMA observed; CREATE TABLE observed.bulky (id int PRIMARY KEY, note text);
        INSERT INTO observed.bulky SELECT n, repeat('x', 1000) FROM generate_series(1, 30000) n; DELETE FROM observed.bulky WHERE id % 10 <> 0;
        CREATE TABLE sparse (id int PRIMARY KEY, note text) WITH (fillfactor = 10); INSERT INTO sparse SELECT n, repeat('x', 700) FROM generate_series(1, 3000) n;
        CREATE TABLE wide (id int PRIMARY KEY, note text); ALTER TABLE wide ALTER note SET STORAGE PLAIN; INSERT INTO wide SELECT n, repeat('x', 4500) FROM generate_series(1, 3000) n;
        ALTER TABLE observed.bulky REPLICA IDENTITY FULL";
    let (held, bulky) = (Maintained::new(TABLES, &[]).await?, QualifiedName { schema: "observed".to_owned(), ..table("bulky") });
    let repacking = Repacking { unused_space: Fraction::try_from(0.3)?, free_bytes: Some(1 << 30) };
    let policy = Policy { repacking: Some(repacking), lock_timeout: Duration::from_secs(30), .. };
    let bytes = async || held.database.value::<i64>("SELECT pg_relation_size('observed.bulky')").await;
    held.database.execute("VACUUM observed.bulky, sparse, wide").await?;
    let before = bytes().await?;

    assert_matches!(held.maintain(&policy).await?.left.first(), Some(Remainder::Obstructed { step, obstacle: Obstacle::MissingIndex }) if step.relation == bulky, "with the whole row as its identity");
    held.database.execute("ALTER TABLE observed.bulky REPLICA IDENTITY DEFAULT").await?;
    assert_eq!(sqlstate(held.database.execute("CREATE UNIQUE INDEX CONCURRENTLY broken ON observed.bulky (note)").await)?.as_deref(), Some("23505"), "a concurrent build over equal rows");
    let beside = held.maintain(&policy).await?;
    assert_matches!(beside.left.first(), Some(Remainder::Obstructed { obstacle: Obstacle::InvalidIndex { index, is_building: false }, .. }) if index == "observed.broken", "beside a failed build");
    held.database.execute("DROP INDEX observed.broken").await?;
    let unknown = Policy { repacking: Some(Repacking { free_bytes: None, ..repacking }), ..policy };
    let outside = Server { container: None, ..held.server() }.maintain(&held.database.name, &unknown, async |_, _| true).await?;
    assert_matches!(
        outside.left.first(),
        Some(Remainder::Obstructed { obstacle: Obstacle::InsufficientDisk { free_bytes: None, .. }, .. }),
        "without a word on the free disk of a server outside of a container"
    );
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
    const INDEXES: &str = "SELECT string_agg(relname, ' ' ORDER BY relname) FROM pg_index JOIN pg_class ON oid = indexrelid WHERE relnamespace = 'public'::regnamespace AND indisvalid";
    let app = App::open().await?;
    sqlx::raw_sql(ITEMS).execute(&mut app.login(&app.roles.writer).await?).await?;
    let matches = async || {
        let mut session = app.login(&app.roles.writer).await?;
        sqlx::raw_sql("SET enable_seqscan = off").execute(&mut session).await?;
        let found = "SELECT sum((SELECT count(*) FROM item WHERE name = 'item' || n))::bigint FROM generate_series(1, 2000) n";
        sqlx::query_scalar::<_, i64>(found).fetch_one(&mut session).await
    };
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
    assert_eq!(app.value::<String>(INDEXES).await?, "item_code item_label item_name item_pkey item_spans", "every index is there once");
    assert_eq!((matches().await?, app.left(app.spec()).await?), (2_000, None), "rows found through the index, and the next plan");
    Ok(())
}
