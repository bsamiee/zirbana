use core::assert_matches;

use rstest::rstest;
use sqlx::{AssertSqlSafe, PgConnection};
use zirbana_jobs::postgres::schema::{Definition, QueueDefinition, QueueLocation, Schema};
use zirbana_jobs::{JobsError, NewJob, PositiveDuration};
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::installation::{SchemaChange, reconcile, reconcile_owned};

use super::worker::{Failed, on, stored};

// --- [VALUES] --------------------------------------------------------------------------

const FOLDED_SEND: &str = "
CREATE OR REPLACE FUNCTION billing.send(name text, message json, key text DEFAULT NULL, delay interval DEFAULT NULL, headers jsonb DEFAULT '{}') RETURNS uuid
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
    AS 'SELECT billing.enqueue(uuidv7(), send.name, send.message, send.headers, lower(send.key), send.delay, clock_timestamp())';";

const EARLIER_REFUND: &str = "CREATE OR REPLACE FUNCTION jobs.refund(invoice int) RETURNS bigint LANGUAGE sql AS 'SELECT 0::bigint';";
const REFUND: &str = "CREATE OR REPLACE FUNCTION jobs.refund(job uuid DEFAULT NULL) RETURNS bigint LANGUAGE sql AS 'SELECT 0::bigint';";

const JOBS_RECORD: &str = "obj_description('jobs'::regnamespace, 'pg_namespace')";
const INSTALLATION_TABLE: &str = "CREATE TABLE billing.installation (origin uuid PRIMARY KEY)";

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Change {
    Release,
    Drift,
}

#[derive(Debug, Clone, Copy)]
enum Operation {
    Install,
    Reconcile,
    ReconcileOwned,
}

#[derive(Debug, Clone, Copy)]
enum Creator {
    SchemaOwner,
    Cashier,
}

fn refunding(refund: &str) -> Definition {
    let declared = Schema::default().definition();
    Definition { routines: format!("{refund}{}", declared.routines), ..declared }
}

async fn with_cashier(case: &str, run: impl AsyncFnOnce(&mut PgConnection, &mut PgConnection) -> Result<(), Failed>) -> Result<(), Failed> {
    on(case, async |server| {
        stored(server, case, async |pool| {
            let mut owner = pool.acquire().await?;
            let mut cashier = pool.acquire().await?;
            sqlx::raw_sql("CREATE ROLE cashier; SET SESSION AUTHORIZATION cashier").execute(&mut *cashier).await?;
            run(&mut owner, &mut cashier).await
        })
        .await
    })
    .await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::newer_release(Change::Release)]
#[case::live_drift(Change::Drift)]
#[tokio::test]
async fn startup_preserves_retry_identity_until_explicit_reconciliation(#[case] change: Change) -> Result<(), Failed> {
    with_cashier("installation", async |owner, cashier| {
        let billing = Schema::new("billing").ok_or(JobsError::UnexpectedReply)?;
        assert_eq!((billing.install(owner).await?, billing.install(owner).await?), (true, false));
        let location = QueueLocation::Local { retention: PositiveDuration::week(), senders: vec!["cashier".to_owned()] };
        let queue = QueueDefinition { name: "receipts".to_owned(), stream: None, location };
        billing.define(&mut *owner, &queue).await?;
        sqlx::raw_sql("GRANT USAGE ON SCHEMA billing TO cashier; GRANT EXECUTE ON FUNCTION billing.send TO cashier").execute(&mut *owner).await?;
        match change {
            Change::Release => {
                let declared = billing.definition();
                let newer = Definition { routines: format!("{}{FOLDED_SEND}", declared.routines), ..declared };
                assert_eq!(reconcile(owner, &newer.schema_objects()).await?, SchemaChange::Repaired);
            }
            Change::Drift => {
                sqlx::raw_sql(FOLDED_SEND).execute(&mut *owner).await?;
            }
        }
        let mut send = async |key: &str, invoice: i32| billing.send(&mut *cashier, &queue.name, &NewJob::new(&invoice)?.with_key(key.to_owned())).await;
        let sent = send("Receipt-42", 42).await?;
        assert_eq!(send("RECEIPT-42", 42).await?, sent, "{change:?} folds case before startup");

        let startup = billing.install(owner).await;
        assert_eq!(send("RECEIPT-42", 42).await?, sent, "cashier retries after {change:?} and startup {startup:?}");
        assert_matches!(startup, Err(JobsError::Schema { source, .. }) if matches!(&*source, PostgresError::SchemaChanged { schema } if schema == "billing"));

        assert_eq!((billing.reconcile(owner).await?, billing.reconcile(owner).await?, billing.install(owner).await?), (SchemaChange::Repaired, SchemaChange::Unchanged, false));
        assert_eq!(send("receipt-42", 42).await?, sent, "the stored key keeps its receipt");
        let distinct = send("RECEIPT-42", 43).await?;
        let leased = sqlx::query_as::<_, (String, i32)>("SELECT id::text, message::text::int FROM billing.lease($1, 5, 3, '1 min', NULL) ORDER BY 2").bind(&queue.name).fetch_all(owner).await?;
        assert_eq!(leased, [(sent, 42), (distinct, 43)], "both receipts must be delivered once after {change:?}");
        Ok(())
    })
    .await
}

#[rstest]
#[case::missing_record("NULL::text", INSTALLATION_TABLE, Operation::Reconcile)]
#[case::app_revision_as_record("'654ad55b22eca2a65087686e0acc0aa60784ff9b'", INSTALLATION_TABLE, Operation::Reconcile)]
#[case::installations_of_another_type(JOBS_RECORD, "CREATE TABLE billing.installation (origin text PRIMARY KEY)", Operation::Reconcile)]
#[case::copied_record(JOBS_RECORD, "", Operation::Reconcile)]
#[case::copied_record_at_startup(JOBS_RECORD, "", Operation::Install)]
#[case::copied_record_as_its_owner(JOBS_RECORD, "", Operation::ReconcileOwned)]
#[tokio::test]
async fn an_application_schema_without_a_job_installation_is_refused_unchanged(#[case] record: &str, #[case] installation: &str, #[case] operation: Operation) -> Result<(), Failed> {
    with_cashier("invoice", async |owner, cashier| {
        sqlx::raw_sql(AssertSqlSafe(format!(
            "CREATE ROLE accountant; CREATE SCHEMA billing AUTHORIZATION accountant; SET ROLE accountant;
             CREATE TABLE billing.invoice (number int PRIMARY KEY, cents int NOT NULL); INSERT INTO billing.invoice VALUES (7, 1999);
             CREATE FUNCTION billing.digest(invoice int) RETURNS text LANGUAGE sql AS 'SELECT concat_ws('':'', number, cents) FROM billing.invoice WHERE number = $1';
             GRANT USAGE ON SCHEMA billing TO cashier; GRANT SELECT ON billing.invoice TO cashier; {installation}; RESET ROLE"
        )))
        .execute(&mut *owner)
        .await?;
        let comment = sqlx::query_scalar::<_, String>(AssertSqlSafe(format!("SELECT format('COMMENT ON SCHEMA billing IS %L', {record})"))).fetch_one(&mut *owner).await?;
        sqlx::raw_sql(AssertSqlSafe(comment)).execute(&mut *owner).await?;
        let relations = || sqlx::query_scalar::<_, String>("SELECT relname::text FROM pg_class WHERE relnamespace = 'billing'::regnamespace ORDER BY 1");
        let digest = || sqlx::query_scalar::<_, String>("SELECT billing.digest(7)");
        let before = relations().fetch_all(&mut *owner).await?;
        assert_eq!(digest().fetch_one(&mut *cashier).await?, "7:1999");

        let billing = Schema::new("billing").ok_or(JobsError::UnexpectedReply)?;
        let refusal = match operation {
            Operation::Install => billing.install(owner).await.err().map(Failed::from),
            Operation::Reconcile => billing.reconcile(owner).await.err().map(Failed::from),
            Operation::ReconcileOwned => reconcile_owned(owner, "accountant", &billing.definition().schema_objects()).await.err().map(Failed::from),
        };
        assert_matches!(digest().fetch_one(cashier).await.as_deref(), Ok("7:1999"), "{operation:?} with refusal {refusal:?}");
        assert_eq!(relations().fetch_all(owner).await?, before, "{operation:?} with refusal {refusal:?}");
        let source = match &refusal {
            Some(Failed::Worker(JobsError::Schema { source, .. })) => Some(source.as_ref()),
            Some(Failed::Postgres(source)) => Some(source),
            _ => None,
        };
        assert_matches!(source, Some(PostgresError::UnmanagedSchema { schema }) if schema == "billing", "{operation:?}");
        Ok(())
    })
    .await
}

#[rstest]
#[case::unrelated_name("total", "", Creator::SchemaOwner)]
#[case::overload_of_an_installed_routine("send", "", Creator::SchemaOwner)]
#[case::name_the_release_adds("refund", "", Creator::SchemaOwner)]
#[case::name_the_release_adds_from_another_role("refund", "", Creator::Cashier)]
#[case::signature_the_release_adds_from_another_role("refund", "job uuid DEFAULT NULL", Creator::Cashier)]
#[tokio::test]
async fn a_release_is_refused_before_it_replaces_an_application_function(#[case] function: &str, #[case] arguments: &str, #[case] creator: Creator) -> Result<(), Failed> {
    with_cashier("functions", async |owner, cashier| {
        let schema = Schema::default();
        let job = NewJob::new(&42)?.with_key("receipt".to_owned());
        let sent = schema.send(&mut *owner, "uploads", &job).await?;
        sqlx::query("GRANT USAGE, CREATE ON SCHEMA jobs TO cashier").execute(&mut *owner).await?;
        let connection = match creator {
            Creator::SchemaOwner => &mut *owner,
            Creator::Cashier => &mut *cashier,
        };
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE FUNCTION jobs.{function}({arguments}) RETURNS bigint LANGUAGE sql AS 'SELECT 1999::bigint'"))).execute(connection).await?;
        let answer = || sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!("SELECT jobs.{function}()")));
        assert_eq!(answer().fetch_one(&mut *cashier).await?, 1999);

        let repair = reconcile(owner, &refunding(REFUND).schema_objects()).await;
        assert_matches!(answer().fetch_one(cashier).await, Ok(1999), "jobs.{function}({arguments}) of {creator:?} after {repair:?}");
        assert_eq!(schema.send(owner, "uploads", &job).await?, sent);
        assert_matches!(repair, Err(PostgresError::Refused { subject, .. }) if subject.contains(function), "jobs.{function}({arguments}) of {creator:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_release_replaces_the_signature_its_predecessor_installed_and_keeps_queued_jobs() -> Result<(), Failed> {
    with_cashier("signature", async |owner, _| {
        let schema = Schema::default();
        assert_eq!(reconcile(owner, &refunding(EARLIER_REFUND).schema_objects()).await?, SchemaChange::Repaired);
        let job = NewJob::new(&42)?.with_key("receipt".to_owned());
        let sent = schema.send(&mut *owner, "uploads", &job).await?;
        let next = refunding(REFUND);
        let changes = (reconcile(owner, &next.schema_objects()).await?, reconcile(owner, &next.schema_objects()).await?);
        assert_eq!(changes, (SchemaChange::Repaired, SchemaChange::Unchanged));
        let signatures = sqlx::query_scalar::<_, String>("SELECT oid::regprocedure::text FROM pg_proc WHERE pronamespace = 'jobs'::regnamespace AND proname = 'refund'").fetch_all(&mut *owner).await?;
        assert_eq!((signatures.as_slice(), schema.send(owner, "uploads", &job).await?), (["jobs.refund(uuid)".to_owned()].as_slice(), sent));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_repair_leaves_an_application_aggregate_callable() -> Result<(), Failed> {
    with_cashier("aggregate", async |owner, cashier| {
        sqlx::raw_sql("CREATE AGGREGATE jobs.revenue(int) (SFUNC = int4pl, STYPE = int, INITCOND = '0'); GRANT USAGE ON SCHEMA jobs TO cashier").execute(&mut *owner).await?;
        let revenue = || sqlx::query_scalar::<_, i32>("SELECT jobs.revenue(cents) FROM unnest(ARRAY[1200, 799]) cents");
        assert_eq!(revenue().fetch_one(&mut *cashier).await?, 1999);
        let repair = reconcile(owner, &refunding(REFUND).schema_objects()).await;
        assert_matches!(revenue().fetch_one(cashier).await, Ok(1999), "after {repair:?}");
        assert_matches!(repair, Ok(SchemaChange::Repaired));
        Ok(())
    })
    .await
}
