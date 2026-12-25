use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::future::join_all;
use sqlx::{AssertSqlSafe, PgPool};
use zirbana_jobs::postgres::schema::{Definition, QueueDefinition, Schema, StreamStorage};
use zirbana_jobs::{InitialPosition, JobsError, NewJob, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::installation::{SchemaChange, SchemaObjects, install, is_current, reconcile};

use super::queue::{installed, local};
use crate::support::shared::{self, Shared};

// --- [VALUES] --------------------------------------------------------------------------

const SEND: &str = "SELECT jobs.send('orders', to_json($1::text), $1)";

const FORMER: &str = "
DROP FUNCTION jobs.enqueue_scheduled;
CREATE FUNCTION jobs.enqueue_scheduled(name text, due timestamptz, first boolean) RETURNS timestamptz LANGUAGE sql AS 'SELECT due';
CREATE FUNCTION jobs.refund(int) RETURNS int LANGUAGE sql AS 'SELECT 0';
";

const CUTS: &str = "
CREATE FUNCTION cut() RETURNS event_trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT FROM pg_namespace WHERE nspname ~ '^jobs_[0-9]+$') THEN RETURN; END IF;
    PERFORM set_config('cuts.remaining', (current_setting('cuts.remaining')::int - 1)::text, false);
    IF current_setting('cuts.remaining') = '0' THEN RAISE EXCEPTION 'cut at %', tg_tag; END IF;
END $$;
CREATE EVENT TRIGGER cut_before ON ddl_command_start EXECUTE FUNCTION cut();
CREATE EVENT TRIGGER cut_after ON ddl_command_end EXECUTE FUNCTION cut();
";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn described(server: &Shared, pool: &PgPool) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let dump = server.dump(pool.connect_options().get_database().unwrap_or_default(), "jobs").await?;
    Ok(dump.lines().filter(|line| !line.starts_with("COMMENT ON SCHEMA")).map(|line| line.trim_end_matches(',').to_owned()).collect())
}

async fn number(pool: &PgPool, statement: &str) -> Result<i64, sqlx::Error> { sqlx::query_scalar(AssertSqlSafe(statement)).fetch_one(pool).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_upgrade_cut_at_any_statement_leaves_the_former_schema_serving_and_its_retry_equals_a_new_installation() -> Result<(), Box<dyn Error>> {
    let (server, current) = (shared::postgres().await?, Schema::default().definition());
    let former = Definition { routines: format!("{}{FORMER}", current.routines), ..current.clone() };
    let next = Definition {
        indexes: format!("{}ALTER TABLE jobs.job ADD COLUMN moved_at timestamptz; CREATE INDEX job_moved ON jobs.job (moved_at);", current.indexes),
        routines: format!("{}CREATE FUNCTION jobs.refund(int, int) RETURNS int LANGUAGE sql AS 'SELECT 0';", current.routines),
        ..current
    };
    let (pool, fresh) = (server.pool("upgrade").await?, server.pool("fresh").await?);
    let mut owner = pool.acquire().await?;
    assert_eq!(reconcile(&mut owner, &former.schema_objects()).await?, SchemaChange::Created, "the former schema");
    sqlx::query("SELECT jobs.define_queue('orders', false, '7 days', '{}')").execute(&pool).await?;
    sqlx::query(SEND).bind("held").execute(&pool).await?;
    let (id, delivery) = sqlx::query_as::<_, (String, String)>("SELECT id::text, delivery::text FROM jobs.lease('orders', 5, 1, '10 min', NULL)").fetch_one(&pool).await?;
    let mut open = pool.begin().await?;
    sqlx::query(SEND).bind("open").execute(&mut *open).await?;
    let refused = reconcile(&mut owner, &SchemaObjects { lock_timeout: Duration::from_nanos(1), ..next.schema_objects() }).await;
    assert_eq!(refused.as_ref().err().and_then(PostgresError::code), Some("55P03"), "{refused:?} behind an open send");
    open.commit().await?;
    sqlx::raw_sql(CUTS).execute(&pool).await?;
    for at in 1.. {
        sqlx::raw_sql(AssertSqlSafe(format!("SET cuts.remaining = {at}"))).execute(&mut *owner).await?;
        match reconcile(&mut owner, &next.schema_objects()).await {
            Ok(change) => {
                assert!(at > 10 && change == SchemaChange::Repaired, "{change:?} at statement {at}");
                break;
            }
            Err(cut) if cut.code() == Some("P0001") => {}
            Err(other) => return Err(other.into()),
        }
        assert_eq!(is_current(&mut owner, &former.schema_objects()).await?, Some(true), "the former schema after a cut at statement {at}");
        sqlx::query(SEND).bind("beside").execute(&pool).await?;
    }
    assert_eq!((reconcile(&mut owner, &next.schema_objects()).await?, install(&mut owner, &next.schema_objects()).await?), (SchemaChange::Unchanged, false), "repeating it, then starting up");
    let created = join_all([(); 3].map(async |()| install(&mut *fresh.acquire().await?, &next.schema_objects()).await)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(created.iter().filter(|is_created| **is_created).count(), 1, "{created:?} of three replicas that start on an empty database");
    let (upgraded, wanted) = (described(&server, &pool).await?, described(&server, &fresh).await?);
    assert_eq!(upgraded.symmetric_difference(&wanted).collect::<Vec<_>>(), [""; 0], "what pg_dump reads of the upgraded schema or of a new one alone");
    assert!(sqlx::query_scalar::<_, bool>("SELECT jobs.complete($1::uuid, $2::uuid)").bind(id).bind(delivery).fetch_one(&pool).await?, "the delivery from before the upgrade");
    let worker = Postgres::new(pool.clone(), Schema::default()).queue("orders".to_owned(), WorkerConfig::default());
    for expected in ["open", "beside"] {
        assert_eq!(work(&worker).await?.decode::<&str>()?, expected, "what was sent throughout the upgrade");
    }
    drop(owner);
    server.dropped(&fresh).await?;
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn startup_refuses_each_drift_and_reconciling_repairs_it_beside_what_the_application_keeps_there() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let pool = installed(&server, "drift", &[]).await?;
    let mut owner = pool.acquire().await?;
    sqlx::raw_sql("CREATE TABLE jobs.note (body text); CREATE AGGREGATE jobs.revenue(int) (SFUNC = int4pl, STYPE = int, INITCOND = '0')").execute(&mut *owner).await?;
    let declared = described(&server, &pool).await?;
    for drift in [
        "DROP INDEX jobs.job_ready",
        "DROP TABLE jobs.worker_version",
        "ALTER TABLE jobs.job ALTER COLUMN attempt SET DEFAULT 9",
        "ALTER TABLE jobs.job DROP CONSTRAINT job_attempt_check",
        "ALTER FUNCTION jobs.send SECURITY INVOKER",
        "GRANT EXECUTE ON FUNCTION jobs.maintain TO PUBLIC",
    ] {
        sqlx::raw_sql(drift).execute(&mut *owner).await?;
        assert_matches!(schema.install(&mut owner).await, Err(JobsError::Schema { source: deref!(PostgresError::SchemaChanged { .. }), .. }), "a start after {drift}");
        assert_eq!([schema.reconcile(&mut owner).await?, schema.reconcile(&mut owner).await?], [SchemaChange::Repaired, SchemaChange::Unchanged], "after {drift}");
        assert_eq!(described(&server, &pool).await?.symmetric_difference(&declared).collect::<Vec<_>>(), [""; 0], "what pg_dump reads differently after {drift} was repaired");
    }
    drop(owner);
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn an_installation_is_refused_before_it_touches_a_function_or_a_schema_of_the_application() -> Result<(), Box<dyn Error>> {
    let (server, current) = (shared::postgres().await?, Schema::default().definition());
    let (pool, billing) = (installed(&server, "foreign", &[]).await?, Schema::new("billing").ok_or("a schema name")?);
    let mut owner = pool.acquire().await?;
    let copied = "obj_description('jobs'::regnamespace, 'pg_namespace')";
    let renamed = format!("jsonb_set({copied}::jsonb, '{{schema}}', '\"billing\"')::text");
    for (record, identity) in [("NULL::text", "uuid"), (copied, "uuid"), (&renamed, "text")] {
        let taken = format!("CREATE SCHEMA billing; CREATE TABLE billing.installation (origin {identity}, cents bigint DEFAULT 1999); INSERT INTO billing.installation DEFAULT VALUES");
        sqlx::raw_sql(AssertSqlSafe(taken)).execute(&mut *owner).await?;
        let comment = sqlx::query_scalar::<_, String>(AssertSqlSafe(format!("SELECT format('COMMENT ON SCHEMA billing IS %L', {record})"))).fetch_one(&mut *owner).await?;
        sqlx::raw_sql(AssertSqlSafe(comment)).execute(&mut *owner).await?;
        for answer in [billing.install(&mut owner).await.map(drop), billing.reconcile(&mut owner).await.map(drop)] {
            assert_matches!(answer, Err(JobsError::Schema { source: deref!(PostgresError::UnmanagedSchema { .. }), .. }), "{record} and an identity of type {identity}");
        }
        assert_eq!(number(&pool, "SELECT cents FROM billing.installation").await?, 1_999, "the row of the application");
        sqlx::raw_sql("DROP SCHEMA billing CASCADE").execute(&mut *owner).await?;
    }
    assert!(billing.install(&mut owner).await?, "under a name that is free again");
    billing.define(&pool, &QueueDefinition { stream: Some(StreamStorage::default()), ..local("orders") }).await?;
    billing.send(&pool, "orders", &NewJob::new(&"kept")?).await?;
    let reader = Postgres::new(pool.clone(), billing).stream("orders".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    assert_eq!(work(&reader).await?.decode::<&str>()?, "kept", "a record in the schema of another name");
    let release = Definition { routines: format!("{}CREATE OR REPLACE FUNCTION jobs.refund(int) RETURNS bigint LANGUAGE sql AS 'SELECT 0::bigint';", current.routines), ..current };
    for (function, place) in [("total", "beside the installation"), ("refund", "under a name the release adds"), ("send", "as an overload")] {
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE FUNCTION jobs.{function}(int) RETURNS bigint LANGUAGE sql AS 'SELECT 1999::bigint'"))).execute(&mut *owner).await?;
        assert_matches!(reconcile(&mut owner, &release.schema_objects()).await, Err(PostgresError::Refused { subject, .. }) if subject.contains(function), "a function {place}");
        assert_eq!(number(&pool, &format!("SELECT jobs.{function}(0)")).await?, 1_999, "the answer of the function {place}");
        sqlx::raw_sql(AssertSqlSafe(format!("DROP FUNCTION jobs.{function}(int)"))).execute(&mut *owner).await?;
    }
    drop(owner);
    Ok(server.dropped(&pool).await?)
}
