use core::{assert_matches, cell::Cell, error::Error, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Itertools, chain, iproduct};
use rstest::rstest;
use sqlx::{AssertSqlSafe, PgPool};
use tokio::time::Instant;
use zirbana_postgres::PostgresError;
use zirbana_postgres::hazards::{InvalidRenames, Renamed, Renames};
use zirbana_postgres::installation::QualifiedName;
use zirbana_postgres::maintenance::{self, Action, Policy, Remainder};
use zirbana_postgres::schema::backfill::{Backfill, Batch, Obstruction};
use zirbana_postgres::schema::catalog::{Catalog, Kind, Scope};
use zirbana_postgres::schema::changes::{Changes, Fill, Mode, Step};
use zirbana_postgres::schema::execution::Limits;
use zirbana_postgres::schema::renames::{Due, Limitation};
use zirbana_postgres::schema::versions::{LOCK, Records, SCHEMA, State, Version};
use zirbana_postgres_tests::{Database, PASSWORD, SharedServer, sqlstate};

use super::{converted, id, renames, same};

// --- [TYPES] ---------------------------------------------------------------------------

struct Release {
    database: Database,
    blank: Database,
    declared: Catalog,
    renames: Renames,
    needed: &'static [&'static str],
    limits: Limits = Limits { .. },
}

impl Release {
    async fn new([former, current]: [&str; 2], renames: Renames) -> Result<Self, Box<dyn Error>> {
        let server = SharedServer::of_this_run()?;
        let [database, blank] = [server.database("versions").await?, server.database("blank").await?];
        database.execute(former).await?;
        SCHEMA.install(&mut *database.pool.acquire().await?).await?;
        let declared = blank.describe(current).await?;
        let release = Self { database, blank, declared, renames, needed: &[FIRST], .. };
        release.record(FIRST, &release.database.catalog().await?).await?;
        Ok(release)
    }

    async fn of_note(schemas: [&str; 2]) -> Result<Self, Box<dyn Error>> { Self::new(schemas, renames(&[("public.sale.note", same("remark"))])?).await }

    fn needed(&self) -> BTreeSet<String> { self.needed.iter().map(|&version| version.to_owned()).collect() }

    async fn columns(&self, table: &str) -> Result<String, sqlx::Error> {
        self.database.value(format!("SELECT string_agg(attname, ' ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = '{table}'::regclass AND attnum > 0 AND NOT attisdropped")).await
    }

    // --- [VERSIONS]

    async fn declare(&mut self, sql: &str, renames: Renames) -> Result<(), sqlx::Error> {
        (self.declared, self.renames) = (self.blank.describe(sql).await?, renames);
        Ok(())
    }

    async fn record(&self, digest: &str, catalog: &Catalog) -> Result<(), PostgresError> {
        let version = Version { interface: catalog.interface(), basis: String::new(), approved: BTreeSet::new(), kept_for: BTreeSet::new() };
        Records::settle(&mut *self.database.pool.acquire().await?, digest, &version, const { &BTreeSet::new() }, &self.needed(), const { &BTreeSet::new() }).await
    }

    // --- [PLANS]

    async fn observed(&self) -> Result<(State, Due), PostgresError> {
        let state = State::read(&mut *self.database.pool.acquire().await?, &Scope { .. }).await?;
        let due = state.due(&self.declared, &self.renames, &self.needed())?;
        Ok((state, due))
    }

    async fn due(&self) -> Result<Due, PostgresError> { self.observed().await.map(|(_, due)| due) }

    async fn changes(&self) -> Result<Changes, Box<dyn Error>> {
        let (state, _) = self.observed().await?;
        Ok(state.changes(&self.declared, &self.needed(), const { &BTreeSet::new() })?)
    }

    // --- [RUNS]

    async fn run(&self, steps: impl IntoIterator<Item = &Step>) -> Result<(), PostgresError> { self.database.run(steps, self.limits).await }

    async fn open(&self) -> Result<Vec<Step>, PostgresError> {
        let mut steps = self.due().await?.before;
        let rest = steps.split_off(1);
        self.run(&steps).await.map(|()| rest)
    }

    async fn apply(&self) -> Result<(), Box<dyn Error>> {
        let due = self.due().await?;
        self.run(&due.before).await?;
        self.run(&self.changes().await?.steps).await?;
        self.run(&due.after).await?;
        let (due, changes) = (self.due().await?, self.changes().await?);
        assert_eq!(chain!(due.before, changes.steps, due.after).join("; "), "", "steps left while {:?} run", self.needed);
        Ok(())
    }

    async fn apply_with_interruptions(&self) -> Result<(), Box<dyn Error>> {
        let reviewed = self.due().await?.before;
        for step in &reviewed {
            self.run([step]).await?;
            let left = self.due().await?.before;
            assert!(reviewed.ends_with(&left), "{left:?} left after `{step}`");
        }
        self.apply().await
    }
}

#[derive(Clone, Copy)]
struct Names {
    table: &'static str,
    name: &'static str,
    amount: &'static str,
    view: &'static str,
    scale: usize,
}

impl Names {
    fn schema(&self) -> String {
        let Self { table, name, amount, view, scale } = self;
        format!("CREATE TABLE {table} (id int PRIMARY KEY, {name} text, {amount} int DEFAULT {}); CREATE MATERIALIZED VIEW {view} AS SELECT 1 AS place", 7 * scale)
    }

    fn leading(former: &[Self], next: &Self) -> Result<Renames, InvalidRenames> {
        let entries = former.iter().flat_map(|Self { table, name, amount, view, scale }| {
            let [up, down] = [format!("{amount} * {} / {scale}", next.scale), format!("{} * {scale} / {}", next.amount, next.scale)];
            [
                (format!("public.{table}"), same(next.table)),
                (format!("public.{table}.{name}"), same(next.name)),
                (format!("public.{table}.{amount}"), converted(next.amount, &up, &down)),
                (format!("public.{view}"), same(next.view)),
            ]
        });
        entries.filter(|(former, renamed)| renamed.path(former).as_ref() != Some(former)).collect::<BTreeMap<_, _>>().try_into()
    }

    fn write(&self, id: usize) -> String {
        let Self { table, name, amount, scale, .. } = self;
        format!("INSERT INTO {table} (id, {name}, {amount}) VALUES ({id}, 'Ada', {}); UPDATE {table} SET {name} = {name} || '.', {amount} = {amount} + {scale}", 5 * scale)
    }

    fn read(&self) -> String { format!("SELECT string_agg(concat_ws(' ', {}, {}, place), ', ' ORDER BY id) FROM {}, {}", self.name, self.amount, self.table, self.view) }
    fn rows(&self, writes: usize) -> String { (1..=writes).rev().map(|age| format!("Ada{} {} 1", ".".repeat(age), (5 + age) * self.scale)).join(", ") }
}

// --- [VALUES] --------------------------------------------------------------------------

const FIRST: &str = "first";
const SECOND: &str = "second";
const PROTECTION: &str = "ALTER TABLE ? ENABLE ROW LEVEL SECURITY; CREATE POLICY own ON ? USING (owner = current_user)";

const CUSTOMER: Names = Names { table: "customer", name: "name", amount: "amount", view: "ranked", scale: 1 };
const ACCOUNT: Names = Names { table: "account", name: "title", amount: "cents", view: "rated", scale: 100 };
const RETITLED: Names = Names { table: "customer", ..ACCOUNT };
const CLIENT: Names = Names { table: "client", name: "heading", amount: "total", view: "listed", scale: 1_000 };

// --- [OPERATIONS] ----------------------------------------------------------------------

fn filling(steps: &[Step], lock_timeout: Duration) -> Result<Backfill<'_>, String> {
    let [Step { mode: Mode::Backfill { relation, columns }, .. }, ..] = steps else { return Err(format!("{steps:?} begin with no backfill")) };
    Ok(Backfill::new(relation, columns, lock_timeout))
}

async fn write(pool: &PgPool, [note, amount]: [&str; 2], rows: i64, longest: &Cell<Duration>) -> Result<(), sqlx::Error> {
    let statements = [format!("UPDATE sale SET {note} = {note} || $1::text, {amount} = {amount} + 1 WHERE id = $1"), format!("INSERT INTO sale ({note}, {amount}) VALUES ('new', $1)")];
    let writes = stream::iter(1_i64..).flat_map(|turn| stream::iter(statements.clone()).map(move |statement| (statement, (turn * 7_919).rem_euclid(rows) + 1)));
    let writing = writes.map(async |(statement, id)| {
        let started = Instant::now();
        sqlx::query(AssertSqlSafe(statement)).bind(id).execute(pool).await.map(|_| started.elapsed())
    });
    let watching = async |elapsed| {
        longest.update(|held| held.max(elapsed));
        Ok(())
    };
    writing.buffer_unordered(4).try_for_each(watching).await
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn renamed_column([former, current]: [&str; 2], renamed: Renamed) -> Result<Release, Box<dyn Error>> {
    let table = |column: &str, data_type: &str| {
        format!(
            "CREATE DOMAIN present AS text CHECK (VALUE IS NOT NULL); CREATE DOMAIN positive AS int CHECK (VALUE > 0);
             CREATE TABLE sale (region text DEFAULT 'us', {column} {data_type}) PARTITION BY LIST (region);
             CREATE TABLE sale_us PARTITION OF sale FOR VALUES IN ('us'); CREATE TABLE sale_eu PARTITION OF sale FOR VALUES IN ('eu')"
        )
    };
    Release::new([&table("note", former), &table("remark", current)], renames(&[("public.sale.note", renamed)])?).await
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [BACKFILLS]

#[tokio::test]
async fn two_releases_write_a_large_table_through_a_rename_and_wait_no_longer_than_stated() -> Result<(), Box<dyn Error>> {
    const LONGEST: Duration = Duration::from_secs(1);
    const ROWS: i64 = 300_000;
    const DIFFERING: &str = "SELECT count(*) FROM sale WHERE remark IS DISTINCT FROM note OR amount IS DISTINCT FROM cents / 100";
    let table = |[note, amount]: [&'static str; 2], default: u32| {
        format!(
            "CREATE TABLE sale (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, {note} text NOT NULL DEFAULT 'open', {amount} int NOT NULL DEFAULT {default});
             CREATE INDEX sale_{note} ON sale ({note})"
        )
    };
    let [former, current] = [["note", "amount"], ["remark", "cents"]];
    let filled = format!("{}; INSERT INTO sale (note, amount) SELECT 'n' || n, n FROM generate_series(1, {ROWS}) n", table(former, 7));
    let entries = renames(&[("public.sale.note", same("remark")), ("public.sale.amount", converted("cents", "amount * 100", "cents / 100"))])?;
    let limits = Limits { lock_timeout: LONGEST / 2, .. };
    let mut release = Release { limits, ..Release::new([&filled, &table(current, 700)], entries).await? };
    let (former, current) = ((release.database.server.connect(&release.database.name), former), (release.database.server.connect(&release.database.name), current));
    let longest = Cell::new(Duration::ZERO);
    let writing = async |(pool, names): &(PgPool, [&str; 2])| write(pool, *names, ROWS, &longest).await;

    let opening = async {
        let steps = release.due().await?.before;
        Ok::<_, Box<dyn Error>>(release.run(&steps).await?)
    };
    tokio::select! { opened = opening => opened?, written = writing(&former) => written? }
    assert_eq!(release.database.value::<i64>(DIFFERING).await?, 0, "rows whose columns differ before the new release starts");

    tokio::select! { applied = release.apply() => applied?, written = writing(&former) => written?, written = writing(&current) => written? }
    assert_eq!(release.database.value::<i64>(DIFFERING).await?, 0, "rows whose columns differ while both releases write");

    release.needed = &[SECOND];
    release.record(SECOND, &release.declared).await?;
    tokio::select! { closed = release.apply() => closed?, written = writing(&current) => written? }
    assert_eq!(release.columns("sale").await?, "id cents remark", "columns once the former release has retired");
    assert!((Duration::from_nanos(1)..=LONGEST).contains(&longest.get()), "{longest:?} is the longest wait of either release");
    Ok(())
}

#[tokio::test]
async fn rows_that_met_no_trigger_are_filled_before_the_new_name_is_used() -> Result<(), Box<dyn Error>> {
    const LOADED: &str = r#"ALTER TABLE sale_first DISABLE TRIGGER ALL; INSERT INTO sale_first (id, note) VALUES (0, 'loaded'); ALTER TABLE sale_first ENABLE ALWAYS TRIGGER "~ renamed columns";
        CREATE TABLE sale_late (LIKE sale); INSERT INTO sale_late (id, note) VALUES (20000, 'attached'); ALTER TABLE sale ATTACH PARTITION sale_late FOR VALUES FROM (20000) TO (30000)"#;
    let table = |column: &str| {
        format!(
            "CREATE TABLE sale (id int, {column} text) PARTITION BY RANGE (id); CREATE TABLE sale_first PARTITION OF sale FOR VALUES FROM (0) TO (10000);
             CREATE TABLE sale_rest PARTITION OF sale FOR VALUES FROM (10000) TO (20000)"
        )
    };
    let filled = format!("{}; INSERT INTO sale SELECT n, repeat('n', 100) FROM generate_series(1, 19999) n", table("note"));
    let release = Release::of_note([&filled, &table("remark")]).await?;
    let rest = release.open().await?;
    let (mut interrupted, mut connection) = (filling(&rest, release.limits.lock_timeout)?, release.database.pool.acquire().await?);
    while !matches!(interrupted.advance(&mut connection).await?, Some(Batch::Filled { table, .. }) if table == "public.sale_rest") {}
    release.database.execute(LOADED).await?;
    release.run(&rest).await?;
    let filled = "SELECT concat_ws(' ', count(*), count(*) FILTER (WHERE remark = note)) FROM sale";
    assert_eq!(release.database.value::<String>(filled).await?, "20001 20001", "all rows and filled ones");
    Ok(())
}

#[tokio::test]
async fn a_slow_backfill_waits_after_a_batch_beyond_its_limit_and_may_outlast_a_standstill() -> Result<(), Box<dyn Error>> {
    const STANDSTILL: Duration = Duration::from_secs(1);
    const SLOWLY: &str = "CREATE FUNCTION slowly(text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS 'BEGIN PERFORM pg_sleep(0.02); RETURN $1; END'";
    let table = |column: &str| format!("{SLOWLY}; CREATE TABLE sale ({column} text) WITH (fillfactor = 10)");
    let filled = format!("{}; INSERT INTO sale SELECT repeat('n', 700) FROM generate_series(1, 30)", table("note"));
    let release = Release::new([&filled, &table("remark")], renames(&[("public.sale.note", converted("remark", "public.slowly(note)", "remark"))])?).await?;
    let rest = release.open().await?;
    let mut connection = release.database.pool.acquire().await?;
    let hurried = filling(&rest, Duration::from_millis(10))?.advance(&mut connection).await?;
    assert_eq!(hurried, Some(Batch::Waiting(Obstruction::Time("public.sale".to_owned()))), "a batch that computes one row for longer than its limit");
    let (started, mut progress) = (Instant::now(), Vec::new());
    let report = |batch: &Batch| progress.extend(if let Batch::Filled { read_bytes, total_bytes, rows, .. } = batch { Some((*read_bytes, *total_bytes, *rows)) } else { None });
    filling(&rest, Duration::from_secs(1))?.run(&mut connection, STANDSTILL, report).await?;
    assert!(started.elapsed() > STANDSTILL, "{:?} for a backfill that has to outlast a standstill", started.elapsed());
    let (rows, end) = (progress.iter().map(|(.., rows)| rows).sum::<u64>(), progress.last().map(|&(read, total, _)| (read, total)));
    assert_eq!((rows, end), (30, Some((30 * 8192, 30 * 8192))), "rows of all batches and the bytes behind the last one of {progress:?}");
    Ok(())
}

#[tokio::test]
async fn a_second_backfill_of_a_table_fills_its_own_columns() -> Result<(), Box<dyn Error>> {
    let release = Release::of_note(["CREATE TABLE sale (note int, cents int, tax int); INSERT INTO sale VALUES (1)", "CREATE TABLE sale (remark int)"]).await?;
    let mut connection = release.database.pool.acquire().await?;
    for column in ["cents", "tax"] {
        let fill = [Fill { column: column.to_owned(), expression: "note * 100".to_owned() }];
        Backfill::new("public.sale", &fill, release.limits.lock_timeout).run(&mut connection, release.limits.standstill, |_| ()).await?;
    }
    assert_eq!(release.database.value::<Vec<i32>>("SELECT ARRAY[cents, tax] FROM sale").await?, [100, 100], "columns of both backfills");
    Ok(())
}

#[tokio::test]
async fn an_open_backfill_goes_on_between_two_changes_and_never_beside_one() -> Result<(), Box<dyn Error>> {
    let [former, current] = ["note", "remark"].map(|column| format!("CREATE TABLE sale (id int PRIMARY KEY, {column} text)"));
    let release = Release::of_note([&format!("{former}; INSERT INTO sale SELECT n, 'note' FROM generate_series(1, 5000) n"), &current]).await?;
    release.open().await?;
    let (Database { name, pool, server, .. }, table) = (&release.database, QualifiedName { schema: "public".to_owned(), name: "sale".to_owned() });
    let server = server.server("tests");
    let unfilled = async || release.database.value::<i64>("SELECT count(*) FROM sale WHERE remark IS DISTINCT FROM note").await;
    let changing = LOCK.acquire(pool.acquire().await?).await?;
    let advance = async |allows: bool| server.advance(name, &Policy { lock_timeout: release.limits.lock_timeout, .. }, async |_, _| allows).await;
    let beside = advance(true).await?;
    assert_matches!((beside.done.as_slice(), beside.left.as_slice(), unfilled().await?), ([], [Remainder::Locked], 5_000), "beside a change of the schema");
    changing.release_now().await?;
    let postponed = advance(false).await?;
    assert_matches!((postponed.left.as_slice(), unfilled().await?), ([Remainder::Postponed { .. }], 5_000), "a turn whose caller allows no step");
    for (turn, expected) in [("the next turn", vec![maintenance::Step { action: Action::Fill, relation: table }]), ("a turn with nothing left to fill", Vec::new())] {
        let report = advance(true).await?;
        assert_eq!((report.done, report.left.len(), unfilled().await?), (expected, 0, 0), "steps, remainders and open rows after {turn}");
    }
    Ok(())
}

#[rstest]
#[case::while_only_the_former_name_is_written(&[], Some("late"))]
#[case::once_a_release_writes_the_new_name(&[SECOND], None)]
#[tokio::test]
async fn a_lost_trigger_comes_back_and_fills_only_what_no_release_wrote(
    #[case] recorded: &[&str],
    #[case] late: Option<&str>,
    #[values("ALTER TABLE sale DISABLE TRIGGER ALL", "DROP TRIGGER \"~ renamed columns\" ON sale")] loss: &str,
) -> Result<(), Box<dyn Error>> {
    let release = Release::of_note(["CREATE TABLE sale (note text)", "CREATE TABLE sale (remark text)"]).await?;
    release.apply().await?;
    for version in recorded {
        release.record(version, &release.declared).await?;
    }
    release.database.execute(format!("{loss}; INSERT INTO sale (note) VALUES ('late')")).await?;
    let diverged = Limitation::Diverged { table: id(Kind::Table, "public.sale"), former: "note".to_owned(), current: "remark".to_owned() };
    assert_eq!(release.due().await?.limitations, recorded.iter().map(|_| diverged.clone()).collect_vec(), "what the plan says after `{loss}`");
    release.apply().await?;
    release.database.execute("INSERT INTO sale (note) VALUES ('next')").await?;
    let written = sqlx::query_scalar::<_, Option<String>>("SELECT remark FROM sale ORDER BY note").fetch_all(&release.database.pool).await?;
    assert_eq!(written, [late.map(str::to_owned), Some("next".to_owned())], "new names of the row beside the lost trigger and of the next one");
    Ok(())
}

#[tokio::test]
async fn records_of_a_dropped_table_leave_with_the_next_release() -> Result<(), Box<dyn Error>> {
    const RECORDS: &str = "SELECT (SELECT count(*) FROM schema_versions.column_rename) + (SELECT count(*) FROM schema_versions.backfill)";
    let release = Release::of_note(["CREATE TABLE sale (note text); INSERT INTO sale VALUES ('one')", "CREATE TABLE sale (remark text)"]).await?;
    let rest = release.open().await?;
    let filled = filling(&rest, release.limits.lock_timeout)?.advance(&mut *release.database.pool.acquire().await?).await?;
    assert_matches!(filled, Some(Batch::Filled { rows: 1, .. }));
    release.database.execute("DROP TABLE sale").await?;
    assert_eq!(release.database.value::<i64>(RECORDS).await?, 2, "records of the dropped table");
    release.record(SECOND, &release.declared).await?;
    assert_eq!(release.database.value::<i64>(RECORDS).await?, 0, "records once a release has settled");
    Ok(())
}

// --- [WRITERS]

#[rstest]
#[case::null_of_the_former_release_beside_a_default(["text DEFAULT 'open'"; 2], same("remark"), "INSERT INTO sale (note) VALUES (NULL)", [None, None])]
#[case::null_of_the_new_release_beside_a_default(["text DEFAULT 'open'"; 2], same("remark"), "INSERT INTO sale (remark) VALUES (NULL)", [None, None])]
#[case::left_out(["int DEFAULT 7", "int DEFAULT 700"], converted("remark", "note * 100", "remark / 100"), "INSERT INTO sale DEFAULT VALUES", [Some("7"), Some("700")])]
#[case::cents_in_a_row_that_moves(
    ["int DEFAULT 7", "int DEFAULT 700"],
    converted("remark", "note * 100", "remark / 100"),
    "INSERT INTO sale (remark) VALUES (1055); UPDATE sale SET region = 'eu'",
    [Some("10"), Some("1055")]
)]
#[case::capitals_in_a_row_that_moves(
    ["text", "text DEFAULT ''"],
    converted("remark", "lower(coalesce(note, ''))", "remark"),
    "INSERT INTO sale (note) VALUES ('A'); UPDATE sale SET region = 'eu'",
    [Some("A"), Some("a")]
)]
#[case::left_out_while_the_new_column_takes_no_null(["int", "int NOT NULL"], converted("remark", "coalesce(note, 0)", "remark"), "INSERT INTO sale DEFAULT VALUES", [None, Some("0")])]
#[case::left_out_beside_a_default_computed_at_each_insert(["int DEFAULT 7 + floor(random())::int", "int NOT NULL"], same("remark"), "INSERT INTO sale DEFAULT VALUES", [Some("7"), Some("7")])]
#[case::type_without_equality(["json"; 2], same("remark"), "INSERT INTO sale (note) VALUES ('1'); UPDATE sale SET remark = '2'", [Some("2"), Some("2")])]
#[case::equal_number_with_more_digits(["numeric"; 2], same("remark"), "INSERT INTO sale (note) VALUES (1.0); UPDATE sale SET note = 1.00", [Some("1.00"), Some("1.00")])]
#[tokio::test]
async fn each_release_reads_what_the_other_one_wrote(#[case] types: [&str; 2], #[case] renamed: Renamed, #[case] writes: &str, #[case] expected: [Option<&str>; 2]) -> Result<(), Box<dyn Error>> {
    let release = renamed_column(types, renamed).await?;
    let steps = release.due().await?.before;
    release.apply().await?;
    release.database.execute(writes).await?;
    release.run(steps.iter().filter(|step| matches!(step.mode, Mode::Backfill { .. }))).await?;
    let held = release.database.value::<Vec<Option<String>>>("SELECT ARRAY[note::text, remark::text] FROM sale").await?;
    assert_eq!(held, expected.map(|value| value.map(str::to_owned)), "former and current column after `{writes}` and one more backfill");
    Ok(())
}

#[rstest]
#[case::domain_whose_check_takes_no_null(["text", "present"], ["coalesce(note, '')", "remark"], Some("23514"))]
#[case::domain_whose_check_passes_null(["int", "positive"], ["note", "remark"], None)]
#[case::value_in_place_of_a_null_that_was_left_out(["int"; 2], ["coalesce(note, 0)", "remark"], Some("P0004"))]
#[case::value_in_place_of_null_that_is_the_new_default(["int", "int DEFAULT 0"], ["coalesce(note, 0)", "remark"], None)]
#[case::value_that_differs_at_each_call(["int"; 2], ["note + floor(random())::int", "remark"], Some("42P17"))]
#[tokio::test]
async fn a_copy_without_rows_shows_what_the_rename_of_a_full_table_would_meet(#[case] types: [&str; 2], #[case] conversion: [&str; 2], #[case] refusal: Option<&str>) -> Result<(), Box<dyn Error>> {
    let release = renamed_column(types, converted("remark", conversion[0], conversion[1])).await?;
    let due = release.due().await?;
    release.run(&due.before).await?;
    let judging = due.judgements.values().flatten().join(";\n");
    let judged = release.database.execute(format!("BEGIN; {judging}; ROLLBACK")).await;
    assert_eq!(sqlstate(judged)?.as_deref(), refusal, "answer to `{judging}`");
    Ok(())
}

#[tokio::test]
async fn a_computed_column_answers_to_both_names_until_the_former_release_retires() -> Result<(), Box<dyn Error>> {
    let [former, current] = ["note", "remark"].map(|name| format!("CREATE TABLE sale (price int, {name} int GENERATED ALWAYS AS (price * 2) STORED)"));
    let mut release = Release::of_note([&former, &current]).await?;
    release.apply().await?;
    assert_eq!(release.database.value::<Vec<i32>>("INSERT INTO sale (price) VALUES (4) RETURNING ARRAY[note, remark]").await?, [8, 8], "former and current column");
    release.record(SECOND, &release.declared).await?;
    release.renames = Renames::new();
    release.apply().await?;
    assert_eq!(release.columns("sale").await?, "price note remark", "columns once the folder has dropped its entry");
    release.needed = &[SECOND];
    release.apply().await?;
    assert_eq!(release.columns("sale").await?, "price remark", "columns once the former release has retired");
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::identity("CREATE TABLE sale (? bigint GENERATED ALWAYS AS IDENTITY)")]
#[case::primary_key("CREATE TABLE sale (? int PRIMARY KEY)")]
#[case::partition_key("CREATE TABLE sale (? int) PARTITION BY LIST (?)")]
#[case::target_of_a_foreign_key("CREATE TABLE sale (? int UNIQUE); CREATE TABLE line (sale int REFERENCES sale (?))")]
#[case::column_with_heirs("CREATE TABLE sale (? int); CREATE TABLE returned () INHERITS (sale)")]
#[case::default_that_differs_at_each_insert("CREATE TABLE sale (? uuid DEFAULT gen_random_uuid())")]
#[case::default_of_each_name("CREATE TABLE sale (? text DEFAULT '?')")]
#[tokio::test]
async fn a_column_that_cannot_stand_twice_waits_for_the_release_that_names_it(#[case] table: &str) -> Result<(), Box<dyn Error>> {
    let [former, current] = ["note", "remark"].map(|name| table.replace('?', name));
    let mut release = Release::of_note([&former, &current]).await?;
    assert_matches!(release.due().await, Err(PostgresError::Refused { .. }), "while a release names it: {former}");
    release.needed = &[];
    release.apply().await?;
    assert_eq!(release.columns("sale").await?, "remark", "columns once nobody waits");
    Ok(())
}

#[rstest]
#[case::column_that_becomes_a_computed_one(
    ["CREATE TABLE sale (price int, note int)", "CREATE TABLE sale (price int, remark int GENERATED ALWAYS AS (price * 2) STORED)"],
    renames(&[("public.sale.note", same("remark"))]),
    "which PostgreSQL computes"
)]
#[case::identity_that_becomes_a_computed_column(
    ["CREATE TABLE sale (price int, note int GENERATED BY DEFAULT AS IDENTITY)", "CREATE TABLE sale (price int, remark int GENERATED ALWAYS AS (price * 2) STORED)"],
    renames(&[("public.sale.note", same("remark"))]),
    "which PostgreSQL computes"
)]
#[case::two_columns_of_one_name(
    ["CREATE TABLE sale (note text, remark text)", "CREATE TABLE sale (entry text)"],
    renames(&[("public.sale.note", same("entry")), ("public.sale.remark", same("entry"))]),
    "values of its own"
)]
#[case::two_tables_of_one_name(
    ["CREATE TABLE sale (id int); CREATE TABLE refund (id int)", "CREATE TABLE deal (id int)"],
    renames(&[("public.sale", same("deal")), ("public.refund", same("deal"))]),
    "objects of their own"
)]
#[case::table_beside_the_one_it_leads_to(
    ["CREATE TABLE sale (id int); CREATE TABLE deal (id int)", "CREATE TABLE deal (id int)"],
    renames(&[("public.sale", same("deal"))]),
    "rows of its own"
)]
#[case::two_expressions_for_one_column(
    ["CREATE TABLE deal (note int)", "CREATE TABLE deal (entry int)"],
    renames(&[("public.sale", same("deal")), ("public.sale.note", converted("entry", "note * 2", "entry / 2")), ("public.deal.note", converted("entry", "note * 3", "entry / 3"))]),
    "other expressions"
)]
#[case::expressions_for_a_table(["CREATE TABLE sale (id int)", "CREATE TABLE deal (id int)"], renames(&[("public.sale", converted("deal", "id", "id"))]), "compute a column")]
#[case::view_that_becomes_a_table(["CREATE VIEW sale AS SELECT 1 AS id", "CREATE TABLE deal (id int)"], renames(&[("public.sale", same("deal"))]), "leads to a table")]
#[case::name_the_folder_lacks(["CREATE TABLE sale (note int)", "CREATE TABLE sale (remark int)"], renames(&[("public.sale.note", same("entry"))]), "does not declare")]
#[case::name_the_folder_still_declares(["CREATE TABLE sale (note int)", "CREATE TABLE sale (note int, remark int)"], renames(&[("public.sale.note", same("remark"))]), "still declares")]
#[tokio::test]
async fn a_rename_that_would_lose_values_is_refused_also_when_no_release_waits(
    #[case] schemas: [&str; 2],
    #[case] entries: Result<Renames, InvalidRenames>,
    #[case] told: &str,
) -> Result<(), Box<dyn Error>> {
    let release = Release { needed: &[], ..Release::new(schemas, entries?).await? };
    assert_matches!(release.due().await, Err(PostgresError::Refused { reason, .. }) if reason.contains(told), "{:?} in a database with {}", release.renames, schemas[0]);
    Ok(())
}

#[rstest]
#[case::type_that_has_one_name(["CREATE TYPE mood AS ENUM ('good')", "CREATE TYPE feeling AS ENUM ('good')"], renames(&[("public.mood", same("feeling"))]), "has one name")]
#[case::column_of_another_type(["CREATE TABLE sale (note int)", "CREATE TABLE sale (remark text)"], renames(&[("public.sale.note", same("remark"))]), "changes the type")]
#[tokio::test]
async fn a_rename_that_a_running_release_could_not_follow_waits_until_nobody_uses_the_former_name(
    #[case] schemas: [&str; 2],
    #[case] entries: Result<Renames, InvalidRenames>,
    #[case] told: &str,
) -> Result<(), Box<dyn Error>> {
    let mut release = Release::new(schemas, entries?).await?;
    assert_matches!(release.due().await, Err(PostgresError::Refused { reason, .. }) if reason.contains(told), "while a release uses {}", schemas[0]);
    release.needed = &[];
    release.apply().await
}

#[tokio::test]
async fn expressions_that_a_release_writes_through_do_not_change_beneath_it() -> Result<(), Box<dyn Error>> {
    let by = |factor: u32| renames(&[("public.sale.note", converted("remark", &format!("note * {factor}"), &format!("remark / {factor}")))]);
    let mut release = Release::new(["CREATE TABLE sale (note int)", "CREATE TABLE sale (remark int)"], by(2)?).await?;
    release.apply().await?;
    release.record(SECOND, &release.declared).await?;
    release.needed = &[FIRST, SECOND];
    release.renames = by(4)?;
    assert_matches!(release.due().await, Err(PostgresError::Refused { reason, .. }) if reason.contains("is open with other expressions"), "other expressions while the second release writes the new name");
    Ok(())
}

#[tokio::test]
async fn a_name_nobody_filled_leads_on_from_the_column_that_has_the_values() -> Result<(), Box<dyn Error>> {
    let table = |column: &str| format!("CREATE TABLE sale ({column} text)");
    let mut release = Release::of_note([&format!("{}; INSERT INTO sale VALUES ('kept')", table("note")), &table("remark")]).await?;
    release.open().await?;
    release.declare(&table("entry"), renames(&[("public.sale.remark", same("entry"))])?).await?;
    assert_matches!(release.due().await, Err(PostgresError::Refused { reason, .. }) if reason.contains("is not filled yet"), "the unfilled name alone");
    release.renames = renames(&[("public.sale.note", same("entry")), ("public.sale.remark", same("entry"))])?;
    release.apply().await?;
    assert_eq!(release.database.value::<String>("SELECT entry FROM sale").await?, "kept", "the value once both names lead to the next one");
    Ok(())
}

#[tokio::test]
async fn a_column_whose_two_names_are_both_used_cannot_return_to_the_first_one_with_another_default() -> Result<(), Box<dyn Error>> {
    let mut release = Release::of_note(["CREATE TABLE sale (note text DEFAULT 'open')", "CREATE TABLE sale (remark text DEFAULT 'open')"]).await?;
    release.apply().await?;
    release.record(SECOND, &release.declared).await?;
    release.needed = &[FIRST, SECOND];
    release.declare("CREATE TABLE sale (note text DEFAULT 'new')", Renames::new()).await?;
    assert_matches!(release.due().await, Err(PostgresError::Refused { reason, .. }) if reason.contains("defaults"), "what stands in the way");
    Ok(())
}

// --- [LIMITATIONS]

#[rstest]
#[case::same_check("text", &[], Some("23514"))]
#[case::check_whose_literal_follows_the_name("body", &["sale_body_check"], None)]
#[tokio::test]
async fn a_new_column_has_the_readers_and_the_constraints_of_the_former_one(#[case] literal: &str, #[case] judging: &[&str], #[case] refusal: Option<&str>) -> Result<(), Box<dyn Error>> {
    let table = |column: &str, literal: &str| format!("CREATE TABLE sale (id int, {column} text UNIQUE CHECK ({column} <> '' AND {column} <> '{literal}'))");
    let release = Release::new([&table("text", "text"), &table("body", literal)], renames(&[("public.sale.text", same("body"))])?).await?;
    let reader = format!("{}_reader", release.database.name);
    release.database.execute(format!("CREATE ROLE {reader} LOGIN PASSWORD '{PASSWORD}'; GRANT SELECT (text) ON sale TO {reader}")).await?;
    let due = release.due().await?;
    let constraint = |name: &str| id(Kind::Constraint, &format!("public.sale.{name}"));
    let judging = judging.iter().map(|name| Limitation::Constraint { constraint: constraint(name), column: "text".to_owned() });
    let unique = Limitation::Uniqueness { former: constraint("sale_text_key"), current: constraint("sale_body_key") };
    assert_eq!(due.limitations, chain!(judging, [unique]).collect_vec(), "what the plan says of the constraints");
    release.run(&due.before).await?;
    let mut session = release.database.login(&reader).await?;
    sqlx::raw_sql("SELECT body FROM sale").execute(&mut session).await?;
    assert_eq!(sqlstate(sqlx::raw_sql("SELECT id FROM sale").execute(&mut session).await)?.as_deref(), Some("42501"), "column the reader could never read");
    let written = release.database.execute("INSERT INTO sale (text) VALUES ('text')").await;
    assert_eq!(sqlstate(written)?.as_deref(), refusal, "row the former check refuses, as long as the folder keeps it");
    Ok(())
}

#[rstest]
#[case::expressions(["CREATE UNIQUE INDEX sale_?_hash ON sale (md5(?)); CREATE UNIQUE INDEX sale_?_lower ON sale (lower(?))"; 2], &["hash", "lower"])]
#[case::condition(["CREATE UNIQUE INDEX sale_?_id ON sale (id) WHERE ? IS NOT NULL"; 2], &["id"])]
#[case::column_beside_the_key(["CREATE UNIQUE INDEX sale_?_id ON sale (id) INCLUDE (?)"; 2], &[])]
#[case::index_that_the_folder_drops(["CREATE UNIQUE INDEX sale_?_part ON sale (?) WHERE id > 0", "CREATE UNIQUE INDEX sale_?_all ON sale (?)"], &[])]
#[tokio::test]
async fn the_plan_names_the_indexes_of_both_names_where_an_upsert_watches_one(#[case] indexes: [&str; 2], #[case] named: &[&str]) -> Result<(), Box<dyn Error>> {
    let [former, current] = [("note", indexes[0]), ("remark", indexes[1])].map(|(column, indexes)| format!("CREATE TABLE sale (id int, {column} text); {}", indexes.replace('?', column)));
    let told = Release::of_note([&former, &current]).await?.due().await?.limitations.into_iter().filter(|limitation| matches!(limitation, Limitation::Uniqueness { .. }));
    let index = |column: &str, name: &str| id(Kind::Index, &format!("public.sale_{column}_{name}"));
    let expected = named.iter().map(|name| Limitation::Uniqueness { former: index("note", name), current: index("remark", name) });
    assert_eq!(told.collect_vec(), expected.collect_vec(), "indexes of both names for {former}");
    Ok(())
}

#[tokio::test]
async fn an_apply_finishes_a_conversion_nobody_waits_for_and_creates_what_no_name_leads_to() -> Result<(), Box<dyn Error>> {
    let schemas = ["CREATE TABLE sale (amount int DEFAULT 7); INSERT INTO sale VALUES (5)", "CREATE TABLE sale (cents int DEFAULT 1); CREATE TABLE refund (id int)"];
    let entries = renames(&[("public.sale.amount", converted("cents", "amount * 100", "cents / 100")), ("public.returned", same("refund"))])?;
    let release = Release { needed: &[], ..Release::new(schemas, entries).await? };
    let absent = Limitation::Absent { former: "public.returned".to_owned(), current: "public.refund".to_owned() };
    assert_eq!(release.due().await?.limitations, [absent], "what the plan says about the renames");
    release.apply().await?;
    assert_eq!(release.database.value::<i32>("SELECT cents FROM sale").await?, 500, "converted value");
    assert_eq!(release.due().await?.limitations, [], "what the next plan says");
    Ok(())
}

// --- [NAMES]

#[tokio::test]
async fn a_plan_over_two_tables_goes_on_after_the_first_one() -> Result<(), Box<dyn Error>> {
    let tables = |column: &str| format!("CREATE TABLE refund ({column}); CREATE TABLE sale ({column})");
    let entry = converted("remark", "note::public.label", "remark::text");
    let current = format!("CREATE DOMAIN label AS text; {}", tables("remark label"));
    let release = Release::new([&tables("note text"), &current], renames(&[("public.sale.note", entry.clone()), ("public.refund.note", entry)])?).await?;
    release.apply_with_interruptions().await?;
    release.database.execute("INSERT INTO sale (remark) VALUES ('one'); INSERT INTO refund (note) VALUES ('two')").await?;
    assert_eq!(release.database.value::<String>("SELECT concat_ws(' ', sale.note, refund.remark) FROM sale, refund").await?, "one two", "what each table keeps equal");
    Ok(())
}

#[rstest]
#[case::given_up("CREATE TABLE sale (note int); CREATE VIEW recent AS SELECT note FROM sale", renames(&[]), "note", 3)]
#[case::to_another_name("CREATE TABLE sale (entry int); CREATE VIEW recent AS SELECT entry AS note FROM sale", renames(&[("public.sale.note", same("entry"))]), "note entry", 6)]
#[case::by_another_conversion(
    "CREATE TABLE sale (remark int UNIQUE); CREATE VIEW recent AS SELECT remark AS note FROM sale",
    renames(&[("public.sale.note", converted("remark", "note * 4", "remark / 4"))]),
    "note remark",
    15
)]
#[tokio::test]
async fn a_rename_that_no_release_uses_yet_can_become_another(
    #[case] next: &str,
    #[case] entries: Result<Renames, InvalidRenames>,
    #[case] columns: &str,
    #[case] total: i64,
    #[values(1, 2, usize::MAX)] reached: usize,
) -> Result<(), Box<dyn Error>> {
    let former = "CREATE TABLE sale (note int); CREATE VIEW recent AS SELECT note FROM sale; INSERT INTO sale VALUES (1), (2)";
    let current = "CREATE TABLE sale (remark int UNIQUE); CREATE VIEW recent AS SELECT remark AS note FROM sale";
    let mut release = Release::new([former, current], renames(&[("public.sale.note", converted("remark", "note * 2", "remark / 2"))])?).await?;
    match release.due().await?.before.get(..reached) {
        Some(steps) => release.run(steps).await?,
        None => release.apply().await?,
    }
    release.declare(next, entries?).await?;
    release.apply().await?;
    assert_eq!(release.columns("sale").await?, columns, "columns of the table");
    let sum = "SELECT sum((SELECT sum(value::int) FROM jsonb_each_text(to_jsonb(sale))))::bigint FROM sale";
    assert_eq!(release.database.value::<i64>(sum).await?, total, "sum of all columns of both rows");
    Ok(())
}

#[tokio::test]
async fn a_release_uses_a_table_a_view_and_a_routine_by_their_former_names_until_it_retires() -> Result<(), Box<dyn Error>> {
    const FORMER: &str = "CREATE TABLE customer (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text NOT NULL, code text UNIQUE, secret text);
        CREATE VIEW recent AS SELECT id, name FROM customer; CREATE FUNCTION total(int) RETURNS int LANGUAGE sql STABLE RETURN $1 * 2;
        CREATE AGGREGATE tally(*) (SFUNC = int8inc, STYPE = int8, INITCOND = 0); REVOKE EXECUTE ON FUNCTION total(int) FROM PUBLIC; INSERT INTO customer (name, code) VALUES ('Ada', 'a')";
    const CURRENT: &str = "CREATE SCHEMA crm; CREATE TABLE crm.account (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, title text NOT NULL, code text UNIQUE, secret text);
        CREATE VIEW latest AS SELECT id, title FROM crm.account; CREATE FUNCTION doubled(int) RETURNS int LANGUAGE sql STABLE RETURN $1 * 2;
        CREATE AGGREGATE crm.counted(*) (SFUNC = int8inc, STYPE = int8, INITCOND = 0)";
    let entries = [
        ("public.customer", same("crm.account")),
        ("public.customer.name", same("title")),
        ("public.recent", same("latest")),
        ("public.total(integer)", same("doubled")),
        ("public.tally()", same("crm.counted")),
    ];
    let mut release = Release::new([FORMER, CURRENT], renames(&entries)?).await?;
    let reader = format!("{}_reader", release.database.name);
    let granted = format!(
        "CREATE ROLE {reader} LOGIN PASSWORD '{PASSWORD}'; GRANT SELECT (id, name, code), INSERT, UPDATE ON customer TO {reader}; GRANT SELECT ON recent TO {reader};
         GRANT EXECUTE ON FUNCTION total(int) TO {reader}"
    );
    release.database.execute(granted).await?;
    release.apply().await?;
    let mut session = release.database.login(&reader).await?;
    sqlx::raw_sql("INSERT INTO customer (name, code) VALUES ('Grace', 'a') ON CONFLICT (code) DO UPDATE SET name = excluded.name").execute(&mut session).await?;
    let read = "SELECT concat_ws(' ', customer.name, recent.name, total(4), (SELECT tally(*) FROM recent)) FROM recent JOIN customer USING (id)";
    assert_eq!(sqlx::query_scalar::<_, String>(read).fetch_one(&mut session).await?, "Grace Grace 8 1", "row and answers under the former names");
    assert_eq!(sqlstate(sqlx::raw_sql("SELECT secret FROM customer").execute(&mut session).await)?.as_deref(), Some("42501"), "column the role could never read");
    assert_eq!(release.database.value::<String>("SELECT title FROM latest").await?, "Grace", "row under the new names");
    release.needed = &[SECOND];
    release.record(SECOND, &release.declared).await?;
    release.apply().await?;
    let former = "SELECT concat_ws(' ', to_regclass('customer'), to_regclass('recent'), to_regprocedure('total(int)'), to_regprocedure('tally()'))";
    assert_eq!(release.database.value::<String>(former).await?, "", "former names after the release has retired");
    Ok(())
}

#[rstest]
#[case::back_by_the_folder_alone(ACCOUNT, CUSTOMER, &[])]
#[case::back_by_its_entries(ACCOUNT, CUSTOMER, &[ACCOUNT])]
#[case::back_in_one_table_by_the_folder_alone(RETITLED, CUSTOMER, &[])]
#[case::back_in_one_table_by_its_entries(RETITLED, CUSTOMER, &[RETITLED])]
#[case::on(ACCOUNT, CLIENT, &[CUSTOMER, ACCOUNT])]
#[case::on_from_the_first_table(RETITLED, CLIENT, &[CUSTOMER, RETITLED])]
#[case::on_in_the_first_table(RETITLED, Names { table: "customer", ..CLIENT }, &[CUSTOMER, RETITLED])]
#[case::on_in_the_second_table(ACCOUNT, Names { table: "account", ..CLIENT }, &[CUSTOMER, ACCOUNT])]
#[case::on_with_the_columns_it_has(RETITLED, ACCOUNT, &[CUSTOMER, RETITLED])]
#[tokio::test]
async fn a_table_reaches_its_next_name_from_wherever_its_second_one_stands_and_every_release_reads_and_writes_all_rows(
    #[case] second: Names,
    #[case] next: Names,
    #[case] former: &[Names],
) -> Result<(), Box<dyn Error>> {
    const RUNNING: [&[&str]; 4] = [&[], &[FIRST], &[SECOND], &[FIRST, SECOND]];
    let standing = iproduct!([Some(0), Some(1), Some(2), Some(usize::MAX), None], RUNNING).filter(|(reached, needed)| reached.is_none() || !needed.contains(&SECOND));
    let histories = stream::iter(standing).map(async |(reached, needed)| {
        let first = format!("{}; {}", CUSTOMER.schema(), CUSTOMER.write(1));
        let mut release = Release::new([&first, &second.schema()], Names::leading(&[CUSTOMER], &second)?).await?;
        match reached {
            Some(steps) => release.run(release.due().await?.before.iter().take(steps)).await?,
            None => {
                release.apply().await?;
                release.record(SECOND, &release.declared).await?;
            }
        }
        release.needed = needed;
        release.declare(&next.schema(), Names::leading(former, &next)?).await?;
        assert!(!release.due().await?.limitations.iter().any(|limitation| matches!(limitation, Limitation::Absent { .. })), "names this database lacks are no news");

        let mut writes = 1;
        for running in (0..=needed.len()).rev().map(|count| &needed[..count]) {
            release.needed = running;
            release.apply_with_interruptions().await?;
            let used = [(FIRST, CUSTOMER), (SECOND, second)].into_iter().filter(|(version, _)| running.contains(version)).map(|(_, names)| names);
            let used = chain!([next], used).collect_vec();
            for names in &used {
                writes += 1;
                release.database.execute(names.write(writes)).await?;
            }
            for names in &used {
                let held = release.database.value::<String>(names.read()).await?;
                assert_eq!(held, names.rows(writes), "rows of `{}` while {running:?} run, where {needed:?} ran and the second names had {reached:?} steps", names.table);
            }
        }
        let left = release.columns(next.table).await?;
        let declared = BTreeSet::from(["id", next.name, next.amount]);
        assert_eq!(left.split(' ').collect::<BTreeSet<_>>(), declared, "columns once nobody uses a former name, where {needed:?} ran and the second names had {reached:?} steps");
        Ok::<_, Box<dyn Error>>(())
    });
    histories.buffer_unordered(4).try_collect().await
}

#[rstest]
#[tokio::test]
async fn a_release_that_stays_or_returns_while_the_next_name_opens_shares_its_column_with_both(#[values(&[SECOND], &[FIRST, SECOND])] opening: &'static [&'static str]) -> Result<(), Box<dyn Error>> {
    const RETURNED: [&[&str]; 2] = [&[FIRST, SECOND], &[FIRST]];
    let table = |column: &str| format!("CREATE TABLE sale ({column} text)");
    let mut release = Release::of_note([&table("note"), &table("remark")]).await?;
    release.apply().await?;
    release.record(SECOND, &release.declared).await?;
    release.needed = opening;
    release.declare(&table("entry"), renames(&[("public.sale.note", same("entry")), ("public.sale.remark", same("entry"))])?).await?;
    release.run(&release.due().await?.before).await?;
    for needed in RETURNED {
        release.needed = needed;
        release.apply().await?;
        for column in ["note", "remark", "entry"] {
            release.database.execute(format!("INSERT INTO sale ({column}) VALUES ('{column}'); UPDATE sale SET {column} = {column} || '.'")).await?;
        }
        let differing = release.database.value::<i64>("SELECT count(*) FROM sale WHERE (note, remark) IS DISTINCT FROM (remark, entry)").await?;
        assert_eq!((release.columns("sale").await?, differing), ("note remark entry".to_owned(), 0), "columns, and rows whose names differ, while {needed:?} run");
    }
    release.needed = &[];
    release.apply().await?;
    assert_eq!(release.columns("sale").await?, "entry", "columns once both releases have retired");
    Ok(())
}

#[rstest]
#[case::past_the_view_of_its_first_name(
    "deal",
    &[("public.sale", same("deal")), ("public.sale.note", same("remark"))],
    "entry",
    &[("public.sale", same("crm.sale")), ("public.deal", same("crm.sale")), ("public.sale.note", same("entry")), ("public.deal.remark", same("entry"))]
)]
#[case::behind_a_view_that_both_releases_use("sale", &[("public.sale.note", same("remark"))], "remark", &[("public.sale", same("crm.sale")), ("public.sale.note", same("remark"))])]
#[tokio::test]
async fn a_table_moves_while_two_releases_use_its_former_names_and_each_retires_by_itself(
    #[case] second: &str,
    #[case] former: &[(&str, Renamed)],
    #[case] column: &str,
    #[case] entries: &[(&str, Renamed)],
) -> Result<(), Box<dyn Error>> {
    const RETIRING: [&[&str]; 2] = [&[SECOND], &[]];
    let mut release = Release::new(["CREATE TABLE sale (note text)", &format!("CREATE TABLE {second} (remark text)")], renames(former)?).await?;
    release.apply().await?;
    release.record(SECOND, &release.declared).await?;
    release.needed = &[FIRST, SECOND];
    release.declare(&format!("CREATE SCHEMA crm; CREATE TABLE crm.sale ({column} text)"), renames(entries)?).await?;
    release.apply_with_interruptions().await?;
    release.database.execute(format!("INSERT INTO sale (note) VALUES ('a'); INSERT INTO {second} (remark) VALUES ('b')")).await?;
    assert_eq!(release.database.value::<String>(format!("SELECT string_agg({column}, ' ' ORDER BY {column}) FROM crm.sale")).await?, "a b", "rows written under both former names");
    for needed in RETIRING {
        release.needed = needed;
        release.apply().await?;
    }
    assert_eq!(release.columns("crm.sale").await?, column, "columns once both releases have retired");
    Ok(())
}

#[tokio::test]
async fn an_index_stays_when_its_function_and_a_copy_of_it_reach_one_new_name() -> Result<(), Box<dyn Error>> {
    const FILE: &str = "SELECT pg_relation_filenode('sale_total')::bigint";
    let schema = |name: &str| format!("CREATE TABLE sale (amount int); CREATE FUNCTION {name}(int) RETURNS int LANGUAGE sql IMMUTABLE RETURN $1 * 2; CREATE INDEX sale_total ON sale ({name}(amount))");
    let mut release = Release::new([&schema("total"), &schema("doubled")], renames(&[("public.total(integer)", same("doubled"))])?).await?;
    let file = release.database.value::<i64>(FILE).await?;
    release.apply().await?;
    release.record(SECOND, &release.declared).await?;
    release.declare(&schema("twice"), renames(&[("public.total(integer)", same("twice")), ("public.doubled(integer)", same("twice"))])?).await?;
    release.apply().await?;
    assert_eq!(release.database.value::<i64>(FILE).await?, file, "file of the index");
    assert_eq!(release.database.value::<i32>("SELECT total(1) + twice(2)").await?, 6, "answers under the first and the last name");
    Ok(())
}

#[rstest]
#[case::since_the_former_release([PROTECTION; 2])]
#[case::from_the_new_release_on(["", PROTECTION])]
#[case::from_a_release_on_whose_folder_knows_no_rename(["", ""])]
#[tokio::test]
async fn row_security_holds_under_the_former_name_of_a_table(#[case] protections: [&str; 2]) -> Result<(), Box<dyn Error>> {
    const COUNT: &str = "SELECT count(*) FROM customer";
    let table = |name: &str, protection: &str| format!("CREATE TABLE {name} (owner name); {}", protection.replace('?', name));
    let mut release = Release::new([&table("customer", protections[0]), &table("account", protections[1])], renames(&[("public.customer", same("account"))])?).await?;
    let reader = format!("{}_reader", release.database.name);
    release.database.execute(format!("CREATE ROLE {reader} LOGIN PASSWORD '{PASSWORD}'; INSERT INTO customer VALUES ('{reader}'), ('another'); GRANT SELECT ON customer TO {reader}")).await?;
    release.apply().await?;
    release.declare(&table("account", PROTECTION), Renames::new()).await?;
    let mut session = release.database.login(&reader).await?;
    for state in ["with the folder that protects it", "after somebody gave the view the rights of its owner"] {
        release.apply().await?;
        assert_eq!(sqlx::query_scalar::<_, i64>(COUNT).fetch_one(&mut session).await?, 1, "rows of the reader {state}");
        release.database.execute("ALTER VIEW customer RESET (security_invoker)").await?;
    }
    Ok(())
}
