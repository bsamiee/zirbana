use core::error::Error;
use core::time::Duration;

use rstest::rstest;
use sqlx::{AssertSqlSafe, PgPool};
use zirbana_jobs::postgres::schema::{Definition, Schema};
use zirbana_jobs::{JobsError, NewJob, Outcome, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::installation::{SchemaChange, SchemaObjects, is_current, reconcile, reconcile_owned};

use super::queue::{installed, local};
use super::server::{TRAP, trapped};
use crate::support::shared;

// --- [FIXTURES] ------------------------------------------------------------------------

const ORDERS: &str = "orders";

const FORMER: &str = "
drop function jobs.enqueue_scheduled;
create function jobs.enqueue_scheduled(name text, due timestamptz, first boolean) returns timestamptz language sql as 'select due';
alter function jobs.send stable;
";

fn former() -> Definition {
    let current = Schema::default().definition();
    let indexes = current.indexes.lines().filter(|line| !line.contains(" job_finished ")).collect::<Vec<_>>().join("\n");
    Definition {
        indexes,
        routines: format!("{}{FORMER}", current.routines.replace("alter function jobs.send stable;", "")),
        objects: current.objects.replace("dropped_records bigint not null default 0,", ""),
        ..current
    }
}

async fn number(pool: &PgPool, statement: String) -> Result<i64, sqlx::Error> { sqlx::query_scalar(AssertSqlSafe(statement)).fetch_one(pool).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_upgrade_cut_at_any_statement_leaves_the_former_schema_serving_and_its_retry_keeps_all_work() -> Result<(), Box<dyn Error>> {
    let (server, schema, former) = (shared::postgres().await?, Schema::default(), former());
    let pool = server.pool("upgrade").await?;
    let mut owner = pool.acquire().await?;
    assert_eq!(reconcile(&mut owner, &former.schema_objects()).await?, SchemaChange::Created);
    schema.define(&pool, &local(ORDERS)).await?;
    let worker = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig::default());
    schema.send(&pool, ORDERS, &NewJob::new(&"held")?).await?;
    let held = work(&worker).await?;
    sqlx::raw_sql(TRAP).execute(&pool).await?;
    for at in 1.. {
        trapped(&pool, at).await?;
        match schema.reconcile(&mut owner).await {
            Ok(change) => {
                assert!(at > 1 && change == SchemaChange::Repaired, "{change:?} at statement {at}");
                break;
            }
            Err(JobsError::Schema { source, .. }) if source.code() == Some("P0001") => {}
            Err(other) => return Err(other.into()),
        }
        assert_eq!(is_current(&mut owner, &former.schema_objects()).await?, Some(true), "the former schema after a cut at statement {at}");
        schema.send(&pool, ORDERS, &NewJob::new(&"beside")?.with_key("beside".to_owned())).await?;
    }
    assert_eq!((schema.reconcile(&mut owner).await?, schema.install(&mut owner).await?), (SchemaChange::Unchanged, false), "repeating the upgrade, then starting up");
    worker.complete(held.lease.completion(Outcome::Completed)).await?;
    assert_eq!(work(&worker).await?.decode::<&str>()?, "beside", "the one job sent throughout the upgrade");
    drop(owner);
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn startup_repairs_nothing_that_drifted_and_reconciling_does() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let pool = installed(&server, "drift", &[local(ORDERS)]).await?;
    let mut owner = pool.acquire().await?;
    sqlx::raw_sql("DROP INDEX jobs.job_ready; DROP TABLE jobs.worker_version; ALTER TABLE jobs.job ALTER COLUMN attempt SET DEFAULT 9; ALTER FUNCTION jobs.send IMMUTABLE")
        .execute(&mut *owner)
        .await?;
    let refused = schema.install(&mut owner).await;
    assert!(matches!(&refused, Err(JobsError::Schema { source, .. }) if matches!(&**source, PostgresError::SchemaChanged { schema: name } if name == "jobs")), "{refused:?} at startup");
    assert_eq!([schema.reconcile(&mut owner).await?, schema.reconcile(&mut owner).await?], [SchemaChange::Repaired, SchemaChange::Unchanged]);
    drop(owner);
    Ok(server.dropped(&pool).await?)
}

#[rstest]
#[case::beside_the_installation("CREATE FUNCTION jobs.total(int) RETURNS bigint LANGUAGE sql AS 'SELECT 1999::bigint'", "jobs.total(0)")]
#[case::under_a_name_the_release_adds("CREATE FUNCTION jobs.refund(int) RETURNS bigint LANGUAGE sql AS 'SELECT 1999::bigint'", "jobs.refund(0)")]
#[case::as_an_overload("CREATE FUNCTION jobs.send(int) RETURNS bigint LANGUAGE sql AS 'SELECT 1999::bigint'", "jobs.send(0)")]
#[tokio::test]
async fn a_release_is_refused_before_it_touches_a_function_of_the_application(#[case] function: &str, #[case] call: &str) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "functions", &[]).await?;
    sqlx::raw_sql(AssertSqlSafe(function)).execute(&pool).await?;
    let current = Schema::default().definition();
    let release = Definition { routines: format!("{}create or replace function jobs.refund(int) returns bigint language sql as 'select 0::bigint';", current.routines), ..current };
    let refused = reconcile(&mut *pool.acquire().await?, &release.schema_objects()).await;
    assert!(matches!(refused, Err(PostgresError::Refused { .. })), "{refused:?} with {function}");
    assert_eq!(number(&pool, format!("SELECT {call}")).await?, 1_999, "the application's answer afterwards");
    Ok(server.dropped(&pool).await?)
}

#[rstest]
#[case::without_a_record("NULL::text", "")]
#[case::with_the_record_of_another_schema("obj_description('jobs'::regnamespace, 'pg_namespace')", "")]
#[case::with_an_identity_of_another_type("obj_description('jobs'::regnamespace, 'pg_namespace')", "CREATE TABLE billing.installation (origin text);")]
#[tokio::test]
async fn a_schema_of_the_application_is_never_taken_for_an_installation(#[case] record: &str, #[case] installation: &str) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "foreign", &[]).await?;
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE SCHEMA billing; CREATE TABLE billing.invoice (cents int); INSERT INTO billing.invoice VALUES (1999); {installation}"))).execute(&pool).await?;
    let comment = sqlx::query_scalar::<_, String>(AssertSqlSafe(format!("SELECT format('COMMENT ON SCHEMA billing IS %L', {record})"))).fetch_one(&pool).await?;
    sqlx::raw_sql(AssertSqlSafe(comment)).execute(&pool).await?;
    let (mut owner, billing) = (pool.acquire().await?, Schema::new("billing").ok_or("a schema name")?);
    let answers = [
        billing.install(&mut owner).await.map(drop),
        billing.reconcile(&mut owner).await.map(drop),
        reconcile_owned(&mut owner, "postgres", &billing.definition().schema_objects()).await.map(drop).map_err(|source| JobsError::Schema { schema: "billing".to_owned(), source: source.into() }),
    ];
    for answer in answers {
        assert!(matches!(&answer, Err(JobsError::Schema { source, .. }) if matches!(&**source, PostgresError::UnmanagedSchema { .. })), "{answer:?}");
    }
    drop(owner);
    let tables = if installation.is_empty() { 1 } else { 2 };
    assert_eq!(number(&pool, "SELECT sum(cents) + (SELECT count(*) FROM pg_class WHERE relnamespace = 'billing'::regnamespace) FROM billing.invoice".to_owned()).await?, 1_999 + tables);
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_reconciliation_behind_an_open_send_gives_up_at_its_lock_timeout_and_succeeds_after_it() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let pool = installed(&server, "locks", &[local(ORDERS)]).await?;
    let current = schema.definition();
    let indexes = format!("{}create index job_enqueued on jobs.job (enqueued_at);", current.indexes);
    let release = SchemaObjects { indexes: &indexes, lock_timeout: Duration::from_nanos(1), ..current.schema_objects() };
    let (mut owner, mut open) = (pool.acquire().await?, pool.begin().await?);
    let sent = schema.send(&mut *open, ORDERS, &NewJob::new(&1)?).await?;
    let refused = reconcile(&mut owner, &release).await;
    assert_eq!(refused.as_ref().err().and_then(PostgresError::code), Some("55P03"), "{refused:?} behind an open send");
    open.commit().await?;
    assert_eq!(reconcile(&mut owner, &release).await?, SchemaChange::Repaired);
    assert!(schema.status(&pool, ORDERS, &sent).await?.is_some(), "the send that held the lock is gone");
    drop(owner);
    Ok(server.dropped(&pool).await?)
}
