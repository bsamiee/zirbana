use core::assert_matches;
use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;
use zirbana::errors::Subject;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_deployment::DeploymentError;
use zirbana_jobs::postgres::schema::{Definition, Schema};
use zirbana_jobs::{ErrorCode, JobsError};
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::roles::privileges::grant_schema;
use zirbana_postgres::schema::installation::{SchemaChange, reconcile};

use super::server::{login, sqlstate};
use crate::support::services::{LocalServices, credential, deployment_failure, endpoints, shared};

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "media_inbox";
const PRODUCER: &str = "notify_uploads";
const UNNAMED: &str = "SELECT last_scheduled_at = $1::timestamptz FROM jobs.enqueue_scheduled('uploads', '', $1::timestamptz)";
const NAMED: &str = "SELECT last_scheduled_at = $1::timestamptz FROM jobs.enqueue_scheduled('uploads', 'digest', $1::timestamptz)";
const RECOVERED: &str = "SELECT count(*) = 0 FROM jobs.recover_lease('uploads', ARRAY[uuidv7()], '1 min') WHERE $1::text IS NOT NULL";
const CATALOG: &str = "TABLE observed.catalog";
const ROWS: &str = "SELECT * FROM observed.rows()";

// --- [FIXTURES] ------------------------------------------------------------------------

const EARLIER: &str = r#"
DROP FUNCTION jobs.holds_records, jobs.recover_lease;
CREATE OR REPLACE FUNCTION jobs.enqueue_scheduled(queue_name text, schedule_name text, due timestamptz DEFAULT NULL) RETURNS TABLE (last_scheduled_at timestamptz, clock timestamptz) LANGUAGE sql AS $$
    WITH advanced AS (
        INSERT INTO jobs.schedule AS s (queue, name, last_scheduled_at) VALUES (queue_name, schedule_name, due)
        ON CONFLICT (queue, name) DO UPDATE SET last_scheduled_at = due WHERE s.last_scheduled_at < due RETURNING s.queue
    )
    SELECT jobs.enqueue(uuidv7(), a.queue, to_json(to_char(due AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), '{}', NULL, NULL, clock_timestamp()) FROM advanced a;
    SELECT s.last_scheduled_at, clock_timestamp() FROM jobs.schedule s WHERE s.queue = queue_name AND s.name = schedule_name
$$;
"#;

const OBSERVE: &str = "
CREATE SCHEMA observed;
CREATE VIEW observed.catalog (subject, held) AS
    WITH object (subject, definition, acl) AS (
        SELECT p.oid::regprocedure::text, md5(pg_get_functiondef(p.oid)), coalesce(p.proacl, acldefault('f', p.proowner)) FROM pg_proc p WHERE p.pronamespace = 'jobs'::regnamespace
        UNION ALL
        SELECT c.oid::regclass::text,
               (SELECT string_agg(concat_ws(' ', a.attname, format_type(a.atttypid, a.atttypmod)), ', ' ORDER BY a.attname)
                FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped),
               coalesce(c.relacl, acldefault('r', c.relowner))
        FROM pg_class c WHERE c.relnamespace = 'jobs'::regnamespace AND c.relkind IN ('r', 'p')
    )
    SELECT subject, concat_ws(' | ', definition, string_agg(concat_ws(' ', a.grantee::regrole, a.privilege_type), ', ' ORDER BY a.grantee::regrole::text, a.privilege_type))
    FROM object LEFT JOIN LATERAL aclexplode(acl) a ON true GROUP BY subject, definition;
CREATE FUNCTION observed.rows() RETURNS TABLE (subject text, held text) LANGUAGE plpgsql AS $$
DECLARE
    relation regclass;
BEGIN
    FOR relation IN SELECT c.oid FROM pg_class c WHERE c.relnamespace = 'jobs'::regnamespace AND c.relkind = 'r' LOOP
        RETURN QUERY EXECUTE format('SELECT %L, jsonb_strip_nulls(to_jsonb(stored))::text FROM %s stored', relation, relation);
    END LOOP;
END $$;
CREATE TABLE observed.declared AS TABLE observed.catalog;
";

const REFUSE_COMPLETING_GRANT: &str = "
CREATE FUNCTION observed.refuse_completing_grant() RETURNS event_trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS (TABLE observed.declared EXCEPT TABLE observed.catalog) THEN
        RAISE EXCEPTION 'this grant completes the declared catalog' USING ERRCODE = 'ZG001';
    END IF;
END $$;
CREATE EVENT TRIGGER refuse_completing_grant ON ddl_command_end WHEN TAG IN ('GRANT') EXECUTE FUNCTION observed.refuse_completing_grant();
";

async fn observed(admin: &mut PgConnection, source: &'static str) -> Result<BTreeSet<(String, String)>, sqlx::Error> { Ok(sqlx::query_as(source).fetch_all(admin).await?.into_iter().collect()) }

#[track_caller]
fn assert_unchanged(before: &BTreeSet<(String, String)>, after: &BTreeSet<(String, String)>, operation: &str) {
    assert_eq!([before - after, after - before], [const { BTreeSet::new() }; 2], "{operation} lost the first set and added the second");
}

async fn schedule(worker: &mut PgConnection, statement: &'static str, slot: &str) -> Result<bool, sqlx::Error> { sqlx::query_scalar(statement).bind(slot).fetch_one(worker).await }

async fn send(producer: &mut PgConnection) -> Result<Uuid, sqlx::Error> { sqlx::query_scalar("SELECT jobs.send('uploads', '42', 'receipt')").fetch_one(producer).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn connected_clients_keep_their_work_through_a_refused_upgrade_and_its_retry() -> Result<(), Box<dyn Error>> {
    let unsupported = "42883";
    let case = LocalServices::new("host-queue-upgrade").await?;
    let uploads = json!({"name": "uploads", "retention": "3d"});
    let apply = || case.apply(json!({"media": {"inbox": {"receive": {"queue": uploads}}}, "notify": {"uploads": {"queue": uploads}}}), shared(ResourceKind::Postgres, &[]));
    apply().await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
    let address = endpoints(&held)?;
    let open = async |role: &str| -> Result<PgConnection, Box<dyn Error>> { Ok(login(address.server, role, credential(&held, role, Generated::Password)?, DATABASE).await?) };
    let mover = engine_role(DATABASE, EngineRole::Mover);
    let mut admin = login(address.server, "postgres", address.password, DATABASE).await?;
    sqlx::raw_sql(OBSERVE).execute(&mut admin).await?;
    let declared = observed(&mut admin, CATALOG).await?;

    let current = Schema::default().definition();
    let previous = Definition { declaration: format!("{}{EARLIER}", current.declaration), ..current };
    let mut owner = open(&mover).await?;
    assert_eq!(reconcile(&mut owner, &previous.schema_objects()).await?, SchemaChange::Repaired, "install the previous declaration");
    owner.close().await?;
    let granted = BTreeMap::from([(DATABASE, Schema::WORKER), (PRODUCER, Schema::PRODUCER)]);
    grant_schema(&mut admin, "jobs", "zirbana", (&granted, &[])).await?;
    sqlx::raw_sql(REFUSE_COMPLETING_GRANT).execute(&mut admin).await?;

    let (mut worker, mut producer) = (open(DATABASE).await?, open(PRODUCER).await?);
    let [first, second, next, digest] = ["2026-11-30T03:00:00Z", "2026-12-01T03:00:00Z", "2026-12-02T03:00:00Z", "2026-11-30T05:00:00Z"];
    let sent = send(&mut producer).await?;
    let (leased, delivery) = sqlx::query_as::<_, (Uuid, Uuid)>("SELECT id, delivery FROM jobs.lease('uploads', ARRAY[uuidv7()], 5, '10 min', NULL)").fetch_one(&mut worker).await?;
    assert_eq!(leased, sent, "the worker leases the producer's upload");
    assert!(schedule(&mut worker, UNNAMED, first).await?, "the previous declaration schedules {first}");
    assert_eq!(sqlstate(schedule(&mut worker, RECOVERED, digest).await)?.as_deref(), Some(unsupported), "the previous declaration recovers no lease");

    let (catalog, serving) = (observed(&mut admin, CATALOG).await?, observed(&mut admin, ROWS).await?);
    let failure = deployment_failure(apply().await);
    assert_matches!(
        failure,
        Some(DeploymentError::At { subject: Subject::Declared(concerned), source: deref!(DeploymentError::Queues { database, source: JobsError::Store { code: ErrorCode::Refused, cause } }) })
            if concerned.to_string() == "app:media/queue:inbox" && database == DATABASE && cause.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("ZG001"),
        "deployment reports the refusal of the grant that completes the declared catalog"
    );
    assert_eq!(sqlstate(schedule(&mut worker, RECOVERED, digest).await)?.as_deref(), Some(unsupported), "the worker still meets the previous declaration after the refusal");
    assert_unchanged(&catalog, &observed(&mut admin, CATALOG).await?, "the refused upgrade");
    assert_unchanged(&serving, &observed(&mut admin, ROWS).await?, "the refused upgrade");
    for slot in [first, second] {
        assert!(schedule(&mut worker, UNNAMED, slot).await?, "the connected worker schedules {slot} after the refusal");
    }
    assert_eq!(send(&mut producer).await?, sent, "the producer repeats its key after the refusal");

    sqlx::raw_sql("DROP EVENT TRIGGER refuse_completing_grant").execute(&mut admin).await?;
    let accepted = observed(&mut admin, ROWS).await?;
    apply().await?;
    assert_unchanged(&declared, &observed(&mut admin, CATALOG).await?, "against a new installation, the retry");
    assert_unchanged(&accepted, &observed(&mut admin, ROWS).await?, "the retry");
    let callers = "SELECT rolname::text FROM pg_roles WHERE rolcanlogin AND NOT rolsuper AND has_function_privilege(oid, 'jobs.enqueue_scheduled'::regproc, 'EXECUTE') ORDER BY 1";
    assert_eq!(sqlx::query_scalar::<_, String>(callers).fetch_all(&mut admin).await?, [DATABASE, &mover], "logins that can schedule after the retry");
    for (statement, slot) in [(RECOVERED, digest), (UNNAMED, second), (UNNAMED, next), (NAMED, digest), (NAMED, digest)] {
        assert!(schedule(&mut worker, statement, slot).await?, "the connected worker schedules {slot} with {statement} after the retry");
    }
    assert_eq!(send(&mut producer).await?, sent, "the producer repeats its key after the retry");
    let completed = sqlx::query_scalar::<_, bool>("SELECT jobs.complete($1, $2)").bind(sent).bind(delivery).fetch_one(&mut worker).await?;
    assert!(completed, "delivery {delivery} from before the upgrade completes {sent}");
    let jobs = sqlx::query_as::<_, (Value, String)>("SELECT message, coalesce(outcome::text, 'waiting') FROM jobs.job").fetch_all(&mut admin).await?;
    let waiting = [first, second, next, digest].map(|slot| (json!(slot), "waiting".to_owned()));
    assert_eq!(jobs.into_iter().counts(), waiting.into_iter().chain([(json!(42), "done".to_owned())]).counts(), "one job for each slot and one for the upload");

    let finished = observed(&mut admin, ROWS).await?;
    apply().await?;
    assert_unchanged(&declared, &observed(&mut admin, CATALOG).await?, "another deployment");
    assert_unchanged(&finished, &observed(&mut admin, ROWS).await?, "another deployment");
    for client in [worker, producer, admin] {
        client.close().await?;
    }
    Ok(())
}
