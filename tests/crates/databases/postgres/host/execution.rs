use core::assert_matches;
use core::cell::Cell;
use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::nonpoison::Mutex;

use itertools::Itertools;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, PgPool};
use tokio::time::{Instant, sleep};
use zirbana_postgres::docker::{Endpoint, EndpointSpec};
use zirbana_postgres::hazards::{Hazard, HazardKind, Renamed, Renames};
use zirbana_postgres::installation::QualifiedName;
use zirbana_postgres::partitions::Partitioning;
use zirbana_postgres::schema::Declaration;
use zirbana_postgres::schema::backfill::{Batch, Obstruction};
use zirbana_postgres::schema::catalog::{Compatibility, Id, Kind, Work};
use zirbana_postgres::schema::changes::{Blocks, Disposition, Effect, Extent, Step};
use zirbana_postgres::schema::execution::{Event, Limits, Progress};
use zirbana_postgres::{Connection, PostgresError};
use zirbana_postgres_tests::{PASSWORD, SharedServer, both, login, until};

use super::declared::{Declared, Folder, changes, unapproved};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOCK_TIMEOUT: Duration = Duration::from_millis(400);

const NOTHING: &BTreeSet<Hazard> = &BTreeSet::new();

const NO_VERSIONS: &BTreeSet<String> = &BTreeSet::new();

fn folder(sql: &str) -> Folder { Folder::new(sql, BTreeSet::new()) }

fn column(path: &str) -> Id { Id { kind: Kind::Column, path: path.to_owned() } }

async fn owned(shared: &SharedServer, purpose: &str) -> Result<[String; 2], Box<dyn Error>> {
    let name = shared.create_database(purpose).await?;
    let owner = format!("{name}_owner");
    shared.administer(format!("CREATE ROLE {owner} LOGIN PASSWORD '{PASSWORD}'; ALTER DATABASE {name} OWNER TO {owner}")).await?;
    Ok([name, owner])
}

async fn count(pool: &PgPool, query: &'static str) -> Result<i64, sqlx::Error> { sqlx::query_scalar(query).fetch_one(pool).await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [WAITS]

#[tokio::test]
async fn an_app_waits_no_longer_than_the_lock_timeout_behind_a_change_that_waits_for_a_reader() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(folder("CREATE TABLE line (n bigint);").spec(&declared)).await?;
    let [impatient, patient] = [Duration::ZERO, Duration::from_mins(1)]
        .map(|patience| Folder { limits: Limits { lock_timeout: LOCK_TIMEOUT, patience, .. }, ..folder("CREATE TABLE line (n bigint, paid boolean NOT NULL DEFAULT false);") });
    let pool = shared.connect(&declared.name);
    let mut reader = pool.begin().await?;
    let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid() FROM (SELECT count(*) FROM line) counted").fetch_one(&mut *reader).await?;

    match declared.reconcile(impatient.spec(&declared)).await {
        Err(PostgresError::SchemaApply { blockers, remaining, .. }) =>
            assert_eq!((blockers.iter().map(|session| session.pid).collect::<Vec<_>>(), remaining.len()), (vec![pid.cast_unsigned()], 1), "who is in the way of {remaining:?}"),
        answer => return Err(format!("{answer:?} behind a reader").into()),
    }
    let is_over = Cell::new(false);
    let changing = async {
        let changed = declared.reconcile(patient.spec(&declared)).await;
        is_over.set(true);
        Ok::<_, Box<dyn Error>>(changed?)
    };
    let using = async {
        let mut waits = Vec::<Duration>::new();
        while !is_over.get() && waits.iter().filter(|wait| **wait > LOCK_TIMEOUT / 4).count() < 2 {
            let started = Instant::now();
            sqlx::raw_sql("SELECT FROM line").execute(&pool).await?;
            waits.push(started.elapsed());
            sleep(Duration::from_millis(5)).await;
        }
        reader.commit().await?;
        Ok(waits)
    };
    let ((), waits) = both(Box::pin(changing), using).await?;
    assert!(waits.iter().max() <= Some(&(LOCK_TIMEOUT * 2)), "{waits:?} for reads during two attempts of a change with {LOCK_TIMEOUT:?}");
    assert_eq!(declared.left(patient.spec(&declared)).await?, None, "a plan once the reader has ended");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn an_index_waits_for_a_writer_as_long_as_it_takes_and_goes_on_with_its_proposal_after_its_session_died() -> Result<(), Box<dyn Error>> {
    const UNFINISHED: &str = "EXISTS (SELECT FROM pg_index WHERE indrelid = 'line'::regclass AND NOT indisvalid)";
    const LONG_AWAITED: &str = "EXISTS (SELECT FROM pg_locks WHERE NOT granted AND locktype = 'virtualxid' AND clock_timestamp() - waitstart > interval '500 milliseconds')";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(folder("CREATE TABLE line (n bigint);").spec(&declared)).await?;
    let limits = Limits { lock_timeout: Duration::from_millis(1), patience: Duration::from_secs(5), .. };
    let indexed = Folder { limits, ..folder("CREATE TABLE line (n bigint); CREATE INDEX line_n ON line (n);") };
    let databases = [indexed.spec(&declared)];
    let spec = declared.server_spec(&databases);
    let plan = changes(&declared.server, &spec).await?;
    let pool = shared.connect(&declared.name);
    let mut writer = pool.begin().await?;
    let pid = sqlx::query_scalar::<_, i32>("INSERT INTO line VALUES (1) RETURNING pg_backend_pid()").fetch_one(&mut *writer).await?;

    let killing = async {
        until(&pool, UNFINISHED).await?;
        Ok::<_, Box<dyn Error>>(sqlx::raw_sql("SELECT pg_terminate_backend(pid) FROM pg_stat_progress_create_index WHERE datname = current_database()").execute(&pool).await?)
    };
    let (killed, stopped) = tokio::join!(declared.apply(&plan), killing);
    stopped?;
    assert!(killed.is_err(), "a run without its session");
    assert_eq!(count(&pool, "SELECT count(*) FROM pg_index WHERE indrelid = 'line'::regclass AND NOT indisvalid").await?, 1, "what the dead session left");

    let blocking = Mutex::new(BTreeSet::new());
    let report = |Progress { event, .. }: Progress<'_>| {
        if let Event::Blocked(sessions) = event {
            blocking.lock().extend(sessions.iter().map(|session| session.pid))
        }
    };
    let releasing = async {
        until(&pool, LONG_AWAITED).await?;
        while !blocking.lock().contains(&pid.cast_unsigned()) {
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, Box<dyn Error>>(writer.commit().await?)
    };
    let (finished, released) = tokio::join!(declared.apply_reporting(&plan, report), releasing);
    released?;
    finished?;
    assert_eq!(count(&pool, "SELECT count(*) FROM pg_index WHERE indrelid = 'line'::regclass AND indisvalid").await?, 1, "indexes after the second run of one plan");
    declared.apply(&plan).await?;
    assert_eq!(declared.left(indexed.spec(&declared)).await?, None, "a second plan, and the first one applied again");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn an_index_refused_by_the_rows_it_finds_leaves_nothing_that_refuses_the_next_ones() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, unique, wider] = [
        "CREATE TABLE seat (n bigint);",
        "CREATE TABLE seat (n bigint); CREATE UNIQUE INDEX seat_n ON seat (n);",
        "CREATE TABLE seat (n bigint, paid boolean); CREATE UNIQUE INDEX seat_n ON seat (n);",
    ]
    .map(folder);
    declared.reconcile(first.spec(&declared)).await?;
    let pool = shared.connect(&declared.name);
    sqlx::raw_sql("INSERT INTO seat VALUES (1), (1)").execute(&pool).await?;
    let refused = declared.reconcile(unique.spec(&declared)).await;
    let is_left = |remaining: &[Step]| matches!(remaining, [Step::ConcurrentIndex { .. }]);
    assert!(matches!(&refused, Err(failure @ PostgresError::SchemaApply { remaining, .. }) if failure.code() == Some("23505") && is_left(remaining)), "{refused:?} for a unique index over duplicates");
    sqlx::raw_sql("INSERT INTO seat VALUES (2), (2)").execute(&pool).await?;
    let by_hand = sqlx::raw_sql("CREATE UNIQUE INDEX CONCURRENTLY seat_n ON seat (n)").execute(&pool).await;
    assert!(by_hand.is_err(), "an index over duplicates, which stays invalid");
    sqlx::raw_sql("DELETE FROM seat a USING seat b WHERE a.n = b.n AND a.ctid > b.ctid").execute(&pool).await?;
    declared.reconcile(wider.spec(&declared)).await?;
    assert_eq!(declared.left(wider.spec(&declared)).await?, None, "a plan after an invalid index was built again behind another step");
    let repeated = sqlx::raw_sql("INSERT INTO seat VALUES (2)").execute(&pool).await;
    assert_eq!(repeated.err().and_then(|failure| failure.as_database_error()?.code().map(Cow::into_owned)), Some("23505".to_owned()), "a duplicate once the index stands");
    Ok(declared.dropped().await?)
}

// --- [PROPOSALS]

#[tokio::test]
async fn a_table_partitioned_by_declaration_takes_rows_at_once_and_counts_all_of_them_in_a_later_change() -> Result<(), Box<dyn Error>> {
    const FIRST: &str = "CREATE TABLE reading (n bigint NOT NULL) PARTITION BY RANGE (n); CREATE TABLE plain (n bigint);";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let partitioned = |name: &str| {
        BTreeMap::from([(QualifiedName { schema: "public".to_owned(), name: name.to_owned() }, Partitioning::Count { every: const { NonZero::new(1_000).unwrap() }, keep: None, ahead: None })])
    };
    let (partitions, misplaced) = (partitioned("reading"), partitioned("plain"));
    let [first, wider] = [FIRST, &FIRST.replace("n bigint NOT NULL", "n bigint NOT NULL, drawn float DEFAULT random()")].map(folder);

    let refused = declared.proposed(declared.declaring(Declaration { partitions: &misplaced, ..first.declaration() })).await;
    assert!(matches!(&refused, Err(PostgresError::Refused { reason, .. }) if reason.contains("public.plain")), "{refused:?} for partitions of a table that has none");
    let declaring = Declaration { partitions: &partitions, ..first.declaration() };
    let announced = declared.proposed(declared.declaring(declaring)).await?.ok_or("a new database has nothing to do")?;
    declared.reconcile(declared.declaring(declaring)).await?;
    let pool = shared.connect(&declared.name);
    let partitions_held = count(&pool, "SELECT count(*) FROM pg_inherits WHERE inhparent = 'reading'::regclass").await?;
    assert_eq!(i64::try_from(announced.partitions.len())?, partitions_held, "partitions announced as {:?}", announced.partitions);
    sqlx::raw_sql("INSERT INTO reading SELECT generate_series(0, 2999)").execute(&pool).await?;
    sqlx::raw_sql("VACUUM (FREEZE) reading").execute(&pool).await?;

    let widening = Declaration { partitions: &partitions, ..wider.declaration() };
    let proposal = declared.proposed(declared.declaring(widening)).await?.ok_or("a new column has nothing to do")?;
    let bytes = u64::try_from(count(&pool, "SELECT sum(pg_total_relation_size(relid))::bigint FROM pg_partition_tree('reading')").await?)?;
    let rewritten = Effect { relation: "public.reading".to_owned(), blocks: Blocks::ReadsAndWrites, work: Work::Rewrite };
    assert_eq!(proposal.extents().cloned().collect::<Vec<_>>(), [Extent { effect: rewritten, bytes: Some(bytes) }], "a volatile default over every partition");
    let databases = [declared.declaring(widening)];
    let spec = declared.server_spec(&databases);
    let mut observed = declared.server.observe(&spec).await?;
    observed.capacity.free_bytes = Some(bytes - 1);
    let short = declared.server.plan(&spec, observed).await.refused;
    assert!(matches!(short.values().collect::<Vec<_>>().as_slice(), [PostgresError::Refused { .. }]), "{short:?} with a byte less than the rewritten table needs");
    declared.reconcile(declared.declaring(widening)).await?;
    assert_eq!(count(&pool, "SELECT count(drawn) FROM reading").await?, 3_000, "rows with their new column");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn partitioned_tables_without_partitions_get_their_first_ones_from_the_folder() -> Result<(), Box<dyn Error>> {
    const PARENTS: &str = "CREATE TABLE trips (n bigint NOT NULL) PARTITION BY RANGE (n); CREATE TABLE parts (n bigint NOT NULL) PARTITION BY HASH (n);";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let children = "CREATE TABLE trips_rest PARTITION OF trips DEFAULT; CREATE TABLE parts_0 PARTITION OF parts FOR VALUES WITH (MODULUS 2, REMAINDER 0);";
    let [parents, whole] = [PARENTS.to_owned(), format!("{PARENTS} {children}")].map(|sql| folder(&sql));
    declared.reconcile(parents.spec(&declared)).await?;
    declared.reconcile(whole.spec(&declared)).await?;
    sqlx::raw_sql("INSERT INTO trips VALUES (1)").execute(&shared.connect(&declared.name)).await?;
    assert_eq!(declared.left(whole.spec(&declared)).await?, None, "a second plan");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_file_that_leaves_its_transaction_open_declares_what_it_holds() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [closed, open] = ["CREATE TABLE note (n bigint);\nCREATE VIEW notes AS SELECT n FROM note;", "BEGIN; CREATE TABLE note (n bigint);\nCREATE VIEW notes AS SELECT n FROM note;"].map(folder);
    declared.reconcile(closed.spec(&declared)).await?;
    let proposal = declared.proposed(open.spec(&declared)).await?.ok_or("other files have nothing to compare")?;
    assert!(proposal.steps.is_empty() && proposal.has_changes(), "{} for the same objects in files that nobody recorded", proposal.steps.changes);
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_version_no_release_needs_is_remembered_while_one_can_return_to_it_and_applied_as_new() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let losses = BTreeSet::from([Hazard { kind: HazardKind::DropColumn, path: "public.note.body".to_owned() }]);
    let [short, long] = ["id bigint PRIMARY KEY", "id bigint PRIMARY KEY, body text"].map(|columns| Folder::new(&format!("CREATE TABLE note ({columns});"), losses.clone()));
    let former = BTreeSet::from([long.declaration().digest()]);
    let answer = async || Ok::<_, PostgresError>(declared.server.schema_compatibility(&declared.name, &former).await?.into_values().next());
    let returning = || declared.declaring(Declaration { former_versions: &former, ..short.declaration() });
    declared.reconcile(long.spec(&declared)).await?;
    declared.reconcile(returning()).await?;
    let Some(Compatibility::Incompatible(gone)) = answer().await? else { return Err("the former version still fits without its column".into()) };
    assert_eq!(gone.into_iter().map(|obstacle| obstacle.object).collect_vec(), [column("public.note.body")], "what the former version misses");
    assert_eq!(declared.left(returning()).await?, None, "a second plan");

    declared.reconcile(long.spec(&declared)).await?;
    let back = answer().await?;
    assert!(matches!(&back, Some(Compatibility::Compatible { .. })), "{back:?} once its files are applied again");
    declared.reconcile(short.spec(&declared)).await?;
    assert_eq!(answer().await?, Some(Compatibility::Unrecorded), "once no release can return to it");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_rename_that_is_given_up_leaves_one_column_with_the_values_of_both_releases() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, renamed] = ["note", "remark"].map(|name| folder(&format!("CREATE TABLE orders (id bigint PRIMARY KEY, {name} text);")));
    declared.reconcile(first.spec(&declared)).await?;
    let pool = shared.connect(&declared.name);
    sqlx::raw_sql("INSERT INTO orders VALUES (1, 'before')").execute(&pool).await?;
    let renames = Renames::try_from(BTreeMap::from([("public.orders.note".to_owned(), Renamed::Same("remark".to_owned()))]))?;
    let serving = BTreeSet::from([first.declaration().digest()]);
    declared.reconcile(declared.declaring(Declaration { renames: &renames, needed_versions: &serving, ..renamed.declaration() })).await?;
    sqlx::raw_sql("INSERT INTO orders (id, note) VALUES (2, 'by the former release'); INSERT INTO orders (id, remark) VALUES (3, 'by the new one'); UPDATE orders SET remark = 'changed' WHERE id = 1")
        .execute(&pool)
        .await?;

    declared.reconcile(first.spec(&declared)).await?;
    let state = "SELECT concat_ws(' | ', (SELECT string_agg(attname, ',' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'orders'::regclass AND attnum > 0 AND NOT attisdropped),
        (SELECT string_agg(note, ', ' ORDER BY id) FROM orders), (SELECT count(*) FROM pg_trigger WHERE tgrelid = 'orders'::regclass))";
    assert_eq!(sqlx::query_scalar::<_, String>(state).fetch_one(&pool).await?, "id,note | changed, by the former release, by the new one | 0", "columns, values and triggers");
    assert_eq!(declared.left(first.spec(&declared)).await?, None, "a second plan");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_table_that_goes_back_to_its_former_name_serves_both_releases_until_the_other_one_has_retired() -> Result<(), Box<dyn Error>> {
    const HELD: &str =
        "SELECT concat_ws(' ', (SELECT count(*) FROM customer), (SELECT string_agg(concat(relname, ' ', relkind), ' ' ORDER BY relname) FROM pg_class WHERE relname IN ('customer', 'account')))";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, renamed] = ["customer", "account"].map(|table| folder(&format!("CREATE TABLE {table} (id bigint PRIMARY KEY, name text);")));
    let [former, later] = [&first, &renamed].map(|folder| folder.declaration().digest());
    let [alone, serving] = [BTreeSet::from([former.clone()]), BTreeSet::from([former, later])];
    let renames = Renames::try_from(BTreeMap::from([("public.customer".to_owned(), Renamed::Same("account".to_owned()))]))?;
    declared.reconcile(first.spec(&declared)).await?;
    declared.reconcile(declared.declaring(Declaration { renames: &renames, needed_versions: &alone, ..renamed.declaration() })).await?;
    let pool = shared.connect(&declared.name);
    let held = async || sqlx::query_scalar::<_, String>(HELD).fetch_one(&pool).await;
    sqlx::raw_sql("INSERT INTO customer VALUES (1, 'Ada'); INSERT INTO account VALUES (2, 'Grace')").execute(&pool).await?;
    assert_eq!(held().await?, "2 account r customer v", "the table under its new name and the former one");

    let back = |needed_versions| declared.declaring(Declaration { needed_versions, ..first.declaration() });
    declared.reconcile(back(&serving)).await?;
    sqlx::raw_sql("INSERT INTO account VALUES (3, 'Edsger'); INSERT INTO customer VALUES (4, 'Barbara')").execute(&pool).await?;
    assert_eq!(held().await?, "4 account v customer r", "the table under its former name again, while the other release writes by the new one");
    assert_eq!(declared.left(back(&serving)).await?, None, "a plan while both releases run");
    declared.reconcile(back(&alone)).await?;
    assert_eq!(held().await?, "4 customer r", "once the release that used the new name has retired");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_rename_behind_a_running_release_goes_on_after_its_time_is_over_and_ends_with_that_release() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, renamed] = ["note", "remark"].map(|name| folder(&format!("CREATE TABLE orders (id bigint PRIMARY KEY, {name} text);")));
    declared.reconcile(first.spec(&declared)).await?;
    let pool = shared.connect(&declared.name);
    sqlx::raw_sql("INSERT INTO orders SELECT n, 'note ' || n FROM generate_series(1, 5000) n").execute(&pool).await?;

    let renames = Renames::try_from(BTreeMap::from([("public.orders.note".to_owned(), Renamed::Same("remark".to_owned()))]))?;
    let (serving, former) = (BTreeSet::from([first.declaration().digest()]), first.declaration().digest());
    let open = Declaration { renames: &renames, needed_versions: &serving, ..renamed.declaration() };
    let brief = Declaration { limits: Limits { standstill: Duration::ZERO, ..open.limits }, ..open };
    let proposal = declared.proposed(declared.declaring(open)).await?.ok_or("a rename has nothing to do")?;
    assert!(matches!(proposal.compatibility().get(&former), Some(Compatibility::Compatible { .. })), "{:?} for the release that runs", proposal.compatibility());
    let stopped = declared.reconcile(declared.declaring(brief)).await;
    assert!(matches!(&stopped, Err(PostgresError::Filling { relation, .. }) if relation == "public.orders"), "{stopped:?} without time to fill a column");
    let mut release = login(shared.port, &declared.roles.writer, &password, &declared.name).await?;
    sqlx::raw_sql("INSERT INTO orders (id, note) VALUES (0, 'by its former name'); UPDATE orders SET note = 'changed' WHERE id = 5000").execute(&mut release).await?;
    declared.reconcile(declared.declaring(open)).await?;
    sqlx::raw_sql("INSERT INTO orders (id, remark) VALUES (-1, 'by its new name')").execute(&mut release).await?;
    assert_eq!(count(&pool, "SELECT count(*) FROM orders WHERE note = remark").await?, 5_002, "rows with one value under both names");
    assert_eq!(declared.left(declared.declaring(open)).await?, None, "a plan while both releases run");

    let closed = Declaration { needed_versions: const { &BTreeSet::new() }, ..open };
    declared.reconcile(declared.declaring(closed)).await?;
    assert_eq!(count(&pool, "SELECT count(*) FROM pg_attribute WHERE attrelid = 'orders'::regclass AND attnum > 0 AND NOT attisdropped").await?, 2, "columns once the former release has ended");
    assert_eq!(count(&pool, "SELECT count(remark) FROM orders").await?, 5_002, "values under the new name");
    let serving = BTreeSet::from([renamed.declaration().digest()]);
    assert_eq!(declared.left(declared.declaring(Declaration { needed_versions: &serving, ..open })).await?, None, "a plan once the release of these files runs");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_run_reports_what_it_fills_and_who_holds_a_row_and_ends_once_nothing_moves() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, renamed] = ["note", "remark"].map(|name| folder(&format!("CREATE TABLE orders (id bigint PRIMARY KEY, {name} text);")));
    declared.reconcile(first.spec(&declared)).await?;
    let pool = shared.connect(&declared.name);
    sqlx::raw_sql("INSERT INTO orders SELECT n, 'note ' || n FROM generate_series(1, 5000) n").execute(&pool).await?;
    let renames = Renames::try_from(BTreeMap::from([("public.orders.note".to_owned(), Renamed::Same("remark".to_owned()))]))?;
    let serving = BTreeSet::from([first.declaration().digest()]);
    let limited = |standstill| Declaration { renames: &renames, needed_versions: &serving, limits: Limits { lock_timeout: Duration::from_secs(2), standstill, .. }, ..renamed.declaration() };
    assert_matches!(declared.reconcile(declared.declaring(limited(Duration::ZERO))).await, Err(PostgresError::Filling { .. }), "a run that opens the rename alone");

    let databases = [declared.declaring(limited(Duration::from_secs(1)))];
    let spec = declared.server_spec(&databases);
    let plan = changes(&declared.server, &spec).await?;
    let steps = plan.databases.values().filter_map(|database| database.schema.as_ref()).flat_map(|proposal| proposal.steps.iter().cloned()).collect::<Vec<_>>();
    let run = async || {
        let (begun, batches) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
        let report = |Progress { step, position, total, event }: Progress<'_>| match event {
            Event::Started => begun.lock().push((position, total, step.clone())),
            Event::Batch(batch) => batches.lock().push(batch.clone()),
            Event::Blocked(_) | Event::Completed => (),
        };
        let ended = declared.apply_reporting(&plan, report).await;
        (ended, begun.into_inner(), batches.into_inner())
    };
    let mut app = pool.begin().await?;
    let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid() FROM orders WHERE id = 1 FOR UPDATE").fetch_one(&mut *app).await?;
    let (held, begun, batches) = run().await;
    assert_matches!(&held, Err(PostgresError::Filling { obstruction: Some(Obstruction::Rows { oldest: Some(oldest), .. }), .. }) if oldest.pid == pid.cast_unsigned(), "a run whose last row belongs to an app");
    assert_eq!(begun, steps.first().map(|step| (1, steps.len(), step.clone())).into_iter().collect::<Vec<_>>(), "steps that began while the app held its row");
    assert_matches!(batches.as_slice(), [Batch::Filled { rows: 1.., .. }, .., Batch::Waiting(Obstruction::Rows { .. })], "batches before the standstill");

    app.commit().await?;
    let (ended, begun, batches) = run().await;
    ended?;
    assert_eq!(begun, iter::zip(1.., &steps).map(|(position, step)| (position, steps.len(), step.clone())).collect::<Vec<_>>(), "steps of the same plan once the app has let go");
    assert_matches!(batches.last(), Some(Batch::Filled { read_bytes, total_bytes, .. }) if read_bytes == total_bytes, "last batch of {batches:?}");
    assert_eq!(count(&pool, "SELECT count(*) FROM orders WHERE note = remark").await?, 5_000, "rows with one value under both names");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_run_goes_on_behind_a_backfill_that_ended_and_refuses_a_rename_whose_record_somebody_changed() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, renamed] = ["note", "remark"].map(|name| folder(&format!("CREATE TABLE orders (id bigint PRIMARY KEY, {name} text);")));
    declared.reconcile(first.spec(&declared)).await?;
    let pool = shared.connect(&declared.name);
    let renames = Renames::try_from(BTreeMap::from([("public.orders.note".to_owned(), Renamed::Same("remark".to_owned()))]))?;
    let serving = BTreeSet::from([first.declaration().digest()]);
    let [open, closed] = [&serving, NO_VERSIONS].map(|needed_versions| [declared.declaring(Declaration { renames: &renames, needed_versions, ..renamed.declaration() })]);

    let opening = declared.server_spec(&open);
    let plan = changes(&declared.server, &opening).await?;
    let steps = plan.databases.values().filter_map(|database| database.schema.as_ref()).flat_map(|proposal| proposal.steps.iter().cloned()).collect::<Vec<_>>();
    let [opened, Step::Backfill { .. }, synchronized, rest @ ..] = steps.as_slice() else { return Err(format!("{steps:?} for a rename").into()) };
    for step in [opened, synchronized] {
        let statements = step.statements().join("; ");
        sqlx::raw_sql(AssertSqlSafe(format!("SET ROLE {}; {statements}; RESET ROLE", declared.roles.owner))).execute(&pool).await?;
    }
    let begun = Mutex::new(Vec::new());
    let report = |Progress { step, event, .. }: Progress<'_>| {
        if matches!(event, Event::Started) {
            begun.lock().push(step.clone())
        }
    };
    declared.apply_reporting(&plan, report).await?;
    assert_eq!(begun.into_inner(), rest, "steps of a run that stopped behind the backfill");

    let closing = declared.server_spec(&closed);
    let plan = changes(&declared.server, &closing).await?;
    sqlx::raw_sql("UPDATE schema_versions.column_rename SET state = 'filling'").execute(&pool).await?;
    let changed = declared.apply(&plan).await;
    assert_matches!(changed, Err(PostgresError::Refused { .. }), "a plan whose rename has another record");
    sqlx::raw_sql("UPDATE schema_versions.column_rename SET state = 'synchronized'").execute(&pool).await?;
    declared.apply(&plan).await?;
    assert_eq!(count(&pool, "SELECT count(*) FROM pg_attribute WHERE attrelid = 'orders'::regclass AND attnum > 0 AND NOT attisdropped").await?, 2, "columns once the former release has ended");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_first_deployment_that_stopped_halfway_goes_on_with_the_review_of_a_database_that_did_not_exist() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let tables = (1..70).map(|next| format!("CREATE TABLE part_{next} (n bigint PRIMARY KEY REFERENCES part_{});", next - 1));
    let whole = folder(&format!("CREATE TABLE part_0 (n bigint PRIMARY KEY); {}", tables.collect::<String>()));
    let first = declared.proposed(whole.spec(&declared)).await?.ok_or("a new database has nothing to do")?;
    let (review, steps) = (first.review(), &first.steps.changes.steps);
    let done = steps.first().ok_or("a new database has no steps")?.statements().join("; ");

    declared.reconcile(folder("").spec(&declared)).await?;
    let pool = shared.connect(&declared.name);
    sqlx::raw_sql(AssertSqlSafe(format!("SET ROLE {}; {done}; RESET ROLE", declared.roles.owner))).execute(&pool).await?;
    let reviewed = Declaration { reviewed: Some(&review), ..whole.declaration() };
    let rest = declared.proposed(declared.declaring(reviewed)).await?.ok_or("nothing is left of the first deployment")?;
    assert_eq!(rest.steps.changes.steps, steps.get(1..).unwrap_or_default(), "what the second run has left to do");
    assert_ne!(rest.extents().next(), None, "a table of the first step that the rest locks");
    declared.reconcile(declared.declaring(reviewed)).await?;
    assert_eq!(declared.left(whole.spec(&declared)).await?, None, "a plan of the whole folder");
    Ok(declared.dropped().await?)
}

// --- [ENDPOINTS]

#[tokio::test]
async fn a_database_changes_through_one_login_and_keeps_what_its_first_folder_did_not_name() -> Result<(), Box<dyn Error>> {
    const HELD: &str = "CREATE TABLE orders (id bigint PRIMARY KEY, note text, legacy text); CREATE TABLE audit (n bigint); INSERT INTO orders VALUES (1, 'kept', 'kept too')";
    const ORDERS: &str = "CREATE TABLE orders (id bigint PRIMARY KEY, note text, title text NOT NULL DEFAULT 'none');";
    const STATE: &str = "SELECT concat_ws(' ', (SELECT string_agg(attname, ',' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'orders'::regclass AND attnum > 0 AND NOT attisdropped),
        to_regclass('audit'), (SELECT string_agg(concat_ws('/', note, legacy), ',') FROM orders), current_setting('statement_timeout'), current_setting('work_mem'))";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [name, owner] = owned(&shared, "endpoint").await?;
    let guest = format!("{name}_guest");
    shared.administer(format!("CREATE ROLE {guest} LOGIN PASSWORD '{PASSWORD}'; ALTER DATABASE {name} SET statement_timeout TO '7s'")).await?;
    sqlx::raw_sql(HELD).execute(&mut login(shared.port, &owner, &password, &name).await?).await?;
    let state = async || Ok::<_, Box<dyn Error>>(sqlx::query_scalar::<_, String>(STATE).fetch_one(&mut login(shared.port, &owner, &password, &name).await?).await?);
    let before = state().await?;

    let connection = Connection { port: shared.port, user: &owner, password: &password, database: &name, .. };
    let [endpoint, foreign] = [connection, Connection { user: &guest, ..connection }].map(|login| Endpoint { login, evaluation: shared.evaluation(), .. });
    let settings = BTreeMap::from([("work_mem".to_owned(), "9MB".to_owned())]);
    let files = |sql: &str| BTreeMap::from([(PathBuf::from("schema.sql"), sql.as_bytes().to_vec())]);
    let [orders, audited] = [ORDERS.to_owned(), format!("{ORDERS} CREATE TABLE audit (n bigint);")].map(|sql| files(&sql));
    let spec = |files| EndpointSpec { settings: &settings, schema: Some(Declaration { files, allowed_hazards: NOTHING, .. }), .. };

    let refused = foreign.plan(&spec(&orders)).await;
    assert!(matches!(&refused, Err(PostgresError::Refused { subject, reason }) if subject.contains(&guest) && reason.contains(&owner)), "{refused:?} for a login that owns nothing there");
    let plan = endpoint.plan(&spec(&orders)).await?;
    let disposed = plan.schema.as_ref().and_then(|proposal| proposal.dispositions().get(&column("public.orders.legacy")));
    assert_eq!((disposed, state().await?), (Some(&Disposition::Excluded), before.clone()), "a column the folder lacks, and the database after its plans");
    let pool = shared.connect(&name);
    sqlx::raw_sql("ALTER TABLE orders ADD COLUMN by_hand int").execute(&pool).await?;
    let changed = endpoint.apply(&plan, &|_| ()).await;
    assert!(matches!(&changed, Err(PostgresError::Refused { .. })), "{changed:?} for a table somebody changed since the plan");
    sqlx::raw_sql("ALTER TABLE orders DROP COLUMN by_hand").execute(&pool).await?;
    assert_eq!(state().await?, before, "columns and settings after the refusal");
    for run in ["first", "repeated"] {
        endpoint.apply(&plan, &|_| ()).await.map_err(|failure| format!("{failure} in the {run} run"))?;
    }
    assert_eq!(state().await?, "id,note,legacy,title audit kept/kept too 7s 9MB", "columns, tables, rows, the setting of its owner and the declared one");
    assert!(endpoint.plan(&spec(&orders)).await?.is_empty(), "a second plan");

    endpoint.apply(&endpoint.plan(&spec(&audited)).await?, &|_| ()).await?;
    let losses = BTreeSet::from([Hazard { kind: HazardKind::DropTable, path: "public.audit".to_owned() }]);
    assert_eq!(unapproved(endpoint.plan(&spec(&orders)).await)?, losses, "a table that a folder declared since");
    shared.drop_database(&pool).await?;
    Ok(shared.administer(format!("DROP ROLE {owner}; DROP ROLE {guest}")).await?)
}

#[tokio::test]
async fn a_table_behind_one_login_gets_its_next_partitions_without_a_change_of_its_folder() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [name, owner] = owned(&shared, "partitions").await?;
    let endpoint = Endpoint { login: Connection { port: shared.port, user: &owner, password: &password, database: &name, .. }, evaluation: shared.evaluation(), .. };
    let reading = folder("CREATE TABLE reading (n bigint NOT NULL) PARTITION BY RANGE (n);");
    let partitions =
        BTreeMap::from([(QualifiedName { schema: "public".to_owned(), name: "reading".to_owned() }, Partitioning::Count { every: const { NonZero::new(1_000).unwrap() }, keep: None, ahead: None })]);
    let spec = EndpointSpec { schema: Some(Declaration { partitions: &partitions, ..reading.declaration() }), .. };
    endpoint.apply(&endpoint.plan(&spec).await?, &|_| ()).await?;
    let pool = shared.connect(&name);
    sqlx::raw_sql("INSERT INTO reading SELECT generate_series(0, 2999)").execute(&pool).await?;

    let plan = endpoint.plan(&spec).await?;
    let proposal = plan.schema.as_ref().ok_or("nothing is due once rows have used up the partitions ahead")?;
    assert!(proposal.steps.is_empty() && !proposal.partitions.is_empty(), "{proposal:?} for partitions alone");
    endpoint.apply(&plan, &|_| ()).await?;
    assert!(endpoint.plan(&spec).await?.is_empty(), "a second plan");
    sqlx::raw_sql("INSERT INTO reading VALUES (6500)").execute(&pool).await?;
    shared.drop_database(&pool).await?;
    Ok(shared.administer(format!("DROP ROLE {owner}")).await?)
}

#[tokio::test]
async fn one_login_fills_no_table_that_hides_rows_from_it_and_learns_which_triggers_a_fill_fires() -> Result<(), Box<dyn Error>> {
    const ORDERS: &str = "CREATE TABLE orders (id bigint PRIMARY KEY, note text); ALTER TABLE orders ENABLE ROW LEVEL SECURITY; CREATE POLICY own ON orders USING (true);
        CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'; CREATE TRIGGER touched BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION touch();";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [name, owner] = owned(&shared, "filling").await?;
    let endpoint = Endpoint { login: Connection { port: shared.port, user: &owner, password: &password, database: &name, .. }, evaluation: shared.evaluation(), .. };
    let [first, renamed] = [ORDERS, &ORDERS.replace("note text", "remark text")].map(folder);
    endpoint.apply(&endpoint.plan(&EndpointSpec { schema: Some(first.declaration()), .. }).await?, &|_| ()).await?;
    let pool = shared.connect(&name);
    sqlx::raw_sql("INSERT INTO orders VALUES (1, 'kept'); ALTER TABLE orders FORCE ROW LEVEL SECURITY").execute(&pool).await?;

    let renames = Renames::try_from(BTreeMap::from([("public.orders.note".to_owned(), Renamed::Same("remark".to_owned()))]))?;
    let serving = BTreeSet::from([first.declaration().digest()]);
    let spec = EndpointSpec { schema: Some(Declaration { renames: &renames, needed_versions: &serving, ..renamed.declaration() }), .. };
    let refused = endpoint.plan(&spec).await;
    assert!(matches!(&refused, Err(PostgresError::Refused { reason, .. }) if reason.contains("public.orders")), "{refused:?} for a table that hides its rows from its own owner");
    sqlx::raw_sql("ALTER TABLE orders NO FORCE ROW LEVEL SECURITY").execute(&pool).await?;
    let plan = endpoint.plan(&spec).await?;
    let fired = plan.schema.as_ref().map(|proposal| &proposal.fired_triggers);
    assert_eq!(fired, Some(&BTreeSet::from([Id { kind: Kind::Trigger, path: "public.orders.touched".to_owned() }])), "triggers of the app that fire for each row");
    endpoint.apply(&plan, &|_| ()).await?;
    assert_eq!(count(&pool, "SELECT count(*) FROM orders WHERE note = remark").await?, 1, "rows with one value under both names");

    sqlx::raw_sql("CREATE TABLE log (n bigint)").execute(&pool).await?;
    let moving = Renames::try_from(BTreeMap::from([("public.orders.note", "remark"), ("public.log", "journal")].map(|(former, name)| (former.to_owned(), Renamed::Same(name.to_owned())))))?;
    let journal = folder(&format!("{} CREATE TABLE journal (n bigint);", ORDERS.replace("note text", "remark text")));
    let foreign = endpoint.plan(&EndpointSpec { schema: Some(Declaration { renames: &moving, needed_versions: &serving, ..journal.declaration() }), .. }).await;
    assert!(matches!(&foreign, Err(PostgresError::Refused { reason, .. }) if reason.contains("public.log")), "{foreign:?} for the rename of a table that belongs to somebody else");
    shared.drop_database(&pool).await?;
    Ok(shared.administer(format!("DROP ROLE {owner}")).await?)
}
