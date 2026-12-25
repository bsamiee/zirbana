use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, PgPool};
use zirbana_postgres::databases::ServerPlan;
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::schema::Declaration;
use zirbana_postgres::schema::changes::{HazardKind, Lock, Work};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, PostgresError, Server, ServerSpec};

use super::server::{TRAP, trapped};
use crate::support::shared::{self, Shared};
use crate::support::unique;

// --- [FIXTURES] ------------------------------------------------------------------------

static NONE: BTreeMap<String, String> = BTreeMap::new();
static UNRECORDED: BTreeMap<String, RoleNames> = BTreeMap::new();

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

#[rstest]
#[case::a_reader("SELECT FROM invoice", "ADD COLUMN", None)]
#[case::a_writer("INSERT INTO line VALUES ('washer')", "CREATE INDEX CONCURRENTLY", Some(false))]
#[tokio::test]
async fn a_change_that_waits_too_long_for_a_lock_keeps_what_it_finished_and_the_next_one_completes_it(
    #[case] blocker: &'static str,
    #[case] refused: &str,
    #[case] left: Option<bool>,
) -> Result<(), Box<dyn Error>> {
    const INDEX: &str = "SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass('line_sku')";
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let [first, second] = [TABLES.to_owned(), format!("{TABLES}{EDITS}")].map(|sql| Folder::new(&sql, &[]));
    let spec = |folder, timeout| DatabaseSpec { schema: Some(Folder::declaration(folder, timeout).into()), ..declared.spec() };
    declared.reconcile(spec(&first, PATIENT)).await?;
    let pool = shared.connected(&declared.name);
    let mut holder = pool.begin().await?;
    sqlx::raw_sql(blocker).execute(&mut *holder).await?;
    let failure = declared.reconcile(spec(&second, Duration::from_micros(1))).await;
    assert!(matches!(&failure, Err(failed @ PostgresError::SchemaApply { statement, .. }) if failed.code() == Some("55P03") && statement.contains(refused)), "{failure:?} behind {blocker}");
    assert_eq!(sqlx::query_scalar::<_, bool>(INDEX).fetch_optional(&pool).await?, left, "the index of the interrupted change");
    holder.rollback().await?;
    declared.reconcile(spec(&second, PATIENT)).await?;
    assert_eq!(sqlx::query_scalar::<_, bool>(INDEX).fetch_optional(&pool).await?, Some(true), "the index afterwards");
    assert_eq!(declared.plan(spec(&second, PATIENT)).await?.changes, [], "a second plan");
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
