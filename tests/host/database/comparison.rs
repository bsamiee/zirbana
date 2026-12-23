use zirbana_jobs::postgres::schema::{Definition, Schema};
use zirbana_postgres::schema::comparison::{SchemaObjects, is_current, reconcile};

use super::worker::{Failed, leased, on, stored};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_declared_schema_repairs_drift_without_reissuing_jobs_or_deliveries() -> Result<(), Failed> {
    on("comparison", async |server| {
        stored(server, "schema", async |pool| {
            let Definition { name, types, tables, indexes, routines, rows } = Schema::default().definition();
            let declared = SchemaObjects { name: &name, types: &types, tables: &tables, indexes: &indexes, routines: &routines, rows: &rows };
            let mut connection = pool.acquire().await?;
            reconcile(&mut connection, &declared).await?;
            sqlx::query(r#"SELECT jobs.send('uploads', '{"n":3}')"#).execute(pool).await?;
            let (id, delivery) = leased(pool, "uploads", "1 day").await?;
            let origin = sqlx::query_scalar::<_, String>("SELECT origin::text FROM jobs.installation").fetch_one(pool).await?;
            sqlx::raw_sql(
                "DROP INDEX jobs.job_ready; DROP TABLE jobs.attempt_result; \
                 ALTER TABLE jobs.consumer_group DROP COLUMN retry_at, DROP COLUMN retried_delivery; ALTER TABLE jobs.job ALTER COLUMN attempt SET DEFAULT 9; \
                 ALTER FUNCTION jobs.send(text, json, text, interval, jsonb) IMMUTABLE",
            )
            .execute(&mut *connection)
            .await?;
            assert_eq!(is_current(&mut connection, &declared).await?, Some(false));
            reconcile(&mut connection, &declared).await?;
            reconcile(&mut connection, &declared).await?;
            let objects = sqlx::query_as::<_, (bool, bool, String)>(
                "SELECT to_regclass('jobs.job_ready') IS NOT NULL,
                 (SELECT provolatile = 'v' FROM pg_proc WHERE oid = 'jobs.send(text,json,text,interval,jsonb)'::regprocedure), origin::text FROM jobs.installation",
            )
            .fetch_one(&mut *connection)
            .await?;
            let kept =
                sqlx::query_as::<_, (String, String, i32, String)>("SELECT id::text, delivery::text, attempt, message->>'n' FROM jobs.job WHERE state = 'waiting'").fetch_one(&mut *connection).await?;
            let fresh = sqlx::query_scalar::<_, i32>(
                "WITH inserted AS (INSERT INTO jobs.job (id, queue, message, visible_at, enqueued_at) VALUES (uuidv7(), 'uploads', '{}', now(), now()) RETURNING attempt) SELECT attempt FROM inserted",
            )
            .fetch_one(&mut *connection)
            .await?;
            assert_eq!((is_current(&mut connection, &declared).await?, objects, kept, fresh), (Some(true), (true, true, origin), (id.clone(), delivery.clone(), 1, "3".to_owned()), 0));
            Schema::default().complete(&mut *connection, &id, &delivery).await?;
            Schema::default().complete(&mut *connection, &id, &delivery).await?;
            let receipts = sqlx::query_as::<_, (String, String, String)>("SELECT job::text, delivery::text, disposition FROM jobs.attempt_result").fetch_all(&mut *connection).await?;
            assert_eq!(receipts, [(id, delivery, "done".to_owned())]);
            Ok(())
        })
        .await
    })
    .await
}
