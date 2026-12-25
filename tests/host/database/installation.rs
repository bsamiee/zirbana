use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::future::join_all;
use sqlx::{AssertSqlSafe, PgPool};
use zirbana_jobs::postgres::schema::{Definition, Schema, StreamStorage};
use zirbana_jobs::{InitialPosition, JobsError, NewJob, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::installation::{SchemaChange, SchemaObjects, install, is_current, reconcile};

use super::queue::{installed, local, stream};
use super::server::{cut_at_each_statement, described};
use crate::support::shared::{self, Shared};

// --- [VALUES] --------------------------------------------------------------------------

const SEND: &str = "SELECT jobs.send('orders', to_json($1::text), $1)";

const FORMER: &str = "
DROP FUNCTION jobs.holds_records, jobs.recover_lease;
CREATE FUNCTION jobs.recover_lease(name text) RETURNS timestamptz LANGUAGE sql AS 'SELECT NULL::timestamptz';
CREATE FUNCTION jobs.refund(int) RETURNS int LANGUAGE sql AS 'SELECT 0';
";

const ADDED: &str = "
ALTER TABLE jobs.job ADD COLUMN moved_at timestamptz;
CREATE INDEX job_moved ON jobs.job (moved_at);
CREATE FUNCTION jobs.refund(int, int) RETURNS int LANGUAGE sql AS 'SELECT 0';
";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn objects(server: &Shared, pool: &PgPool) -> Result<BTreeSet<String>, Box<dyn Error>> { described(server, pool.connect_options().get_database().unwrap_or_default(), "jobs").await }

async fn number(pool: &PgPool, statement: &str) -> Result<i64, sqlx::Error> { sqlx::query_scalar(AssertSqlSafe(statement)).fetch_one(pool).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_upgrade_cut_at_any_statement_leaves_the_former_schema_serving_and_its_retry_equals_a_new_installation() -> Result<(), Box<dyn Error>> {
    let (server, current) = (shared::postgres().await?, Schema::default().definition());
    let former = Definition { declaration: format!("{}{FORMER}", current.declaration), ..current.clone() };
    let next = Definition { declaration: format!("{}{ADDED}", current.declaration), ..current };
    let (pool, fresh) = (server.pool("upgrade").await?, server.pool("fresh").await?);
    let mut owner = pool.acquire().await?;
    assert_eq!(reconcile(&mut owner, &former.schema_objects()).await?, SchemaChange::Created, "the former schema");
    Schema::default().define(&pool, &local("orders")).await?;
    sqlx::query(SEND).bind("held").execute(&pool).await?;
    let (id, delivery) = sqlx::query_as::<_, (String, String)>("SELECT id::text, delivery::text FROM jobs.lease('orders', ARRAY[uuidv7()], 5, '10 min', NULL)").fetch_one(&pool).await?;
    let mut open = pool.begin().await?;
    sqlx::query(SEND).bind("open").execute(&mut *open).await?;
    let refused = reconcile(&mut *pool.acquire().await?, &SchemaObjects { lock_timeout: Duration::from_nanos(1), ..next.schema_objects() }).await;
    assert_eq!(refused.as_ref().err().and_then(PostgresError::code), Some("55P03"), "{refused:?} behind an open send");
    open.commit().await?;
    let serving = async |cut: &str| {
        assert_eq!(is_current(&mut *pool.acquire().await?, &former.schema_objects()).await?, Some(true), "the former schema after {cut}");
        sqlx::query(SEND).bind("beside").execute(&pool).await?;
        Ok::<_, Box<dyn Error>>(())
    };
    let change = cut_at_each_statement(&pool, async || reconcile(&mut *pool.acquire().await?, &next.schema_objects()).await, &serving).await?;
    assert_eq!(change, SchemaChange::Repaired, "the retry that no cut met");
    assert_eq!((reconcile(&mut owner, &next.schema_objects()).await?, install(&mut owner, &next.schema_objects()).await?), (SchemaChange::Unchanged, false), "repeating it, then starting up");
    let created = join_all([(); 3].map(async |()| install(&mut *fresh.acquire().await?, &next.schema_objects()).await)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(created.iter().filter(|is_created| **is_created).count(), 1, "{created:?} of three replicas that start on an empty database");
    let (upgraded, wanted) = (objects(&server, &pool).await?, objects(&server, &fresh).await?);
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
async fn an_upgraded_stream_begins_at_the_first_record_it_still_has() -> Result<(), Box<dyn Error>> {
    const TRIMMED: [&str; 3] = [
        "SELECT sum(jobs.append_records(name)) FROM jobs.stream, generate_series(1, 3)",
        "UPDATE jobs.stream_record SET sent_at = sent_at - interval '1 year' WHERE position < 15",
        "SELECT jobs.maintain()",
    ];
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let stored = |name, partition_size| stream(name, StreamStorage { partition_size, max_bytes: None });
    let pool = installed(&server, "trimmed", &[stored("short", const { NonZero::new(10).unwrap() }), stored("long", const { NonZero::new(100).unwrap() })]).await?;
    let job = NewJob::new(&1)?;
    schema.send_batch(&pool, ["short", "long"].into_iter().flat_map(|name| core::iter::repeat_n((name, &job), 25))).await?;
    for statement in TRIMMED.into_iter().chain(["ALTER TABLE jobs.stream DROP COLUMN first_position"]) {
        sqlx::query(statement).execute(&pool).await?;
    }
    assert_eq!(schema.reconcile(&mut *pool.acquire().await?).await?, SchemaChange::Repaired);
    sqlx::query("SELECT jobs.feed_group(name, 'mail', 1, true, NULL) FROM jobs.stream").execute(&pool).await?;
    let begun = "SELECT g.stream, (SELECT min(j.stream_position) FROM jobs.job j WHERE j.queue = g.stream), g.dropped_records FROM jobs.consumer_group g ORDER BY 1";
    let begun = sqlx::query_as::<_, (String, i64, i64)>(begun).fetch_all(&pool).await?;
    assert_eq!(begun, [("long".to_owned(), 15, 0), ("short".to_owned(), 10, 0)], "where a new group begins, and what it counts as dropped");
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn startup_refuses_each_drift_and_reconciling_repairs_it_beside_what_the_application_keeps_there() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let pool = installed(&server, "drift", &[]).await?;
    let mut owner = pool.acquire().await?;
    sqlx::raw_sql("CREATE TABLE jobs.note (body text); CREATE AGGREGATE jobs.revenue(int) (SFUNC = int4pl, STYPE = int, INITCOND = '0')").execute(&mut *owner).await?;
    let declared = objects(&server, &pool).await?;
    for drift in [
        "DROP INDEX jobs.job_ready",
        "DROP TABLE jobs.worker_version",
        "ALTER TABLE jobs.job ALTER COLUMN attempt SET DEFAULT 9",
        "ALTER TABLE jobs.job DROP CONSTRAINT job_attempt_check",
        "ALTER FUNCTION jobs.send SECURITY INVOKER",
        "GRANT EXECUTE ON FUNCTION jobs.maintain TO PUBLIC",
        "ALTER TABLE jobs.job ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE jobs.job SET (fillfactor = 70)",
        "ALTER TABLE jobs.job ALTER COLUMN message SET STORAGE EXTERNAL",
        "ALTER TABLE jobs.job REPLICA IDENTITY FULL",
        "ALTER TABLE jobs.job ALTER COLUMN key SET DEFAULT 'one'",
        "COMMENT ON TABLE jobs.job IS 'by hand'",
    ] {
        sqlx::raw_sql(drift).execute(&mut *owner).await?;
        assert_matches!(schema.install(&mut owner).await, Err(JobsError::Schema { source: deref!(PostgresError::SchemaChanged { .. }), .. }), "a start after {drift}");
        assert_eq!([schema.reconcile(&mut owner).await?, schema.reconcile(&mut owner).await?], [SchemaChange::Repaired, SchemaChange::Unchanged], "after {drift}");
        assert_eq!(objects(&server, &pool).await?.symmetric_difference(&declared).collect::<Vec<_>>(), [""; 0], "what pg_dump reads differently after {drift} was repaired");
    }
    for (made, name) in [
        ("CREATE INDEX by_hand ON jobs.job (enqueued_at)", "by_hand"),
        ("ALTER TABLE jobs.job ADD COLUMN paid int", "paid"),
        ("ALTER TABLE jobs.job ADD CONSTRAINT short CHECK (length(key) < 9)", "short"),
    ] {
        sqlx::raw_sql(made).execute(&mut *owner).await?;
        let refused = schema.reconcile(&mut owner).await;
        assert_matches!(&refused, Err(JobsError::Schema { source: deref!(PostgresError::Refused { subject, .. }), .. }) if subject.contains(name), "after {made}");
        assert_eq!(objects(&server, &pool).await?.iter().filter(|line| line.contains(name)).count().min(1), 1, "what {made} made, after the refusal");
        sqlx::raw_sql("DROP INDEX IF EXISTS jobs.by_hand; ALTER TABLE jobs.job DROP COLUMN IF EXISTS paid, DROP CONSTRAINT IF EXISTS short").execute(&mut *owner).await?;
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
    billing.define(&pool, &stream("orders", StreamStorage::default())).await?;
    billing.send(&pool, "orders", &NewJob::new(&"kept")?).await?;
    let reader = Postgres::new(pool.clone(), billing).stream("orders".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    assert_eq!(work(&reader).await?.decode::<&str>()?, "kept", "a record in the schema of another name");
    let release = Definition { declaration: format!("{}CREATE OR REPLACE FUNCTION jobs.refund(int) RETURNS bigint LANGUAGE sql AS 'SELECT 0::bigint';", current.declaration), ..current };
    for (function, place) in [("total", "beside the installation"), ("refund", "under a name the release adds"), ("send", "as an overload")] {
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE FUNCTION jobs.{function}(int) RETURNS bigint LANGUAGE sql AS 'SELECT 1999::bigint'"))).execute(&mut *owner).await?;
        assert_matches!(reconcile(&mut owner, &release.schema_objects()).await, Err(PostgresError::Refused { subject, .. }) if subject.contains(function), "a function {place}");
        assert_eq!(number(&pool, &format!("SELECT jobs.{function}(0)")).await?, 1_999, "the answer of the function {place}");
        sqlx::raw_sql(AssertSqlSafe(format!("DROP FUNCTION jobs.{function}(int)"))).execute(&mut *owner).await?;
    }
    drop(owner);
    Ok(server.dropped(&pool).await?)
}
