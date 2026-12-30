use core::assert_matches;
use core::cell::Cell;
use core::error::Error;
use core::slice;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use rstest::rstest;
use secrecy::SecretString;
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use tokio::time::{Instant, sleep};
use zirbana_postgres::PostgresError;
use zirbana_postgres::hazards::{Hazard, HazardKind, Renames};
use zirbana_postgres::schema::backfill::{Backfill, Batch, Obstruction, Outcome};
use zirbana_postgres::schema::catalog::{Catalog, Id, Kind, Scope};
use zirbana_postgres::schema::changes::{Changes, Fill, Retention, Step};
use zirbana_postgres::schema::installation;
use zirbana_postgres::schema::renames::{Due, Limitation, Transition};
use zirbana_postgres::schema::versions::{Records, SCHEMA, Version};
use zirbana_postgres_tests::{PASSWORD, SharedServer, options, sqlstate, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOCK_TIMEOUT: Duration = Duration::from_secs(1);

const PATIENCE: Duration = Duration::from_secs(120);

const ROWS: i64 = 300_000;

const FIRST: &str = "first";

const SECOND: &str = "second";

const CENTS: Option<[&str; 2]> = Some(["note * 100", "remark / 100"]);

const LOWERCASE: Option<[&str; 2]> = Some(["lower(coalesce(note, ''))", "remark"]);

type Tried<T> = Result<T, Box<dyn Error>>;

struct Release<'case> {
    pool: PgPool,
    declared: Catalog,
    renames: Renames,
    needed: &'case [&'case str],
}

impl Release<'_> {
    async fn due(&self) -> Tried<Due> { Ok(self.observed().await?.2) }

    async fn observed(&self) -> Tried<(Catalog, Records, Due)> {
        let mut connection = self.pool.acquire().await?;
        let (live, records) = (Catalog::read(&mut connection, &Scope { .. }).await?, Records::read(&mut connection).await?);
        let needed = self.needed.iter().map(|&version| version.to_owned()).collect();
        let due = Transition { live: &live, declared: &self.declared, renames: &self.renames, records: &records, needed: &needed }.due()?;
        Ok((live, records, due))
    }

    async fn planned(&self) -> Tried<(Due, Changes)> {
        let (live, records, due) = self.observed().await?;
        let versions = records.versions.into_iter().filter(|(digest, _)| self.needed.contains(&digest.as_str())).map(|(digest, version)| (digest, version.interface)).collect();
        let changes = live.changes(&self.declared, &Retention { versions: &versions, renamed: &due.renamed, .. })?;
        Ok((due, changes))
    }

    async fn change(&self) -> Tried<()> {
        let (_, changes) = self.planned().await?;
        run(&self.pool, &changes.steps).await
    }

    async fn apply(&self) -> Tried<()> {
        let due = self.due().await?;
        run(&self.pool, &due.before).await?;
        self.change().await?;
        run(&self.pool, &due.after).await
    }

    async fn apply_with_interruptions(&self) -> Tried<()> {
        let reviewed = self.due().await?;
        for step in &reviewed.before {
            run(&self.pool, slice::from_ref(step)).await?;
            let left = self.due().await?;
            assert!(reviewed.before.ends_with(&left.before), "steps left after `{step}`: {:?}", left.before);
            assert_eq!(left.after, reviewed.after, "steps that close what `{step}` began");
        }
        self.change().await?;
        run(&self.pool, &reviewed.after).await
    }

    async fn is_refused(&self) -> Tried<bool> {
        match self.due().await.map_err(<dyn Error>::downcast::<PostgresError>) {
            Err(Ok(failure)) => Ok(matches!(*failure, PostgresError::Refused { .. })),
            Err(Err(other)) => Err(other),
            Ok(_) => Ok(false),
        }
    }

    async fn assert_settled(&self) -> Tried<()> {
        let (due, changes) = self.planned().await?;
        assert_eq!((due, changes.steps), (Due::default(), Vec::new()), "steps left");
        Ok(())
    }

    async fn assert_open(&self) -> Tried<()> {
        let (due, changes) = self.planned().await?;
        assert_eq!((due.before, changes.steps, due.after), (Vec::new(), Vec::new(), Vec::new()), "steps left while a release needs the former names");
        Ok(())
    }

    async fn record(&self, digest: &str, catalog: &Catalog) -> Tried<()> {
        let version = Version { interface: catalog.interface(), basis: String::new(), approved: BTreeSet::new(), kept_for: BTreeSet::new() };
        let needed = self.needed.iter().map(|&version| version.to_owned()).collect();
        Ok(Records::settle(&mut *self.pool.acquire().await?, digest, &version, catalog.ids(), &needed, const { &BTreeSet::new() }).await?)
    }

    fn login(&self, role: &str) -> Tried<PgPool> { login(self.pool.connect_options().get_database().unwrap_or_default(), role) }
}

fn login(database: &str, role: &str) -> Tried<PgPool> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    Ok(PgPoolOptions::new().max_connections(4).connect_lazy_with(options(shared.port, role, &password, database)))
}

async fn with_logins<const COUNT: usize>(purposes: [&str; COUNT], check: impl AsyncFnOnce([String; COUNT]) -> Tried<()>) -> Tried<()> {
    let (shared, logins) = (SharedServer::of_this_run()?, purposes.map(unique));
    shared.administer(logins.iter().map(|login| format!("CREATE ROLE \"{login}\" LOGIN PASSWORD '{PASSWORD}'")).join("; ")).await?;
    let outcome = check(logins.clone()).await;
    let dropped = shared.administer(logins.iter().map(|login| format!("DROP ROLE \"{login}\"")).join("; ")).await;
    outcome?;
    Ok(dropped?)
}

async fn catalog(pool: &PgPool) -> Result<Catalog, sqlx::Error> { Catalog::read(&mut *pool.acquire().await?, &Scope { .. }).await }

async fn declared(sql: &str) -> Tried<Catalog> {
    let shared = SharedServer::of_this_run()?;
    let declaring = async |name: &str| {
        let pool = shared.connect(name);
        sqlx::raw_sql(AssertSqlSafe(sql.to_owned())).execute(&pool).await?;
        Ok::<_, Box<dyn Error>>(catalog(&pool).await?)
    };
    shared.with_database("declared", declaring).await
}

async fn with_release(former: &str, current: &str, renames: &str, needed: &[&str], check: impl AsyncFnOnce(Release<'_>) -> Tried<()>) -> Tried<()> {
    let shared = SharedServer::of_this_run()?;
    let run = async |live: &str| {
        let (declared, pool) = (declared(current).await?, shared.connect(live));
        sqlx::raw_sql(AssertSqlSafe(former.to_owned())).execute(&pool).await?;
        installation::install(&mut *pool.acquire().await?, &SCHEMA).await?;
        let release = Release { pool, declared, renames: decoded(renames)?, needed };
        release.record(FIRST, &catalog(&release.pool).await?).await?;
        check(release).await
    };
    shared.with_database("versions", run).await
}

async fn with_renamed_column(types: [&str; 2], conversion: Option<[&str; 2]>, check: impl AsyncFnOnce(Release<'_>) -> Tried<()>) -> Tried<()> {
    let table = |column: &str, data_type: &str| {
        format!(
            "CREATE DOMAIN present AS text CHECK (VALUE IS NOT NULL); CREATE DOMAIN positive AS int CHECK (VALUE > 0);
             CREATE TABLE sale (region text DEFAULT 'us', {column} {data_type}) PARTITION BY LIST (region);
             CREATE TABLE sale_us PARTITION OF sale FOR VALUES IN ('us'); CREATE TABLE sale_eu PARTITION OF sale FOR VALUES IN ('eu')"
        )
    };
    let [former, current] = [table("note", types[0]), table("remark", types[1])];
    let renamed = conversion.map_or_else(|| serde_json::json!("remark"), |[up, down]| serde_json::json!({ "to": "remark", "up": up, "down": down }));
    with_release(&former, &current, &serde_json::json!({ "public.sale.note": renamed }).to_string(), &[FIRST], check).await
}

async fn run(pool: &PgPool, steps: &[Step]) -> Tried<()> {
    let mut connection = pool.acquire().await?;
    for step in steps {
        match step {
            Step::Transaction { statements, .. } | Step::Build { statements, .. } => transact(&mut connection, statements).await?,
            Step::Backfill { relation, columns } => {
                let outcome = Backfill::new(relation, columns, LOCK_TIMEOUT).run(&mut connection, PATIENCE, |_| ()).await?;
                assert_eq!(outcome, Outcome::Complete, "the backfill of {relation}");
            }
            Step::Alone { .. } | Step::IndexRemoval { .. } | Step::ConcurrentIndex { .. } =>
                for statement in step.statements() {
                    sqlx::raw_sql(AssertSqlSafe(statement.clone())).execute(&mut *connection).await?;
                },
        }
    }
    Ok(())
}

async fn transact(connection: &mut PgConnection, statements: &[String]) -> Tried<()> {
    let bounded = format!("SET LOCAL lock_timeout = {}; {}", (LOCK_TIMEOUT / 2).as_millis(), statements.join(";\n"));
    let end = Instant::now() + PATIENCE;
    loop {
        match sqlx::raw_sql(AssertSqlSafe(bounded.clone())).execute(&mut *connection).await {
            Err(sqlx::Error::Database(answer)) if answer.code().as_deref() == Some("55P03") && Instant::now() < end => sleep(LOCK_TIMEOUT / 4).await,
            settled => break Ok(settled.map(drop)?),
        }
    }
}

async fn write(pool: &PgPool, [note, amount]: [&str; 2], longest: &Cell<Duration>) -> Result<(), sqlx::Error> {
    let statements = [format!("UPDATE orders SET {note} = {note} || $1::text, {amount} = {amount} + 1 WHERE id = $1"), format!("INSERT INTO orders ({note}, {amount}) VALUES ('new', $1)")];
    let writes = stream::iter(1_i64..).flat_map(|turn| stream::iter(statements.clone()).map(move |statement| (statement, (turn * 7_919).rem_euclid(ROWS) + 1)));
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

fn decoded(renames: &str) -> Tried<Renames> { Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(renames))?) }

async fn value<T>(pool: &PgPool, statement: &'static str) -> Result<T, sqlx::Error>
where T: for<'row> sqlx::Decode<'row, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin {
    sqlx::query_scalar(statement).fetch_one(pool).await
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LOAD]

#[tokio::test]
async fn two_releases_write_a_large_table_through_a_rename_and_wait_no_longer_than_stated() -> Tried<()> {
    const DIFFERING: &str = "SELECT count(*) FROM orders WHERE remark IS DISTINCT FROM note OR amount IS DISTINCT FROM cents / 100";
    let former = format!(
        "CREATE TABLE orders (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, note text NOT NULL DEFAULT 'open', amount int NOT NULL DEFAULT 7);
         CREATE INDEX orders_note ON orders (note);
         INSERT INTO orders (note, amount) SELECT 'n' || n, n FROM generate_series(1, {ROWS}) n"
    );
    let current = "CREATE TABLE orders (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, remark text NOT NULL DEFAULT 'open', cents int NOT NULL DEFAULT 700);
        CREATE INDEX orders_remark ON orders (remark)";
    let renames = r#"{ "public.orders.note": "remark", "public.orders.amount": { "to": "cents", "up": "amount * 100", "down": "cents / 100" } }"#;
    let check = async |mut release: Release<'_>, logins: [String; 2]| {
        let granted = logins.iter().map(|login| format!("GRANT SELECT, INSERT, UPDATE ON orders TO \"{login}\"")).join("; ");
        sqlx::raw_sql(AssertSqlSafe(granted)).execute(&release.pool).await?;
        let [former, current] = [release.login(&logins[0])?, release.login(&logins[1])?];
        let waits = [const { Cell::new(Duration::ZERO) }; 2];
        let former = async || write(&former, ["note", "amount"], &waits[0]).await;
        let current = async || write(&current, ["remark", "cents"], &waits[1]).await;

        let opening = async {
            let due = release.due().await?;
            let [open, rest @ ..] = due.before.as_slice() else { return Err("no rename is due".into()) };
            run(&release.pool, slice::from_ref(open)).await?;
            let [Step::Backfill { relation, columns }, ..] = rest else { return Err("no backfill follows".into()) };
            let mut interrupted = Backfill::new(relation, columns, LOCK_TIMEOUT);
            for _ in 0..6 {
                while let Batch::Waiting(_) = interrupted.advance(&mut *release.pool.acquire().await?).await? {}
            }
            let (position, blocks) = sqlx::query_as::<_, (i64, i64)>("SELECT position, blocks FROM schema_versions.backfill").fetch_one(&release.pool).await?;
            assert!(0 < position && position < blocks, "block {position} of {blocks} at the interruption");
            assert_eq!(release.due().await?.before, rest, "steps that are left are the end of the reviewed ones");
            run(&release.pool, rest).await
        };
        tokio::select! { opened = opening => opened?, written = former() => written? }
        assert_eq!(value::<i64>(&release.pool, DIFFERING).await?, 0, "rows whose columns differ before the new release starts");

        tokio::select! { changed = release.change() => changed?, written = former() => written?, written = current() => written? }
        assert_eq!(value::<i64>(&release.pool, DIFFERING).await?, 0, "rows whose columns differ while both releases write");
        assert_eq!(release.due().await?.after, [] as [Step; 0], "steps after the changes while the former release is needed");

        release.needed = &[SECOND];
        release.record(SECOND, &release.declared).await?;
        let closing = async {
            run(&release.pool, &release.due().await?.after).await?;
            release.change().await
        };
        tokio::select! { closed = closing => closed?, written = current() => written? }
        let columns = "SELECT string_agg(attname, ' ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'orders'::regclass AND attnum > 0 AND NOT attisdropped";
        assert_eq!(value::<String>(&release.pool, columns).await?, "id cents remark", "columns once the former release has retired");
        let longest = waits.map(Cell::into_inner);
        assert!(longest.iter().all(|longest| (Duration::from_nanos(1)..=LOCK_TIMEOUT).contains(longest)), "longest waits of the former and the current release: {longest:?}");
        Ok(())
    };
    with_logins(["former", "current"], async |logins| with_release(&former, current, renames, &[FIRST], async |release: Release<'_>| check(release, logins).await).await).await
}

#[tokio::test]
async fn rows_that_met_no_trigger_are_filled_before_the_new_name_is_used() -> Tried<()> {
    let table = |column: &str| {
        format!(
            "CREATE TABLE orders (id int, {column} text) PARTITION BY RANGE (id);
             CREATE TABLE orders_first PARTITION OF orders FOR VALUES FROM (0) TO (10000);
             CREATE TABLE orders_rest PARTITION OF orders FOR VALUES FROM (10000) TO (20000)"
        )
    };
    let (former, current) = (format!("{}; INSERT INTO orders SELECT n, repeat('n', 100) FROM generate_series(1, 19999) n", table("note")), table("remark"));
    let check = async |release: Release<'_>| {
        let due = release.due().await?;
        let [open, Step::Backfill { relation, columns }, rest @ ..] = due.before.as_slice() else { return Err("no backfill is due".into()) };
        run(&release.pool, slice::from_ref(open)).await?;
        let mut connection = release.pool.acquire().await?;
        let mut backfill = Backfill::new(relation, columns, LOCK_TIMEOUT);
        while !matches!(backfill.advance(&mut connection).await?, Batch::Filled { table, .. } if table == "public.orders_rest") {}
        let loaded = "ALTER TABLE orders_first DISABLE TRIGGER ALL; INSERT INTO orders_first (id, note) VALUES (0, 'loaded'); ALTER TABLE orders_first ENABLE ALWAYS TRIGGER \"~ renamed columns\";
            CREATE TABLE orders_late (LIKE orders); INSERT INTO orders_late (id, note) VALUES (20000, 'attached');
            ALTER TABLE orders ATTACH PARTITION orders_late FOR VALUES FROM (20000) TO (30000)";
        sqlx::raw_sql(loaded).execute(&release.pool).await?;
        assert_eq!(backfill.run(&mut connection, PATIENCE, |_| ()).await?, Outcome::Complete);
        run(&release.pool, rest).await?;
        let filled = sqlx::query_as::<_, (i64, i64)>("SELECT count(*), count(*) FILTER (WHERE remark = note) FROM orders").fetch_one(&release.pool).await?;
        assert_eq!(filled, (20_001, 20_001), "all rows and filled ones");
        Ok(())
    };
    with_release(&former, &current, r#"{ "public.orders.note": "remark" }"#, &[FIRST], check).await
}

#[tokio::test]
async fn a_batch_that_takes_too_long_waits_and_leaves_its_rows_to_a_longer_one() -> Tried<()> {
    let table = |column: &str| format!("CREATE FUNCTION slowly(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN PERFORM pg_sleep(0.1); RETURN $1; END'; CREATE TABLE sale ({column} int)");
    let (former, current) = (format!("{}; INSERT INTO sale VALUES (1)", table("note")), table("remark"));
    let renames = r#"{ "public.sale.note": { "to": "remark", "up": "public.slowly(note)", "down": "remark" } }"#;
    let check = async |release: Release<'_>| {
        let due = release.due().await?;
        let [open, rest @ ..] = due.before.as_slice() else { return Err("no rename is due".into()) };
        run(&release.pool, slice::from_ref(open)).await?;
        let [Step::Backfill { relation, columns }, ..] = rest else { return Err("no backfill follows".into()) };
        let hurried = Backfill::new(relation, columns, Duration::from_millis(50)).advance(&mut *release.pool.acquire().await?).await?;
        assert_eq!(hurried, Batch::Waiting(Obstruction::Time(relation.clone())), "answer of a batch that computes one row for longer than its limit");
        run(&release.pool, rest).await?;
        assert_eq!(value::<i32>(&release.pool, "SELECT remark FROM sale").await?, 1, "row the longer batch filled");
        Ok(())
    };
    with_release(&former, &current, renames, &[FIRST], check).await
}

#[tokio::test]
async fn a_backfill_that_moves_takes_longer_than_a_standstill_lasts() -> Tried<()> {
    const STANDSTILL: Duration = Duration::from_secs(1);
    let table = |column: &str| {
        format!("CREATE FUNCTION slowly(text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS 'BEGIN PERFORM pg_sleep(0.02); RETURN $1; END'; CREATE TABLE sale ({column} text) WITH (fillfactor = 10)")
    };
    let (former, current) = (format!("{}; INSERT INTO sale SELECT repeat('n', 700) FROM generate_series(1, 30)", table("note")), table("remark"));
    let renames = r#"{ "public.sale.note": { "to": "remark", "up": "public.slowly(note)", "down": "remark" } }"#;
    let check = async |release: Release<'_>| {
        let due = release.due().await?;
        let [open, Step::Backfill { relation, columns }, ..] = due.before.as_slice() else { return Err("no backfill is due".into()) };
        run(&release.pool, slice::from_ref(open)).await?;
        let (started, mut batches) = (Instant::now(), Vec::new());
        let outcome = Backfill::new(relation, columns, LOCK_TIMEOUT).run(&mut *release.pool.acquire().await?, STANDSTILL, |batch| batches.push(batch.clone())).await?;
        assert_eq!(outcome, Outcome::Complete, "answer after {:?} and {batches:?}", started.elapsed());
        assert!(started.elapsed() > STANDSTILL, "{:?} for a backfill that has to outlast a standstill", started.elapsed());
        let filled = batches.iter().filter_map(|batch| if let Batch::Filled { read_bytes, total_bytes, rows, .. } = batch { Some((*read_bytes, *total_bytes, *rows)) } else { None }).collect_vec();
        let (rows, last) = (filled.iter().map(|(.., rows)| rows).sum::<u64>(), filled.last().map(|&(read, total, _)| (read, total)));
        assert_eq!((rows, last), (30, Some((30 * 8192, 30 * 8192))), "rows of all batches, and the bytes behind the last one of {filled:?}");
        Ok(())
    };
    with_release(&former, &current, renames, &[FIRST], check).await
}

#[tokio::test]
async fn a_row_that_an_app_holds_is_filled_once_the_app_lets_go() -> Tried<()> {
    let table = |column: &str| format!("CREATE TABLE sale ({column} int)");
    let former = format!("{}; INSERT INTO sale VALUES (1), (2)", table("note"));
    let check = async |release: Release<'_>| {
        let due = release.due().await?;
        let [open, Step::Backfill { relation, columns }, ..] = due.before.as_slice() else { return Err("no backfill is due".into()) };
        run(&release.pool, slice::from_ref(open)).await?;
        let (mut connection, mut app) = (release.pool.acquire().await?, release.pool.begin().await?);
        let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid() FROM sale WHERE note = 1 FOR UPDATE").fetch_one(&mut *app).await?;
        let mut waits = 0;
        let held = Backfill::new(relation, columns, LOCK_TIMEOUT).run(&mut connection, Duration::from_secs(1), |batch| waits += usize::from(matches!(batch, Batch::Waiting(_)))).await?;
        let Outcome::Unfinished(Some(Obstruction::Rows { table, oldest: Some(oldest) })) = held else { return Err(format!("{held:?} while the app holds a row").into()) };
        assert_eq!((&table, oldest.pid, waits), (relation, pid.cast_unsigned(), 1), "table, session in the way, and how often a run reports it");
        assert_eq!(value::<i64>(&release.pool, "SELECT count(*) FROM sale WHERE remark = note").await?, 1, "rows filled beside the one the app holds");
        app.commit().await?;
        assert_eq!(Backfill::new(relation, columns, LOCK_TIMEOUT).run(&mut connection, PATIENCE, |_| ()).await?, Outcome::Complete, "answer once the app has let go");
        assert_eq!(value::<i64>(&release.pool, "SELECT count(*) FROM sale WHERE remark = note").await?, 2, "rows filled in the end");
        Ok(())
    };
    with_release(&former, &table("remark"), r#"{ "public.sale.note": "remark" }"#, &[FIRST], check).await
}

#[tokio::test]
async fn a_backfill_leaves_what_the_new_release_wrote() -> Tried<()> {
    let check = async |release: Release<'_>| {
        let due = release.due().await?;
        run(&release.pool, &due.before).await?;
        sqlx::raw_sql("INSERT INTO sale (remark) VALUES (1055)").execute(&release.pool).await?;
        let backfills = due.before.iter().filter(|step| matches!(step, Step::Backfill { .. })).cloned().collect_vec();
        run(&release.pool, &backfills).await?;
        let held = sqlx::query_as::<_, (i32, i32)>("SELECT note, remark FROM sale").fetch_one(&release.pool).await?;
        assert_eq!((backfills.len(), held), (1, (10, 1055)), "backfills run once more, and the former and current column after them");
        Ok(())
    };
    with_renamed_column(["int"; 2], CENTS, check).await
}

#[tokio::test]
async fn rows_a_policy_hides_from_the_login_end_a_backfill_before_it_records_anything() -> Tried<()> {
    let table = "CREATE TABLE sale (tenant int, note text, remark text); INSERT INTO sale SELECT n % 2, 'n' FROM generate_series(1, 10) n;
        ALTER TABLE sale ENABLE ROW LEVEL SECURITY; ALTER TABLE sale FORCE ROW LEVEL SECURITY; CREATE POLICY half ON sale USING (tenant = 0)";
    with_logins(["owner"], async |[owner]| {
        let shared = SharedServer::of_this_run()?;
        let check = async |database: &str| {
            let administrator = shared.connect(database);
            sqlx::raw_sql(AssertSqlSafe(format!("ALTER DATABASE {database} OWNER TO \"{owner}\""))).execute(&administrator).await?;
            let pool = login(database, &owner)?;
            sqlx::raw_sql(table).execute(&pool).await?;
            let mut connection = pool.acquire().await?;
            installation::install(&mut connection, &SCHEMA).await?;
            let columns = [Fill { column: "remark".to_owned(), expression: "note".to_owned() }];
            let failed = Backfill::new("public.sale", &columns, LOCK_TIMEOUT).run(&mut connection, PATIENCE, |_| ()).await;
            assert_eq!(failed.map_err(|failure| failure.code().map(str::to_owned)), Err(Some("42501".to_owned())), "answer to a login that sees half of the rows");
            let filled = "SELECT (SELECT count(*) FROM schema_versions.backfill) + (SELECT count(remark) FROM sale)";
            assert_eq!(value::<i64>(&administrator, filled).await?, 0, "records and filled rows");
            Ok::<_, Box<dyn Error>>(())
        };
        shared.with_database("hidden", check).await
    })
    .await
}

#[tokio::test]
async fn a_plan_over_two_tables_goes_on_after_the_first_one() -> Tried<()> {
    let tables = |column: &str| format!("CREATE TABLE refund ({column}); CREATE TABLE sale ({column})");
    let (former, current) = (tables("note text"), format!("CREATE DOMAIN label AS text; {}", tables("remark label")));
    let renamed = serde_json::json!({ "to": "remark", "up": "note::public.label", "down": "remark::text" });
    let check = async |release: Release<'_>| {
        release.apply_with_interruptions().await?;
        sqlx::raw_sql("INSERT INTO sale (remark) VALUES ('one'); INSERT INTO refund (note) VALUES ('two')").execute(&release.pool).await?;
        let read = "SELECT concat_ws(' ', sale.note, refund.remark) FROM sale, refund";
        assert_eq!(value::<String>(&release.pool, read).await?, "one two", "what each table keeps equal");
        release.assert_open().await
    };
    with_release(&former, &current, &serde_json::json!({ "public.sale.note": renamed, "public.refund.note": renamed }).to_string(), &[FIRST], check).await
}

#[rstest]
#[case::while_only_the_former_name_is_written(&[], Some("late"))]
#[case::once_a_release_writes_the_new_name(&[SECOND], None)]
#[tokio::test]
async fn a_lost_trigger_comes_back_and_fills_only_what_no_release_wrote(
    #[case] recorded: &[&str],
    #[case] late: Option<&str>,
    #[values("ALTER TABLE sale DISABLE TRIGGER ALL", "DROP TRIGGER \"~ renamed columns\" ON sale")] loss: &'static str,
) -> Tried<()> {
    let check = async |release: Release<'_>| {
        run(&release.pool, &release.due().await?.before).await?;
        release.change().await?;
        for version in recorded {
            release.record(version, &release.declared).await?;
        }
        sqlx::raw_sql(loss).execute(&release.pool).await?;
        sqlx::raw_sql("INSERT INTO sale (note) VALUES ('late')").execute(&release.pool).await?;
        let (due, table) = (release.due().await?, Id { kind: Kind::Table, path: "public.sale".to_owned() });
        let diverged = recorded.iter().map(|_| Limitation::Diverged { table: table.clone(), former: "note".to_owned(), current: "remark".to_owned() }).collect_vec();
        assert_eq!(due.limitations, diverged, "what the plan says after `{loss}`");
        run(&release.pool, &due.before).await?;
        sqlx::raw_sql("INSERT INTO sale (note) VALUES ('next')").execute(&release.pool).await?;
        let written = sqlx::query_scalar::<_, Option<String>>("SELECT remark FROM sale ORDER BY note").fetch_all(&release.pool).await?;
        assert_eq!(written, [late.map(str::to_owned), Some("next".to_owned())], "new names of the row beside the lost trigger and of the next one");
        assert_eq!(release.due().await?.before, [] as [Step; 0], "steps left");
        Ok(())
    };
    with_release("CREATE TABLE sale (note text)", "CREATE TABLE sale (remark text)", r#"{ "public.sale.note": "remark" }"#, &[FIRST], check).await
}

#[tokio::test]
async fn records_of_a_dropped_table_leave_with_the_next_release() -> Tried<()> {
    let [former, current] = ["note", "remark"].map(|name| format!("CREATE TABLE sale ({name} text); INSERT INTO sale VALUES ('one')"));
    let check = async |release: Release<'_>| {
        let due = release.due().await?;
        let [open, Step::Backfill { relation, columns }, ..] = due.before.as_slice() else { return Err("no backfill is due".into()) };
        run(&release.pool, slice::from_ref(open)).await?;
        assert_matches!(Backfill::new(relation, columns, LOCK_TIMEOUT).advance(&mut *release.pool.acquire().await?).await?, Batch::Filled { rows: 1, .. });
        sqlx::raw_sql("DROP TABLE sale").execute(&release.pool).await?;
        let records = "SELECT (SELECT count(*) FROM schema_versions.column_rename) + (SELECT count(*) FROM schema_versions.backfill)";
        assert_eq!(value::<i64>(&release.pool, records).await?, 2, "records of the dropped table");
        release.record(SECOND, &release.declared).await?;
        assert_eq!(value::<i64>(&release.pool, records).await?, 0, "records once a release has settled");
        Ok(())
    };
    with_release(&former, &current, r#"{ "public.sale.note": "remark" }"#, &[FIRST], check).await
}

// --- [WRITERS]

#[rstest]
#[case::null_of_the_former_release_beside_a_default(["text DEFAULT 'open'"; 2], None, "INSERT INTO sale (note) VALUES (NULL)", [None, None])]
#[case::null_of_the_new_release_beside_a_default(["text DEFAULT 'open'"; 2], None, "INSERT INTO sale (remark) VALUES (NULL)", [None, None])]
#[case::left_out(["int DEFAULT 7", "int DEFAULT 700"], CENTS, "INSERT INTO sale DEFAULT VALUES", [Some("7"), Some("700")])]
#[case::cents_in_a_row_that_moves(["int DEFAULT 7", "int DEFAULT 700"], CENTS, "INSERT INTO sale (remark) VALUES (1055); UPDATE sale SET region = 'eu'", [Some("10"), Some("1055")])]
#[case::capitals_in_a_row_that_moves(["text", "text DEFAULT ''"], LOWERCASE, "INSERT INTO sale (note) VALUES ('A'); UPDATE sale SET region = 'eu'", [Some("A"), Some("a")])]
#[case::type_without_equality(["json"; 2], None, "INSERT INTO sale (note) VALUES ('1'); UPDATE sale SET remark = '2'", [Some("2"), Some("2")])]
#[case::left_out_while_the_new_column_takes_no_null(["int", "int NOT NULL"], Some(["coalesce(note, 0)", "remark"]), "INSERT INTO sale DEFAULT VALUES", [None, Some("0")])]
#[case::left_out_beside_a_default_computed_at_each_insert(["int DEFAULT 7 + floor(random())::int", "int NOT NULL"], None, "INSERT INTO sale DEFAULT VALUES", [Some("7"), Some("7")])]
#[case::equal_number_with_more_digits(["numeric"; 2], None, "INSERT INTO sale (note) VALUES (1.0); UPDATE sale SET note = 1.00", [Some("1.00"), Some("1.00")])]
#[tokio::test]
async fn each_release_reads_what_the_other_one_wrote(#[case] types: [&str; 2], #[case] conversion: Option<[&str; 2]>, #[case] writes: &'static str, #[case] expected: [Option<&str>; 2]) -> Tried<()> {
    let check = async |release: Release<'_>| {
        run(&release.pool, &release.due().await?.before).await?;
        sqlx::raw_sql(writes).execute(&release.pool).await?;
        let held = sqlx::query_as::<_, (Option<String>, Option<String>)>("SELECT note::text, remark::text FROM sale").fetch_one(&release.pool).await?;
        assert_eq!([held.0.as_deref(), held.1.as_deref()], expected, "former and current column after `{writes}`");
        Ok(())
    };
    with_renamed_column(types, conversion, check).await
}

#[rstest]
#[case::domain_whose_check_takes_no_null(["text", "present"], ["coalesce(note, '')", "remark"], Some("23514"))]
#[case::domain_whose_check_passes_null(["int", "positive"], ["note", "remark"], None)]
#[case::value_in_place_of_a_null_that_was_left_out(["int"; 2], ["coalesce(note, 0)", "remark"], Some("P0004"))]
#[case::value_in_place_of_null_that_is_the_new_default(["int", "int DEFAULT 0"], ["coalesce(note, 0)", "remark"], None)]
#[case::value_that_differs_at_each_call(["int"; 2], ["note + floor(random())::int", "remark"], Some("42P17"))]
#[tokio::test]
async fn a_copy_without_rows_shows_what_the_rename_of_a_full_table_would_meet(#[case] types: [&str; 2], #[case] conversion: [&str; 2], #[case] refusal: Option<&str>) -> Tried<()> {
    let check = async |release: Release<'_>| {
        let due = release.due().await?;
        run(&release.pool, &due.before).await?;
        let judging = due.judgements.iter().flat_map(|judgement| &judgement.statements).join(";\n");
        let mut transaction = release.pool.begin().await?;
        let judged = sqlx::raw_sql(AssertSqlSafe(judging.clone())).execute(&mut *transaction).await;
        assert_eq!(sqlstate(judged)?.as_deref(), refusal, "answer to `{judging}`");
        Ok(())
    };
    with_renamed_column(types, Some(conversion), check).await
}

#[rstest]
#[case::identity("CREATE TABLE sale (? bigint GENERATED ALWAYS AS IDENTITY)")]
#[case::primary_key("CREATE TABLE sale (? int PRIMARY KEY)")]
#[case::partition_key("CREATE TABLE sale (? int) PARTITION BY LIST (?)")]
#[case::target_of_a_foreign_key("CREATE TABLE sale (? int UNIQUE); CREATE TABLE line (sale int REFERENCES sale (?))")]
#[case::column_with_heirs("CREATE TABLE sale (? int); CREATE TABLE returned () INHERITS (sale)")]
#[case::default_that_differs_at_each_insert("CREATE TABLE sale (? uuid DEFAULT gen_random_uuid())")]
#[tokio::test]
async fn a_column_that_cannot_stand_twice_waits_for_the_release_that_names_it(#[case] table: &str) -> Tried<()> {
    let [former, current] = ["note", "remark"].map(|name| table.replace('?', name));
    let check = async |mut release: Release<'_>| {
        assert!(release.is_refused().await?, "while a release names it: {former}");
        release.needed = &[];
        run(&release.pool, &release.due().await?.before).await?;
        release.change().await?;
        release.assert_settled().await
    };
    with_release(&former, &current, r#"{ "public.sale.note": "remark" }"#, &[FIRST], check).await
}

#[rstest]
#[case::plain_column("CREATE TABLE sale (price int, note int)")]
#[case::identity("CREATE TABLE sale (price int, note int GENERATED BY DEFAULT AS IDENTITY)")]
#[tokio::test]
async fn a_column_with_values_of_its_own_never_becomes_a_computed_one(#[case] former: &str) -> Tried<()> {
    let check = async |release: Release<'_>| {
        assert!(release.is_refused().await?, "without a release that names it: {former}");
        Ok(())
    };
    with_release(former, "CREATE TABLE sale (price int, remark int GENERATED ALWAYS AS (price * 2) STORED)", r#"{ "public.sale.note": "remark" }"#, &[], check).await
}

#[tokio::test]
async fn a_computed_column_answers_to_both_names_until_the_former_release_retires() -> Tried<()> {
    let [former, current] = ["note", "remark"].map(|name| format!("CREATE TABLE sale (price int, {name} int GENERATED ALWAYS AS (price * 2) STORED)"));
    let check = async |mut release: Release<'_>| {
        run(&release.pool, &release.due().await?.before).await?;
        release.change().await?;
        let read = sqlx::query_as::<_, (i32, i32)>("INSERT INTO sale (price) VALUES (4) RETURNING note, remark").fetch_one(&release.pool).await?;
        assert_eq!(read, (8, 8), "former and current column");
        release.needed = &[SECOND];
        release.record(SECOND, &release.declared).await?;
        run(&release.pool, &release.due().await?.after).await?;
        assert_eq!(value::<i64>(&release.pool, "SELECT count(*) FROM pg_attribute WHERE attrelid = 'sale'::regclass AND attname = 'note'").await?, 0, "former columns left");
        release.assert_settled().await
    };
    with_release(&former, &current, r#"{ "public.sale.note": "remark" }"#, &[FIRST], check).await
}

#[rstest]
#[case::given_up("CREATE TABLE sale (note int); CREATE VIEW recent AS SELECT note FROM sale", "{}", "note", 3)]
#[case::to_another_name("CREATE TABLE sale (entry int); CREATE VIEW recent AS SELECT entry AS note FROM sale", r#"{ "public.sale.note": "entry" }"#, "note entry", 6)]
#[case::by_another_conversion(
    "CREATE TABLE sale (remark int UNIQUE); CREATE VIEW recent AS SELECT remark AS note FROM sale",
    r#"{ "public.sale.note": { "to": "remark", "up": "note * 4", "down": "remark / 4" } }"#,
    "note remark",
    15
)]
#[tokio::test]
async fn a_rename_that_no_release_uses_yet_can_become_another(
    #[case] next: &str,
    #[case] renames: &str,
    #[case] columns: &str,
    #[case] total: i64,
    #[values(1, 2, usize::MAX)] reached: usize,
) -> Tried<()> {
    let former = "CREATE TABLE sale (note int); CREATE VIEW recent AS SELECT note FROM sale; INSERT INTO sale VALUES (1), (2)";
    let current = "CREATE TABLE sale (remark int UNIQUE); CREATE VIEW recent AS SELECT remark AS note FROM sale";
    let check = async |mut release: Release<'_>| {
        let due = release.due().await?;
        match due.before.get(..reached) {
            Some(steps) => run(&release.pool, steps).await?,
            None => release.apply().await?,
        }
        (release.declared, release.renames) = (declared(next).await?, decoded(renames)?);
        release.apply().await?;
        let held = "SELECT string_agg(attname, ' ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'sale'::regclass AND attnum > 0 AND NOT attisdropped";
        assert_eq!(value::<String>(&release.pool, held).await?, columns, "columns of the table");
        let sum = "SELECT sum((SELECT sum(value::int) FROM jsonb_each_text(to_jsonb(sale))))::bigint FROM sale";
        assert_eq!(value::<i64>(&release.pool, sum).await?, total, "sum of all columns of both rows");
        release.assert_open().await
    };
    with_release(former, current, r#"{ "public.sale.note": { "to": "remark", "up": "note * 2", "down": "remark / 2" } }"#, &[FIRST], check).await
}

#[rstest]
#[case::first_name_with_its_release(false, &[FIRST], Ok("note entry"))]
#[case::first_name_alone(false, &[], Ok("entry"))]
#[case::open_rename_whose_releases_both_run(true, &[FIRST, SECOND], Err("first"))]
#[case::open_rename_given_up(true, &[FIRST], Ok("note entry"))]
#[case::open_rename_whose_first_release_retired(true, &[SECOND], Ok("remark entry"))]
#[case::open_rename_that_nobody_needs(true, &[], Ok("entry"))]
#[tokio::test]
async fn one_folder_leads_databases_at_two_former_names_to_one_new_name(#[case] is_open: bool, #[case] needed: &'static [&'static str], #[case] expected: Result<&str, &str>) -> Tried<()> {
    let [former, current] = ["note", "remark"].map(|name| format!("CREATE TABLE sale ({name} text)"));
    let filled = format!("{former}; INSERT INTO sale VALUES ('one'), (NULL)");
    let check = async |mut release: Release<'_>| {
        if is_open {
            release.apply().await?;
            release.record(SECOND, &release.declared).await?;
        }
        (release.declared, release.needed) = (declared("CREATE TABLE sale (entry text)").await?, needed);
        release.renames = decoded(r#"{ "public.sale.note": "entry", "public.sale.remark": "entry" }"#)?;
        let columns = match expected {
            Ok(columns) => columns,
            Err(waiting) => {
                let refused = release.due().await.map_err(|failure| failure.to_string());
                assert_matches!(refused, Err(reason) if reason.contains(waiting) && !reason.contains(SECOND), "release the plan waits for");
                return Ok(());
            }
        };
        assert_eq!(release.due().await?.limitations, [] as [Limitation; 0], "what the plan says of names this database lacks");
        release.apply_with_interruptions().await?;
        let held = "SELECT string_agg(attname, ' ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'sale'::regclass AND attnum > 0 AND NOT attisdropped";
        assert_eq!(value::<String>(&release.pool, held).await?, columns, "columns of the table");
        assert_eq!(value::<i64>(&release.pool, "SELECT count(*) FROM sale WHERE entry = 'one'").await?, 1, "rows with the value of the former name");
        release.assert_open().await
    };
    with_release(&filled, &current, r#"{ "public.sale.note": "remark" }"#, &[FIRST], check).await
}

#[rstest]
#[case::columns("CREATE TABLE sale (note text, remark text)", "CREATE TABLE sale (entry text)", r#"{ "public.sale.note": "entry", "public.sale.remark": "entry" }"#)]
#[case::tables("CREATE TABLE sale (id int); CREATE TABLE refund (id int)", "CREATE TABLE deal (id int)", r#"{ "public.sale": "deal", "public.refund": "deal" }"#)]
#[case::expressions_for_one_column(
    "CREATE TABLE deal (note int)",
    "CREATE TABLE deal (entry int)",
    r#"{ "public.sale": "deal", "public.sale.note": { "to": "entry", "up": "note * 2", "down": "entry / 2" }, "public.deal.note": { "to": "entry", "up": "note * 3", "down": "entry / 3" } }"#
)]
#[tokio::test]
async fn values_of_two_objects_never_meet_under_one_new_name(#[case] former: &str, #[case] current: &str, #[case] renames: &str) -> Tried<()> {
    let check = async |release: Release<'_>| {
        assert!(release.is_refused().await?, "{renames} in a database with {former}");
        Ok(())
    };
    with_release(former, current, renames, &[], check).await
}

#[rstest]
#[case::with_its_default("'open'", false)]
#[case::with_another_default("'new'", true)]
#[tokio::test]
async fn a_column_goes_back_to_its_former_name_and_loses_no_write(#[case] default: &str, #[case] is_refused: bool, #[values("{}", r#"{ "public.sale.remark": "note" }"#)] back: &str) -> Tried<()> {
    let [former, current] = ["note", "remark"].map(|name| format!("CREATE TABLE sale (id int GENERATED ALWAYS AS IDENTITY, {name} text DEFAULT 'open')"));
    let check = async |mut release: Release<'_>| {
        release.apply().await?;
        release.record(SECOND, &release.declared).await?;
        let restored = format!("CREATE TABLE sale (id int GENERATED ALWAYS AS IDENTITY, note text DEFAULT {default})");
        (release.declared, release.renames, release.needed) = (declared(&restored).await?, decoded(back)?, &[FIRST, SECOND]);
        assert_eq!(release.is_refused().await?, is_refused, "whether the plan refuses the default {default}");
        if !is_refused {
            release.apply().await?;
            sqlx::raw_sql("INSERT INTO sale (remark) VALUES ('second'); INSERT INTO sale (note) VALUES ('first')").execute(&release.pool).await?;
            let written = "SELECT string_agg(concat_ws(' ', note, remark), ', ' ORDER BY id) FROM sale";
            assert_eq!(value::<String>(&release.pool, written).await?, "second second, first first", "both columns of what each release wrote");
        }
        Ok(())
    };
    with_release(&former, &current, r#"{ "public.sale.note": "remark" }"#, &[FIRST], check).await
}

#[rstest]
#[case::same_check("text", &[], Some("23514"))]
#[case::check_whose_literal_follows_the_name("body", &["sale_body_check"], None)]
#[tokio::test]
async fn a_new_column_has_the_readers_and_the_constraints_of_the_former_one(#[case] literal: &str, #[case] judging: &[&str], #[case] refusal: Option<&str>) -> Tried<()> {
    let table = |column: &str, literal: &str| format!("CREATE TABLE sale (id int, {column} text UNIQUE CHECK ({column} <> '' AND {column} <> '{literal}'))");
    let check = async |release: Release<'_>, reader: &str| {
        sqlx::raw_sql(AssertSqlSafe(format!("GRANT SELECT (text) ON sale TO \"{reader}\""))).execute(&release.pool).await?;
        let due = release.due().await?;
        let constraint = |name: &str| Id { kind: Kind::Constraint, path: format!("public.sale.{name}") };
        let judging = judging.iter().map(|name| Limitation::Constraint { constraint: constraint(name), column: "text".to_owned() });
        let expected = judging.chain([Limitation::Uniqueness { former: constraint("sale_text_key"), current: constraint("sale_body_key") }]).collect_vec();
        assert_eq!(due.limitations, expected, "what the plan says of the constraints");
        run(&release.pool, &due.before).await?;
        let reader = release.login(reader)?;
        sqlx::raw_sql("SELECT body FROM sale").execute(&reader).await?;
        assert_eq!(sqlstate(sqlx::raw_sql("SELECT id FROM sale").execute(&reader).await)?.as_deref(), Some("42501"), "column the reader could never read");
        assert_eq!(
            sqlstate(sqlx::raw_sql("INSERT INTO sale (text) VALUES ('text')").execute(&release.pool).await)?.as_deref(),
            refusal,
            "row the former check refuses, as long as the folder keeps it"
        );
        Ok(())
    };
    with_logins(["reader"], async |[reader]| {
        with_release(&table("text", "text"), &table("body", literal), r#"{ "public.sale.text": "body" }"#, &[FIRST], async |release: Release<'_>| check(release, &reader).await).await
    })
    .await
}

#[rstest]
#[case::expressions(["CREATE UNIQUE INDEX sale_?_hash ON sale (md5(?)); CREATE UNIQUE INDEX sale_?_lower ON sale (lower(?))"; 2], &["hash", "lower"])]
#[case::condition(["CREATE UNIQUE INDEX sale_?_id ON sale (id) WHERE ? IS NOT NULL"; 2], &["id"])]
#[case::column_beside_the_key(["CREATE UNIQUE INDEX sale_?_id ON sale (id) INCLUDE (?)"; 2], &[])]
#[case::index_that_the_folder_drops(["CREATE UNIQUE INDEX sale_?_part ON sale (?) WHERE id > 0", "CREATE UNIQUE INDEX sale_?_all ON sale (?)"], &[])]
#[tokio::test]
async fn the_plan_names_the_indexes_of_both_names_where_an_upsert_watches_one(#[case] indexes: [&str; 2], #[case] named: &[&str]) -> Tried<()> {
    let [former, current] = [("note", indexes[0]), ("remark", indexes[1])].map(|(column, indexes)| format!("CREATE TABLE sale (id int, {column} text); {}", indexes.replace('?', column)));
    let check = async |release: Release<'_>| {
        let (due, _) = release.planned().await?;
        let told = due.limitations.into_iter().filter(|limitation| matches!(limitation, Limitation::Uniqueness { .. })).collect_vec();
        let index = |column: &str, name: &str| Id { kind: Kind::Index, path: format!("public.sale_{column}_{name}") };
        let expected = named.iter().map(|name| Limitation::Uniqueness { former: index("note", name), current: index("remark", name) }).collect_vec();
        assert_eq!(told, expected, "indexes of both names for {former}");
        Ok(())
    };
    with_release(&former, &current, r#"{ "public.sale.note": "remark" }"#, &[FIRST], check).await
}

#[tokio::test]
async fn an_apply_finishes_a_conversion_nobody_waits_for_and_creates_what_no_name_leads_to() -> Tried<()> {
    let (former, current) = ("CREATE TABLE sale (amount int DEFAULT 7); INSERT INTO sale VALUES (5)", "CREATE TABLE sale (cents int DEFAULT 1); CREATE TABLE refund (id int)");
    let renames = r#"{ "public.sale.amount": { "to": "cents", "up": "amount * 100", "down": "cents / 100" }, "public.returned": "refund" }"#;
    let check = async |release: Release<'_>| {
        let due = release.due().await?;
        assert_eq!(due.limitations, [Limitation::Absent { former: "public.returned".to_owned(), current: "public.refund".to_owned() }], "what the plan says about the renames");
        run(&release.pool, &due.before).await?;
        release.change().await?;
        run(&release.pool, &due.after).await?;
        assert_eq!(value::<i32>(&release.pool, "SELECT cents FROM sale").await?, 500, "converted value");
        release.assert_settled().await
    };
    with_release(former, current, renames, &[], check).await
}

// --- [NAMES]

#[tokio::test]
async fn a_release_uses_a_table_a_view_and_a_routine_by_their_former_names_until_it_retires() -> Tried<()> {
    let former = "CREATE TABLE customer (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text NOT NULL, code text UNIQUE, secret text);
        CREATE VIEW recent AS SELECT id, name FROM customer;
        CREATE FUNCTION total(int) RETURNS int LANGUAGE sql STABLE RETURN $1 * 2;
        CREATE AGGREGATE tally(*) (SFUNC = int8inc, STYPE = int8, INITCOND = 0);
        REVOKE EXECUTE ON FUNCTION total(int) FROM PUBLIC;
        INSERT INTO customer (name, code) VALUES ('Ada', 'a')";
    let current = "CREATE SCHEMA crm;
        CREATE TABLE crm.account (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, title text NOT NULL, code text UNIQUE, secret text);
        CREATE VIEW latest AS SELECT id, title FROM crm.account;
        CREATE FUNCTION doubled(int) RETURNS int LANGUAGE sql STABLE RETURN $1 * 2;
        CREATE AGGREGATE crm.counted(*) (SFUNC = int8inc, STYPE = int8, INITCOND = 0)";
    let renames = r#"{ "public.customer": "crm.account", "public.customer.name": "title", "public.recent": "latest", "public.total(integer)": "doubled", "public.tally()": "crm.counted" }"#;
    let check = async |mut release: Release<'_>, reader: &str| {
        let granted =
            format!("GRANT SELECT (id, name, code), INSERT, UPDATE ON customer TO \"{reader}\"; GRANT SELECT ON recent TO \"{reader}\"; GRANT EXECUTE ON FUNCTION total(int) TO \"{reader}\"");
        sqlx::raw_sql(AssertSqlSafe(granted)).execute(&release.pool).await?;
        release.apply().await?;
        let reader = release.login(reader)?;
        sqlx::raw_sql("INSERT INTO customer (name, code) VALUES ('Grace', 'a') ON CONFLICT (code) DO UPDATE SET name = excluded.name").execute(&reader).await?;
        let read = sqlx::query_as::<_, (String, String, i32, i64)>("SELECT customer.name, recent.name, total(4), (SELECT tally(*) FROM recent) FROM recent JOIN customer USING (id)");
        assert_eq!(read.fetch_one(&reader).await?, ("Grace".to_owned(), "Grace".to_owned(), 8, 1), "row and answers under the former names");
        assert_eq!(sqlstate(sqlx::raw_sql("SELECT secret FROM customer").execute(&reader).await)?.as_deref(), Some("42501"), "column the role could never read");
        assert_eq!(value::<String>(&release.pool, "SELECT title FROM latest").await?, "Grace", "row under the new names");
        release.needed = &[SECOND];
        release.record(SECOND, &release.declared).await?;
        release.change().await?;
        let left = "SELECT to_regclass('customer') IS NULL AND to_regclass('recent') IS NULL AND to_regprocedure('total(int)') IS NULL AND to_regprocedure('tally()') IS NULL";
        assert!(value::<bool>(&release.pool, left).await?, "former names after the release has retired");
        release.assert_settled().await
    };
    with_logins(["reader"], async |[reader]| with_release(former, current, renames, &[FIRST], async |release: Release<'_>| check(release, &reader).await).await).await
}

#[rstest]
#[case::as_the_folder_alone_says("{}")]
#[case::as_entries_say(
    r#"{ "public.account": "customer", "public.account.title": "name", "public.account.cents": { "to": "amount", "up": "cents / 100", "down": "amount * 100" }, "public.rated": "ranked" }"#
)]
#[tokio::test]
async fn a_table_goes_back_to_its_former_name_while_releases_use_both(#[case] back: &str) -> Tried<()> {
    let former =
        "CREATE TABLE customer (id int PRIMARY KEY, name text, amount int NOT NULL DEFAULT 7); CREATE MATERIALIZED VIEW ranked AS SELECT 1 AS place; INSERT INTO customer VALUES (1, 'Ada', 5)";
    let current = "CREATE TABLE account (id int PRIMARY KEY, title text, cents int DEFAULT 700); CREATE MATERIALIZED VIEW rated AS SELECT 1 AS place";
    let renames =
        r#"{ "public.customer": "account", "public.customer.name": "title", "public.customer.amount": { "to": "cents", "up": "amount * 100", "down": "cents / 100" }, "public.ranked": "rated" }"#;
    let check = async |mut release: Release<'_>| {
        let restored = catalog(&release.pool).await?;
        release.apply().await?;
        release.assert_open().await?;
        release.record(SECOND, &release.declared).await?;
        (release.declared, release.renames, release.needed) = (restored, decoded(back)?, &[FIRST, SECOND]);
        release.apply().await?;
        sqlx::raw_sql("INSERT INTO account (id, title, cents) VALUES (2, 'Grace', 300)").execute(&release.pool).await?;
        let read = "SELECT string_agg(concat_ws(' ', name, amount, title, account.cents, ranked.place, rated.place), ', ' ORDER BY id) FROM customer JOIN account USING (id), ranked, rated";
        assert_eq!(value::<String>(&release.pool, read).await?, "Ada 5 Ada 500 1 1, Grace 3 Grace 300 1 1", "rows under both names");
        release.assert_open().await?;
        release.needed = &[FIRST];
        release.apply().await?;
        assert_eq!(
            value::<String>(&release.pool, "SELECT string_agg(attname, ' ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'customer'::regclass AND attnum > 0 AND NOT attisdropped").await?,
            "id name amount"
        );
        release.assert_settled().await
    };
    with_release(former, current, renames, &[FIRST], check).await
}

#[rstest]
#[case::before_the_second_name(false, &[FIRST], "id heading amount total")]
#[case::after_the_second_name_was_given_up(true, &[FIRST], "id heading amount total")]
#[case::after_the_first_release_retired(true, &[SECOND], "id heading cents total")]
#[case::after_both_retired(true, &[], "id heading total")]
#[tokio::test]
async fn tables_at_two_former_names_reach_one_new_name_with_their_columns(#[case] is_second: bool, #[case] needed: &'static [&'static str], #[case] columns: &str) -> Tried<()> {
    let former = "CREATE TABLE customer (id int PRIMARY KEY, name text, amount int); INSERT INTO customer VALUES (1, 'Ada', 5)";
    let current = "CREATE TABLE account (id int PRIMARY KEY, title text, cents int)";
    let renames = r#"{ "public.customer": "account", "public.customer.name": "title", "public.customer.amount": { "to": "cents", "up": "amount * 100", "down": "cents / 100" } }"#;
    let next = r#"{ "public.customer": "client", "public.account": "client", "public.customer.name": "heading", "public.account.title": "heading",
        "public.customer.amount": { "to": "total", "up": "amount * 1000", "down": "total / 1000" }, "public.account.cents": { "to": "total", "up": "cents * 10", "down": "total / 10" } }"#;
    let check = async |mut release: Release<'_>| {
        if is_second {
            release.apply().await?;
            release.record(SECOND, &release.declared).await?;
        }
        (release.declared, release.needed) = (declared("CREATE TABLE client (id int PRIMARY KEY, heading text, total int)").await?, needed);
        release.renames = decoded(next)?;
        assert!(!release.due().await?.limitations.iter().any(|limitation| matches!(limitation, Limitation::Absent { .. })), "names this database lacks are no news");
        release.apply_with_interruptions().await?;
        let held = "SELECT string_agg(attname, ' ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'client'::regclass AND attnum > 0 AND NOT attisdropped";
        assert_eq!(value::<String>(&release.pool, held).await?, columns, "columns of the table");
        assert_eq!(value::<String>(&release.pool, "SELECT concat_ws(' ', heading, total) FROM client").await?, "Ada 5000", "row under the new names");
        for version in needed {
            let read = if *version == FIRST { "SELECT concat_ws(' ', name, amount) FROM customer" } else { "SELECT concat_ws(' ', title, cents) FROM account" };
            let row = if *version == FIRST { "Ada 5" } else { "Ada 500" };
            assert_eq!(value::<String>(&release.pool, read).await?, row, "row under the names of the {version} release");
        }
        release.assert_open().await
    };
    with_release(former, current, renames, &[FIRST], check).await
}

#[tokio::test]
async fn an_index_stays_when_its_function_and_a_copy_of_it_reach_one_new_name() -> Tried<()> {
    const FILE: &str = "SELECT pg_relation_filenode('sale_total')::bigint";
    let schema = |name: &str| format!("CREATE TABLE sale (amount int); CREATE FUNCTION {name}(int) RETURNS int LANGUAGE sql IMMUTABLE RETURN $1 * 2; CREATE INDEX sale_total ON sale ({name}(amount))");
    let check = async |mut release: Release<'_>| {
        let file = value::<i64>(&release.pool, FILE).await?;
        release.apply().await?;
        release.record(SECOND, &release.declared).await?;
        release.declared = declared(&schema("twice")).await?;
        release.renames = decoded(r#"{ "public.total(integer)": "twice", "public.doubled(integer)": "twice" }"#)?;
        release.apply().await?;
        assert_eq!(value::<i64>(&release.pool, FILE).await?, file, "file of the index");
        assert_eq!(value::<i32>(&release.pool, "SELECT total(1) + twice(2)").await?, 6, "answers under the first and the last name");
        release.assert_open().await
    };
    with_release(&schema("total"), &schema("doubled"), r#"{ "public.total(integer)": "doubled" }"#, &[FIRST], check).await
}

#[rstest]
#[case::since_the_former_release([true, true])]
#[case::from_the_new_release_on([false, true])]
#[case::from_a_release_on_whose_folder_knows_no_rename([false, false])]
#[tokio::test]
async fn row_security_holds_under_the_former_name_of_a_table(#[case] is_protected: [bool; 2]) -> Tried<()> {
    const PROTECTED: &str = "CREATE TABLE account (owner name); ALTER TABLE account ENABLE ROW LEVEL SECURITY; CREATE POLICY own ON account USING (owner = current_user)";
    let [former, current] = [("customer", is_protected[0]), ("account", is_protected[1])]
        .map(|(table, is_protected)| if is_protected { PROTECTED.replace("account", table) } else { format!("CREATE TABLE {table} (owner name)") });
    let check = async |mut release: Release<'_>, reader: &str| {
        let filled = format!("INSERT INTO customer VALUES ('{reader}'), ('another'); GRANT SELECT ON customer TO \"{reader}\"");
        sqlx::raw_sql(AssertSqlSafe(filled)).execute(&release.pool).await?;
        release.apply().await?;
        (release.declared, release.renames) = (declared(PROTECTED).await?, Renames::new());
        release.apply().await?;
        let reader = release.login(reader)?;
        assert_eq!(value::<i64>(&reader, "SELECT count(*) FROM customer").await?, 1, "rows of the reader");
        sqlx::raw_sql("ALTER VIEW customer RESET (security_invoker)").execute(&release.pool).await?;
        release.apply().await?;
        assert_eq!(value::<i64>(&reader, "SELECT count(*) FROM customer").await?, 1, "rows of the reader after somebody gave the view the rights of its owner");
        Ok(())
    };
    let renames = r#"{ "public.customer": "account" }"#;
    with_logins(["reader"], async |[reader]| with_release(&former, &current, renames, &[FIRST], async |release: Release<'_>| check(release, &reader).await).await).await
}

#[rstest]
#[case::with_the_rights_of_its_owner("", Some(HazardKind::ExposeRows))]
#[case::with_the_rights_of_its_reader("WITH (security_invoker = true)", None)]
#[tokio::test]
async fn a_view_that_a_former_release_alone_reads_needs_approval_to_show_what_a_policy_hides(#[case] rights: &str, #[case] hazard: Option<HazardKind>) -> Tried<()> {
    let former = format!("CREATE TABLE sale (owner name); CREATE VIEW recent {rights} AS SELECT owner FROM sale");
    let current = "CREATE TABLE sale (owner name); ALTER TABLE sale ENABLE ROW LEVEL SECURITY; CREATE POLICY own ON sale USING (owner = current_user)";
    let check = async |release: Release<'_>| {
        let (_, changes) = release.planned().await?;
        assert_eq!(changes.hazards, hazard.map(|kind| Hazard { kind, path: "public.recent".to_owned() }).into_iter().collect::<BTreeSet<_>>(), "losses of the change");
        Ok(())
    };
    with_release(&former, current, "{}", &[FIRST], check).await
}
