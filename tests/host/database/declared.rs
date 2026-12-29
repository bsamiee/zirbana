use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::nonpoison::Mutex;

use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::json;
use sqlx::{AssertSqlSafe, ConnectOptions, PgPool};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::{self, Target};
use zirbana_deployment::report::Scope;
use zirbana_docker::DockerError;
use zirbana_postgres::databases::{Acquisition, DatabaseRefusal, DeclaredSchema, Effect, Refusal, ServerPlan};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::schema::Declaration;
use zirbana_postgres::schema::changes::{Lock, Work};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, PostgresError, Server, ServerSpec};
use zirbana_terminal::process::CommandError;

use super::server::{cut_at_each_statement, described, until};
use crate::support::services::{LocalServices, decoded};
use crate::support::shared::{self, Shared};
use crate::support::unique;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Clone)]
pub(super) struct Declared<'held> {
    pub(super) server: Server<'held>,
    pub(super) name: String,
    pub(super) roles: RoleNames,
    pub(super) extensions: BTreeMap<String, Option<String>>,
    pub(super) settings: BTreeMap<String, String>,
    pub(super) credentials: BTreeMap<String, &'held SecretString>,
}

impl<'held> Declared<'held> {
    pub(super) fn new(shared: &'held Shared, owner: &'held str, password: &'held SecretString) -> Self {
        let name = unique("declared").replace('-', "_");
        let roles = RoleNames::derived(&name);
        let credentials = roles.iter().map(|role| (role.to_owned(), password)).collect();
        Self { server: shared.server(owner, password), name, roles, extensions: BTreeMap::new(), settings: BTreeMap::new(), credentials }
    }

    pub(super) fn spec(&self) -> DatabaseSpec<'_> { DatabaseSpec { name: &self.name, roles: &self.roles, extensions: &self.extensions, settings: &self.settings, schema: None, replicas: 1, .. } }

    pub(super) async fn reconcile(&self, spec: DatabaseSpec<'_>) -> Result<(), PostgresError> {
        self.server.reconcile(&ServerSpec { databases: &[spec], logins: &[], recorded: &[], .. }, &self.credentials).await.map(drop)
    }

    pub(super) async fn plan(&self, spec: DatabaseSpec<'_>) -> Result<ServerPlan, PostgresError> {
        let spec = ServerSpec { databases: &[spec], logins: &[], recorded: &[], .. };
        let (observed, unread) = self.server.observe(&spec, &self.credentials).await?;
        let (plan, failures) = self.server.plan(&spec, &observed, unread).await;
        let is_limited = observed.databases.get(&self.name).is_some_and(|held| !held.temp_file_limits.is_empty() && held.temp_file_limits.iter().all(Option::is_some));
        let follows_the_disk = |change: &DatabaseChange| is_limited && matches!(change, DatabaseChange::SetTempFileLimit { kibibytes: Some(_), .. });
        let kept = |(database, changes): (String, Vec<_>)| (database, changes.into_iter().filter(|change| !follows_the_disk(change)).collect::<Vec<_>>());
        let databases = plan.databases.into_iter().map(kept).filter(|(_, changes)| !changes.is_empty()).collect();
        let plan = ServerPlan { databases, ..plan };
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
    lock_timeout: Duration,
}

impl Folder {
    fn new(sql: &str, allowed: BTreeSet<HazardKind>) -> Self {
        let files = sql.split_inclusive(";\n").enumerate().map(|(index, text)| (PathBuf::from(format!("{index:02}.sql")), format!("{} -- without a line end", text.trim_end()).into_bytes()));
        Self { files: files.collect(), allowed, lock_timeout: Duration::from_secs(30) }
    }

    fn spec<'held>(&'held self, declared: &'held Declared<'_>) -> DatabaseSpec<'held> {
        DatabaseSpec { schema: Some(Declaration { files: &self.files, allowed_hazards: &self.allowed, lock_timeout: self.lock_timeout, .. }.into()), ..declared.spec() }
    }
}

#[derive(Clone, Copy)]
struct Change {
    first: &'static str,
    edits: &'static [(&'static str, &'static str)],
    losses: &'static [(HazardKind, &'static str)],
    impossible: &'static [((&'static str, &'static str), &'static str)],
    rows: &'static str,
    kept: (&'static str, &'static str),
}

const SCHEMAS: &str = "public|shop|old";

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

async fn numbers(pool: &PgPool, statement: &'static str) -> Result<Vec<i64>, sqlx::Error> { sqlx::query_scalar(statement).fetch_all(pool).await }

fn named<T>(answer: Result<T, PostgresError>) -> Result<BTreeSet<(HazardKind, String)>, PostgresError> {
    match answer {
        Ok(_) => Ok(BTreeSet::new()),
        Err(PostgresError::Hazards { hazards, .. }) => Ok(hazards.into_iter().map(|hazard| (hazard.kind, hazard.path)).collect()),
        Err(other) => Err(other),
    }
}

async fn settled(change: Change, settings: BTreeMap<String, String>) -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let [declared, alone] = [(); 2].map(|()| Declared { settings: settings.clone(), ..Declared::new(&shared, "tests", &password) });
    let kinds = change.losses.iter().map(|(kind, _)| *kind).collect::<BTreeSet<_>>();
    let folder = |held: &Declared<'_>, edits: &[(&str, &str)], allowed| {
        let first = change.first.replace("WRITER", &held.roles.writer);
        Folder::new(&edits.iter().fold(first, |sql, (former, next)| sql.replace(former, next)), allowed)
    };
    declared.reconcile(folder(&declared, &[], BTreeSet::new()).spec(&declared)).await?;
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql(change.rows).execute(&pool).await?;
    let before = described(&shared, &declared.name, SCHEMAS).await?;
    let withheld = BTreeSet::from([kinds.clone(), kinds.first().copied().into_iter().collect()]);
    for denied in withheld.into_iter().filter(|denied| !denied.is_empty()) {
        let expected = change.losses.iter().filter(|(kind, _)| denied.contains(kind)).map(|(kind, path)| (*kind, (*path).to_owned())).collect::<BTreeSet<_>>();
        let refused = declared.reconcile(folder(&declared, change.edits, &kinds - &denied).spec(&declared)).await;
        assert_eq!(named(refused)?, expected, "losses named while {denied:?} is not allowed");
        assert_eq!(described(&shared, &declared.name, SCHEMAS).await?, before, "the schema after the refusal");
    }
    for (edit, reason) in change.impossible {
        let refused = declared.reconcile(folder(&declared, &[*edit], kinds.clone()).spec(&declared)).await;
        let stated = match &refused {
            Err(PostgresError::Refused { reason: stated, .. } | PostgresError::Docker(deref!(DockerError::Exited { source: CommandError { diagnostic: stated, .. }, .. }))) => stated.as_str(),
            _ => "",
        };
        assert!(stated.contains(reason), "{refused:?} for {edit:?}, where {reason} is at fault");
        assert_eq!(described(&shared, &declared.name, SCHEMAS).await?, before, "the schema after {edit:?} was refused");
    }
    let stands = async |state: &str| {
        let (query, kept) = change.kept;
        assert_eq!(sqlx::query_scalar::<_, String>(query).fetch_one(&pool).await?, kept, "rows after {state}");
        Ok::<_, Box<dyn Error>>(())
    };
    let second = folder(&declared, change.edits, kinds.clone());
    let plan = declared.plan(second.spec(&declared)).await?;
    cut_at_each_statement(&pool, async || declared.apply(&plan).await, &stands).await?;
    stands("the whole change").await?;
    assert_eq!(declared.plan(second.spec(&declared)).await?, ServerPlan::default(), "a second plan");
    alone.reconcile(folder(&alone, change.edits, BTreeSet::new()).spec(&alone)).await?;
    let (held, wanted) = (described(&shared, &declared.name, SCHEMAS).await?, described(&shared, &alone.name, SCHEMAS).await?);
    assert_eq!(held, wanted, "what pg_dump reads after the change or of the second folder alone");
    declared.dropped().await?;
    Ok(alone.dropped().await?)
}

async fn outlasts([first, second]: [&str; 2], holder: &'static str, refused: Option<&str>) -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(Folder::new(first, BTreeSet::new()).spec(&declared)).await?;
    let (pool, patient) = (shared.connected(&declared.name), Folder::new(second, BTreeSet::new()));
    let impatient = Folder { lock_timeout: Duration::from_micros(1), ..Folder::new(second, BTreeSet::new()) };
    let mut transaction = pool.begin().await?;
    sqlx::raw_sql(holder).execute(&mut *transaction).await?;
    if let Some(stated) = refused {
        let answer = declared.reconcile(impatient.spec(&declared)).await;
        assert!(matches!(&answer, Err(failed @ PostgresError::SchemaApply { statement, .. }) if failed.code() == Some("55P03") && statement.contains(stated)), "{answer:?} behind {holder}");
    }
    let finishing = async { Ok::<_, Box<dyn Error>>(declared.reconcile(refused.map_or(&impatient, |_| &patient).spec(&declared)).await?) };
    let released = async {
        until(&pool, WAITING).await?;
        Ok::<_, Box<dyn Error>>(transaction.commit().await?)
    };
    let (finished, freed) = tokio::join!(finishing, released);
    finished?;
    freed?;
    assert_eq!(declared.plan(patient.spec(&declared)).await?, ServerPlan::default(), "a plan once {holder} has ended");
    Ok(declared.dropped().await?)
}

const ORDERS: &str = "
CREATE TABLE orders (id bigint PRIMARY KEY, total int, code text);
CREATE VIEW recent AS SELECT id FROM orders;
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
";

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nested("nested/orders.sql")]
#[case::suffix("orders.SQL")]
#[tokio::test]
async fn a_new_server_reports_misplaced_sql_before_installation(#[case] file: &str) -> Result<(), Box<dyn Error>> {
    let services = LocalServices::new("misplaced").await?;
    let folder = services.host.root.join("shop/sql");
    fs_err::create_dir_all(folder.join("nested"))?;
    fs_err::write(folder.join(file), ORDERS)?;
    let document = decoded(&services.document(&json!({"shop": {"db": {"postgres": {"structure": "./sql"}}}}), &json!({})))?;
    let run = Run::new("plan", Timestamp::now());
    let plan = Box::pin(plan::inspect(&run, &document, &Target::Local, &BTreeSet::new(), &services.host, false)).await?;
    let Scope::Local { failures, .. } = plan.scope else { return Err("expected a checkout plan".into()) };
    let paths = failures.iter().filter_map(|failure| match failure {
        DeploymentError::At { source: deref!(DeploymentError::Postgres(PostgresError::Database(DatabaseRefusal { reason: Refusal::SchemaFile { path }, .. }))), .. } => Some(path),
        _ => None,
    });
    assert_eq!(paths.cloned().collect::<Vec<_>>(), [PathBuf::from(file)]);
    Ok(())
}

#[tokio::test]
async fn a_comparison_states_its_statements_and_what_waits_for_their_locks() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let held = Declared::new(&shared, "tests", &password);
    let compared = async |sql: &str| {
        let plan = held.plan(Folder::new(sql, [HazardKind::AlterColumnType].into()).spec(&held)).await?;
        let compared = plan.databases.into_values().flatten().find_map(|change| if let DatabaseChange::ApplySchema(DeclaredSchema { compared, .. }) = change { compared } else { None });
        Ok::<_, Box<dyn Error>>(compared.transpose()?)
    };
    held.reconcile(Folder::new(ORDERS, BTreeSet::new()).spec(&held)).await?;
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
    let hazards = widened.changes.hazards.iter().map(|hazard| (hazard.kind, hazard.path.as_str())).collect::<Vec<_>>();
    assert_eq!((hazards, widened.locks), (vec![(HazardKind::AlterColumnType, "public.orders.total")], Ok(orders(true, Work::Rewrite))));
    Ok(held.dropped().await?)
}

// --- [CHANGES]

#[rstest]
#[case::every_kind_of_object(Change {
    first: EVERY_KIND,
    edits: &[("1201", "1307")],
    losses: &[(HazardKind::AlterColumnType, "shop.orders.code"), (HazardKind::AlterColumnType, "shop.parcel.code")],
    impossible: &[],
    rows: "INSERT INTO shop.orders (total) VALUES (5), (7)",
    kept: ("SELECT string_agg(total::text, ' ' ORDER BY total) FROM shop.orders", "5 7"),
})]
#[case::every_kind_of_loss(Change {
    first: "CREATE SCHEMA old; CREATE TABLE note (body text, extra text, size int); CREATE TABLE draft (body text); CREATE SEQUENCE ticket; CREATE SEQUENCE batch; CREATE TYPE mood AS ENUM ('good');",
    edits: &[
        ("CREATE SCHEMA old;", ""),
        ("extra text, size int", "size smallint"),
        ("CREATE TABLE draft (body text); CREATE SEQUENCE ticket;", ""),
        ("batch; CREATE TYPE mood AS ENUM ('good');", "batch MAXVALUE 3;"),
    ],
    losses: &[
        (HazardKind::DropSchema, "old"),
        (HazardKind::DropTable, "public.draft"),
        (HazardKind::DropColumn, "public.note.extra"),
        (HazardKind::DropSequence, "public.ticket"),
        (HazardKind::DropType, "public.mood"),
        (HazardKind::AlterColumnType, "public.note.size"),
        (HazardKind::RestartSequence, "public.batch"),
    ],
    impossible: &[],
    rows: "INSERT INTO note VALUES ('kept', 'lost', 7); INSERT INTO draft VALUES ('lost'); SELECT setval('batch', 5)",
    kept: ("SELECT string_agg(concat_ws(' ', body, size), ',') FROM note", "kept 7"),
})]
#[case::objects_that_others_depend_on(Change {
    first: "CREATE TYPE mood AS ENUM ('good', 'bad'); CREATE TABLE note (feeling mood); CREATE FUNCTION rated() RETURNS int RETURN 1; CREATE VIEW page AS SELECT feeling, rated() AS stars FROM note;",
    edits: &[("'good', ", "'good', 'fine', "), ("int RETURN 1", "bigint RETURN 2")],
    losses: &[],
    impossible: &[(("'bad'", "'fine'"), "public.note.feeling"), (("int RETURN 1", "missing_type RETURN 1"), "missing_type")],
    rows: "INSERT INTO note VALUES ('bad')",
    kept: ("SELECT string_agg(feeling::text, ' ') FROM page", "bad"),
})]
#[case::a_table_that_leaves_its_parent(Change {
    first: "CREATE TABLE asset (id int, note text NOT NULL, CHECK (id > 0)); CREATE TABLE photo (width int) INHERITS (asset); CREATE TABLE scan (dpi int) INHERITS (photo);",
    edits: &[("(width int) INHERITS (asset)", "(id int, width int)")],
    losses: &[(HazardKind::DropColumn, "public.photo.note")],
    impossible: &[],
    rows: "INSERT INTO photo VALUES (7, 'lost', 3)",
    kept: ("SELECT string_agg(concat_ws(' ', id, width), ',') FROM photo", "7 3"),
})]
#[case::a_table_that_leaves_one_of_two_parents(Change {
    first: "CREATE TABLE asset (id int, note text); CREATE TABLE dated (id int, taken date); CREATE TABLE photo () INHERITS (asset, dated);",
    edits: &[("INHERITS (asset, dated)", "INHERITS (dated)")],
    losses: &[(HazardKind::DropColumn, "public.photo.note")],
    impossible: &[],
    rows: "INSERT INTO photo VALUES (7, 'lost', '2026-05-01')",
    kept: ("SELECT string_agg(concat_ws(' ', id, taken), ',') FROM photo", "7 2026-05-01"),
})]
#[case::a_partition_that_stands_alone(Change {
    first: "CREATE TABLE sale (id int, sold date) PARTITION BY RANGE (sold); CREATE INDEX by_id ON sale (id); CREATE TABLE former PARTITION OF sale FOR VALUES FROM ('2025-01-01') TO ('2026-01-01');",
    edits: &[("PARTITION OF sale FOR VALUES FROM ('2025-01-01') TO ('2026-01-01')", "(id int, sold date)")],
    losses: &[],
    impossible: &[],
    rows: "INSERT INTO sale VALUES (7, '2025-05-01')",
    kept: ("SELECT string_agg(id::text, ' ') FROM former", "7"),
})]
#[case::a_policy_for_a_role_of_the_database(Change {
    first: "CREATE TABLE note (body text); ALTER TABLE note ENABLE ROW LEVEL SECURITY; CREATE POLICY own ON note TO WRITER USING (body > 'a');",
    edits: &[("'a'", "'b'")],
    losses: &[(HazardKind::ExposeRows, "public.note.own")],
    impossible: &[],
    rows: "INSERT INTO note VALUES ('kept')",
    kept: ("SELECT string_agg(body, ' ') FROM note", "kept"),
})]
#[tokio::test]
async fn a_change_cut_at_each_statement_names_its_losses_keeps_its_rows_and_ends_as_the_second_folder_alone(#[case] change: Change) -> Result<(), Box<dyn Error>> {
    Box::pin(settled(change, BTreeMap::new())).await
}

#[tokio::test]
async fn a_statement_that_blocks_others_gives_up_at_the_lock_timeout_and_a_longer_one_outlasts_the_reader() -> Result<(), Box<dyn Error>> {
    outlasts(["CREATE TABLE line (n bigint);", "CREATE TABLE line (n bigint, paid boolean NOT NULL DEFAULT false);"], "SELECT FROM line", Some("ADD COLUMN")).await
}

#[tokio::test]
async fn tables_an_extension_manages_outlive_every_change_and_their_namesakes_leave_by_name() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared { extensions: ["pg_partman", "pgmq"].map(|name| (name.to_owned(), None)).into(), ..Declared::new(&shared, "tests", &password) };
    let parent = r#"CREATE TABLE "Trips" (n bigint NOT NULL) PARTITION BY RANGE (n);"#;
    let zoned = format!(r#"{parent} ALTER TABLE "Trips" ADD COLUMN zone int NOT NULL DEFAULT 3;"#);
    let own = "CREATE TABLE trips (n bigint NOT NULL) PARTITION BY RANGE (n); CREATE TABLE trips_rest PARTITION OF trips DEFAULT;";
    let leaving = r#"CREATE TABLE trips_p10 PARTITION OF trips FOR VALUES FROM (10) TO (20); CREATE TABLE "q_upload receipts" (id bigint); CREATE TABLE template_public_trips (n bigint);"#;
    let [all, unapproved] = [format!("{parent}{own}{leaving}"), format!("{zoned}{own}")].map(|sql| Folder::new(&sql, BTreeSet::new()));
    let [approved, orphaned, last] = [format!("{zoned}{own}"), String::new(), zoned].map(|sql| Folder::new(&sql, BTreeSet::from([HazardKind::DropTable])));
    declared.reconcile(all.spec(&declared)).await?;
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

    let dropped = ["public.q_upload receipts", "public.template_public_trips", "public.trips_p10"].map(|path| (HazardKind::DropTable, path.to_owned()));
    assert_eq!(named(declared.reconcile(unapproved.spec(&declared)).await)?, dropped.into(), "tables that need approval");
    assert_eq!(numbers(&pool, "SELECT n FROM trips ORDER BY n").await?, [13, 700], "rows of the app before the approval");
    declared.reconcile(approved.spec(&declared)).await?;
    assert_eq!((managed().await?, numbers(&pool, "SELECT n FROM trips ORDER BY n").await?), (before.clone(), vec![700]), "managed tables and rows of the app after the approval");
    let refused = declared.reconcile(orphaned.spec(&declared)).await;
    assert!(matches!(&refused, Err(PostgresError::Refused { reason, .. }) if reason.contains("public.Trips")), "{refused:?} for the parent of managed partitions");
    declared.reconcile(last.spec(&declared)).await?;
    assert_eq!(managed().await?, before, "the managed tables, their identity and their bounds");
    let kept = r#"SELECT n * 10 + zone FROM "Trips" UNION ALL SELECT count(*) FROM pgmq."q_upload receipts" UNION ALL SELECT count(*) FROM pgmq."a_upload receipts"
        UNION ALL SELECT count(to_regclass('trips')) ORDER BY 1"#;
    assert_eq!(numbers(&pool, kept).await?, [0, 1, 1, 133, 7_003], "the table of the app, both messages and the managed rows with their new column");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn an_index_from_before_an_update_of_its_extension_is_listed_until_it_is_rebuilt() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared { extensions: [("pg_trgm".to_owned(), None)].into(), ..Declared::new(&shared, "tests", &password) };
    let folder = Folder::new("CREATE TABLE note (id int PRIMARY KEY, body text); CREATE INDEX by_words ON note USING gin (body gin_trgm_ops);", BTreeSet::new());
    declared.reconcile(folder.spec(&declared)).await?;
    let outdated = async || {
        let indexes = declared.server.extension_indexes(&declared.name).await?;
        Ok::<_, PostgresError>(indexes.into_iter().map(|index| (index.name, index.extensions, index.is_outdated)).collect::<Vec<_>>())
    };
    let listed = |is_outdated| vec![("by_words".to_owned(), vec!["pg_trgm".to_owned()], is_outdated)];
    assert_eq!(outdated().await?, listed(false), "an index made after its extension");
    sqlx::raw_sql("UPDATE pg_extension SET extrelocatable = extrelocatable WHERE extname = 'pg_trgm'").execute(&shared.connected(&declared.name)).await?;
    assert_eq!(outdated().await?, listed(true), "the index once its extension changed");
    declared.server.rebuild_indexes(&declared.name, &["by_words".to_owned()]).await?;
    assert_eq!(outdated().await?, listed(false), "the index after its rebuild");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn an_unchanged_folder_compares_nothing_until_somebody_changes_the_database_by_hand() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let formats = [("TimeZone", "Asia/Tehran"), ("DateStyle", "SQL, DMY"), ("IntervalStyle", "iso_8601"), ("bytea_output", "escape")];
    let declared = Declared { settings: formats.map(|(name, value)| (name.to_owned(), value.to_owned())).into(), ..Declared::new(&shared, "tests", &password) };
    let sql = r"CREATE TABLE event (at timestamptz DEFAULT '2026-02-03 00:00+00', day date DEFAULT '2026-02-03', span interval DEFAULT '1 day 2 hours', raw bytea DEFAULT '\xdead');";
    let [first, reworded] = [sql.to_owned(), format!("{sql} -- the same table")].map(|sql| Folder::new(&sql, BTreeSet::new()));
    declared.reconcile(first.spec(&declared)).await?;
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql("CREATE SEQUENCE counted; DROP SEQUENCE counted; INSERT INTO event DEFAULT VALUES").execute(&pool).await?;
    assert_eq!(declared.plan(first.spec(&declared)).await?, ServerPlan::default(), "a plan after new rows");
    let plan = declared.plan(reworded.spec(&declared)).await?;
    let compared = plan.databases.into_values().flatten().find_map(|change| if let DatabaseChange::ApplySchema(DeclaredSchema { compared, .. }) = change { compared } else { None });
    let differences = compared.ok_or("the reworded folder was not compared")??.changes;
    assert!(differences.is_empty(), "{differences}");
    sqlx::raw_sql("ALTER TABLE event ADD COLUMN note text").execute(&pool).await?;
    assert_eq!(named(declared.plan(first.spec(&declared)).await)?, [(HazardKind::DropColumn, "public.event.note".to_owned())].into(), "a column added by hand");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_folder_of_two_thousand_tables_is_applied_and_compared() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let tables = (0..2_000).map(|index| format!("CREATE TABLE stock_{index} (id bigint PRIMARY KEY, name text NOT NULL, note text DEFAULT 'none');")).collect::<Vec<_>>().concat();
    let [first, second] = [tables.clone(), format!("{tables} ALTER TABLE stock_7 ADD COLUMN size int;")].map(|sql| Folder::new(&sql, BTreeSet::new()));
    declared.reconcile(declared.spec()).await?;
    let changes = |plan: &ServerPlan| {
        let compared = plan.databases.values().flatten().find_map(|change| if let DatabaseChange::ApplySchema(DeclaredSchema { compared, .. }) = change { compared.clone() } else { None });
        Ok::<_, Box<dyn Error>>(compared.ok_or("the folder was not compared")??.changes)
    };
    let first_plan = declared.plan(first.spec(&declared)).await?;
    let largest = changes(&first_plan)?.steps.iter().map(|step| step.statements().len()).max();
    assert_eq!(largest, Some(64), "statements of the largest transaction");
    declared.apply(&first_plan).await?;
    let statements = changes(&declared.plan(second.spec(&declared)).await?)?.statements().cloned().collect::<Vec<_>>();
    assert!(matches!(statements.as_slice(), [statement] if statement.contains("stock_7") && statement.contains("size")), "{statements:?}");
    Ok(declared.dropped().await?)
}

// --- [APPS]

#[tokio::test]
async fn two_apps_read_one_database_with_a_login_each_and_one_leaves_the_other_alone() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(declared.spec()).await?;
    let pool = shared.connected(&declared.name);
    sqlx::raw_sql(AssertSqlSafe(format!("SET ROLE {}; CREATE TABLE entry (n bigint); INSERT INTO entry VALUES (1201)", declared.roles.writer))).execute(&pool).await?;

    let apps @ [_, blog] = &["shop", "blog"].map(|app| RoleNames::derived(&format!("{}_{app}", declared.name)));
    let logins = || apps.iter().flat_map(RoleNames::runtime);
    let credentials = logins().map(|role| (role.to_owned(), &password)).collect::<BTreeMap<_, _>>();
    let reading = apps.each_ref().map(|roles| DatabaseSpec { acquisition: Acquisition::Read, roles, ..declared.spec() });
    let (both, (first, _)) = (reading.as_slice(), reading.split_at(1));
    let spec = |databases| ServerSpec { databases, logins: &[], recorded: &[], .. };
    let changes = async || {
        let (observed, unread) = declared.server.observe(&spec(both), &credentials).await?;
        Ok::<_, PostgresError>(declared.server.plan(&spec(both), &observed, unread).await.0)
    };
    declared.server.reconcile(&spec(first), &credentials).await?;
    let granting = changes().await?.databases.into_values().flatten().filter_map(|change| if let DatabaseChange::GrantAccess { roles } = change { Some(roles) } else { None }).collect::<Vec<_>>();
    assert_eq!(granting.iter().collect::<Vec<_>>(), [blog], "the second app alone lacks access");

    declared.server.reconcile(&spec(both), &credentials).await?;
    for login in logins() {
        let mut reader = shared.login(&declared.name).username(login).connect().await?;
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT n FROM entry").fetch_one(&mut reader).await?, 1201, "read as {login}");
    }
    assert_eq!(changes().await?, ServerPlan::default(), "a second plan");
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
async fn a_statement_that_blocks_nobody_outlasts_a_writer_whatever_the_lock_timeout() -> Result<(), Box<dyn Error>> {
    const FIRST: &str =
        "CREATE TABLE line (n bigint); CREATE TABLE trip (n bigint DEFAULT 7 CHECK (n >= 0)) PARTITION BY RANGE (n); CREATE TABLE trip_low PARTITION OF trip FOR VALUES FROM (0) TO (10);";
    let second = format!("{FIRST} CREATE INDEX line_n ON line (n); CREATE TABLE trip_high PARTITION OF trip FOR VALUES FROM (10) TO (20);");
    outlasts([FIRST, &second], "INSERT INTO line VALUES (17); INSERT INTO trip VALUES (7)", None).await
}

#[tokio::test]
async fn a_time_without_a_zone_means_what_the_time_zone_of_the_database_makes_of_it() -> Result<(), Box<dyn Error>> {
    let change = Change {
        first: "CREATE TABLE visit (at timestamptz DEFAULT '2026-01-02') PARTITION BY RANGE (at); CREATE TABLE visit_second PARTITION OF visit FOR VALUES FROM ('2026-01-02') TO ('2026-01-03');",
        edits: &[("DEFAULT '2026-01-02'", "DEFAULT '2026-01-02 12:00'")],
        losses: &[],
        impossible: &[],
        rows: "INSERT INTO visit DEFAULT VALUES",
        kept: ("SELECT string_agg((at AT TIME ZONE 'UTC')::text, ' ') FROM visit_second", "2026-01-01 20:30:00"),
    };
    Box::pin(settled(change, BTreeMap::from([("TimeZone".to_owned(), "Asia/Tehran".to_owned())]))).await
}

#[tokio::test]
async fn a_change_reads_every_value_in_the_formats_its_own_plan_gives_the_database() -> Result<(), Box<dyn Error>> {
    const HELD: &str = "SELECT concat_ws(' ', to_char(due AT TIME ZONE 'UTC', 'MM-DD HH24:MI'), to_char(at AT TIME ZONE 'UTC', 'MM-DD HH24:MI'), to_char(day, 'MM-DD'), (SELECT to_char(day, \
        'MM-DD') FROM dated)) FROM visit WHERE at IS NOT NULL";
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let mut declared = Declared::new(&shared, "tests", &password);
    let first = "CREATE TABLE visit (at timestamp, day text, due timestamptz DEFAULT '2026-01-02');";
    let second =
        format!("{} CREATE MATERIALIZED VIEW dated AS SELECT at::date AS day FROM visit WHERE at IS NOT NULL;", first.replace("at timestamp", "at timestamptz").replace("day text", "day date"));
    let [first, second] = [first, &second].map(|sql| Folder::new(sql, BTreeSet::from([HazardKind::AlterColumnType])));
    declared.reconcile(first.spec(&declared)).await?;
    let pool = shared.connected(&declared.name);
    declared.settings = [("TimeZone", "Asia/Tehran"), ("DateStyle", "SQL, DMY")].map(|(name, value)| (name.to_owned(), value.to_owned())).into();
    declared.reconcile(first.spec(&declared)).await?;
    assert_eq!(declared.plan(first.spec(&declared)).await?, ServerPlan::default(), "a plan of the same folder in its new time zone");
    sqlx::raw_sql("INSERT INTO visit VALUES ('2026-01-02', '03/02/2026')").execute(&pool).await?;
    declared.reconcile(second.spec(&declared)).await?;
    assert_eq!(sqlx::query_scalar::<_, String>(HELD).fetch_one(&pool).await?, "01-01 20:30 01-01 20:30 02-03 01-02", "the default, the converted columns and the materialized view");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_change_that_may_show_hidden_rows_names_what_it_opens_and_one_that_hides_more_names_nothing() -> Result<(), Box<dyn Error>> {
    const WHOLE: &str =
        "CREATE FUNCTION opening() RETURNS int RETURN 8; CREATE TABLE note (body text, hour int); ALTER TABLE note ENABLE ROW LEVEL SECURITY; ALTER TABLE note FORCE ROW LEVEL SECURITY;
        CREATE POLICY hours ON note AS RESTRICTIVE USING (hour > opening()); CREATE POLICY own ON note USING (body = current_user);
        CREATE VIEW page WITH (security_invoker) AS SELECT body FROM note; CREATE TABLE board (body text);";
    const EDITS: [(&str, &str, &[(HazardKind, &str)]); 15] = [
        ("ALTER TABLE note ENABLE ROW LEVEL SECURITY;", "", &[(HazardKind::ExposeRows, "public.note")]),
        ("ALTER TABLE note FORCE ROW LEVEL SECURITY;", "", &[(HazardKind::ExposeRows, "public.note")]),
        ("CREATE POLICY hours ON note AS RESTRICTIVE USING (hour > opening());", "", &[(HazardKind::ExposeRows, "public.note.hours")]),
        ("hour > opening()", "hour > 6", &[(HazardKind::ExposeRows, "public.note.hours")]),
        ("RETURN 8", "RETURN 6", &[(HazardKind::ExposeRows, "public.note.hours")]),
        ("AS RESTRICTIVE ", "", &[(HazardKind::ExposeRows, "public.note.hours")]),
        ("body = current_user", "true", &[(HazardKind::ExposeRows, "public.note.own")]),
        ("CREATE VIEW", "CREATE POLICY shared ON note USING (body = 'shared'); CREATE VIEW", &[(HazardKind::ExposeRows, "public.note.shared")]),
        ("CREATE VIEW", "CREATE POLICY adding ON note FOR INSERT WITH CHECK (true); CREATE VIEW", &[]),
        ("WITH (security_invoker) ", "", &[(HazardKind::ExposeRows, "public.page")]),
        ("CREATE POLICY own ON note USING (body = current_user);", "", &[]),
        ("own ON note USING", "own ON note AS RESTRICTIVE USING", &[]),
        ("board (body text);", "board (body text); ALTER TABLE board ENABLE ROW LEVEL SECURITY; CREATE POLICY own ON board USING (true);", &[]),
        ("hour int", "hour bigint", &[(HazardKind::AlterColumnType, "public.note.hour")]),
        (WHOLE, "", &[(HazardKind::DropTable, "public.board"), (HazardKind::DropTable, "public.note")]),
    ];
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(Folder::new(WHOLE, BTreeSet::new()).spec(&declared)).await?;
    let changes = EDITS.map(|(former, next, _)| Folder::new(&WHOLE.replace(former, next), BTreeSet::new()));
    let answers = stream::iter(&changes).map(async |folder| named(declared.plan(folder.spec(&declared)).await)).buffered(4).try_collect::<Vec<_>>().await?;
    for ((former, next, hazards), found) in EDITS.into_iter().zip(answers) {
        let expected = hazards.iter().map(|(kind, path)| (*kind, (*path).to_owned())).collect::<BTreeSet<_>>();
        assert_eq!(found, expected, "hazards of {next:?} in place of {former:?}");
    }
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_statement_with_an_effect_no_catalog_holds_is_refused_by_its_file_before_and_after_the_first_schema() -> Result<(), Box<dyn Error>> {
    const DECLARING: &str =
        "CREATE SEQUENCE ticket; CREATE TABLE note (body text); CREATE TABLE shape AS SELECT body FROM note WITH NO DATA; CREATE TEMP TABLE draft (n int); INSERT INTO draft VALUES (1);
        CREATE FUNCTION fill() RETURNS void BEGIN ATOMIC INSERT INTO note VALUES ('filled'); END;";
    const EFFECTS: [(&str, &str, &[(&str, Effect)]); 8] = [
        ("05.sql", "SELECT setval('ticket', 7);", &[("SELECT setval('public.ticket', 7)", Effect::Rows)]),
        ("10.sql", "/* a\ncomment */\nINSERT INTO note\nVALUES ('new');", &[("/* a comment */ INSERT INTO note VALUES ('new')", Effect::Rows)]),
        ("20.sql", "UPDATE note SET body = 'changed';\nDELETE FROM note; ALTER TABLE note DISABLE TRIGGER USER; TRUNCATE note", &[
            ("UPDATE note SET body = 'changed';", Effect::Rows),
            ("DELETE FROM note;", Effect::Rows),
            ("TRUNCATE note", Effect::Rows),
        ]),
        ("30.sql", "DO $$ BEGIN PERFORM fill(); PERFORM fill(); END $$;", &[("DO $$ BEGIN PERFORM fill(); PERFORM fill(); END $$;", Effect::Rows)]),
        ("40.sql", "CREATE TABLE copied AS SELECT 'row' AS body;", &[("CREATE TABLE copied AS SELECT 'row' AS body;", Effect::Rows)]),
        ("50.sql", "GRANT CONNECT ON DATABASE NAME TO PUBLIC;", &[("GRANT ON DATABASE NAME", Effect::Privileges)]),
        ("60.sql", "ALTER DATABASE NAME SET timezone = 'Asia/Tehran';", &[("ALTER DATABASE NAME SET", Effect::Settings)]),
        ("it's.sql", "GRANT SELECT ON note TO PUBLIC; REVOKE ALL ON FUNCTION fill() FROM PUBLIC; ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO PUBLIC;", &[
            ("GRANT SELECT ON note TO PUBLIC;", Effect::Privileges),
            ("REVOKE ALL ON FUNCTION fill() FROM PUBLIC;", Effect::Privileges),
            ("ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO PUBLIC;", Effect::Privileges),
        ]),
    ];
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let files = |stated: &[(&str, &str)]| stated.iter().map(|(path, sql)| (PathBuf::from(path), sql.replace("NAME", &declared.name).into_bytes())).collect();
    let stated = core::iter::once(("00.sql", DECLARING)).chain(EFFECTS.map(|(path, sql, _)| (path, sql))).collect::<Vec<_>>();
    let [whole, plain] = [files(&stated), files(&[("00.sql", DECLARING)])].map(|files| Folder { files, ..Folder::new("", BTreeSet::new()) });
    let refusal = |path: &str, statement: &str, effect| DatabaseRefusal {
        database: declared.name.clone(),
        reason: Refusal::SchemaStatement { path: path.into(), statement: statement.trim_end_matches(';').replace("NAME", &declared.name), effect },
    };
    let expected = EFFECTS.iter().flat_map(|(path, _, effects)| effects.iter().map(|(statement, effect)| refusal(path, statement, *effect))).collect::<Vec<_>>();
    let refused = async || match declared.reconcile(whole.spec(&declared)).await {
        Err(PostgresError::Independent(failures)) => Ok(failures.into_iter().filter_map(|failure| if let PostgresError::Database(named) = failure { Some(named) } else { None }).collect::<Vec<_>>()),
        other => Err(format!("{other:?} for a folder that writes")),
    };
    assert_eq!(refused().await?, expected, "statements of the first schema");
    declared.reconcile(plain.spec(&declared)).await?;
    assert_eq!(declared.plan(plain.spec(&declared)).await?, ServerPlan::default(), "a plan of the statements a catalog holds");
    let before = described(&shared, &declared.name, SCHEMAS).await?;
    assert_eq!(refused().await?, expected, "statements of a later schema");
    assert_eq!(described(&shared, &declared.name, SCHEMAS).await?, before, "the schema after the refusal");
    Ok(declared.dropped().await?)
}
