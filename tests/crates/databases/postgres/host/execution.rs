use core::cell::Cell;
use core::error::Error;
use core::num::NonZero;
use core::{assert_matches, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use itertools::Itertools;
use tokio::sync::watch;
use tokio::time::{Instant, sleep};
use zirbana_postgres::databases::{Acquisition, Contents, Subject, UndeclaredSettings};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::installation::{QualifiedName, RoleNames};
use zirbana_postgres::partitions::Partitioning;
use zirbana_postgres::schema::backfill::{Backfill, Batch, Obstruction};
use zirbana_postgres::schema::catalog::{Compatibility, Kind, Work};
use zirbana_postgres::schema::changes::{Blocks, Disposition, Effect, Fill, Mode, Step};
use zirbana_postgres::schema::execution::{Event, Limits, Progress, Proposal, Review};
use zirbana_postgres::{Connection, DatabaseSpec, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{PASSWORD, SharedServer, both, sqlstate, until};

use super::{App, Folder, hazards, id, planned, renames, same, unapproved};

// --- [VALUES] --------------------------------------------------------------------------

const LOCK_TIMEOUT: Duration = Duration::from_millis(400);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Folder {
    fn reviewed(&self, proposal: &Proposal) -> Self { Self { reviewed: Some(Review::Changes(Box::new(proposal.clone()))), ..self.clone() } }
}

impl App {
    async fn behind_one_login() -> Result<Self, Box<dyn Error>> {
        let database = SharedServer::of_this_run()?.database("endpoint").await?;
        let owner = format!("{}_owner", database.name);
        database.execute(format!("CREATE ROLE {owner} LOGIN PASSWORD '{PASSWORD}'; ALTER DATABASE {} OWNER TO {owner}", database.name)).await?;
        let roles = RoleNames::single(&owner);
        Ok(Self { database, owner: "tests", administrator: Some(owner), roles, extensions: BTreeMap::new(), settings: BTreeMap::new() })
    }

    const fn visited<'spec>(&'spec self, folder: &'spec Folder) -> DatabaseSpec<'spec> {
        self.acquiring(Acquisition::Contents(Contents { undeclared_settings: UndeclaredSettings::Keep, ..self.declared(folder) }))
    }

    async fn refused_with(&self, free_bytes: u64, database: DatabaseSpec<'_>) -> Result<Vec<Subject>, PostgresError> {
        let (server, spec) = (self.server(), self.server_spec(database));
        let mut observed = server.observe(&spec).await?;
        observed.capacity.free_bytes = Some(free_bytes);
        Ok(server.propose(&spec, observed).await.refused.into_keys().collect())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn partitioned(table: &str) -> BTreeMap<QualifiedName, Partitioning> {
    let every = const { NonZero::new(1_000).unwrap() };
    BTreeMap::from([(QualifiedName { schema: "public".to_owned(), name: table.to_owned() }, Partitioning::Count { every, keep: None, ahead: None })])
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [WAITS]

#[tokio::test]
async fn an_app_waits_no_longer_than_the_lock_timeout_behind_a_change_that_waits_for_a_reader() -> Result<(), Box<dyn Error>> {
    let app = App::declaring(&Folder::new("CREATE TABLE line (n bigint);")).await?;
    let [impatient, patient] = [Duration::ZERO, Duration::from_mins(1)]
        .map(|patience| Folder { limits: Limits { lock_timeout: LOCK_TIMEOUT, patience, .. }, ..Folder::new("CREATE TABLE line (n bigint, paid boolean NOT NULL DEFAULT false);") });
    let mut reader = app.pool.begin().await?;
    let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid() FROM (SELECT count(*) FROM line) counted").fetch_one(&mut *reader).await?;
    match app.reconcile(app.with(&impatient)).await {
        Err(PostgresError::SchemaApply { blockers, remaining, .. }) =>
            assert_eq!((blockers.iter().map(|session| session.pid).collect::<Vec<_>>(), remaining.len()), (vec![pid.cast_unsigned()], 1), "who is in the way of {remaining:?}"),
        answer => return Err(format!("{answer:?} behind a reader").into()),
    }

    let is_over = Cell::new(false);
    let changing = async {
        let changed = app.reconcile(app.with(&patient)).await;
        is_over.set(true);
        Ok::<_, Box<dyn Error>>(changed?)
    };
    let using = async {
        let mut waits = Vec::<Duration>::new();
        while !is_over.get() && waits.iter().filter(|wait| **wait > LOCK_TIMEOUT / 4).count() < 2 {
            let started = Instant::now();
            app.execute("SELECT FROM line").await?;
            waits.push(started.elapsed());
            sleep(Duration::from_millis(5)).await;
        }
        reader.commit().await?;
        Ok(waits)
    };
    let ((), waits) = both(Box::pin(changing), using).await?;
    assert!(waits.iter().max() <= Some(&(LOCK_TIMEOUT * 2)), "{waits:?} for reads during two attempts of a change with {LOCK_TIMEOUT:?}");
    assert_eq!(app.left(app.with(&patient)).await?, None, "a plan once the reader has ended");
    Ok(())
}

#[tokio::test]
async fn an_index_waits_for_a_writer_as_long_as_it_takes_and_goes_on_with_its_proposal_after_its_session_died() -> Result<(), Box<dyn Error>> {
    const INDEXES: &str = "SELECT string_agg(indisvalid::text, ' ') FROM pg_index WHERE indrelid = 'line'::regclass";
    const LONG_AWAITED: &str = "EXISTS (SELECT FROM pg_locks WHERE NOT granted AND locktype = 'virtualxid' AND clock_timestamp() - waitstart > interval '500 milliseconds')";
    let app = App::declaring(&Folder::new("CREATE TABLE line (n bigint);")).await?;
    let limits = Limits { lock_timeout: Duration::from_millis(1), patience: Duration::from_secs(5), .. };
    let indexed = Folder { limits, ..Folder::new("CREATE TABLE line (n bigint); CREATE INDEX line_n ON line (n);") };
    let spec = app.server_spec(app.with(&indexed));
    let plan = planned(&app.server(), &spec).await?;
    let mut writer = app.pool.begin().await?;
    let pid = sqlx::query_scalar::<_, i32>("INSERT INTO line VALUES (1) RETURNING pg_backend_pid()").fetch_one(&mut *writer).await?;

    let killing = async {
        until(&app.pool, "EXISTS (SELECT FROM pg_index WHERE indrelid = 'line'::regclass AND NOT indisvalid)").await?;
        Ok::<_, Box<dyn Error>>(app.execute("SELECT pg_terminate_backend(pid) FROM pg_stat_progress_create_index WHERE datname = current_database()").await?)
    };
    let (killed, stopped) = tokio::join!(app.apply(&plan, |_| ()), killing);
    stopped?;
    assert!(killed.is_err(), "a run without its session");
    assert_eq!(app.value::<String>(INDEXES).await?, "false", "whether the index that the dead session left is valid");

    let (told, mut blocking) = watch::channel(BTreeSet::new());
    let report = |Progress { event, .. }: Progress<'_>| {
        if let Event::Blocked(sessions) = event {
            told.send_modify(|pids| pids.extend(sessions.iter().map(|session| session.pid)));
        }
    };
    let releasing = async {
        until(&app.pool, LONG_AWAITED).await?;
        blocking.wait_for(|pids| pids.contains(&pid.cast_unsigned())).await.map(drop)?;
        Ok::<_, Box<dyn Error>>(writer.commit().await?)
    };
    both(releasing, async { Ok(app.apply(&plan, report).await?) }).await?;
    assert_eq!(app.value::<String>(INDEXES).await?, "true", "whether the one index after the second run of the plan is valid");
    app.apply(&plan, |_| ()).await?;
    assert_eq!(app.left(app.with(&indexed)).await?, None, "a second plan, and the first one applied again");
    Ok(())
}

#[tokio::test]
async fn an_index_refused_by_the_rows_it_finds_leaves_nothing_that_refuses_the_next_ones() -> Result<(), Box<dyn Error>> {
    let [first, unique, wider] = [
        "CREATE TABLE seat (n bigint);",
        "CREATE TABLE seat (n bigint, drawn float DEFAULT random()); CREATE UNIQUE INDEX seat_n ON seat (n);",
        "CREATE TABLE seat (n bigint, drawn float DEFAULT random(), paid boolean); CREATE UNIQUE INDEX seat_n ON seat (n);",
    ]
    .map(Folder::new);
    let app = App::declaring(&first).await?;
    app.execute("INSERT INTO seat VALUES (1), (1)").await?;
    let proposed = app.proposed(app.with(&unique)).await?.ok_or("a table without its index has nothing to do")?;
    let unique = unique.reviewed(&proposed);
    let refused = app.reconcile(app.with(&unique)).await;
    let is_left = |remaining: &[Step]| matches!(remaining, [Step { mode: Mode::Index(_), .. }]);
    assert!(matches!(&refused, Err(failure @ PostgresError::SchemaApply { remaining, .. }) if failure.code() == Some("23505") && is_left(remaining)), "{refused:?} for a unique index over duplicates");
    assert_eq!(app.refused_with(0, app.with(&unique)).await?, [], "a repeat without free disk, once the table is rewritten");
    app.execute("INSERT INTO seat VALUES (2), (2)").await?;
    assert_eq!(sqlstate(app.execute("CREATE UNIQUE INDEX CONCURRENTLY seat_n ON seat (n)").await)?.as_deref(), Some("23505"), "an index by hand, which stays invalid");
    app.execute("DELETE FROM seat a USING seat b WHERE a.n = b.n AND a.ctid > b.ctid").await?;
    app.reconcile(app.with(&wider)).await?;
    assert_eq!(app.left(app.with(&wider)).await?, None, "a plan after an invalid index was built again behind another step");
    assert_eq!(sqlstate(app.execute("INSERT INTO seat VALUES (2)").await)?.as_deref(), Some("23505"), "a duplicate once the index stands");
    Ok(())
}

// --- [PROPOSALS]

#[tokio::test]
async fn a_table_partitioned_by_declaration_takes_rows_at_once_and_counts_all_of_them_in_a_later_change() -> Result<(), Box<dyn Error>> {
    const FIRST: &str = "CREATE TABLE reading (n bigint NOT NULL) PARTITION BY RANGE (n); CREATE TABLE plain (n bigint);";
    let app = App::new("tests")?;
    let first = Folder { partitions: partitioned("reading"), ..Folder::new(FIRST) };
    let wider = Folder { partitions: partitioned("reading"), ..Folder::new(&FIRST.replace("n bigint NOT NULL", "n bigint NOT NULL, drawn float DEFAULT random()")) };
    let refused = app.proposed(app.with(&Folder { partitions: partitioned("plain"), ..first.clone() })).await;
    assert!(matches!(&refused, Err(PostgresError::Refused { reason, .. }) if reason.contains("public.plain")), "{refused:?} for partitions of a table that has none");
    let announced = app.proposed(app.with(&first)).await?.ok_or("a new database has nothing to do")?.partitions.clone();
    app.reconcile(app.with(&first)).await?;
    let held = app.value::<i64>("SELECT count(*) FROM pg_inherits WHERE inhparent = 'reading'::regclass").await?;
    assert_eq!(i64::try_from(announced.len())?, held, "partitions announced as {announced:?}");
    let filled = async || {
        app.execute("INSERT INTO reading SELECT generate_series(0, 2999)").await?;
        app.execute("VACUUM (FREEZE) reading").await?;
        let bytes = app.value::<i64>("SELECT sum(pg_total_relation_size(relid))::bigint FROM pg_partition_tree('reading')").await?;
        Ok::<_, Box<dyn Error>>(u64::try_from(bytes)?)
    };

    let bytes = filled().await?;
    let proposal = app.proposed(app.with(&wider)).await?.ok_or("a new column has nothing to do")?;
    let rewritten = Effect { relation: "public.reading".to_owned(), blocks: Blocks::ReadsAndWrites, work: Work::Rewrite, bytes: Some(bytes) };
    assert_eq!(proposal.effects().cloned().collect::<Vec<_>>(), [rewritten], "a volatile default over every partition");
    let (grown, wider) = (filled().await?, wider.reviewed(&proposal));
    for (free_bytes, refused) in [(bytes, vec![Subject::Database(app.name.clone())]), (grown - 1, vec![Subject::Database(app.name.clone())]), (grown, vec![])] {
        assert_eq!(app.refused_with(free_bytes, app.with(&wider)).await?, refused, "a plan for {bytes} bytes, where {free_bytes} are free and the table has {grown} by now");
    }
    app.reconcile(app.with(&wider)).await?;
    assert_eq!(app.value::<i64>("SELECT count(drawn) FROM reading").await?, 6_000, "rows with their new column");
    Ok(())
}

#[tokio::test]
async fn a_change_that_differs_from_its_review_is_refused() -> Result<(), Box<dyn Error>> {
    let [first, reviewed, other] = ["n bigint", "n bigint, body text", "n bigint, body int"].map(|columns| Folder::new(&format!("CREATE TABLE note ({columns});")));
    let app = App::declaring(&first).await?;
    let proposal = app.proposed(app.with(&reviewed)).await?.ok_or("a new column has nothing to do")?;
    for (folder, review) in [(other.reviewed(&proposal), "another column"), (Folder { reviewed: Some(Review::Unchanged), ..reviewed }, "no change")] {
        let refused = app.left(app.with(&folder)).await;
        assert_matches!(&refused, Err(PostgresError::Refused { reason, .. }) if reason.contains("differ from the review"), "a change whose review has {review}");
    }
    Ok(())
}

#[tokio::test]
async fn a_file_that_leaves_its_transaction_open_declares_what_it_holds() -> Result<(), Box<dyn Error>> {
    let [closed, open] = ["", "BEGIN; "].map(|start| Folder::new(&format!("{start}CREATE TABLE note (n bigint);\nCREATE VIEW notes AS SELECT n FROM note;")));
    let app = App::declaring(&closed).await?;
    let spec = app.server_spec(app.with(&open));
    let plan = planned(&app.server(), &spec).await?;
    let approved = plan.databases.values().find_map(|database| database.schema.as_ref()).ok_or("other files have nothing to compare")?;
    assert_eq!((approved.steps.as_slice(), approved.has_changes()), (&[][..], true), "steps to the same objects in files that nobody recorded, and whether those are to be recorded");
    Ok(())
}

#[tokio::test]
async fn a_version_no_release_needs_is_remembered_while_one_can_return_to_it_and_applied_as_new() -> Result<(), Box<dyn Error>> {
    let [short, long] = ["id bigint PRIMARY KEY", "id bigint PRIMARY KEY, body text"]
        .map(|columns| Folder { allowed: hazards(&[(HazardKind::DropColumn, "public.note.body")]), ..Folder::new(&format!("CREATE TABLE note ({columns});")) });
    let (app, returning) = (App::declaring(&long).await?, Folder { former: long.version(), ..short.clone() });
    let answer = async || Ok::<_, PostgresError>(app.server().schema_compatibility(&app.name, &returning.former).await?.into_values().next());
    app.reconcile(app.with(&returning)).await?;
    let Some(Compatibility::Incompatible(gone)) = answer().await? else { return Err("the former version still fits without its column".into()) };
    assert_eq!(gone.into_iter().map(|obstacle| obstacle.object).collect_vec(), [id(Kind::Column, "public.note.body")], "what the former version misses");
    assert_eq!(app.left(app.with(&returning)).await?, None, "a second plan");
    app.reconcile(app.with(&long)).await?;
    assert_matches!(answer().await?, Some(Compatibility::Compatible { .. }), "once its files are applied again");
    app.reconcile(app.with(&short)).await?;
    assert_eq!(answer().await?, Some(Compatibility::Unrecorded), "once no release can return to it");
    Ok(())
}

#[tokio::test]
async fn a_rename_behind_a_running_release_names_who_holds_a_row_goes_on_after_its_time_and_ends_with_that_release() -> Result<(), Box<dyn Error>> {
    const COLUMNS: &str = "SELECT string_agg(attname, ',' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'orders'::regclass AND attnum > 0 AND NOT attisdropped";
    let [first, renamed] = ["note", "remark"].map(|name| Folder::new(&format!("CREATE TABLE orders (id bigint PRIMARY KEY, {name} text);")));
    let app = App::declaring(&first).await?;
    app.execute("INSERT INTO orders SELECT n, 'note ' || n FROM generate_series(1, 5000) n").await?;
    let limits = Limits { lock_timeout: Duration::from_secs(2), standstill: Duration::from_secs(1), .. };
    let open = Folder { renames: renames(&[("public.orders.note", same("remark"))])?, needed: first.version(), limits, ..renamed.clone() };
    let brief = Folder { limits: Limits { standstill: Duration::ZERO, ..limits }, ..open.clone() };
    let stopped = app.reconcile(app.with(&brief)).await;
    assert!(matches!(&stopped, Err(PostgresError::Filling { relation, .. }) if relation == "public.orders"), "{stopped:?} without time to fill a column");
    let mut release = app.login(&app.roles.writer).await?;
    sqlx::raw_sql("INSERT INTO orders (id, note) VALUES (0, 'by its former name'); UPDATE orders SET note = 'changed' WHERE id = 5000").execute(&mut release).await?;

    let spec = app.server_spec(app.with(&open));
    let plan = planned(&app.server(), &spec).await?;
    let total = plan.databases.values().filter_map(|database| database.schema.as_ref()).map(|proposal| proposal.steps.len()).sum::<usize>();
    let run = async || {
        let (begun, batches) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
        let report = |Progress { position, total, event, .. }: Progress<'_>| match event {
            Event::Started => begun.lock().push((position, total)),
            Event::Batch(batch) => batches.lock().push(batch.clone()),
            Event::Blocked(_) | Event::Completed => (),
        };
        let ended = app.apply(&plan, report).await;
        (ended, begun.into_inner(), batches.into_inner())
    };
    let mut holder = app.pool.begin().await?;
    let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid() FROM orders WHERE id = 4999 FOR UPDATE").fetch_one(&mut *holder).await?;
    let (held, begun, batches) = run().await;
    assert_matches!(
        &held,
        Err(PostgresError::Filling { obstruction: Some(Obstruction::Rows { oldest: Some(oldest), .. }), .. }) if oldest.pid == pid.cast_unsigned(),
        "a run whose last row belongs to an app"
    );
    assert_eq!(begun, [(1, total)], "steps that began while the app held its row");
    assert_matches!(batches.as_slice(), [Batch::Filled { rows: 1.., .. }, .., Batch::Waiting(Obstruction::Rows { .. })], "batches before the standstill");
    holder.commit().await?;
    let (ended, begun, batches) = run().await;
    ended?;
    assert_eq!(begun, (1..=total).map(|position| (position, total)).collect::<Vec<_>>(), "steps of the same plan once the app has let go");
    assert_matches!(batches.last(), Some(Batch::Filled { read_bytes, total_bytes, .. }) if read_bytes == total_bytes, "last batch of {batches:?}");

    sqlx::raw_sql("INSERT INTO orders (id, remark) VALUES (-1, 'by its new name')").execute(&mut release).await?;
    assert_eq!(app.value::<i64>("SELECT count(*) FROM orders WHERE note = remark").await?, 5_002, "rows with one value under both names");
    assert_eq!(app.left(app.with(&open)).await?, None, "a plan while both releases run");
    let closed = Folder { needed: BTreeSet::new(), ..open.clone() };
    let spec = app.server_spec(app.with(&closed));
    let closing = planned(&app.server(), &spec).await?;
    app.execute("ALTER TABLE orders DISABLE TRIGGER ALL").await?;
    assert_matches!(app.apply(&closing, |_| ()).await, Err(PostgresError::Refused { .. }), "a plan that drops the former name, once nothing keeps both names equal");
    app.execute(r#"ALTER TABLE orders ENABLE ALWAYS TRIGGER "~ renamed columns""#).await?;
    app.apply(&closing, |_| ()).await?;
    assert_eq!(app.value::<String>(COLUMNS).await?, "id,remark", "columns once the former release has ended");
    assert_eq!(app.value::<i64>("SELECT count(remark) FROM orders").await?, 5_002, "values under the new name");
    assert_eq!(app.left(app.with(&Folder { needed: renamed.version(), ..open.clone() })).await?, None, "a plan once the release of these files runs");
    Ok(())
}

#[tokio::test]
async fn a_first_deployment_that_stopped_halfway_goes_on_with_the_review_of_a_database_that_did_not_exist() -> Result<(), Box<dyn Error>> {
    let app = App::new("tests")?;
    let tables = (1..70).map(|next| format!("CREATE TABLE part_{next} (n bigint PRIMARY KEY REFERENCES part_{});", next - 1));
    let whole = Folder::new(&format!("CREATE TABLE part_0 (n bigint PRIMARY KEY); {}", tables.collect::<String>()));
    let first = app.proposed(app.with(&whole)).await?.ok_or("a new database has nothing to do")?;
    let [done, _, ..] = first.steps.as_slice() else { return Err(format!("{:?} for seventy tables", first.steps).into()) };
    app.reconcile(app.with(&Folder::new(""))).await?;
    app.execute(format!("SET ROLE {}; {}; RESET ROLE", app.roles.owner, done.statements.join("; "))).await?;
    app.reconcile(app.with(&whole.reviewed(&first))).await?;
    assert_eq!(app.left(app.with(&whole)).await?, None, "a plan of the whole folder");
    Ok(())
}

// --- [ENDPOINTS]

#[tokio::test]
async fn a_database_changes_through_one_login_and_keeps_what_its_first_folder_did_not_name() -> Result<(), Box<dyn Error>> {
    const HELD: &str = "CREATE TABLE orders (id bigint PRIMARY KEY, note text, legacy text); CREATE TABLE audit (n bigint); INSERT INTO orders VALUES (1, 'kept', 'kept too')";
    const ORDERS: &str = "CREATE TABLE orders (id bigint PRIMARY KEY, note text, title text NOT NULL DEFAULT 'none');";
    const STATE: &str = "SELECT concat_ws(' ', (SELECT string_agg(attname, ',' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'orders'::regclass AND attnum > 0 AND NOT attisdropped),
        to_regclass('audit'), (SELECT string_agg(concat_ws('/', note, legacy), ',') FROM orders), current_setting('statement_timeout'), current_setting('work_mem'))";
    let app = App { settings: BTreeMap::from([("work_mem".to_owned(), "9MB".to_owned())]), ..App::behind_one_login().await? };
    let (name, owner, guest) = (&app.name, &app.roles.owner, format!("{}_guest", app.name));
    app.execute(format!("CREATE ROLE {guest} LOGIN PASSWORD '{PASSWORD}'; ALTER DATABASE {name} SET statement_timeout TO '7s'")).await?;
    sqlx::raw_sql(HELD).execute(&mut app.login(owner).await?).await?;
    let state = async || sqlx::query_scalar::<_, String>(STATE).fetch_one(&mut app.login(owner).await?).await;
    let before = state().await?;
    let [orders, audited] = [ORDERS, &format!("{ORDERS} CREATE TABLE audit (n bigint, team text);")].map(Folder::new);

    let (server, roles) = (app.server(), RoleNames::single(&guest));
    let visiting = ServerSpec { credentials: BTreeMap::from([(guest.as_str(), app.server.password)]), ..app.server_spec(DatabaseSpec { roles: &roles, ..app.visited(&orders) }) };
    let refused = planned(&Server { administrator: Connection { user: &guest, ..server.administrator }, ..server }, &visiting).await;
    assert!(matches!(&refused, Err(PostgresError::Refused { subject, reason }) if subject.contains(&guest) && reason.contains(owner)), "{refused:?} for a login that owns nothing there");
    let ordering = app.server_spec(app.visited(&orders));
    let plan = planned(&server, &ordering).await?;
    let disposed = plan.databases.values().find_map(|planned| planned.schema.as_ref()?.dispositions.get(&id(Kind::Column, "public.orders.legacy")));
    assert_eq!((disposed, state().await?), (Some(&Disposition::Excluded), before.clone()), "a column the folder lacks, and the database after its plans");
    let prepared = plan.databases.values().flat_map(|planned| &planned.preparation).collect::<Vec<_>>();
    assert_eq!((prepared, plan.roles.len()), (vec![&format!("ALTER DATABASE {name} SET work_mem TO '9MB'")], 0), "what runs before the schema changes, and roles that change");
    app.execute("ALTER TABLE orders ADD COLUMN by_hand int").await?;
    let changed = app.apply(&plan, |_| ()).await;
    assert!(matches!(&changed, Err(PostgresError::Refused { .. })), "{changed:?} for a table somebody changed since the plan");
    app.execute("ALTER TABLE orders DROP COLUMN by_hand; ALTER TABLE audit ADD COLUMN team text").await?;
    assert_eq!(state().await?, before, "columns and settings after the refusal");
    for run in ["first", "repeated"] {
        app.apply(&plan, |_| ()).await.map_err(|failure| format!("{failure} in the {run} run"))?;
    }
    assert_eq!(state().await?, "id,note,legacy,title audit kept/kept too 7s 9MB", "columns, tables, rows, the setting of its owner and the declared one");
    let marked = app.value::<Option<String>>("SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = current_database()").await?;
    assert_eq!((app.left(app.visited(&orders)).await?, marked), (None, None), "a second plan, and a comment that would claim the database");
    app.reconcile(app.visited(&audited)).await?;
    assert_eq!(unapproved(app.left(app.visited(&orders)).await)?, hazards(&[(HazardKind::DropTable, "public.audit")]), "a table that a folder declared since");
    Ok(())
}

#[tokio::test]
async fn a_first_folder_behind_one_login_is_read_in_the_time_zone_that_comes_with_it() -> Result<(), Box<dyn Error>> {
    let app = App { settings: BTreeMap::from([("timezone".to_owned(), "Asia/Tehran".to_owned())]), ..App::behind_one_login().await? };
    let visits = Folder::new("CREATE TABLE visit (id bigint PRIMARY KEY, at timestamptz DEFAULT '2026-01-02')");
    app.reconcile(app.visited(&visits)).await?;
    app.execute("INSERT INTO visit VALUES (1)").await?;
    assert_eq!(app.value::<String>("SELECT to_char(at AT TIME ZONE 'UTC', 'MM-DD HH24:MI') FROM visit").await?, "01-01 20:30", "the default of a column");
    assert_eq!(app.left(app.visited(&visits)).await?, None, "a second plan");
    Ok(())
}

#[tokio::test]
async fn a_table_behind_one_login_gets_its_next_partitions_without_a_change_of_its_folder() -> Result<(), Box<dyn Error>> {
    let app = App::behind_one_login().await?;
    let reading = Folder { partitions: partitioned("reading"), ..Folder::new("CREATE TABLE reading (n bigint NOT NULL) PARTITION BY RANGE (n);") };
    app.reconcile(app.visited(&reading)).await?;
    app.execute("INSERT INTO reading SELECT generate_series(0, 2999)").await?;
    let due = app.proposed(app.visited(&reading)).await?.map(|proposal| (proposal.steps.len(), proposal.partitions.is_empty()));
    assert_eq!(due, Some((0, false)), "steps, and whether no partition is due once rows have used up those ahead");
    app.reconcile(app.visited(&reading)).await?;
    assert_eq!(app.left(app.visited(&reading)).await?, None, "a second plan");
    Ok(app.execute("INSERT INTO reading VALUES (6500)").await?)
}

#[tokio::test]
async fn one_login_fills_no_table_that_hides_rows_from_it_and_learns_which_triggers_a_fill_fires() -> Result<(), Box<dyn Error>> {
    const ORDERS: &str = "CREATE TABLE orders (id bigint PRIMARY KEY, note text); ALTER TABLE orders ENABLE ROW LEVEL SECURITY; CREATE POLICY own ON orders USING (true);
        CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'; CREATE TRIGGER touched BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION touch();";
    let app = App::behind_one_login().await?;
    let (first, next) = (Folder::new(ORDERS), ORDERS.replace("note text", "remark text"));
    let renamed = Folder { renames: renames(&[("public.orders.note", same("remark"))])?, needed: first.version(), ..Folder::new(&next) };
    let moved = Folder {
        renames: renames(&[("public.orders.note", same("remark")), ("public.log", same("journal"))])?,
        needed: first.version(),
        ..Folder::new(&format!("{next} CREATE TABLE journal (n bigint);"))
    };
    let refusal = async |folder: &Folder| match app.proposed(app.visited(folder)).await {
        Err(PostgresError::Refused { reason, .. }) => Ok(reason),
        answer => Err(format!("{answer:?} in place of a refusal")),
    };
    app.reconcile(app.visited(&first)).await?;
    app.execute("INSERT INTO orders VALUES (1, 'kept'); ALTER TABLE orders FORCE ROW LEVEL SECURITY").await?;
    let hidden = refusal(&renamed).await?;
    assert!(hidden.contains("public.orders"), "`{hidden}` for a table that hides its rows from its own owner");
    let hiding = [Fill { column: "note".to_owned(), expression: "'filled'".to_owned() }];
    let batch = Backfill::new("public.orders", &hiding, LOCK_TIMEOUT).advance(&mut app.login(&app.roles.owner).await?).await;
    assert_eq!(batch.map_err(|failure| failure.code().map(str::to_owned)), Err(Some("42501".to_owned())), "a batch that meets such a table all the same");
    app.execute("ALTER TABLE orders NO FORCE ROW LEVEL SECURITY").await?;
    let fired = app.proposed(app.visited(&renamed)).await?.map(|proposal| proposal.fired_triggers);
    assert_eq!(fired, Some([id(Kind::Trigger, "public.orders.touched")].into()), "triggers of the app that fire for each row");
    app.reconcile(app.visited(&renamed)).await?;
    assert_eq!(app.value::<i64>("SELECT count(*) FROM orders WHERE note = remark").await?, 1, "rows with one value under both names");
    app.execute("CREATE TABLE log (n bigint)").await?;
    let foreign = refusal(&moved).await?;
    assert!(foreign.contains("public.log"), "`{foreign}` for the rename of a table that belongs to somebody else");
    Ok(())
}
