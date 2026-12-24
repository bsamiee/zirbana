use core::assert_matches;
use core::error::Error;
use core::time::Duration;

use rstest::rstest;
use serde_json::json;
use sqlx::PgPool;
use tokio::time::{interval, timeout};
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_deployment::{DeploymentError, DriverError};
use zirbana_docker::DockerError;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::comparison::{SchemaChange, SchemaObjects, is_current, reconcile};

use super::server::options;
use super::worker::{Failed, on, stored};
use crate::support::services::{LocalServices, endpoints, shared};

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "shop_db";
const BACKSTOP: Duration = Duration::from_secs(45);

const TABLES: &str = "
CREATE SCHEMA payments;
CREATE SCHEMA orders;
CREATE TABLE payments.invoice (id bigint PRIMARY KEY);
CREATE TABLE orders.line (sku text NOT NULL);
";

const EDITS: &str = "
ALTER TABLE payments.invoice ADD COLUMN paid boolean NOT NULL DEFAULT false;
CREATE VIEW orders.unpaid AS SELECT id FROM payments.invoice WHERE NOT paid;
CREATE INDEX line_sku ON orders.line (sku);
";

const INDEX: &str = "orders.line_sku ON orders.line (sku)";
const WRITER: &str = "INSERT INTO orders.line VALUES ('washer') RETURNING pg_backend_pid()";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn apply(case: &LocalServices, budget: &str) -> Result<(), Box<dyn Error>> {
    let resources = json!({"shop": {"db": {"postgres": {"structure": {"folder": "sql", "lockTimeout": budget}}}}});
    case.apply(resources, shared(ResourceKind::Postgres, &[])).await
}

async fn shop() -> Result<(LocalServices, PgPool), Box<dyn Error>> {
    let case = LocalServices::new("host-schema-locks").await?;
    let folder = case.host.root.join("shop/sql");
    fs_err::create_dir_all(&folder)?;
    let schema = folder.join("schema.sql");
    fs_err::write(&schema, TABLES)?;
    apply(&case, "3s").await?;
    let instance = case.stored(ServiceKind::RelationalDatabase).await?;
    let address = endpoints(&instance)?;
    let pool = PgPool::connect_with(options(address.server, "postgres", address.password, DATABASE)).await?;
    sqlx::raw_sql("INSERT INTO payments.invoice VALUES (17); INSERT INTO orders.line VALUES ('bolt'), ('nut')").execute(&pool).await?;
    fs_err::write(schema, format!("{TABLES}{EDITS}"))?;
    Ok((case, pool))
}

async fn indexes(pool: &PgPool, relation: &str) -> Result<Vec<(String, bool, bool)>, sqlx::Error> {
    let observed = "SELECT format('%s ON %s (%s)', indexrelid::regclass, indrelid::regclass, (SELECT string_agg(attname, ', ' ORDER BY attnum) FROM pg_attribute WHERE attrelid = indexrelid)),
        indisready, indisvalid FROM pg_index WHERE to_regclass($1) IN (indrelid, indexrelid) ORDER BY 1";
    sqlx::query_as(observed).bind(relation).fetch_all(pool).await
}

async fn assert_orders(pool: &PgPool, expected: &[&str]) -> Result<(), sqlx::Error> {
    assert_eq!(indexes(pool, "orders.line").await?, [(INDEX.to_owned(), true, true)], "one index ready for writes and valid for queries");
    let unpaid = sqlx::query_scalar::<_, i64>("SELECT id FROM orders.unpaid ORDER BY id").fetch_all(pool).await?;
    assert_eq!(unpaid, [17], "orders sees the original invoice through payments.invoice.paid");
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT sku FROM orders.line ORDER BY sku").fetch_all(pool).await?, expected, "only committed order lines survive");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::column_behind_a_reader("SELECT FROM payments.invoice", "1us", "payments", &[], &[])]
#[case::index_behind_a_table_lock("LOCK TABLE orders.line IN SHARE MODE", "250ms", "orders", &["payments"], &[])]
#[case::index_behind_a_writer(WRITER, "1us", "orders", &["payments"], &[(INDEX.to_owned(), false, false)])]
#[tokio::test]
async fn an_expired_lock_wait_keeps_completed_schemas_and_the_next_apply_finishes(
    #[case] blocker: &'static str,
    #[case] budget: &str,
    #[case] blocked: &str,
    #[case] prefix: &[&str],
    #[case] interrupted: &[(String, bool, bool)],
) -> Result<(), Box<dyn Error>> {
    let (case, pool) = shop().await?;
    let mut holder = pool.begin().await?;
    sqlx::raw_sql(blocker).execute(&mut *holder).await?;
    let failure = timeout(BACKSTOP, apply(&case, budget)).await?.err().ok_or("apply succeeded while blocked")?.downcast::<DeploymentError>()?;
    let failures = match *failure {
        DeploymentError::Driver(errors) => Ok(errors),
        other => Err(other),
    }?;
    assert_matches!(
        failures.split_first(),
        (DriverError::Postgres(PostgresError::SchemaApply { database, schema, completed, source: deref!(PostgresError::Docker(deref!(DockerError::Exited { command, stderr, .. }))) }), [])
            if database == DATABASE && schema == blocked && completed == prefix && command == "pgschema" && stderr.contains("(SQLSTATE 55P03)"),
        "{blocker} with a {budget} lock timeout"
    );
    assert_eq!(indexes(&pool, "orders.line").await?, interrupted, "state after {blocker} interrupted apply");
    let paid = || sqlx::query_scalar::<_, String>("SELECT xmin::text FROM pg_attribute WHERE attrelid = 'payments.invoice'::regclass AND attname = 'paid'");
    let completed = paid().fetch_optional(&pool).await?;
    holder.rollback().await?;

    apply(&case, "3s").await?;
    let recovered = paid().fetch_one(&pool).await?;
    assert_eq!(completed, prefix.contains(&"payments").then_some(recovered), "retry must preserve the completed column after {blocker}");
    assert_orders(&pool, &["bolt", "nut"]).await?;
    Ok(case.closed().await?)
}

#[tokio::test]
async fn a_lock_released_within_the_budget_lets_the_same_apply_finish() -> Result<(), Box<dyn Error>> {
    let (case, pool) = shop().await?;
    let mut writer = pool.begin().await?;
    let pid = sqlx::query_scalar::<_, i32>(WRITER).fetch_one(&mut *writer).await?;
    let waiting = async {
        let blocked = "SELECT EXISTS (
            SELECT FROM pg_stat_progress_create_index JOIN pg_locks USING (pid)
            WHERE index_relid = to_regclass('orders.line_sku') AND current_locker_pid = $1
              AND command = 'CREATE INDEX CONCURRENTLY' AND NOT granted AND clock_timestamp() - waitstart >= interval '4 seconds'
        )";
        let mut observations = interval(Duration::from_millis(100));
        while !sqlx::query_scalar::<_, bool>(blocked).bind(pid).fetch_one(&pool).await? {
            observations.tick().await;
        }
        Ok::<_, sqlx::Error>(())
    };
    let mut applying = Box::pin(timeout(BACKSTOP, apply(&case, "30s")));
    let early = tokio::select! {
        answer = &mut applying => Some(answer),
        observed = waiting => { observed?; None },
    };
    assert_matches!(early, None, "apply ended before the concurrent index build waited past the default lock timeout for writer {pid}");
    writer.commit().await?;
    applying.await??;
    assert_orders(&pool, &["bolt", "nut", "washer"]).await?;
    Ok(case.closed().await?)
}

#[rstest]
#[case::another_reconciliation(None)]
#[case::an_open_send(Some(r#"SELECT jobs.send('uploads', '{"n":3}')::text"#))]
#[tokio::test]
async fn a_blocked_reconciliation_expires_as_lock_not_available_and_repairs_after_release(#[case] blocker: Option<&'static str>) -> Result<(), Failed> {
    on("schema-locks", async |server| {
        stored(server, "schema", async |pool| {
            let definition = Schema::default().definition();
            let declarations = format!("{}CREATE INDEX job_enqueued ON jobs.job (enqueued_at);", definition.indexes);
            let declared = SchemaObjects { indexes: &declarations, lock_timeout: Duration::from_nanos(1), ..definition.schema_objects() };
            let mut connection = pool.acquire().await?;
            let mut holder = pool.begin().await?;
            let receipt = match blocker {
                Some(statement) => Some(sqlx::query_scalar::<_, String>(statement).fetch_one(&mut *holder).await?),
                None => {
                    assert_eq!(reconcile(&mut holder, &definition.schema_objects()).await?, SchemaChange::Unchanged);
                    None
                }
            };
            assert_matches!(
                timeout(BACKSTOP, reconcile(&mut connection, &declared)).await?,
                Err(PostgresError::Query(deref!(sqlx::Error::Database(error)))) if error.code().as_deref() == Some("55P03"),
                "1 ns lock timeout behind {blocker:?}"
            );
            holder.commit().await?;
            let added = || indexes(pool, "jobs.job_enqueued");
            assert_matches!(added().await?.as_slice(), [], "{blocker:?} leaves no index after expiry");
            let change = reconcile(&mut connection, &declared).await?;
            let repaired = vec![("jobs.job_enqueued ON jobs.job (enqueued_at)".to_owned(), true, true)];
            assert_eq!((change, added().await?, is_current(&mut connection, &declared).await?), (SchemaChange::Repaired, repaired, Some(true)));
            assert_eq!(sqlx::query_scalar::<_, String>("SELECT id::text FROM jobs.job").fetch_all(pool).await?, receipt.as_slice());
            Ok(())
        })
        .await
    })
    .await
}
