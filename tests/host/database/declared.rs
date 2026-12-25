use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::nonpoison::Mutex;

use futures::{StreamExt, TryStreamExt, stream};
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, ConnectOptions, PgPool};
use tokio::time::sleep;
use zirbana_postgres::databases::{Acquisition, ServerPlan};
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::schema::Declaration;
use zirbana_postgres::schema::changes::{HazardKind, Lock, Work};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, PostgresError, Server, ServerSpec};

use super::server::{TRAP, trapped};
use crate::support::shared::{self, Shared};
use crate::support::unique;

// --- [FIXTURES] ------------------------------------------------------------------------

static NONE: BTreeMap<String, String> = BTreeMap::new();
pub(super) struct Declared<'held> {
    pub(super) server: Server<'held>,
    pub(super) name: String,
    pub(super) roles: RoleNames,
    pub(super) extensions: BTreeMap<String, Option<String>>,
    credentials: BTreeMap<String, &'held SecretString>,
}

impl<'held> Declared<'held> {
    pub(super) fn new(shared: &'held Shared, owner: &'held str, password: &'held SecretString) -> Self {
        let name = unique("declared").replace('-', "_");
        let roles = RoleNames::derived(&name);
        let credentials = roles.iter().map(|role| (role.to_owned(), password)).collect();
        Self { server: shared.server(owner, password), name, roles, extensions: BTreeMap::new(), credentials }
    }

    pub(super) fn spec(&self) -> DatabaseSpec<'_> { DatabaseSpec { name: &self.name, roles: &self.roles, extensions: &self.extensions, settings: &NONE, schema: None, replicas: 1, .. } }

    pub(super) async fn reconcile(&self, spec: DatabaseSpec<'_>) -> Result<(), PostgresError> {
        self.server.reconcile(&ServerSpec { databases: &[spec], logins: &[], recorded: &[] }, &self.credentials).await.map(drop)
    }

    pub(super) async fn plan(&self, spec: DatabaseSpec<'_>) -> Result<ServerPlan, PostgresError> {
        let spec = ServerSpec { databases: &[spec], logins: &[], recorded: &[] };
        let (observed, unread) = self.server.observe(&spec, &self.credentials).await?;
        let (plan, failures) = self.server.plan(&spec, &observed, unread).await;
        failures.into_values().next().map_or(Ok(plan), Err)
    }

    pub(super) async fn apply(&self, plan: &ServerPlan) -> Result<(), PostgresError> {
        let failed = Mutex::new(Vec::new());
        let settled = async |_: &str, result: Result<(), PostgresError>| failed.lock().extend(result.err());
        let left = self.server.apply(plan, &BTreeSet::new(), &|role| self.credentials.get(role).copied(), async |_, _| Ok(()), settled).await;
        failed.into_inner().into_iter().chain(left).next().map_or(Ok(()), Err)
    }

    pub(super) async fn dropped(&self) -> Result<(), PostgresError> { self.server.drop_database(&self.name, &self.roles).await }
}

struct Folder {
    files: BTreeMap<PathBuf, Vec<u8>>,
    allowed: BTreeSet<HazardKind>,
}

impl Folder {
    fn new(sql: &str, allowed: &[HazardKind]) -> Self { Self { files: BTreeMap::from([(PathBuf::from("schema.sql"), sql.as_bytes().to_vec())]), allowed: allowed.iter().copied().collect() } }

    const fn declaration(&self, lock_timeout: Duration) -> Declaration<'_> { Declaration { files: &self.files, allowed_hazards: &self.allowed, lock_timeout } }
}

const PATIENT: Duration = Duration::from_secs(10);

const EVERY_KIND: &str = "
CREATE SCHEMA shop;
CREATE DOMAIN shop.amount AS int DEFAULT 1201 CHECK (VALUE < 1201);
CREATE SEQUENCE shop.numbers INCREMENT BY 1201;
CREATE TYPE shop.parcel AS (code varchar(1201));
CREATE FUNCTION shop.ceiling() RETURNS int LANGUAGE sql RETURN 1201;
CREATE FUNCTION shop.touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
CREATE AGGREGATE shop.summed(int) (SFUNC = int4pl, STYPE = int, INITCOND = '1201');
CREATE TABLE shop.orders (
    id bigint GENERATED ALWAYS AS IDENTITY (INCREMENT BY 1201) PRIMARY KEY,
    total int DEFAULT 1201,
    code varchar(1201),
    twice int GENERATED ALWAYS AS (total * 1201) STORED,
    CONSTRAINT small CHECK (total < 1201)
) WITH (autovacuum_vacuum_threshold = 1201);
ALTER TABLE shop.orders ALTER COLUMN total SET STATISTICS 1201;
COMMENT ON TABLE shop.orders IS 'up to 1201';
CREATE INDEX large ON shop.orders (total) WHERE total > 1201;
CREATE STATISTICS shop.spread ON id, total FROM shop.orders;
ALTER STATISTICS shop.spread SET STATISTICS 1201;
CREATE VIEW shop.recent AS SELECT id FROM shop.orders WHERE total < 1201;
CREATE MATERIALIZED VIEW shop.daily AS SELECT id FROM shop.orders WHERE total > 1201;
CREATE INDEX daily_id ON shop.daily (id);
CREATE TRIGGER touched BEFORE UPDATE ON shop.orders FOR EACH ROW WHEN (NEW.total > 1201) EXECUTE FUNCTION shop.touch();
CREATE RULE kept AS ON DELETE TO shop.orders WHERE OLD.total > 1201 DO INSTEAD NOTHING;
CREATE POLICY reading ON shop.orders USING (total < 1201);
";

const MANAGED: &str = r#"SELECT string_agg(concat_ws(' ', inhrelid::regclass, inhrelid::oid, pg_get_expr(relpartbound, c.oid)), ', ' ORDER BY inhrelid) FROM pg_inherits JOIN pg_class c ON c.oid = inhrelid WHERE inhparent IN ('"Trips"'::regclass, 'pgmq.q_uploads'::regclass)"#;

async fn numbers(pool: &PgPool, statement: &'static str) -> Result<Vec<i64>, sqlx::Error> { sqlx::query_scalar(AssertSqlSafe(statement)).fetch_all(pool).await }

const ORDERS: &str = "
CREATE TABLE orders (id bigint PRIMARY KEY, total int, code text);
CREATE VIEW recent AS SELECT id FROM orders;
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
";

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_comparison_states_its_statements_and_what_waits_for_their_locks() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let held = Declared::new(&shared, "tests", &password);
    let compared = async |sql: &str| {
        let folder = Folder::new(sql, &[HazardKind::AlterColumnType]);
        let plan = held.plan(DatabaseSpec { schema: Some(folder.declaration(PATIENT).into()), ..held.spec() }).await?;
        let compared = plan.changes.into_iter().find_map(|change| if let DatabaseChange::ApplySchema { compared, .. } = change { compared } else { None });
        Ok::<_, Box<dyn Error>>(compared.transpose()?)
    };
    let first = Folder::new(ORDERS, &[]);
    held.reconcile(DatabaseSpec { schema: Some(first.declaration(PATIENT).into()), ..held.spec() }).await?;
    assert_eq!(compared(ORDERS).await?, None, "an applied folder changes nothing");
    let orders = |reads, work| vec![Lock { relation: "public.orders".to_owned(), reads, work }];
    let edits = [
        ("ALTER TABLE orders ADD COLUMN note text;", orders(true, Work::Definition)),
        ("ALTER TABLE orders ADD COLUMN drawn float DEFAULT random();", orders(true, Work::Rewrite)),
        ("ALTER TABLE orders ADD CONSTRAINT single EXCLUDE USING btree (code WITH =);", orders(true, Work::Scan)),
        ("ALTER TABLE orders ADD CONSTRAINT positive CHECK (total > 0);", orders(true, Work::Definition)),
        ("CREATE INDEX by_code ON orders (code);", Vec::new()),
        ("CREATE TRIGGER touched BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION touch();", orders(false, Work::Definition)),
        ("CREATE TABLE line (id bigint REFERENCES orders);", orders(false, Work::Definition)),
        ("CREATE FUNCTION twice(int) RETURNS int LANGUAGE sql RETURN $1 * 2;", Vec::new()),
    ];
    let answers = stream::iter(&edits).map(async |(edit, _)| compared(&format!("{ORDERS}{edit}")).await).buffered(4).try_collect::<Vec<_>>().await?;
    for ((edit, expected), found) in edits.into_iter().zip(answers) {
        let found = found.ok_or("the edit changes the schema")?;
        assert_eq!(found.locks, Ok(expected), "{edit} as {}", found.changes);
    }
    let widened = compared(&ORDERS.replace("total int", "total bigint")).await?.ok_or("the edit changes the schema")?;
    let hazards = widened.changes.hazards.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!((hazards, widened.locks), (vec!["alter-column-type at public.orders.total".to_owned()], Ok(orders(true, Work::Rewrite))));
    Ok(held.dropped().await?)
}

#[tokio::test]
async fn a_change_to_every_kind_of_object_cut_at_any_statement_is_finished_by_its_retry_with_all_rows() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let changed = EVERY_KIND.replace("1201", "1307");
    let [first, second] = [EVERY_KIND, &changed].map(|sql| Folder::new(sql, &[HazardKind::AlterColumnType]));
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, PATIENT).into()), ..declared.spec() };
    declared.reconcile(spec(&first)).await?;
    let pool = shared.connected(&declared.name);
    let former = shared.dump(&declared.name, "shop").await?;
    sqlx::raw_sql("INSERT INTO shop.orders (total) VALUES (5), (7)").execute(&pool).await?;
    sqlx::raw_sql(TRAP).execute(&pool).await?;
    let plan = declared.plan(spec(&second)).await?;
    for at in (1..).step_by(7) {
        trapped(&pool, at).await?;
        match declared.apply(&plan).await {
            Ok(()) => {
                assert!(at > 30, "only {at} statements changed every kind of object");
                break;
            }
            Err(cut) if cut.code() == Some("P0001") => {}
            Err(other) => return Err(other.into()),
        }
        assert_eq!(numbers(&pool, "SELECT total::bigint FROM shop.orders ORDER BY 1").await?, [5, 7], "rows after a cut at statement {at}");
    }
    let (wanted, held) = (former.replace("1201", "1307"), shared.dump(&declared.name, "shop").await?);
    let differing = wanted.lines().zip(held.lines()).filter(|(wanted, held)| wanted != held).collect::<Vec<_>>();
    assert_eq!((differing, held.lines().count()), (Vec::new(), wanted.lines().count()), "what pg_dump reads, beside the declaration");
    assert_eq!(numbers(&pool, "SELECT twice::bigint FROM shop.orders ORDER BY 1").await?, [5 * 1_307, 7 * 1_307], "the generated column of the former rows");
    assert_eq!(declared.plan(spec(&second)).await?.changes, [], "a second plan");
    Ok(declared.dropped().await?)
}

const TABLES: &str = "CREATE TABLE invoice (id bigint PRIMARY KEY); CREATE TABLE line (sku text NOT NULL);";
const EDITS: &str = "ALTER TABLE invoice ADD COLUMN paid boolean NOT NULL DEFAULT false; CREATE INDEX line_sku ON line (sku);";

const INDEX: &str = "SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass('line_sku')";

#[tokio::test]
async fn a_change_that_blocks_the_app_gives_up_its_lock_in_time_and_the_next_one_completes_it() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, second] = [TABLES.to_owned(), format!("{TABLES}{EDITS}")].map(|sql| Folder::new(&sql, &[]));
    let spec = |folder, timeout| DatabaseSpec { schema: Some(Folder::declaration(folder, timeout).into()), ..declared.spec() };
    declared.reconcile(spec(&first, PATIENT)).await?;
    let pool = shared.connected(&declared.name);
    let mut reader = pool.begin().await?;
    sqlx::raw_sql("SELECT FROM invoice").execute(&mut *reader).await?;
    let failure = declared.reconcile(spec(&second, Duration::from_micros(1))).await;
    assert!(matches!(&failure, Err(failed @ PostgresError::SchemaApply { statement, .. }) if failed.code() == Some("55P03") && statement.contains("ADD COLUMN")), "{failure:?} behind a reader");
    assert_eq!(sqlx::query_scalar::<_, bool>(INDEX).fetch_optional(&pool).await?, None, "the index of the interrupted change");
    reader.rollback().await?;
    declared.reconcile(spec(&second, PATIENT)).await?;
    assert_eq!(sqlx::query_scalar::<_, bool>(INDEX).fetch_optional(&pool).await?, Some(true), "the index afterwards");
    assert_eq!(declared.plan(spec(&second, PATIENT)).await?.changes, [], "a second plan");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn an_index_build_blocks_nobody_and_waits_for_an_open_writer_past_the_lock_timeout() -> Result<(), Box<dyn Error>> {
    const WAITING: &str = "SELECT EXISTS (SELECT FROM pg_stat_progress_create_index WHERE datname = current_database() AND phase LIKE 'waiting%')";
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, second] = [TABLES.to_owned(), format!("{TABLES}{EDITS}")].map(|sql| Folder::new(&sql, &[]));
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, Duration::from_micros(1)).into()), ..declared.spec() };
    declared.reconcile(spec(&first)).await?;
    let pool = shared.connected(&declared.name);
    let mut writer = pool.begin().await?;
    sqlx::raw_sql("INSERT INTO line VALUES ('washer')").execute(&mut *writer).await?;
    let writing = async {
        while !sqlx::query_scalar::<_, bool>(WAITING).fetch_one(&pool).await? {
            sleep(Duration::from_millis(50)).await;
        }
        sqlx::raw_sql("INSERT INTO line VALUES ('bolt')").execute(&pool).await?;
        writer.commit().await
    };
    let (built, written) = tokio::join!(declared.reconcile(spec(&second)), writing);
    written?;
    built?;
    assert_eq!(sqlx::query_scalar::<_, bool>(INDEX).fetch_optional(&pool).await?, Some(true), "the index behind the writer");
    assert_eq!(numbers(&pool, "SELECT count(*) FROM line").await?, [2], "rows written during the build");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_folder_that_opens_rows_to_more_readers_is_refused_and_one_that_hides_them_is_not() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let guarded = [
        "CREATE TABLE note (body text);",
        "ALTER TABLE note ENABLE ROW LEVEL SECURITY;",
        "ALTER TABLE note FORCE ROW LEVEL SECURITY;",
        "CREATE POLICY shown ON note USING (true);",
        "CREATE POLICY hidden ON note AS RESTRICTIVE USING (body <> 'secret');",
    ];
    let first = Folder::new(&guarded.concat(), &[]);
    declared.reconcile(DatabaseSpec { schema: Some(first.declaration(PATIENT).into()), ..declared.spec() }).await?;
    let hazards = async |sql: String| {
        let folder = Folder::new(&sql, &[]);
        match declared.plan(DatabaseSpec { schema: Some(folder.declaration(PATIENT).into()), ..declared.spec() }).await {
            Ok(_) => Ok(Vec::new()),
            Err(PostgresError::Hazards { hazards, .. }) => Ok(hazards.iter().map(|hazard| hazard.kind).collect()),
            Err(other) => Err(other),
        }
    };
    let without = |line: usize| guarded.iter().enumerate().filter(|(at, _)| *at != line).map(|(_, sql)| *sql).collect::<String>();
    let expected = [
        (without(1), vec![HazardKind::ExposeRows]),
        (without(2), vec![HazardKind::ExposeRows]),
        (without(3), Vec::new()),
        (without(4), vec![HazardKind::ExposeRows]),
        (String::new(), vec![HazardKind::DropTable]),
    ];
    let answers = stream::iter(&expected).map(async |(sql, _)| Ok::<_, PostgresError>((sql.clone(), hazards(sql.clone()).await?))).buffered(5).try_collect::<Vec<_>>().await?;
    assert_eq!(answers, expected, "hazards of each folder");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_database_with_formats_of_its_own_matches_the_folder_it_took() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let settings = [("TimeZone", "Asia/Tehran"), ("DateStyle", "SQL, DMY"), ("IntervalStyle", "iso_8601"), ("bytea_output", "escape")].map(|(name, value)| (name.to_owned(), value.to_owned())).into();
    let sql = r"CREATE TABLE event (at timestamptz NOT NULL DEFAULT '2026-02-03 00:00:00+00', day date DEFAULT '2026-02-03', span interval DEFAULT '1 day 2 hours', raw bytea DEFAULT '\xdead') PARTITION BY RANGE (at);
        CREATE TABLE event_2026 PARTITION OF event FOR VALUES FROM ('2026-01-01 00:00:00+00') TO ('2027-01-01 00:00:00+00');";
    let [first, reworded] = [sql.to_owned(), format!("{sql} -- the same tables")].map(|sql| Folder::new(&sql, &[]));
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, PATIENT).into()), settings: &settings, ..declared.spec() };
    declared.reconcile(spec(&first)).await?;
    let plan = declared.plan(spec(&reworded)).await?;
    let compared = plan.changes.into_iter().find_map(|change| if let DatabaseChange::ApplySchema { compared, .. } = change { compared } else { None });
    let differences = compared.ok_or("the reworded folder was not compared")??.changes;
    assert!(differences.is_empty(), "{differences}");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn an_unchanged_plan_is_empty_until_somebody_changes_the_database_by_hand() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let folder = Folder::new(TABLES, &[]);
    let spec = || DatabaseSpec { schema: Some(folder.declaration(PATIENT).into()), ..declared.spec() };
    declared.reconcile(spec()).await?;
    assert_eq!(declared.plan(spec()).await?.changes, [], "a second plan");
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql("CREATE SEQUENCE counted; DROP SEQUENCE counted; INSERT INTO invoice VALUES (1)").execute(&pool).await?;
    assert_eq!(declared.plan(spec()).await?.changes, [], "a plan after new rows");
    sqlx::raw_sql("ALTER TABLE invoice ADD COLUMN note text").execute(&pool).await?;
    assert!(matches!(declared.plan(spec()).await, Err(PostgresError::Hazards { .. })), "a column added by hand");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn two_apps_read_one_database_with_a_login_each_and_one_leaves_the_other_alone() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(declared.spec()).await?;
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql("CREATE TABLE entry (n int); INSERT INTO entry VALUES (1201)").execute(&pool).await?;

    let apps @ [_, blog] = &["shop", "blog"].map(|app| RoleNames::derived(&format!("{}_{app}", declared.name)));
    let logins = || apps.iter().flat_map(RoleNames::runtime);
    let credentials = logins().map(|role| (role.to_owned(), &password)).collect::<BTreeMap<_, _>>();
    let databases = apps.each_ref().map(|roles| DatabaseSpec { acquisition: Acquisition::Read, roles, ..declared.spec() });
    let (both, (first, _)) = (databases.as_slice(), databases.split_at(1));
    let spec = |databases| ServerSpec { databases, logins: &[], recorded: &[] };
    let changes = async || {
        let (observed, unread) = declared.server.observe(&spec(both), &credentials).await?;
        Ok::<_, PostgresError>(declared.server.plan(&spec(both), &observed, unread).await.0.changes)
    };
    declared.server.reconcile(&spec(first), &credentials).await?;
    let granting = changes().await?.into_iter().filter_map(|change| if let DatabaseChange::GrantAccess { roles, .. } = change { Some(roles) } else { None }).collect::<Vec<_>>();
    assert_eq!(granting, [blog.clone()], "the second app alone lacks access");

    declared.server.reconcile(&spec(both), &credentials).await?;
    for login in logins() {
        let mut reader = shared.login(&declared.name).username(login).connect().await?;
        assert_eq!(sqlx::query_scalar::<_, i32>("SELECT n FROM entry").fetch_one(&mut reader).await?, 1201, "read as {login}");
    }
    assert_eq!(changes().await?, [], "a second plan");
    declared.dropped().await?;
    Ok(shared.administered(format!("DROP ROLE {}", logins().collect::<Vec<_>>().join(", "))).await?)
}

#[tokio::test]
async fn the_copies_of_a_release_connect_beside_the_ones_they_replace() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(DatabaseSpec { replicas: 3, surge: 3, ..declared.spec() }).await?;
    for login in declared.roles.runtime() {
        let options = shared.login(&declared.name).username(login);
        let sessions = stream::iter(0..6).map(async |_| options.connect().await).buffered(6).try_collect::<Vec<_>>().await?;
        assert_eq!(sessions.len(), 6, "sessions of {login}");
    }
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_change_that_would_lose_data_names_each_loss_and_touches_nothing_until_it_is_allowed() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let rich = "CREATE SCHEMA old; CREATE TABLE note (body text, extra text); CREATE TABLE draft (body text); CREATE SEQUENCE ticket; CREATE TYPE mood AS ENUM ('good');";
    let losses = [HazardKind::DropSchema, HazardKind::DropTable, HazardKind::DropColumn, HazardKind::DropSequence, HazardKind::DropType];
    let [first, refused, allowed] = [Folder::new(rich, &[]), Folder::new("CREATE TABLE note (body text);", &[]), Folder::new("CREATE TABLE note (body text);", &losses)];
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, PATIENT).into()), ..declared.spec() };
    declared.reconcile(spec(&first)).await?;
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql("INSERT INTO note VALUES ('kept', 'lost'); INSERT INTO draft VALUES ('lost')").execute(&pool).await?;
    let before = shared.dump(&declared.name, "public").await?;
    let answer = declared.reconcile(spec(&refused)).await;
    let Err(PostgresError::Hazards { hazards, .. }) = &answer else { return Err(format!("{answer:?} where data would be lost").into()) };
    assert_eq!(hazards.iter().map(|hazard| hazard.kind).collect::<BTreeSet<_>>(), losses.into(), "{hazards:?}");
    assert_eq!(shared.dump(&declared.name, "public").await?, before, "the schema after the refusal");
    declared.reconcile(spec(&allowed)).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT to_jsonb(note)::text FROM note").fetch_all(&pool).await?, [r#"{"body": "kept"}"#]);
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_folder_postgresql_cannot_run_leaves_the_database_as_it_was_and_a_repaired_one_applies() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [broken, repaired] = ["CREATE TABLE half (id int); CREATE TABLE other (id missing_type);", "CREATE TABLE half (id int);"].map(|sql| Folder::new(sql, &[]));
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, PATIENT).into()), ..declared.spec() };
    let failure = declared.reconcile(spec(&broken)).await;
    assert!(matches!(failure, Err(PostgresError::Docker(_))), "{failure:?} for a type that does not exist");
    let pool = shared.connected(&declared.name);
    assert_eq!(numbers(&pool, "SELECT count(*) FROM pg_class WHERE relname IN ('half', 'other')").await?, [0], "tables of the broken folder");
    declared.reconcile(spec(&repaired)).await?;
    assert_eq!(numbers(&pool, "SELECT count(*) FROM half").await?, [0]);
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn partitions_an_extension_manages_outlive_every_change_and_their_namesakes_do_not() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared { extensions: ["pg_partman", "pgmq"].map(|name| (name.to_owned(), None)).into(), ..Declared::new(&shared, "tests", &password) };
    let parent = r#"CREATE TABLE "Trips" (n bigint NOT NULL) PARTITION BY RANGE (n);"#;
    let own = "CREATE TABLE trips (n bigint NOT NULL) PARTITION BY RANGE (n); CREATE TABLE trips_p10 PARTITION OF trips FOR VALUES FROM (10) TO (20); CREATE TABLE q_uploads (id bigint);";
    let [first, second, without] =
        [format!("{parent}{own}"), format!("{parent}ALTER TABLE \"Trips\" ADD COLUMN zone int NOT NULL DEFAULT 3;"), String::new()].map(|sql| Folder::new(&sql, &[HazardKind::DropTable]));
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, PATIENT).into()), ..declared.spec() };
    declared.reconcile(spec(&first)).await?;
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql(AssertSqlSafe(format!(
        r#"GRANT ALL ON part_config, part_config_sub TO {0}; SET ROLE {0}; SELECT create_partition('public.Trips', 'n', '10', p_premake := 2); RESET ROLE; REVOKE ALL ON part_config, part_config_sub FROM {0};
           SELECT pgmq.create_partitioned('uploads', '10', '100'); SELECT pgmq.send('uploads', '{{}}'); INSERT INTO "Trips" VALUES (13), (700)"#,
        declared.roles.owner
    )))
    .execute(&pool)
    .await?;
    let managed = async || sqlx::query_scalar::<_, String>(MANAGED).fetch_one(&pool).await;
    let before = managed().await?;
    declared.reconcile(spec(&second)).await?;
    assert_eq!(managed().await?, before, "the managed partitions, their identity and their bounds");
    let left = r#"SELECT n * 10 + zone FROM "Trips" UNION ALL SELECT count(*) FROM pgmq.q_uploads UNION ALL SELECT count(*) FROM pg_class WHERE oid IN (to_regclass('trips'), to_regclass('trips_p10'), to_regclass('public.q_uploads')) ORDER BY 1"#;
    assert_eq!(numbers(&pool, left).await?, [0, 1, 133, 7_003], "tables of the app, messages of the queue and managed rows with their new column");
    let refused = declared.reconcile(spec(&without)).await;
    assert!(matches!(&refused, Err(PostgresError::Refused { reason, .. }) if reason.contains("Trips")), "{refused:?} for the parent of managed partitions");
    Ok(declared.dropped().await?)
}
