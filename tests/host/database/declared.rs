use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use futures::future::join_all;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Column, Connection, PgPool, PgTransaction, Row, ValueRef};
use zirbana_postgres::databases::ServerPlan;
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::schema::Declaration;
use zirbana_postgres::schema::changes::HazardKind;
use zirbana_postgres::statements::{DescribeError, Type, describe};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, PostgresError, Server, ServerSpec};

use super::server::until;
use crate::support::shared::{self, Shared};
use crate::support::unique;

// --- [FIXTURES] ------------------------------------------------------------------------

static NONE: BTreeMap<String, String> = BTreeMap::new();
static UNRECORDED: BTreeMap<String, RoleNames> = BTreeMap::new();

#[derive(Clone)]
pub(super) struct Declared<'held> {
    pub(super) server: Server<'held>,
    pub(super) name: String,
    pub(super) roles: RoleNames,
    pub(super) extensions: BTreeMap<String, Option<String>>,
    pub(super) credentials: BTreeMap<String, &'held SecretString>,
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
        self.server.reconcile(&ServerSpec { databases: &[spec], logins: &[], recorded: &UNRECORDED }, &self.credentials).await.map(drop)
    }

    pub(super) async fn plan(&self, spec: DatabaseSpec<'_>) -> Result<ServerPlan, PostgresError> {
        let spec = ServerSpec { databases: &[spec], logins: &[], recorded: &UNRECORDED };
        let (observed, unread) = self.server.observe(&spec, &self.credentials).await?;
        let (plan, failures) = self.server.plan(&spec, &observed, unread).await;
        failures.into_values().next().map_or(Ok(plan), Err)
    }

    pub(super) async fn apply(&self, plan: &ServerPlan) -> Result<(), PostgresError> {
        let failed = Mutex::new(Vec::new());
        let settled = async |_: &str, result: Result<(), PostgresError>| failed.lock().unwrap_or_else(PoisonError::into_inner).extend(result.err());
        let left = self.server.apply(plan, &BTreeSet::new(), &|role| self.credentials.get(role).copied(), async |_, _| Ok(()), settled).await;
        failed.into_inner().unwrap_or_else(PoisonError::into_inner).into_iter().chain(left).next().map_or(Ok(()), Err)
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

const IMPATIENT: Duration = Duration::from_micros(1);
const PATIENT: Duration = Duration::from_secs(30);

const CUT_ONCE: &str = "
CREATE SCHEMA observed;
CREATE TABLE observed.cut (at text);
CREATE FUNCTION observed.spring() RETURNS event_trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
DECLARE reached text := concat_ws(' of ', tg_event, current_query());
BEGIN
    IF reached NOT IN (SELECT at FROM observed.cut) THEN RAISE EXCEPTION '%', reached; END IF;
END $$;
REVOKE EXECUTE ON FUNCTION observed.spring() FROM PUBLIC;
CREATE EVENT TRIGGER cut_before ON ddl_command_start EXECUTE FUNCTION observed.spring();
CREATE EVENT TRIGGER cut_after ON ddl_command_end EXECUTE FUNCTION observed.spring();
";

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

const MANAGED: &str = r#"
SELECT string_agg(concat_ws(' ', c.oid, c.oid::regclass, pg_get_expr(c.relpartbound, c.oid)), ', ' ORDER BY c.oid)
FROM pg_class c LEFT JOIN pg_inherits ON inhrelid = c.oid
WHERE inhparent IN ('"Trips"'::regclass, 'pgmq."q_upload receipts"'::regclass, 'pgmq."a_upload receipts"'::regclass) OR c.oid = to_regclass('"template_public_Trips"')"#;

const WAITING: &str = "EXISTS (SELECT FROM pg_locks JOIN pg_stat_activity USING (pid) WHERE datname = current_database() AND NOT granted AND clock_timestamp() - waitstart > interval '3 seconds')";

async fn numbers(pool: &PgPool, statement: &'static str) -> Result<Vec<i64>, sqlx::Error> { sqlx::query_scalar(AssertSqlSafe(statement)).fetch_all(pool).await }

fn named<T>(answer: Result<T, PostgresError>) -> Result<BTreeSet<(String, String)>, PostgresError> {
    match answer {
        Ok(_) => Ok(BTreeSet::new()),
        Err(PostgresError::Hazards { hazards, .. }) => Ok(hazards.iter().map(|hazard| (hazard.kind.to_string(), hazard.path.clone())).collect()),
        Err(other) => Err(other),
    }
}

async fn finished_behind(declared: &Declared<'_>, spec: DatabaseSpec<'_>, pool: &PgPool, holder: PgTransaction<'static>) -> Result<(), Box<dyn Error>> {
    let released = async {
        until(pool, WAITING).await?;
        Ok::<_, Box<dyn Error>>(holder.commit().await?)
    };
    let (finished, ended) = tokio::join!(declared.reconcile(spec), released);
    finished?;
    ended
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INTERRUPTION]

#[tokio::test]
async fn a_change_to_every_kind_of_object_cut_once_at_each_statement_is_finished_by_its_retry_with_all_rows() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let changed = EVERY_KIND.replace("1201", "1307");
    let [first, second] = [EVERY_KIND, &changed].map(|sql| Folder::new(sql, &[HazardKind::AlterColumnType]));
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, PATIENT)), ..declared.spec() };
    declared.reconcile(spec(&first)).await?;
    let pool = shared.connected(&declared.name);
    let former = shared.dump(&declared.name, "shop").await?;
    sqlx::raw_sql("INSERT INTO shop.orders (total) VALUES (5), (7)").execute(&pool).await?;
    sqlx::raw_sql(CUT_ONCE).execute(&pool).await?;
    let plan = declared.plan(spec(&second)).await?;
    assert!(matches!(plan.changes.as_slice(), [DatabaseChange::ApplySchema { desired: Some(_), .. }]), "a plan that leaves its comparison to each apply");
    let mut cuts = Vec::new();
    while let Err(failure) = declared.apply(&plan).await {
        let answer = failure.query().and_then(sqlx::Error::as_database_error).filter(|answer| answer.code().as_deref() == Some("P0001"));
        let Some(cut) = answer.map(|answer| answer.message().to_owned()) else { return Err(failure.into()) };
        sqlx::query("INSERT INTO observed.cut VALUES ($1)").bind(&cut).execute(&pool).await?;
        assert_eq!(numbers(&pool, "SELECT total::bigint FROM shop.orders ORDER BY 1").await?, [5, 7], "rows after a cut at {cut}");
        cuts.push(cut);
    }
    assert!(cuts.iter().any(|cut| cut.starts_with("ddl_command_end of CREATE INDEX CONCURRENTLY")), "no cut left an unfinished index: {cuts:?}");
    let (wanted, held) = (former.replace("1201", "1307"), shared.dump(&declared.name, "shop").await?);
    let differing = wanted.lines().zip(held.lines()).filter(|(wanted, held)| wanted != held).collect::<Vec<_>>();
    assert_eq!((differing, held.lines().count()), (Vec::new(), wanted.lines().count()), "what pg_dump reads, beside the declaration");
    assert_eq!(numbers(&pool, "SELECT twice::bigint FROM shop.orders ORDER BY 1").await?, [5 * 1_307, 7 * 1_307], "the generated column of the former rows");
    assert_eq!(declared.plan(spec(&second)).await?.changes, [], "a second plan");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_statement_that_blocks_others_gives_up_at_the_lock_timeout_and_a_longer_one_outlasts_the_reader() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, second] = ["CREATE TABLE invoice (id bigint);", "CREATE TABLE invoice (id bigint, paid boolean NOT NULL DEFAULT false);"].map(|sql| Folder::new(sql, &[]));
    let spec = |folder, timeout| DatabaseSpec { schema: Some(Folder::declaration(folder, timeout)), ..declared.spec() };
    declared.reconcile(spec(&first, PATIENT)).await?;
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql("INSERT INTO invoice VALUES (17)").execute(&pool).await?;
    let mut reader = pool.begin().await?;
    sqlx::raw_sql("SELECT FROM invoice").execute(&mut *reader).await?;
    let refused = declared.reconcile(spec(&second, IMPATIENT)).await;
    assert!(matches!(&refused, Err(failed @ PostgresError::SchemaApply { statement, .. }) if failed.code() == Some("55P03") && statement.contains("ADD COLUMN")), "{refused:?} behind a reader");
    finished_behind(&declared, spec(&second, PATIENT), &pool, reader).await?;
    assert_eq!(numbers(&pool, "SELECT id FROM invoice WHERE NOT paid").await?, [17]);
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_statement_that_blocks_nobody_outlasts_a_writer_whatever_the_lock_timeout() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, second] = ["CREATE TABLE line (n bigint);", "CREATE TABLE line (n bigint); CREATE INDEX line_n ON line (n);"].map(|sql| Folder::new(sql, &[]));
    let spec = |folder, timeout| DatabaseSpec { schema: Some(Folder::declaration(folder, timeout)), ..declared.spec() };
    declared.reconcile(spec(&first, PATIENT)).await?;
    let pool = shared.connected(&declared.name);
    let mut writer = pool.begin().await?;
    sqlx::raw_sql("INSERT INTO line VALUES (17)").execute(&mut *writer).await?;
    finished_behind(&declared, spec(&second, IMPATIENT), &pool, writer).await?;
    assert_eq!(numbers(&pool, "SELECT n FROM line JOIN pg_index ON indexrelid = 'line_n'::regclass AND indisvalid").await?, [17]);
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_folder_postgresql_cannot_run_leaves_the_database_as_it_was_and_a_repaired_one_applies() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let broken = Folder::new("CREATE TABLE half (id int); CREATE TABLE other (id missing_type);", &[]);
    let files = [("1_tables.sql", "CREATE TABLE half (id int); -- without a line end"), ("2_views.sql", "CREATE VIEW whole AS SELECT id FROM half;")];
    let repaired = Folder { files: files.map(|(path, sql)| (PathBuf::from(path), sql.as_bytes().to_vec())).into(), allowed: BTreeSet::new() };
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, PATIENT)), ..declared.spec() };
    let failure = declared.reconcile(spec(&broken)).await;
    assert!(matches!(failure, Err(PostgresError::Docker(_))), "{failure:?} for a type that does not exist");
    let pool = shared.connected(&declared.name);
    assert_eq!(numbers(&pool, "SELECT count(*) FROM pg_class WHERE relname IN ('half', 'other')").await?, [0], "tables of the broken folder");
    declared.reconcile(spec(&repaired)).await?;
    assert_eq!(numbers(&pool, "SELECT count(*) FROM whole").await?, [0], "a view of the second file");
    Ok(declared.dropped().await?)
}

// --- [LOSSES]

#[tokio::test]
async fn a_change_that_would_lose_data_names_each_loss_and_touches_nothing_until_every_one_is_allowed() -> Result<(), Box<dyn Error>> {
    const LOSSES: [(HazardKind, &str); 7] = [
        (HazardKind::DropSchema, "old"),
        (HazardKind::DropTable, "public.draft"),
        (HazardKind::DropColumn, "public.note.extra"),
        (HazardKind::DropSequence, "public.ticket"),
        (HazardKind::DropType, "public.mood"),
        (HazardKind::AlterColumnType, "public.note.size"),
        (HazardKind::RestartSequence, "public.batch"),
    ];
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let rich =
        "CREATE SCHEMA old; CREATE TABLE note (body text, extra text, size int); CREATE TABLE draft (body text); CREATE SEQUENCE ticket; CREATE SEQUENCE batch; CREATE TYPE mood AS ENUM ('good');";
    let reduced = Folder::new("CREATE TABLE note (body text, size smallint); CREATE SEQUENCE batch MAXVALUE 3;", &LOSSES.map(|(kind, _)| kind));
    let first = Folder::new(rich, &[]);
    let refusals = [reduced.allowed.clone(), BTreeSet::from([HazardKind::DropTable])]
        .map(|denied| (Folder { files: reduced.files.clone(), allowed: reduced.allowed.difference(&denied).copied().collect() }, denied));
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, PATIENT)), ..declared.spec() };
    declared.reconcile(spec(&first)).await?;
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql("INSERT INTO note VALUES ('kept', 'lost', 7); INSERT INTO draft VALUES ('lost'); SELECT setval('batch', 5)").execute(&pool).await?;
    let before = shared.dump(&declared.name, "public").await?;
    for (folder, withheld) in &refusals {
        let expected = LOSSES.iter().filter(|(kind, _)| withheld.contains(kind)).map(|(kind, path)| (kind.to_string(), (*path).to_owned())).collect::<BTreeSet<_>>();
        assert_eq!(named(declared.reconcile(spec(folder)).await)?, expected, "losses named while {withheld:?} is not allowed");
        assert_eq!(shared.dump(&declared.name, "public").await?, before, "the schema after the refusal");
    }
    declared.reconcile(spec(&reduced)).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT to_jsonb(note)::text FROM note").fetch_all(&pool).await?, [r#"{"body": "kept", "size": 7}"#]);
    assert_eq!(numbers(&pool, "SELECT nextval('batch')").await?, [1], "a sequence whose position its new limits exclude");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_change_that_shows_hidden_rows_names_what_it_opens_and_one_that_hides_more_names_nothing() -> Result<(), Box<dyn Error>> {
    const TABLE: &str = "CREATE TABLE note (body text, hour int);";
    const GUARDS: [(&str, Option<&str>); 4] = [
        ("ALTER TABLE note ENABLE ROW LEVEL SECURITY;", Some("public.note")),
        ("ALTER TABLE note FORCE ROW LEVEL SECURITY;", Some("public.note")),
        ("CREATE POLICY hours ON note AS RESTRICTIVE USING (hour > 8);", Some("public.note.hours")),
        ("CREATE POLICY own ON note USING (body = current_user);", None),
    ];
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let guarded = |table: &str, omitted: Option<&str>| core::iter::once(table).chain(GUARDS.iter().map(|(guard, _)| *guard).filter(|guard| Some(*guard) != omitted)).collect::<String>();
    let omissions = GUARDS.iter().map(|(guard, opened)| (guarded(TABLE, Some(*guard)), opened.map(|path| ("expose-rows", path))));
    let kept = [(String::new(), Some(("drop-table", "public.note"))), (guarded(&TABLE.replace("int", "bigint"), None), Some(("alter-column-type", "public.note.hour")))];
    let whole = Folder::new(&guarded(TABLE, None), &[]);
    let changes = omissions.chain(kept).map(|(sql, hazard)| (Folder::new(&sql, &[]), hazard)).collect::<Vec<_>>();
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, PATIENT)), ..declared.spec() };
    declared.reconcile(spec(&whole)).await?;
    let answers = join_all(changes.iter().map(async |(folder, _)| named(declared.plan(spec(folder)).await))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    let expected = changes.iter().map(|(_, hazard)| hazard.iter().map(|(kind, path)| ((*kind).to_owned(), (*path).to_owned())).collect::<BTreeSet<_>>()).collect::<Vec<_>>();
    assert_eq!(answers, expected, "hazards of leaving out each of {GUARDS:?}, then the table, then of changing the column a policy reads");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_changed_object_takes_along_what_depends_on_it_and_is_refused_where_that_holds_rows() -> Result<(), Box<dyn Error>> {
    const ALL: [HazardKind; 3] = [HazardKind::DropType, HazardKind::DropColumn, HazardKind::AlterColumnType];
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, changed, shortened] = [("'good', 'bad'", "int RETURN 1"), ("'good', 'fine', 'bad'", "bigint RETURN 2"), ("'good'", "bigint RETURN 2")].map(|(moods, stars)| {
        let sql =
            format!("CREATE TYPE mood AS ENUM ({moods}); CREATE TABLE note (feeling mood); CREATE FUNCTION rated() RETURNS {stars}; CREATE VIEW page AS SELECT feeling, rated() AS stars FROM note;");
        Folder::new(&sql, &ALL)
    });
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, PATIENT)), ..declared.spec() };
    declared.reconcile(spec(&first)).await?;
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql("INSERT INTO note VALUES ('bad')").execute(&pool).await?;
    declared.reconcile(spec(&changed)).await?;
    let refused = declared.reconcile(spec(&shortened)).await;
    assert!(matches!(&refused, Err(PostgresError::Refused { reason, .. }) if reason.contains("public.note.feeling")), "{refused:?} for a value that rows may hold");
    let page = "SELECT concat_ws(' ', feeling, stars, pg_typeof(stars), enum_range(feeling)) FROM page";
    assert_eq!(sqlx::query_scalar::<_, String>(page).fetch_all(&pool).await?, ["bad 2 bigint {good,fine,bad}"]);
    Ok(declared.dropped().await?)
}

// --- [SURROUNDINGS]

#[tokio::test]
async fn a_folder_means_on_the_database_what_its_settings_and_roles_make_of_it() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let settings = BTreeMap::from([("TimeZone".to_owned(), "Asia/Tehran".to_owned())]);
    let sql = format!(
        "CREATE TABLE visit (at timestamptz DEFAULT '2026-01-02') PARTITION BY RANGE (at); CREATE TABLE visit_second PARTITION OF visit FOR VALUES FROM ('2026-01-02') TO ('2026-01-03');
         CREATE POLICY own ON visit TO {} USING (at > '2026-01-02');",
        declared.roles.writer
    );
    let folder = Folder::new(&sql, &[]);
    let spec = || DatabaseSpec { settings: &settings, schema: Some(folder.declaration(PATIENT)), ..declared.spec() };
    declared.reconcile(spec()).await?;
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql("INSERT INTO visit DEFAULT VALUES").execute(&pool).await?;
    assert_eq!(numbers(&pool, "SELECT count(*) FROM visit_second WHERE at = '2026-01-01 20:30+00'").await?, [1], "midnight in Tehran");
    assert_eq!(declared.plan(spec()).await?.changes, [], "a second plan");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn tables_an_extension_manages_outlive_every_change_and_their_namesakes_leave_by_name() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared { extensions: ["pg_partman", "pgmq"].map(|name| (name.to_owned(), None)).into(), ..Declared::new(&shared, "tests", &password) };
    let parent = r#"CREATE TABLE "Trips" (n bigint NOT NULL) PARTITION BY RANGE (n);"#;
    let zoned = format!(r#"{parent} ALTER TABLE "Trips" ADD COLUMN zone int NOT NULL DEFAULT 3;"#);
    let own = "CREATE TABLE trips (n bigint NOT NULL) PARTITION BY RANGE (n); CREATE TABLE trips_rest PARTITION OF trips DEFAULT;";
    let leaving = r#"CREATE TABLE trips_p10 PARTITION OF trips FOR VALUES FROM (10) TO (20); CREATE TABLE "q_upload receipts" (id bigint); CREATE TABLE template_public_trips (n bigint);"#;
    let all = Folder::new(&format!("{parent}{own}{leaving}"), &[]);
    let unapproved = Folder::new(&format!("{zoned}{own}"), &[]);
    let [approved, orphaned, last] = [format!("{zoned}{own}"), String::new(), zoned].map(|sql| Folder::new(&sql, &[HazardKind::DropTable]));
    let spec = |folder| DatabaseSpec { schema: Some(Folder::declaration(folder, PATIENT)), ..declared.spec() };
    declared.reconcile(spec(&all)).await?;
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql(AssertSqlSafe(format!(
        r#"GRANT ALL ON part_config, part_config_sub TO {0}; SET ROLE {0}; SELECT create_partition('public.Trips', 'n', '10', p_premake := 2); RESET ROLE;
           REVOKE ALL ON part_config, part_config_sub FROM {0};
           SELECT pgmq.create_partitioned('Upload Receipts', '10', '100'); SELECT pgmq.send('Upload Receipts', '{{}}');
           SELECT pgmq.archive('Upload Receipts', id) FROM pgmq.send('Upload Receipts', '{{}}') AS id;
           INSERT INTO "Trips" VALUES (13), (700); INSERT INTO trips VALUES (13), (700)"#,
        declared.roles.owner
    )))
    .execute(&pool)
    .await?;
    let managed = async || sqlx::query_scalar::<_, String>(MANAGED).fetch_one(&pool).await;
    let before = managed().await?;
    assert!(before.contains("template_public_Trips"), "no template beside its namesake: {before}");

    let dropped = ["public.q_upload receipts", "public.template_public_trips", "public.trips_p10"].map(|path| ("drop-table".to_owned(), path.to_owned()));
    assert_eq!(named(declared.reconcile(spec(&unapproved)).await)?, dropped.into(), "tables that need approval");
    assert_eq!(numbers(&pool, "SELECT n FROM trips ORDER BY n").await?, [13, 700], "rows of the app before the approval");
    declared.reconcile(spec(&approved)).await?;
    assert_eq!((managed().await?, numbers(&pool, "SELECT n FROM trips ORDER BY n").await?), (before.clone(), vec![700]), "managed tables and rows of the app after the approval");
    let refused = declared.reconcile(spec(&orphaned)).await;
    assert!(matches!(&refused, Err(PostgresError::Refused { reason, .. }) if reason.contains("public.Trips")), "{refused:?} for the parent of managed partitions");
    declared.reconcile(spec(&last)).await?;
    assert_eq!(managed().await?, before, "the managed tables, their identity and their bounds");
    let kept = r#"SELECT n * 10 + zone FROM "Trips" UNION ALL SELECT count(*) FROM pgmq."q_upload receipts" UNION ALL SELECT count(*) FROM pgmq."a_upload receipts"
        UNION ALL SELECT count(to_regclass('trips')) ORDER BY 1"#;
    assert_eq!(numbers(&pool, kept).await?, [0, 1, 1, 133, 7_003], "the table of the app, both messages and the managed rows with their new column");
    Ok(declared.dropped().await?)
}

// --- [STATEMENTS]

const STOCK: &str = "
CREATE DOMAIN cents AS int CHECK (VALUE > 0);
CREATE DOMAIN price AS cents;
CREATE TABLE item (id bigint PRIMARY KEY, price price NOT NULL, note text);
CREATE TABLE sale (item bigint NOT NULL, buyer text NOT NULL);
CREATE TABLE stock (code text, CONSTRAINT coded NOT NULL code NO INHERIT);
CREATE TABLE retired () INHERITS (stock);
CREATE TABLE imported (code text);
CREATE VIEW listing AS SELECT item.id, sale.buyer FROM item LEFT JOIN sale ON sale.item = item.id;
INSERT INTO item VALUES (1, 100, NULL), (2, 200, 'worn');
INSERT INTO sale VALUES (1, 'Ann');
INSERT INTO retired VALUES (NULL);
INSERT INTO imported VALUES (NULL);
ALTER TABLE imported ADD CONSTRAINT coded NOT NULL code NOT VALID;
";

const PREPARED: &str = "
WITH kinds AS (SELECT parameter_types, result_types FROM pg_prepared_statements WHERE name = 'held')
SELECT ARRAY(SELECT concat(typnamespace::regnamespace, '.', typname) FROM kinds, unnest(parameter_types) WITH ORDINALITY u(kind, place) JOIN pg_type t ON t.oid = pg_basetype(kind) ORDER BY place),
       ARRAY(SELECT concat(typnamespace::regnamespace, '.', typname) FROM kinds, unnest(result_types) WITH ORDINALITY u(kind, place) JOIN pg_type t ON t.oid = pg_basetype(kind) ORDER BY place)";

#[tokio::test]
async fn a_described_statement_takes_and_returns_what_postgresql_does_when_it_runs() -> Result<(), Box<dyn Error>> {
    const PLAIN: [(&str, &str); 6] = [
        ("SELECT id, price, note FROM item WHERE id = ANY($1) ORDER BY price LIMIT $2", "('{1,2}', 5)"),
        ("INSERT INTO item (id, price, note) VALUES ($1, $2, $3) RETURNING price, note, id, id", "(3, 300, NULL)"),
        ("SELECT id FROM (SELECT id FROM item UNION ALL SELECT NULL) listed", ""),
        ("SELECT (SELECT buyer FROM sale WHERE false) AS buyer", ""),
        ("SELECT code FROM stock", ""),
        ("SELECT code FROM imported", ""),
    ];
    const ADDING_NULLS: [(&str, &str); 11] = [
        ("SELECT id, buyer FROM listing", ""),
        ("SELECT $1::item AS whole, $2::price AS price", "(NULL, 5)"),
        ("SELECT id, buyer FROM item LEFT JOIN sale ON item.id = sale.item", ""),
        ("SELECT id, buyer FROM sale RIGHT JOIN item ON item.id = sale.item", ""),
        ("SELECT id, buyer FROM sale FULL JOIN item ON item.id = sale.item", ""),
        ("SELECT id, count(*) FROM item GROUP BY ROLLUP (id)", ""),
        ("SELECT id, count(*) FROM item GROUP BY CUBE (id)", ""),
        ("SELECT id, count(*) FROM item GROUP BY GROUPING SETS ((id), ())", ""),
        ("INSERT INTO sale VALUES (2, 'Bo') RETURNING old.buyer", ""),
        ("DELETE FROM sale RETURNING new.buyer", ""),
        ("MERGE INTO item USING sale ON sale.item = item.id WHEN MATCHED THEN UPDATE SET note = buyer WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING buyer", ""),
    ];
    let server = shared::postgres().await?;
    let pool = server.pool("statements").await?;
    let mut connection = pool.acquire().await?;
    sqlx::raw_sql(STOCK).execute(&mut *connection).await?;
    let mut mistaken = Vec::new();
    for ((sql, arguments), is_plain) in PLAIN.map(|statement| (statement, true)).into_iter().chain(ADDING_NULLS.map(|statement| (statement, false))) {
        let described = describe(&mut connection, "held", sql).await?;
        let mut transaction = connection.begin().await?;
        sqlx::raw_sql(AssertSqlSafe(format!("PREPARE held AS {sql}"))).execute(&mut *transaction).await?;
        let (parameters, results) = sqlx::query_as::<_, (Vec<String>, Vec<String>)>(PREPARED).fetch_one(&mut *transaction).await?;
        let rows = sqlx::raw_sql(AssertSqlSafe(format!("EXECUTE held {arguments}"))).fetch_all(&mut *transaction).await?;
        transaction.rollback().await?;
        sqlx::raw_sql("DEALLOCATE held").execute(&mut *connection).await?;

        let kind = |held: &Type| format!("{}.{}", held.schema, held.name);
        assert_eq!(described.parameters.iter().map(kind).collect::<Vec<_>>(), parameters, "parameters of {sql}");
        let returned = rows.first().into_iter().flat_map(Row::columns).map(|column| column.name().to_owned()).zip(results).collect::<Vec<_>>();
        assert_eq!(described.columns.iter().map(|column| (column.name.clone(), kind(&column.data_type))).collect::<Vec<_>>(), returned, "columns of {sql}");
        let returned_null = |index: usize| rows.iter().map(|row| row.try_get_raw(index).map(|value| value.is_null())).collect::<Result<Vec<_>, _>>().map(|held| held.contains(&true));
        let nulls = (0..returned.len()).map(returned_null).collect::<Result<Vec<_>, _>>()?;
        assert!(nulls.contains(&true), "no null to describe in {sql}");
        let wrong = described.columns.into_iter().zip(nulls).filter(|(column, is_null)| *is_null && !column.is_nullable || is_plain && column.is_nullable && !*is_null);
        mistaken.extend(wrong.map(|(column, is_null)| (sql, column.name, is_null)));
    }
    assert!(mistaken.is_empty(), "columns that returned nulls (true) or never do (false), described as the opposite: {mistaken:?}");
    drop(connection);
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_refused_statement_is_located_at_the_word_postgresql_refuses() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = server.pool("refusals").await?;
    let mut connection = pool.acquire().await?;
    sqlx::raw_sql(STOCK).execute(&mut *connection).await?;
    for (sql, word) in [("SELECT '🎷' AS icon, missing FROM item", "missing"), ("SELECT id,\n\tabsent(id) FROM item", "absent"), ("SELECT id\nFROM item\n\nWHERE '🎷' = note nonsense 5", "nonsense")]
    {
        let answer = describe(&mut connection, "held", sql).await;
        let Err(DescribeError::Rejected { position: Some(at), .. }) = &answer else { return Err(format!("{answer:?} for {sql}").into()) };
        let line = sql.lines().zip(1..).find(|(_, line)| *line == at.line).map(|(text, _)| text);
        let rest = line.into_iter().flat_map(str::chars).zip(1..).filter(|(_, column)| *column >= at.column).map(|(character, _)| character).collect::<String>();
        assert!(rest.starts_with(word), "{at:?} is at {rest:?} of {sql}");
    }
    drop(connection);
    Ok(server.dropped(&pool).await?)
}
