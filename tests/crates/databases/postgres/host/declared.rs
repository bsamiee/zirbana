use core::error::Error;
use core::{mem, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::nonpoison::Mutex;

use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, ConnectOptions, PgPool};
use zirbana_docker::DockerError;
use zirbana_postgres::databases::{Acquisition, Applied, DatabaseRefusal, Effect, Refusal};
use zirbana_postgres::docker::Evaluation;
use zirbana_postgres::extensions::ExtensionChange;
use zirbana_postgres::hazards::{Hazard, HazardKind};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::schema::catalog::Work;
use zirbana_postgres::schema::changes::{self, Blocks, Conflict};
use zirbana_postgres::schema::execution::{Approved, Limits, Progress};
use zirbana_postgres::schema::{Declaration, Desired};
use zirbana_postgres::{DatabaseSpec, Demand, PostgresError, Server, ServerPlan, ServerSpec};
use zirbana_postgres_tests::{PASSWORD, SharedServer, cut_at_each_statement, unique};
use zirbana_terminal::process::CommandError;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Clone)]
pub(super) struct Declared<'held> {
    pub(super) server: Server<'held>,
    pub(super) evaluation: Evaluation<'held>,
    pub(super) name: String,
    pub(super) roles: RoleNames,
    pub(super) extensions: BTreeMap<String, Option<String>>,
    pub(super) settings: BTreeMap<String, String>,
    pub(super) credentials: BTreeMap<String, &'held SecretString>,
}

impl<'held> Declared<'held> {
    pub(super) fn new(shared: &'held SharedServer, owner: &'held str, password: &'held SecretString) -> Self {
        let name = unique("declared").replace('-', "_");
        let roles = RoleNames::derived(&name);
        let credentials = roles.iter().map(|role| (role.to_owned(), password)).collect();
        Self { server: *shared.server(owner, password), evaluation: shared.evaluation(), name, roles, extensions: BTreeMap::new(), settings: BTreeMap::new(), credentials }
    }

    pub(super) fn spec(&self) -> DatabaseSpec<'_> {
        DatabaseSpec { name: &self.name, roles: &self.roles, extensions: &self.extensions, settings: &self.settings, schema: None, demand: Demand::default(), .. }
    }

    pub(super) fn declaring<'spec>(&'spec self, declaration: Declaration<'spec>) -> DatabaseSpec<'spec> {
        DatabaseSpec { schema: Some(Desired::Declared { declaration, evaluation: self.evaluation }), ..self.spec() }
    }

    pub(super) const fn server_spec<'spec>(&'spec self, databases: &'spec [DatabaseSpec<'spec>]) -> ServerSpec<'spec> { ServerSpec { databases, credentials: &self.credentials, .. } }

    pub(super) async fn reconcile(&self, database: DatabaseSpec<'_>) -> Result<(), PostgresError> { settle(&self.server, &self.server_spec(&[database])).await }

    pub(super) async fn left(&self, database: DatabaseSpec<'_>) -> Result<Option<String>, PostgresError> { left(&self.server, &self.server_spec(&[database])).await }

    pub(super) async fn proposed(&self, database: DatabaseSpec<'_>) -> Result<Option<Approved>, PostgresError> {
        let databases = [database];
        let spec = self.server_spec(&databases);
        Ok(changes(&self.server, &spec).await?.databases.into_values().find_map(|database| database.schema))
    }

    pub(super) async fn apply(&self, plan: &ServerPlan<'_>) -> Result<(), PostgresError> { self.apply_reporting(plan, |_| ()).await }

    pub(super) async fn apply_reporting(&self, plan: &ServerPlan<'_>, report: impl Fn(Progress<'_>) + Sync) -> Result<(), PostgresError> {
        let failed = Mutex::new(Vec::new());
        let settled = async |_: &str, result: Result<(), PostgresError>| failed.lock().extend(result.err());
        let Applied { poolers, failures } = self.server.apply(plan, async |_| Ok(()), |_, progress| report(progress), settled).await;
        failed.into_inner().into_iter().chain(failures.into_values()).next().map_or(Ok(()), Err)?;
        self.server.follow(poolers).await
    }

    pub(super) async fn dropped(&self) -> Result<(), PostgresError> { self.server.drop_databases(&ServerSpec { recorded: &[(self.name.clone(), self.roles.clone())], .. }).await }
}

pub(super) async fn settle(server: &Server<'_>, spec: &ServerSpec<'_>) -> Result<(), PostgresError> { server.follow(server.reconcile(spec).await?).await }

pub(super) async fn changes<'spec>(server: &Server<'_>, spec: &'spec ServerSpec<'spec>) -> Result<ServerPlan<'spec>, PostgresError> {
    let mut plan = server.plan(spec, server.observe(spec).await?).await;
    plan.databases.retain(|_, database| !database.is_empty());
    mem::take(&mut plan.refused).into_values().next().map_or(Ok(plan), Err)
}

pub(super) async fn left(server: &Server<'_>, spec: &ServerSpec<'_>) -> Result<Option<String>, PostgresError> {
    let plan = changes(server, spec).await?;
    Ok((!plan.is_empty()).then(|| format!("{:?}, {:?}, {:?}, {:?}", plan.roles, plan.databases, plan.logins, plan.retired_logins)))
}

pub(super) struct Folder {
    pub(super) files: BTreeMap<PathBuf, Vec<u8>>,
    pub(super) allowed: BTreeSet<Hazard>,
    pub(super) limits: Limits,
}

impl Folder {
    pub(super) fn new(sql: &str, allowed: BTreeSet<Hazard>) -> Self {
        let files = sql.split_inclusive(";\n").enumerate().map(|(index, text)| (PathBuf::from(format!("{index:02}.sql")), format!("{} -- without a line end", text.trim_end()).into_bytes()));
        Self { files: files.collect(), allowed, limits: Limits { lock_timeout: Duration::from_secs(30), .. } }
    }

    pub(super) const fn declaration(&self) -> Declaration<'_> { Declaration { files: &self.files, allowed_hazards: &self.allowed, limits: self.limits, .. } }

    pub(super) fn spec<'held>(&'held self, declared: &'held Declared<'_>) -> DatabaseSpec<'held> { declared.declaring(self.declaration()) }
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
CREATE AGGREGATE shop.distance(int) (
    SFUNC = int4pl, STYPE = int, FINALFUNC = int4abs, INITCOND = '1201', MSFUNC = int4pl, MINVFUNC = int4mi, MSTYPE = int, MFINALFUNC = int4abs, MINITCOND = '1201'
);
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

async fn numbers(pool: &PgPool, statement: &'static str) -> Result<Vec<i64>, sqlx::Error> { sqlx::query_scalar(statement).fetch_all(pool).await }

fn hazards(named: &[(HazardKind, &str)]) -> BTreeSet<Hazard> { named.iter().map(|&(kind, path)| Hazard { kind, path: path.to_owned() }).collect() }

pub(super) fn unapproved<T>(answer: Result<T, PostgresError>) -> Result<BTreeSet<Hazard>, PostgresError> {
    match answer {
        Ok(_) => Ok(BTreeSet::new()),
        Err(PostgresError::Hazards { hazards, .. }) => Ok(hazards.into_iter().collect()),
        Err(other) => Err(other),
    }
}

async fn settled(change: Change, settings: BTreeMap<String, String>) -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [declared, alone] = [(); 2].map(|()| Declared { settings: settings.clone(), ..Declared::new(&shared, "tests", &password) });
    let losses = hazards(change.losses);
    let folder = |held: &Declared<'_>, edits: &[(&str, &str)], allowed| {
        let first = change.first.replace("WRITER", &held.roles.writer);
        Folder::new(&edits.iter().fold(first, |sql, (former, next)| sql.replace(former, next)), allowed)
    };
    declared.reconcile(folder(&declared, &[], BTreeSet::new()).spec(&declared)).await?;
    let pool = shared.connect(&declared.name);
    sqlx::raw_sql(change.rows).execute(&pool).await?;
    let before = shared.definition(&declared.name, SCHEMAS).await?;
    let withheld = BTreeSet::from([losses.clone(), losses.first().cloned().into_iter().collect()]);
    for denied in withheld.into_iter().filter(|denied| !denied.is_empty()) {
        let refused = declared.reconcile(folder(&declared, change.edits, &losses - &denied).spec(&declared)).await;
        assert_eq!(unapproved(refused)?, denied, "losses named without their approval");
        assert_eq!(shared.definition(&declared.name, SCHEMAS).await?, before, "the schema after the refusal");
    }
    for (edit, reason) in change.impossible {
        let refused = declared.reconcile(folder(&declared, &[*edit], losses.clone()).spec(&declared)).await;
        let stated = match &refused {
            Err(PostgresError::Docker(deref!(DockerError::Exited { source: CommandError { diagnostic, .. }, .. }))) => diagnostic.as_str(),
            _ => "",
        };
        assert!(stated.contains(reason), "{refused:?} for {edit:?}, where {reason} is at fault");
        assert_eq!(shared.definition(&declared.name, SCHEMAS).await?, before, "the schema after {edit:?} was refused");
    }
    let stands = async |state: &str| {
        let (query, kept) = change.kept;
        assert_eq!(sqlx::query_scalar::<_, String>(query).fetch_one(&pool).await?, kept, "rows after {state}");
        Ok::<_, Box<dyn Error>>(())
    };
    let second = folder(&declared, change.edits, losses.clone());
    let databases = [second.spec(&declared)];
    let spec = declared.server_spec(&databases);
    let plan = changes(&declared.server, &spec).await?;
    cut_at_each_statement(&pool, async || declared.apply(&plan).await, &stands).await?;
    stands("the whole change").await?;
    assert_eq!(declared.left(second.spec(&declared)).await?, None, "a second plan");
    alone.reconcile(folder(&alone, change.edits, BTreeSet::new()).spec(&alone)).await?;
    let (held, wanted) = (shared.definition(&declared.name, SCHEMAS).await?, shared.definition(&alone.name, SCHEMAS).await?);
    assert_eq!(held, wanted, "what pg_dump reads after the change or of the second folder alone");
    declared.dropped().await?;
    Ok(alone.dropped().await?)
}

const ORDERS: &str = "
CREATE TABLE orders (id bigint PRIMARY KEY, total int, code text);
CREATE VIEW recent AS SELECT id FROM orders;
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
";

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_comparison_states_what_each_change_blocks_and_how_long() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let held = Declared::new(&shared, "tests", &password);
    let compared = async |sql: &str| held.proposed(Folder::new(sql, hazards(&[(HazardKind::AlterColumnType, "public.orders.total")])).spec(&held)).await;
    let effects = |proposal: &Approved| proposal.extents().map(|extent| extent.effect.clone()).collect::<Vec<_>>();
    held.reconcile(Folder::new(ORDERS, BTreeSet::new()).spec(&held)).await?;
    assert_eq!(compared(ORDERS).await?, None, "an applied folder changes nothing");
    let orders = |blocks, work| changes::Effect { relation: "public.orders".to_owned(), blocks, work };
    let edits = [
        ("ALTER TABLE orders ADD COLUMN note text;", vec![orders(Blocks::ReadsAndWrites, Work::Definition)]),
        ("ALTER TABLE orders ADD COLUMN drawn float DEFAULT random();", vec![orders(Blocks::ReadsAndWrites, Work::Rewrite)]),
        ("ALTER TABLE orders ADD CONSTRAINT single EXCLUDE USING btree (code WITH =);", vec![orders(Blocks::ReadsAndWrites, Work::Build)]),
        ("ALTER TABLE orders ADD CONSTRAINT positive CHECK (total > 0);", vec![orders(Blocks::ReadsAndWrites, Work::Definition), orders(Blocks::Nothing, Work::Scan)]),
        ("CREATE INDEX by_code ON orders (code);", vec![orders(Blocks::Nothing, Work::Build)]),
        ("CREATE TRIGGER touched BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION touch();", vec![orders(Blocks::Writes, Work::Definition)]),
        ("CREATE TABLE line (id bigint REFERENCES orders);", vec![orders(Blocks::Writes, Work::Definition)]),
        ("CREATE FUNCTION twice(int) RETURNS int LANGUAGE sql RETURN $1 * 2;", Vec::new()),
        ("CREATE MATERIALIZED VIEW daily AS SELECT id FROM orders;", vec![changes::Effect { relation: "public.daily".to_owned(), blocks: Blocks::Nothing, work: Work::Build }]),
    ];
    let answers = stream::iter(&edits).map(async |(edit, _)| compared(&format!("{ORDERS}{edit}")).await).buffered(4).try_collect::<Vec<_>>().await?;
    for ((edit, expected), found) in edits.into_iter().zip(answers) {
        let found = found.ok_or("the edit changes the schema")?;
        assert_eq!(effects(&found), expected, "{edit} as {}", found.steps.changes);
    }
    let widened = compared(&ORDERS.replace("total int", "total bigint")).await?.ok_or("the edit changes the schema")?;
    assert_eq!(effects(&widened), [orders(Blocks::ReadsAndWrites, Work::Rewrite)], "a wider column as {}", widened.steps.changes);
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
    impossible: &[(("extra text", "extra missing_type"), "missing_type")],
    rows: "INSERT INTO note VALUES ('kept', 'lost', 7); INSERT INTO draft VALUES ('lost'); SELECT setval('batch', 5)",
    kept: ("SELECT string_agg(concat_ws(' ', body, size), ',') FROM note", "kept 7"),
})]
#[tokio::test]
async fn a_change_cut_at_each_statement_names_its_losses_keeps_its_rows_and_ends_as_the_second_folder_alone(#[case] change: Change) -> Result<(), Box<dyn Error>> {
    Box::pin(settled(change, BTreeMap::new())).await
}

#[tokio::test]
async fn tables_an_extension_manages_outlive_every_change_and_their_namesakes_leave_by_name() -> Result<(), Box<dyn Error>> {
    const DROPPED: &[(HazardKind, &str)] =
        &[(HazardKind::DropTable, r#"public."q_upload receipts""#), (HazardKind::DropTable, "public.template_public_trips"), (HazardKind::DropTable, "public.trips_p10")];
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared { extensions: ["pg_partman", "pgmq"].map(|name| (name.to_owned(), None)).into(), ..Declared::new(&shared, "tests", &password) };
    let parent = r#"CREATE TABLE "Trips" (n bigint NOT NULL) PARTITION BY RANGE (n);"#;
    let zoned = format!(r#"{parent} ALTER TABLE "Trips" ADD COLUMN zone int NOT NULL DEFAULT 3;"#);
    let own = "CREATE TABLE trips (n bigint NOT NULL) PARTITION BY RANGE (n); CREATE TABLE trips_rest PARTITION OF trips DEFAULT;";
    let leaving = r#"CREATE TABLE trips_p10 PARTITION OF trips FOR VALUES FROM (10) TO (20); CREATE TABLE "q_upload receipts" (id bigint); CREATE TABLE template_public_trips (n bigint);"#;
    let [all, unapproved_folder] = [format!("{parent}{own}{leaving}"), format!("{zoned}{own}")].map(|sql| Folder::new(&sql, BTreeSet::new()));
    let [approved, orphaned] = [format!("{zoned}{own}"), String::new()].map(|sql| Folder::new(&sql, hazards(DROPPED)));
    let last = Folder::new(&zoned, hazards(&["public.trips", "public.trips_rest"].map(|table| (HazardKind::DropTable, table))));
    declared.reconcile(all.spec(&declared)).await?;
    let pool = shared.connect(&declared.name);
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

    assert_eq!(unapproved(declared.reconcile(unapproved_folder.spec(&declared)).await)?, hazards(DROPPED), "tables that need approval");
    assert_eq!(numbers(&pool, "SELECT n FROM trips ORDER BY n").await?, [13, 700], "rows of the app before the approval");
    declared.reconcile(approved.spec(&declared)).await?;
    assert_eq!((managed().await?, numbers(&pool, "SELECT n FROM trips ORDER BY n").await?), (before.clone(), vec![700]), "managed tables and rows of the app after the approval");
    let refused = declared.reconcile(orphaned.spec(&declared)).await;
    assert!(
        matches!(&refused, Err(PostgresError::Conflict { conflict: deref!(Conflict::Dependent { object, .. }), .. }) if object.path == r#"public."Trips""#),
        "{refused:?} for the parent of managed partitions"
    );
    declared.reconcile(last.spec(&declared)).await?;
    assert_eq!(managed().await?, before, "the managed tables, their identity and their bounds");
    let kept = r#"SELECT n * 10 + zone FROM "Trips" UNION ALL SELECT count(*) FROM pgmq."q_upload receipts" UNION ALL SELECT count(*) FROM pgmq."a_upload receipts"
        UNION ALL SELECT count(to_regclass('trips')) ORDER BY 1"#;
    assert_eq!(numbers(&pool, kept).await?, [0, 1, 1, 133, 7_003], "the table of the app, both messages and the managed rows with their new column");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn an_index_from_before_an_update_of_its_extension_is_listed_until_it_is_rebuilt() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let pinned = Declared { extensions: [("pg_trgm".to_owned(), Some("1.5".to_owned()))].into(), ..Declared::new(&shared, "tests", &password) };
    let declared = Declared { extensions: [("pg_trgm".to_owned(), None)].into(), ..pinned.clone() };
    let folder = Folder::new("CREATE TABLE note (id int PRIMARY KEY, body text); CREATE INDEX by_words ON note USING gin (body gin_trgm_ops);", BTreeSet::new());
    pinned.reconcile(folder.spec(&pinned)).await?;
    let outdated = async |updates: &[ExtensionChange]| {
        let indexes = declared.server.outdated_indexes(&declared.name, updates).await?;
        Ok::<_, PostgresError>(indexes.into_iter().map(|index| (index.name, index.extensions)).collect::<Vec<_>>())
    };
    let by_words = [("by_words".to_owned(), vec!["pg_trgm".to_owned()])];
    let update = ExtensionChange { name: "pg_trgm".to_owned(), installed: Some("1.5".to_owned()), version: "1.6".to_owned(), is_dependency: false };
    assert_eq!((outdated(&[]).await?, outdated(&[update]).await?), (vec![], by_words.to_vec()), "indexes made after their extension, now and after its update");
    declared.reconcile(folder.spec(&declared)).await?;
    assert_eq!(outdated(&[]).await?, by_words, "the index once its extension was updated");
    sqlx::raw_sql("ALTER INDEX by_words SET (fastupdate = off)").execute(&shared.connect(&declared.name)).await?;
    assert_eq!(outdated(&[]).await?, by_words, "the index after a change that rebuilds nothing");
    declared.server.rebuild_indexes(&declared.name, &["by_words".to_owned()]).await?;
    assert_eq!(outdated(&[]).await?, [], "the index after its rebuild");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn an_unchanged_folder_compares_nothing_until_somebody_changes_the_database_by_hand() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let formats = [("TimeZone", "Asia/Tehran"), ("DateStyle", "SQL, DMY"), ("IntervalStyle", "iso_8601"), ("bytea_output", "escape")];
    let declared = Declared { settings: formats.map(|(name, value)| (name.to_owned(), value.to_owned())).into(), ..Declared::new(&shared, "tests", &password) };
    let sql = r"CREATE TABLE event (at timestamptz DEFAULT '2026-02-03 00:00+00', day date DEFAULT '2026-02-03', span interval DEFAULT '1 day 2 hours', raw bytea DEFAULT '\xdead');";
    let [first, reworded] = [sql.to_owned(), format!("{sql} -- the same table")].map(|sql| Folder::new(&sql, BTreeSet::new()));
    declared.reconcile(first.spec(&declared)).await?;
    let pool = shared.connect(&declared.name);
    sqlx::raw_sql("CREATE SEQUENCE counted; DROP SEQUENCE counted; INSERT INTO event DEFAULT VALUES").execute(&pool).await?;
    assert_eq!(declared.left(first.spec(&declared)).await?, None, "a plan after new rows");
    let proposal = declared.proposed(reworded.spec(&declared)).await?.ok_or("the reworded folder was not compared")?;
    assert!(proposal.steps.is_empty(), "{}", proposal.steps.changes);
    sqlx::raw_sql("ALTER TABLE event ADD COLUMN note text").execute(&pool).await?;
    assert_eq!(unapproved(declared.left(first.spec(&declared)).await)?, hazards(&[(HazardKind::DropColumn, "public.event.note")]), "a column added by hand");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_partitioned_table_is_repacked_in_each_partition_by_the_order_of_its_index() -> Result<(), Box<dyn Error>> {
    const SALES: &str = "
        CREATE TABLE sale (id int, sold date, PRIMARY KEY (id, sold)) PARTITION BY RANGE (sold);
        CREATE TABLE sale_25 PARTITION OF sale FOR VALUES FROM ('2025-01-01') TO ('2026-01-01');
        CREATE TABLE sale_26 PARTITION OF sale FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
        CREATE INDEX sale_by_day ON sale (sold);
        INSERT INTO sale SELECT n, date '2025-12-31' - n FROM generate_series(1, 300) n;
        INSERT INTO sale VALUES (1, '2026-05-01');";
    const FILES: &str = "SELECT pg_relation_filenode(relid)::bigint FROM pg_partition_tree('sale') WHERE isleaf";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(declared.spec()).await?;
    let pool = shared.connect(&declared.name);
    sqlx::raw_sql(SALES).execute(&pool).await?;
    let before = numbers(&pool, FILES).await?;
    declared.server.repack(&declared.name, "sale", Some("sale_by_day"), Duration::from_secs(30)).await?;
    let after = numbers(&pool, FILES).await?;
    assert_eq!((after.len(), after.iter().filter(|file| before.contains(file)).count()), (2, 0), "partitions, and those still in the file they had");
    assert_eq!(numbers(&pool, "SELECT id::bigint FROM sale_25 ORDER BY ctid LIMIT 1").await?, [300], "the row that lies first");
    Ok(declared.dropped().await?)
}

// --- [APPS]

#[tokio::test]
async fn two_apps_read_one_database_with_a_login_each_and_one_leaves_the_other_alone() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(declared.spec()).await?;
    let pool = shared.connect(&declared.name);
    sqlx::raw_sql(AssertSqlSafe(format!("SET ROLE {}; CREATE TABLE entry (n bigint); INSERT INTO entry VALUES (1201)", declared.roles.writer))).execute(&pool).await?;

    let apps @ [_, blog] = &["shop", "blog"].map(|app| RoleNames::derived(&format!("{}_{app}", declared.name)));
    let logins = || apps.iter().flat_map(RoleNames::runtime);
    let credentials = logins().map(|role| (role.to_owned(), &password)).collect::<BTreeMap<_, _>>();
    let reading = apps.each_ref().map(|roles| DatabaseSpec { acquisition: Acquisition::Read, roles, ..declared.spec() });
    let (both, (first, _)) = (reading.as_slice(), reading.split_at(1));
    let spec = |databases| ServerSpec { databases, credentials: &credentials, .. };
    settle(&declared.server, &spec(first)).await?;
    let wanted = spec(both);
    let plan = changes(&declared.server, &wanted).await?;
    assert_eq!(plan.databases.values().flat_map(|database| database.readers.iter().copied()).collect::<Vec<_>>(), [blog], "the second app alone lacks access");

    settle(&declared.server, &wanted).await?;
    for login in logins() {
        let mut reader = shared.login(&declared.name).username(login).connect().await?;
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT n FROM entry").fetch_one(&mut reader).await?, 1201, "read as {login}");
    }
    assert_eq!(left(&declared.server, &wanted).await?, None, "a second plan");
    declared.dropped().await?;
    Ok(shared.administer(format!("DROP ROLE {}", logins().collect::<Vec<_>>().join(", "))).await?)
}

#[tokio::test]
async fn the_copies_of_a_release_connect_beside_the_ones_they_replace() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(DatabaseSpec { demand: Demand { replicas: 3, surge: 3, ..Demand::default() }, ..declared.spec() }).await?;
    for login in declared.roles.runtime() {
        let options = shared.login(&declared.name).username(login);
        let sessions = stream::iter(0..6).map(async |_| options.connect().await).buffered(6).try_collect::<Vec<_>>().await?;
        assert_eq!(sessions.len(), 6, "sessions of {login}");
    }
    Ok(declared.dropped().await?)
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
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let mut declared = Declared::new(&shared, "tests", &password);
    let first = "CREATE TABLE visit (at timestamp, day text, due timestamptz DEFAULT '2026-01-02');";
    let second =
        format!("{} CREATE MATERIALIZED VIEW dated AS SELECT at::date AS day FROM visit WHERE at IS NOT NULL;", first.replace("at timestamp", "at timestamptz").replace("day text", "day date"));
    let [first, second] = [first, &second].map(|sql| Folder::new(sql, hazards(&[(HazardKind::AlterColumnType, "public.visit.at"), (HazardKind::AlterColumnType, "public.visit.day")])));
    declared.reconcile(first.spec(&declared)).await?;
    let pool = shared.connect(&declared.name);
    declared.settings = [("TimeZone", "Asia/Tehran"), ("DateStyle", "SQL, DMY")].map(|(name, value)| (name.to_owned(), value.to_owned())).into();
    declared.reconcile(first.spec(&declared)).await?;
    assert_eq!(declared.left(first.spec(&declared)).await?, None, "a plan of the same folder in its new time zone");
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
    const EDITS: [(&str, &str, &[(HazardKind, &str)]); 16] = [
        ("ALTER TABLE note ENABLE ROW LEVEL SECURITY;", "", &[(HazardKind::ExposeRows, "public.note")]),
        ("ALTER TABLE note FORCE ROW LEVEL SECURITY;", "", &[(HazardKind::ExposeRows, "public.note")]),
        ("CREATE POLICY hours ON note AS RESTRICTIVE USING (hour > opening());", "", &[(HazardKind::ExposeRows, "public.note.hours")]),
        ("hour > opening()", "hour > 6", &[(HazardKind::ExposeRows, "public.note.hours")]),
        ("RETURN 8", "RETURN 6", &[(HazardKind::ExposeRows, "public.note.hours")]),
        ("AS RESTRICTIVE ", "", &[(HazardKind::ExposeRows, "public.note.hours")]),
        ("body = current_user", "true", &[(HazardKind::ExposeRows, "public.note.own")]),
        ("own ON note USING", "own ON note TO WRITER USING", &[(HazardKind::ExposeRows, "public.note.own")]),
        ("CREATE VIEW", "CREATE POLICY shared ON note USING (body = 'shared'); CREATE VIEW", &[(HazardKind::ExposeRows, "public.note.shared")]),
        ("CREATE VIEW", "CREATE POLICY adding ON note FOR INSERT WITH CHECK (true); CREATE VIEW", &[]),
        ("WITH (security_invoker) ", "", &[(HazardKind::ExposeRows, "public.page")]),
        ("CREATE POLICY own ON note USING (body = current_user);", "", &[]),
        ("own ON note USING", "own ON note AS RESTRICTIVE USING", &[]),
        ("board (body text);", "board (body text); ALTER TABLE board ENABLE ROW LEVEL SECURITY; CREATE POLICY own ON board USING (true);", &[]),
        ("hour int", "hour bigint", &[(HazardKind::AlterColumnType, "public.note.hour")]),
        (WHOLE, "", &[(HazardKind::DropTable, "public.board"), (HazardKind::DropTable, "public.note")]),
    ];
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(Folder::new(WHOLE, BTreeSet::new()).spec(&declared)).await?;
    let changes = EDITS.map(|(former, next, _)| Folder::new(&WHOLE.replace(former, next).replace("WRITER", &declared.roles.writer), BTreeSet::new()));
    let answers = stream::iter(&changes).map(async |folder| unapproved(declared.left(folder.spec(&declared)).await)).buffered(4).try_collect::<Vec<_>>().await?;
    for ((former, next, exposed), found) in EDITS.into_iter().zip(answers) {
        assert_eq!(found, hazards(exposed), "hazards of {next:?} in place of {former:?}");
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
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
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
    assert_eq!(declared.left(plain.spec(&declared)).await?, None, "a plan of the statements a catalog holds");
    let before = shared.definition(&declared.name, SCHEMAS).await?;
    assert_eq!(refused().await?, expected, "statements of a later schema");
    assert_eq!(shared.definition(&declared.name, SCHEMAS).await?, before, "the schema after the refusal");
    Ok(declared.dropped().await?)
}
