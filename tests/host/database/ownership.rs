use core::assert_matches;
use core::error::Error;
use std::collections::{BTreeSet, HashSet};

use serde_json::json;
use sqlx::postgres::types::Oid;
use sqlx::{Connection, FromRow, PgConnection};
use zirbana::errors::Subject;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_deployment::DeploymentError;
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::changes::HazardKind;

use super::server::login;
use crate::support::services::{LocalServices, deployment_failure, endpoints, shared};

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "transit_db";

const OWNER: &str = "app:transit/database:db";

const BASE: &str = r#"
CREATE SCHEMA "Fleet";
CREATE SCHEMA fleet;
CREATE TABLE "Stop ""Log""" (n bigint NOT NULL, rider text NOT NULL) PARTITION BY RANGE (n);
"#;

const MANAGED: &str = r#"CREATE TABLE "Fleet"."Trips" (n bigint NOT NULL, rider text NOT NULL) PARTITION BY RANGE (n);"#;

const APP: &str = "
CREATE TABLE fleet.trips (n bigint NOT NULL, rider text NOT NULL) PARTITION BY RANGE (n);
CREATE TABLE fleet.trips_default PARTITION OF fleet.trips DEFAULT;
";

const PARTITION: &str = "CREATE TABLE fleet.trips_p10 PARTITION OF fleet.trips FOR VALUES FROM (10) TO (20);";

const NAMESAKES: &str = r#"CREATE TABLE template_fleet_trips (n bigint); CREATE TABLE "q_upload receipts" (id bigint);"#;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Hash, FromRow)]
struct Table {
    name: String,
    oid: Oid,
    parent: Option<Oid>,
    bound: Option<String>,
}

struct Snapshot {
    tables: HashSet<Table>,
    rows: Vec<(String, i64, String)>,
}

impl Snapshot {
    async fn read(admin: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let tables = sqlx::query_as(
            "SELECT format('%I.%I', n.nspname, c.relname) AS name, c.oid, i.inhparent AS parent, pg_get_expr(c.relpartbound, c.oid) AS bound
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace LEFT JOIN pg_inherits i ON i.inhrelid = c.oid
             WHERE c.relkind IN ('r', 'p') AND n.nspname <> 'information_schema' AND NOT starts_with(n.nspname, 'pg_')",
        );
        let rows = sqlx::query_as(
            r#"SELECT tableoid::regclass::text, n, rider FROM "Fleet"."Trips"
               UNION ALL SELECT tableoid::regclass::text, n, rider FROM "Stop ""Log"""
               UNION ALL SELECT tableoid::regclass::text, msg_id, message::text FROM pgmq."q_upload receipts"
               UNION ALL SELECT tableoid::regclass::text, msg_id, message::text FROM pgmq."a_upload receipts"
               ORDER BY n"#,
        );
        Ok(Self { tables: tables.fetch_all(&mut *admin).await?.into_iter().collect(), rows: rows.fetch_all(admin).await? })
    }

    #[track_caller]
    fn assert_withdrawn<const N: usize>(&self, after: &Self, withdrawn: [&str; N]) {
        let removed = self.tables.difference(&after.tables).map(|table| table.name.as_str()).collect::<BTreeSet<_>>();
        let added = after.tables.difference(&self.tables).collect::<HashSet<_>>();
        assert_eq!((removed, added), (BTreeSet::from(withdrawn), HashSet::new()), "only the withdrawn app tables can change identity or partition bounds");
        assert_eq!(after.rows, self.rows, "retained rows and messages must stay in their partitions");
    }
}

async fn declare(case: &LocalServices, tables: &[&str], allow: &[HazardKind]) -> Result<(), Box<dyn Error>> {
    fs_err::write(case.host.root.join("transit/sql/schema.sql"), core::iter::once(BASE).chain(tables.iter().copied()).collect::<String>())?;
    let resources = json!({"transit": {"db": {"postgres": {"extensions": ["pg_partman", "pgmq"], "structure": {"folder": "sql", "allow": allow}}}}});
    case.apply(resources, shared(ResourceKind::Postgres, &[])).await
}

async fn partitioned() -> Result<(LocalServices, PgConnection, Snapshot), Box<dyn Error>> {
    let case = LocalServices::new("host-ownership").await?;
    fs_err::create_dir_all(case.host.root.join("transit/sql"))?;
    declare(&case, &[MANAGED, APP, PARTITION, NAMESAKES], &[]).await?;
    let held = case.stored(ServiceKind::RelationalDatabase).await?;
    let address = endpoints(&held)?;
    let mut admin = login(address.server, "postgres", address.password, DATABASE).await?;
    sqlx::raw_sql(
        r#"GRANT SELECT, INSERT, UPDATE ON part_config, part_config_sub TO transit_db_owner;
           SET ROLE transit_db_owner;
           SELECT create_partition('Fleet.Trips', 'n', '10', p_premake := 2);
           RESET ROLE;
           REVOKE ALL ON part_config, part_config_sub FROM transit_db_owner;
           SELECT create_partition('public.Stop "Log"', 'n', '10', p_premake := 1);
           SELECT pgmq.create_partitioned('Upload Receipts', '10', '100');
           SELECT pgmq.send('Upload Receipts', '{"receipt":"pending"}');
           SELECT pgmq.archive('Upload Receipts', id) FROM pgmq.send('Upload Receipts', '{"receipt":"paid"}') AS id;
           INSERT INTO "Fleet"."Trips" VALUES (13, 'managed'), (700, 'managed default');
           INSERT INTO "Stop ""Log""" VALUES (4, 'quoted');
           INSERT INTO fleet.trips VALUES (13, 'app'), (700, 'app default');"#,
    )
    .execute(&mut admin)
    .await?;
    let before = Snapshot::read(&mut admin).await?;
    let placed = [
        (r#"pgmq."q_upload receipts_p0""#, 1, r#"{"receipt": "pending"}"#),
        (r#"pgmq."a_upload receipts_p0""#, 2, r#"{"receipt": "paid"}"#),
        (r#""Stop ""Log""_p0""#, 4, "quoted"),
        (r#""Fleet"."Trips_p10""#, 13, "managed"),
        (r#""Fleet"."Trips_default""#, 700, "managed default"),
    ];
    assert_eq!(
        before.rows,
        placed.map(|(partition, number, text)| (partition.to_owned(), number, text.to_owned())),
        "each extension must hold its rows in partitions before the app withdraws a table"
    );
    assert!(before.tables.iter().any(|table| table.name == r#"public."template_Fleet_Trips""#), "pg_partman must create the template that the app's table resembles: {:?}", before.tables);
    Ok((case, admin, before))
}

async fn app_rows(admin: &mut PgConnection) -> Result<Vec<(i64, String)>, sqlx::Error> { sqlx::query_as("SELECT n, rider FROM fleet.trips ORDER BY n").fetch_all(admin).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn approval_drops_only_the_app_tables_named_in_its_review() -> Result<(), Box<dyn Error>> {
    let (case, mut admin, before) = partitioned().await?;
    let zone = r#"ALTER TABLE "Fleet"."Trips" ADD COLUMN zone int NOT NULL DEFAULT 3;"#;
    let review = deployment_failure(declare(&case, &[MANAGED, zone, APP], &[]).await);
    let named = ["fleet.trips_p10", "public.q_upload receipts", "public.template_fleet_trips"].map(|path| (HazardKind::DropTable, path));
    assert_matches!(
        review,
        Some(DeploymentError::At { subject: Subject::Declared(owner), source: deref!(DeploymentError::Postgres(PostgresError::Hazards { database, hazards })) })
            if owner.to_string() == OWNER && database == DATABASE && hazards.iter().map(|hazard| (hazard.kind, hazard.path.as_str())).collect::<BTreeSet<_>>() == BTreeSet::from(named)
    );
    before.assert_withdrawn(&Snapshot::read(&mut admin).await?, []);
    assert_eq!(app_rows(&mut admin).await?, [(13, "app".to_owned()), (700, "app default".to_owned())]);
    declare(&case, &[MANAGED, zone, APP], &[HazardKind::DropTable]).await?;
    before.assert_withdrawn(&Snapshot::read(&mut admin).await?, ["fleet.trips_p10", r#"public."q_upload receipts""#, "public.template_fleet_trips"]);
    assert_eq!(app_rows(&mut admin).await?, [(700, "app default".to_owned())]);
    let zones = sqlx::query_as::<_, (i64, i32)>(r#"SELECT n, zone FROM "Fleet"."Trips" ORDER BY n"#).fetch_all(&mut admin).await?;
    assert_eq!(zones, [(13, 3), (700, 3)], "the declared column reaches both managed partitions");
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn withdrawing_both_parents_is_refused_until_the_managed_parent_returns() -> Result<(), Box<dyn Error>> {
    let (case, mut admin, before) = partitioned().await?;
    let refused = deployment_failure(declare(&case, &[NAMESAKES], &[HazardKind::DropTable]).await);
    assert_matches!(
        refused,
        Some(DeploymentError::At { subject: Subject::Declared(owner), source: deref!(DeploymentError::Postgres(PostgresError::Refused { subject, reason })) })
            if owner.to_string() == OWNER && subject == "database `transit_db`" && reason.contains("Fleet.Trips")
    );
    before.assert_withdrawn(&Snapshot::read(&mut admin).await?, []);
    assert_eq!(app_rows(&mut admin).await?, [(13, "app".to_owned()), (700, "app default".to_owned())]);
    declare(&case, &[MANAGED, NAMESAKES], &[HazardKind::DropTable]).await?;
    before.assert_withdrawn(&Snapshot::read(&mut admin).await?, ["fleet.trips", "fleet.trips_default", "fleet.trips_p10"]);
    admin.close().await?;
    Ok(())
}
