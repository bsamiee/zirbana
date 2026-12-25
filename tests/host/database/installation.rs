use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::future::try_join_all;
use sqlx::{AssertSqlSafe, PgPool};
use tokio::process::Command;
use zirbana_jobs::postgres::schema::{Definition, QueueDefinition, Schema, StreamStorage};
use zirbana_jobs::{InitialPosition, JobsError, NewJob, Outcome, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::installation::{SchemaChange, SchemaObjects, install, is_current, reconcile};

use super::queue::{installed, local};
use crate::support::shared::{self, Shared};

// --- [VALUES] --------------------------------------------------------------------------

const OLDEST_SUPPORTED: &str = "ea609c4e";
const SEND: &str = "SELECT jobs.send('orders', to_json($1::text), $1)";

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

async fn published(files: &[&str]) -> Result<String, Box<dyn Error>> {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../crates/messaging/jobs/postgres/schema");
    let answer = Command::new("git").args(["-C", folder, "grep", "-h", "--no-line-number", "", OLDEST_SUPPORTED, "--"]).args(files).output().await?;
    answer.status.exit_ok().map_err(|status| format!("{status}: {}", String::from_utf8_lossy(&answer.stderr)))?;
    Ok(String::from_utf8(answer.stdout)?)
}

async fn described(server: &Shared, pool: &PgPool) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let dump = server.dump(pool.connect_options().get_database().unwrap_or_default(), "jobs").await?;
    Ok(dump.lines().filter(|line| !line.starts_with("COMMENT ON SCHEMA")).map(|line| line.trim_end_matches(',').to_owned()).collect())
}

async fn number(pool: &PgPool, statement: &str) -> Result<i64, sqlx::Error> { sqlx::query_scalar(AssertSqlSafe(statement)).fetch_one(pool).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_upgrade_cut_at_any_statement_leaves_the_published_schema_serving_and_its_retry_equals_a_new_installation() -> Result<(), Box<dyn Error>> {
    let (server, current) = (shared::postgres().await?, Schema::default().definition());
    let routines = published(&[".", ":!objects.sql", ":!indexes.sql"]).await?;
    let former = Definition {
        objects: published(&["objects.sql"]).await?,
        indexes: published(&["indexes.sql"]).await?,
        routines: format!("{routines}CREATE FUNCTION jobs.refund(int) RETURNS int LANGUAGE sql AS 'SELECT 0';"),
        ..current.clone()
    };
    let next = Definition {
        indexes: format!("{}ALTER TABLE jobs.job ADD COLUMN moved_at timestamptz; CREATE INDEX job_moved ON jobs.job (moved_at);", current.indexes),
        routines: format!("{}CREATE FUNCTION jobs.refund(int, int) RETURNS int LANGUAGE sql AS 'SELECT 0';", current.routines),
        ..current
    };
    let (pool, fresh) = (server.pool("upgrade").await?, server.pool("fresh").await?);
    let mut owner = pool.acquire().await?;
    assert_eq!(reconcile(&mut owner, &former.schema_objects()).await?, SchemaChange::Created, "the schema of {OLDEST_SUPPORTED}");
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
        assert_eq!(is_current(&mut owner, &former.schema_objects()).await?, Some(true), "the published schema after a cut at statement {at}");
        sqlx::query(SEND).bind("beside").execute(&pool).await?;
    }
    assert_eq!((reconcile(&mut owner, &next.schema_objects()).await?, install(&mut owner, &next.schema_objects()).await?), (SchemaChange::Unchanged, false), "repeating it, then starting up");
    assert!(install(&mut *fresh.acquire().await?, &next.schema_objects()).await?, "a new installation");
    let (upgraded, wanted) = (described(&server, &pool).await?, described(&server, &fresh).await?);
    assert_eq!(upgraded.symmetric_difference(&wanted).collect::<Vec<_>>(), [""; 0], "what pg_dump reads of the upgraded schema or of a new one alone");

    let completed = sqlx::query_scalar::<_, bool>("SELECT jobs.complete($1::uuid, $2::uuid)").bind(id).bind(delivery).fetch_one(&pool).await?;
    assert!(completed, "the delivery from before the upgrade");
    let worker = Postgres::new(pool.clone(), Schema::default()).queue("orders".to_owned(), WorkerConfig::default());
    for expected in ["open", "beside"] {
        assert_eq!(work(&worker).await?.decode::<&str>()?, expected, "what was sent throughout the upgrade");
    }
    drop(owner);
    server.dropped(&fresh).await?;
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn replicas_that_start_together_install_one_schema_that_works_under_its_own_name() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::new("Billing").ok_or("a schema name")?);
    let pool = server.pool("replicas").await?;
    let created = try_join_all([(); 3].map(async |()| schema.install(&mut *pool.acquire().await?).await)).await?;
    assert_eq!(created.iter().filter(|is_created| **is_created).count(), 1, "{created:?} of three replicas");
    schema.define(&pool, &QueueDefinition { stream: Some(StreamStorage::default()), ..local("orders") }).await?;
    schema.send(&pool, "orders", &NewJob::new(&"kept")?).await?;
    let reader = Postgres::new(pool.clone(), schema).stream("orders".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    reader.complete(work(&reader).await?.lease.completion(Outcome::Completed)).await?;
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
        let refused = schema.install(&mut owner).await;
        assert!(matches!(&refused, Err(JobsError::Schema { source, .. }) if matches!(&**source, PostgresError::SchemaChanged { .. })), "{refused:?} at a start after {drift}");
        assert_eq!([schema.reconcile(&mut owner).await?, schema.reconcile(&mut owner).await?], [SchemaChange::Repaired, SchemaChange::Unchanged], "after {drift}");
        assert_eq!(described(&server, &pool).await?.symmetric_difference(&declared).collect::<Vec<_>>(), [""; 0], "what pg_dump reads differently after {drift} was repaired");
    }
    drop(owner);
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_release_is_refused_before_it_touches_a_function_of_the_application() -> Result<(), Box<dyn Error>> {
    let (server, current) = (shared::postgres().await?, Schema::default().definition());
    let pool = installed(&server, "functions", &[]).await?;
    let release = Definition { routines: format!("{}CREATE OR REPLACE FUNCTION jobs.refund(int) RETURNS bigint LANGUAGE sql AS 'SELECT 0::bigint';", current.routines), ..current };
    for (function, place) in [("total", "beside the installation"), ("refund", "under a name the release adds"), ("send", "as an overload")] {
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE FUNCTION jobs.{function}(int) RETURNS bigint LANGUAGE sql AS 'SELECT 1999::bigint'"))).execute(&pool).await?;
        let refused = reconcile(&mut *pool.acquire().await?, &release.schema_objects()).await;
        assert!(matches!(&refused, Err(PostgresError::Refused { subject, .. }) if subject.contains(function)), "{refused:?} with a function {place}");
        assert_eq!(number(&pool, &format!("SELECT jobs.{function}(0)")).await?, 1_999, "the answer of the function {place}");
        sqlx::raw_sql(AssertSqlSafe(format!("DROP FUNCTION jobs.{function}(int)"))).execute(&pool).await?;
    }
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_schema_of_the_application_is_never_taken_for_an_installation() -> Result<(), Box<dyn Error>> {
    let (server, billing) = (shared::postgres().await?, Schema::new("billing").ok_or("a schema name")?);
    let pool = installed(&server, "foreign", &[]).await?;
    let mut owner = pool.acquire().await?;
    let copied = "obj_description('jobs'::regnamespace, 'pg_namespace')";
    let renamed = format!("jsonb_set({copied}::jsonb, '{{schema}}', '\"billing\"')::text");
    for (record, identity) in [("NULL::text", "uuid"), (copied, "uuid"), (&renamed, "text")] {
        let taken = format!("CREATE SCHEMA billing; CREATE TABLE billing.installation (origin {identity}, cents bigint DEFAULT 1999); INSERT INTO billing.installation DEFAULT VALUES");
        sqlx::raw_sql(AssertSqlSafe(taken)).execute(&mut *owner).await?;
        let comment = sqlx::query_scalar::<_, String>(AssertSqlSafe(format!("SELECT format('COMMENT ON SCHEMA billing IS %L', {record})"))).fetch_one(&mut *owner).await?;
        sqlx::raw_sql(AssertSqlSafe(comment)).execute(&mut *owner).await?;
        for answer in [billing.install(&mut owner).await.map(drop), billing.reconcile(&mut owner).await.map(drop)] {
            assert!(matches!(&answer, Err(JobsError::Schema { source, .. }) if matches!(&**source, PostgresError::UnmanagedSchema { .. })), "{answer:?} for {record} and an identity of type {identity}");
        }
        assert_eq!(number(&pool, "SELECT cents FROM billing.installation").await?, 1_999, "the row of the application");
        sqlx::raw_sql("DROP SCHEMA billing CASCADE").execute(&mut *owner).await?;
    }
    drop(owner);
    Ok(server.dropped(&pool).await?)
}
