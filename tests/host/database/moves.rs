use core::assert_matches;
use core::error::Error;
use core::iter::once;
use std::path::Path;
use std::process::Output;

use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool};
use tokio::process::Command;
use zirbana::errors::Subject;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::state::record::Instance;
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::schema::{Definition, Schema, StoredQueue};
use zirbana_jobs::{InitialPosition, JobsError, NewJob, Outcome, Postgres, Worker, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::schema::installation::{SchemaChange, reconcile};
use zirbana_postgres::{PostgresError, installation::LOCK_TIMEOUT};
use zirbana_postgres_tests::{login, options, sqlstate, until};

use crate::support::ENGINE;
use crate::support::endpoint::docker_host;
#[cfg(target_os = "linux")]
use crate::support::machine::{Machine, app, unrouted};
use crate::support::services::{LocalServices, credential, deployment_failure, postgres, shared};

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DATABASES]

const UPLOADS: &str = "uploads";

const EXPIRE: &str = "
UPDATE jobs.outbox SET acknowledged_at = acknowledged_at - interval '30 days';
UPDATE jobs.job SET finished_at = finished_at - interval '30 days';
SELECT jobs.delete_expired();
";

struct Database {
    app: PgPool,
    admin: PgPool,
    mover: PgConnectOptions,
}

impl Database {
    fn open(held: &Instance, name: &str) -> Result<Self, Box<dyn Error>> {
        let server = postgres(held)?;
        let role = engine_role(name, EngineRole::Mover);
        let mover = zirbana_postgres::Connection { user: &role, password: credential(held, &role, Generated::Password)?, database: name, ..server.administrator };
        let pool = |login| PgPoolOptions::new().max_connections(2).connect_lazy_with(login);
        Ok(Self {
            app: pool(options(server.administrator.port, name, credential(held, name, Generated::Password)?, name)),
            admin: pool(server.options(name)?),
            mover: mover.maintenance_options(LOCK_TIMEOUT)?,
        })
    }

    async fn send(&self, queue: &str, number: i32) -> Result<(), JobsError> { Schema::default().send(&self.app, queue, &NewJob::new(&number)?).await.map(drop) }

    fn worker(&self, queue: &str) -> Worker { Postgres::new(self.app.clone(), Schema::default()).queue(queue.to_owned(), WorkerConfig::default()) }

    async fn relay(&self, home: &Self, queue: &str) -> Result<(), Box<dyn Error>> {
        let stored = Schema::default().queues(&self.admin).await?;
        let destination = stored.get(queue).and_then(StoredQueue::destination).ok_or("a queue of another database")?;
        let relaying = OutboxRelay::new(self.mover.clone(), Schema::default()).with_destination(destination.to_owned(), home.mover.clone(), Schema::default()).spawn();
        let settled = format!(
            "NOT EXISTS (SELECT FROM jobs.outbox WHERE queue = '{queue}' AND acknowledged_at IS NULL)
             AND NOT EXISTS (SELECT FROM jobs.queue WHERE name = '{queue}' AND pruned_through > receipts_pruned_through)"
        );
        let outcome = until(&self.admin, settled).await;
        let failures = relaying.close().await;
        outcome.map_err(|late| format!("{late}, {failures:?}").into())
    }

    async fn expire(&self) -> Result<(), sqlx::Error> { sqlx::raw_sql(EXPIRE).execute(&self.admin).await.map(drop) }

    async fn access(&self, queue: &str) -> Result<[String; 2], sqlx::Error> {
        let send = sqlx::query("SELECT jobs.send($1, '0')").bind(queue).execute(&self.app).await;
        let lease = sqlx::query("SELECT FROM jobs.lease($1, ARRAY[]::uuid[], 5, '1 min', NULL)").bind(queue).execute(&self.app).await;
        Ok([sqlstate(send)?, sqlstate(lease)?].map(|refusal| refusal.unwrap_or_else(|| "00000".to_owned())))
    }

    async fn uploads(&self) -> Result<(Option<String>, bool, Vec<i32>), sqlx::Error> {
        let uploads = sqlx::query_as(
            "SELECT split_part(remote_database, '/', 2), retired, ARRAY(
                 SELECT (message #>> '{}')::int FROM jobs.outbox WHERE acknowledged_at IS NULL
                 UNION ALL SELECT (message #>> '{}')::int FROM jobs.job WHERE finished_at IS NULL ORDER BY 1)
             FROM jobs.queue WHERE name = $1",
        );
        uploads.bind(UPLOADS).fetch_one(&self.admin).await
    }
}

async fn handled(worker: &Worker, count: usize) -> Result<Vec<i32>, Box<dyn Error>> {
    let mut numbers = Vec::new();
    while numbers.len() < count {
        let delivery = work(worker).await?;
        numbers.push(delivery.envelope().decode()?);
        delivery.complete(Outcome::Completed).await?;
    }
    Ok(numbers)
}

async fn administered(server: &mut PgConnection, statements: &[&'static str]) -> Result<(), sqlx::Error> {
    for &statement in statements {
        sqlx::query(statement).execute(&mut *server).await?;
    }
    Ok(())
}

fn uploads() -> Value { json!({"name": UPLOADS, "retention": "3d"}) }

fn database_request() -> Value { json!({"postgres": {}}) }

// --- [HOMES]

const MEDIA: (&str, &str) = ("media", "db");
const SPARE: (&str, &str) = ("media", "spare");
const ARCHIVE: (&str, &str) = ("archive", "db");

const TAKE_POINT: &[&str] = &[
    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = 'api_db'",
    "CREATE DATABASE api_point TEMPLATE api_db OWNER api_db",
    "DO $$ BEGIN
         EXECUTE (SELECT format('COMMENT ON DATABASE api_point IS %L', shobj_description(oid, 'pg_database')) FROM pg_database WHERE datname = 'api_db');
     END $$",
    "UPDATE pg_database SET datacl = (SELECT datacl FROM pg_database WHERE datname = 'api_db') WHERE datname = 'api_point'",
];
const RETURN_TO_POINT: &[&str] = &["DROP DATABASE api_db WITH (FORCE)", "ALTER DATABASE api_point RENAME TO api_db"];

struct Backend {
    case: LocalServices,
    api: Database,
    media: Database,
    archive: Database,
}

impl Backend {
    async fn homes(&self) -> Result<[(Option<String>, bool, Vec<i32>); 3], sqlx::Error> { Ok([self.api.uploads().await?, self.media.uploads().await?, self.archive.uploads().await?]) }

    async fn refused(&self, receiver: (&str, &str), holders: &[&str]) -> Result<(), Box<dyn Error>> {
        let before = self.homes().await?;
        let refusal = deployment_failure(place(&self.case, Some(receiver)).await);
        let named = match &refusal {
            Some(DeploymentError::At { source: deref!(DeploymentError::Shared(deref!(DeploymentError::Unsupported { reason, .. }))), .. }) =>
                ["api_db", "media_db", "media_spare", "archive_db"].into_iter().filter(|home| reason.contains(home)).collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        assert_eq!(named, holders, "homes that hold uploads back from {receiver:?}, answered {refusal:?}");
        assert_eq!(self.homes().await?, before, "uploads after a refused move to {receiver:?}");
        Ok(())
    }
}

async fn place(case: &LocalServices, receiver: Option<(&str, &str)>) -> Result<(), Box<dyn Error>> {
    let inbox = |app| receiver.filter(|(selected, _)| *selected == app).map(|(_, key)| ("inbox", json!({"receive": {"queue": uploads(), "database": key}})));
    let apps = json!({
        "api": Value::from_iter(once(("db", database_request())).chain(receiver.map(|_| (UPLOADS, json!({"queue": uploads()}))))),
        "media": Value::from_iter([("db", database_request()), ("spare", database_request())].into_iter().chain(inbox("media"))),
        "archive": Value::from_iter(once(("db", database_request())).chain(inbox("archive")))
    });
    case.apply(apps, shared(ResourceKind::Postgres, &[])).await
}

// --- [UPGRADE]

const FORMER: &str = "
drop function jobs.holds_records, jobs.recover_lease;
create function jobs.recover_lease(name text) returns timestamptz language sql as 'select null::timestamptz';
";

const REFUSE_GRANT: &str = "
GRANT EXECUTE ON FUNCTION jobs.recover_lease TO media_inbox;
CREATE SCHEMA observed;
CREATE FUNCTION observed.refuse() RETURNS event_trigger LANGUAGE plpgsql AS $$
BEGIN
    IF has_function_privilege('media_inbox', to_regprocedure('jobs.recover_lease(text, uuid[], interval, text)'), 'EXECUTE') THEN RAISE EXCEPTION 'refused'; END IF;
END $$;
CREATE EVENT TRIGGER refusing ON ddl_command_end WHEN TAG IN ('GRANT') EXECUTE FUNCTION observed.refuse();
";

const RECOVER: &str = "SELECT jobs.recover_lease('uploads')";
const RECOVER_BY_REQUEST: &str = "SELECT jobs.recover_lease('uploads', ARRAY[uuidv7()], '1 min')";

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_queue_moves_once_no_home_holds_its_work_and_each_send_is_handled_once_through_withdrawal_and_restore() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-moves").await?;
    for receiver in [ARCHIVE, MEDIA] {
        place(&case, Some(receiver)).await?;
    }
    let held = case.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
    let backend = Backend { case, api: Database::open(&held, "api_db")?, media: Database::open(&held, "media_db")?, archive: Database::open(&held, "archive_db")? };
    let Backend { api, media, archive, .. } = &backend;
    let mut server = PgConnection::connect_with(&postgres(&held)?.options("postgres")?).await?;

    api.send(UPLOADS, 1).await?;
    backend.refused(SPARE, &["api_db"]).await?;
    place(&backend.case, None).await?;
    backend.refused(ARCHIVE, &["api_db"]).await?;
    place(&backend.case, Some(MEDIA)).await?;
    api.send(UPLOADS, 2).await?;

    administered(&mut server, TAKE_POINT).await?;
    api.relay(media, UPLOADS).await?;
    assert_eq!(handled(&media.worker(UPLOADS), 2).await?, [1, 2], "uploads sent before and after the withdrawal");
    media.expire().await?;
    administered(&mut server, RETURN_TO_POINT).await?;
    backend.refused(ARCHIVE, &["api_db", "media_db"]).await?;

    api.send(UPLOADS, 3).await?;
    api.relay(media, UPLOADS).await?;
    api.expire().await?;
    api.relay(media, UPLOADS).await?;
    let worker = media.worker(UPLOADS);
    let running = work(&worker).await?;
    assert_eq!(running.envelope().decode::<i32>()?, 3, "the restored source sends 1 and 2 again, and their receipts drop them");
    backend.refused(ARCHIVE, &["media_db"]).await?;
    running.complete(Outcome::Completed).await?;
    drop(worker);
    backend.refused(ARCHIVE, &["media_db"]).await?;
    place(&backend.case, None).await?;

    let drained = backend.homes().await?;
    administered(&mut server, &["ALTER DATABASE media_db ALLOW_CONNECTIONS false"]).await?;
    let unread = deployment_failure(place(&backend.case, Some(ARCHIVE)).await);
    administered(&mut server, &["ALTER DATABASE media_db ALLOW_CONNECTIONS true"]).await?;
    assert_matches!(&unread, Some(DeploymentError::At { source: deref!(DeploymentError::Shared(deref!(DeploymentError::Postgres(PostgresError::Session { database, .. })))), .. }) if database == "media_db");
    assert_eq!(backend.homes().await?, drained, "uploads after a move past a home that cannot be read");

    place(&backend.case, Some(ARCHIVE)).await?;
    api.send(UPLOADS, 4).await?;
    api.relay(archive, UPLOADS).await?;
    assert_eq!(handled(&archive.worker(UPLOADS), 1).await?, [4], "uploads at the home they moved to");
    let moved = [(Some("archive_db".to_owned()), false, Vec::new()), (None, true, Vec::new()), (None, false, Vec::new())];
    assert_eq!(backend.homes().await?, moved, "destination, retirement and open uploads of api_db, media_db and archive_db");
    server.close().await?;
    Ok(())
}

#[tokio::test]
async fn an_app_whose_queue_is_withdrawn_keeps_its_access_until_the_last_job_is_done_and_its_other_queues_after_it() -> Result<(), Box<dyn Error>> {
    const JOBS: &str = "api_jobs";
    const EVENTS: &str = "api_events";
    let case = LocalServices::new("host-withdrawal").await?;
    let events = || json!({"stream": {"retention": "5d"}});
    let serving = json!({
        "api": {"db": database_request(), "events": events(), "jobs": {"queue": {"retention": "3d"}}, "uploads": {"queue": uploads()}},
        "media": {"db": database_request(), "inbox": {"receive": {"queue": uploads(), "database": "db"}}}
    });
    case.apply(serving, shared(ResourceKind::Postgres, &[])).await?;
    let apps = |draft: Option<Value>| {
        let kept = [("api", json!({"db": database_request(), "events": events()})), ("media", json!({"db": database_request()}))];
        Value::from_iter(kept.into_iter().chain(draft.map(|resources| ("draft", resources))))
    };
    let withdraw = || case.apply(apps(None), shared(ResourceKind::Postgres, &[]));
    let held = case.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
    let (api, media, stream) = (Database::open(&held, "api_db")?, Database::open(&held, "media_db")?, Database::open(&held, EVENTS)?);
    let relays = async || sqlx::query_as::<_, (String, i32)>("SELECT rolname::text, rolconnlimit FROM pg_roles WHERE rolcanlogin AND rolname LIKE '%\\_mover' ORDER BY 1").fetch_all(&api.admin).await;
    let limits = relays().await?;
    for (queue, number) in [(UPLOADS, 1), (JOBS, 1), (JOBS, 2)] {
        api.send(queue, number).await?;
    }
    let publisher = api.worker(JOBS);
    let running = work(&publisher).await?;

    let refused = case.apply(apps(Some(json!({"db": {"postgres": {"structure": "./absent"}}}))), shared(ResourceKind::Postgres, &[])).await;
    let absent = Subject::Declared("app:draft/database:db".parse()?);
    assert_matches!(deployment_failure(refused), Some(DeploymentError::At { subject, .. }) if subject == absent);
    for deployment in ["the withdrawal", "a second deployment"] {
        assert_eq!(relays().await?, limits, "relays that may log in, and their sessions, before {deployment}");
        withdraw().await?;
        let access = [api.access(UPLOADS).await?, api.access(JOBS).await?, media.access(UPLOADS).await?];
        assert_eq!(access, [["JB006", "JB005"], ["JB006", "00000"], ["JB006", "00000"]], "sending and leasing after {deployment}, with an upload still at api_db");
        assert_eq!(relays().await?, limits, "sessions each relay may open after {deployment}, with an upload still to carry");
    }
    running.complete(Outcome::Completed).await?;
    api.send(EVENTS, 1).await?;
    api.relay(&media, UPLOADS).await?;
    let receiver = media.worker(UPLOADS);
    let late = work(&receiver).await?;
    assert_eq!(late.envelope().decode::<i32>()?, 1, "the upload that reached its home after the withdrawal");

    withdraw().await?;
    late.complete(Outcome::Completed).await?;
    assert_eq!(handled(&publisher, 1).await?, [2], "the job that waited through three deployments");
    drop((receiver, publisher));

    withdraw().await?;
    assert_eq!([api.access(JOBS).await?, media.access(UPLOADS).await?], [["42501"; 2]; 2], "sending and leasing once each queue is drained");
    api.send(EVENTS, 2).await?;
    api.relay(&stream, EVENTS).await?;
    let reader = Postgres::new(stream.app.clone(), Schema::default()).stream(EVENTS.to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    assert_eq!(handled(&reader, 2).await?, [1, 2], "events sent while the queues drained and afterwards");
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_withdrawn_sender_loses_its_relay_login_after_the_last_route_drains() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("outbox-withdrawal").await?;
    let api = app("api", &json!({"db": database_request(), "uploads": {"queue": uploads()}}), &json!({"serve": unrouted("api")}));
    let media = app("media", &json!({"db": database_request(), "inbox": {"receive": {"queue": uploads(), "database": "db"}}}), &json!({"serve": unrouted("media")}));
    let environment = |apps: &[&str]| json!({"instances": [{"id": "instance:rows", "service": "postgres", "serves": apps}]});
    machine.define(&json!([api, media]), &environment(&["app:api", "app:media"]))?;
    machine.converge().await?;
    let enabled = async || {
        let mover = engine_role("api_db", EngineRole::Mover);
        let mut server = machine.postgres("postgres").await?;
        Ok::<_, Box<dyn Error>>(sqlx::query_scalar::<_, bool>("SELECT rolcanlogin FROM pg_roles WHERE rolname = $1").bind(mover).fetch_one(&mut server).await?)
    };
    let publishing = enabled().await?;
    machine.define(&json!([media]), &environment(&["app:media"]))?;
    machine.converge().await?;
    machine.converge().await?;
    assert_eq!([publishing, enabled().await?], [true, false]);
    Ok(())
}

#[tokio::test]
async fn a_recorded_database_that_was_dropped_by_hand_is_named_by_the_next_command_that_relays() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-dropped").await?;
    let media = json!({"db": database_request(), "inbox": {"receive": {"queue": uploads(), "database": "db"}}});
    let (whole, left) = (json!({"api": {"db": database_request(), "uploads": {"queue": uploads()}}, "media": media}), json!({"media": media}));
    for resources in [&whole, &left] {
        case.apply(resources.clone(), shared(ResourceKind::Postgres, &[])).await?;
    }
    let definition = case.document(&left, &shared(ResourceKind::Postgres, &[]));
    fs_err::write(case.host.root.join("backend.ts"), format!("export default {definition};\n"))?;
    fs_err::create_dir(case.host.root.join("media"))?;
    fs_err::create_dir(case.host.root.join("node_modules"))?;
    fs_err::os::unix::fs::symlink(Path::new(env!("CARGO_MANIFEST_DIR")).with_file_name("sdks/typescript/zirbana"), case.host.root.join("node_modules/zirbana"))?;
    let relayed = async || -> Result<String, Box<dyn Error>> {
        let mut command = Command::new(ENGINE);
        command.args(["exec", "app:media", "--", "true"]).current_dir(&case.host.root).env("HOME", &case.host.home).env("DOCKER_HOST", docker_host()?).env("ZIRBANA_LOG", "warn");
        let Output { status, stderr, .. } = command.output().await?;
        let told = String::from_utf8(stderr)?;
        status.exit_ok().map_err(|error| format!("{error}\n{told}"))?;
        Ok(told)
    };
    let before = relayed().await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
    sqlx::raw_sql("DROP DATABASE api_db WITH (FORCE)").execute(&mut PgConnection::connect_with(&postgres(&held)?.options("postgres")?).await?).await?;
    let after = relayed().await?;
    assert_eq!([&before, &after].map(|told| [told.contains("api_db"), told.contains("media_db")]), [[false; 2], [true, false]], "{before}\n{after}");
    Ok(())
}

#[tokio::test]
async fn a_server_that_leaves_with_its_queue_runs_until_it_has_the_uploads_sent_to_it() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-awaited").await?;
    let receiving = json!({"db": database_request(), "inbox": {"receive": {"queue": uploads(), "database": "db"}}});
    case.apply(json!({"api": {"db": database_request(), "uploads": {"queue": uploads()}}, "media": receiving}), json!({})).await?;
    let held = case.recorded().await?;
    let on = |database: &str| held.iter().find(|(_, server)| server.shares.contains_key(database)).ok_or("a server without a record");
    let ((_, sender), (name, home)) = (on("api_db")?, on("media_db")?);
    let (api, media, unit) = (Database::open(sender, "api_db")?, Database::open(home, "media_db")?, case.project.container_name(name));
    let left = async || -> Result<bool, Box<dyn Error>> {
        case.apply(json!({"api": {"db": database_request()}}), json!({})).await?;
        Ok(case.docker.container(&unit).await?.is_some())
    };
    api.send(UPLOADS, 1).await?;
    assert!(left().await?, "api_db still holds an upload for the server");
    api.relay(&media, UPLOADS).await?;
    assert_eq!(handled(&media.worker(UPLOADS), 1).await?, [1], "the upload sent before the server left the definition");
    assert!(!left().await?, "nothing is on its way to the server any more");
    Ok(())
}

#[tokio::test]
async fn a_home_on_another_server_keeps_room_for_the_relay_of_a_sender_that_was_withdrawn() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-servers").await?;
    let apps = |sends: bool| {
        let api = once(("db", database_request())).chain(sends.then(|| (UPLOADS, json!({"queue": uploads()}))));
        json!({"api": Value::from_iter(api), "media": {"db": database_request(), "inbox": {"receive": {"queue": uploads(), "database": "db"}}}})
    };
    case.apply(apps(true), json!({})).await?;
    let held = case.recorded().await?;
    let on = |name: &str| Database::open(held.values().find(|server| server.shares.contains_key(name)).ok_or("a server without a record")?, name);
    let (api, media) = (on("api_db")?, on("media_db")?);
    assert_eq!(held.len(), 2, "one server for each database");
    let room = async || sqlx::query_scalar::<_, i32>("SELECT rolconnlimit FROM pg_roles WHERE rolname = 'media_db_mover'").fetch_one(&media.admin).await;
    let serving = room().await?;
    api.send(UPLOADS, 1).await?;
    case.apply(apps(false), json!({})).await?;
    assert_eq!(room().await?, serving, "sessions at media_db while api_db still holds an upload");
    api.relay(&media, UPLOADS).await?;
    assert_eq!(handled(&media.worker(UPLOADS), 1).await?, [1], "the upload sent before the withdrawal");
    Ok(())
}

#[tokio::test]
async fn an_upgrade_refused_at_a_grant_leaves_the_former_definition_serving_and_the_next_deployment_finishes_it() -> Result<(), Box<dyn Error>> {
    const INBOX: &str = "media_inbox";
    const PRODUCER: &str = "notify_uploads";
    let case = LocalServices::new("host-upgrade").await?;
    let deploy = || case.apply(json!({"media": {"inbox": {"receive": {"queue": uploads()}}}, "notify": {"uploads": {"queue": uploads()}}}), shared(ResourceKind::Postgres, &[]));
    deploy().await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
    let inbox = Database::open(&held, INBOX)?;
    let mut producer = login(postgres(&held)?.administrator.port, PRODUCER, credential(&held, PRODUCER, Generated::Password)?, INBOX).await?;

    let current = Schema::default().definition();
    let former = Definition { declaration: format!("{}{FORMER}", current.declaration), ..current };
    let mut owner = PgConnection::connect_with(&inbox.mover).await?;
    assert_eq!(reconcile(&mut owner, &former.schema_objects()).await?, SchemaChange::Repaired, "installing the former definition");
    owner.close().await?;
    sqlx::raw_sql(REFUSE_GRANT).execute(&inbox.admin).await?;

    let (schema, waiting) = (Schema::default(), NewJob::new(&2)?.with_key("receipt".to_owned()));
    schema.send(&mut producer, UPLOADS, &NewJob::new(&1)?).await?;
    let worker = inbox.worker(UPLOADS);
    let running = work(&worker).await?;
    let sent = schema.send(&mut producer, UPLOADS, &waiting).await?;

    let refusal = deployment_failure(deploy().await);
    assert_matches!(
        &refusal,
        Some(DeploymentError::At { source: deref!(DeploymentError::Shared(deref!(DeploymentError::Queues { database, source: JobsError::Store { cause, .. } }))), .. })
            if database == INBOX && cause.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("P0001")
    );
    let recovered = async |statement: &'static str| sqlstate(sqlx::query(statement).execute(&inbox.app).await);
    assert_eq!([recovered(RECOVER).await?, recovered(RECOVER_BY_REQUEST).await?], [None, Some("42883".to_owned())], "functions of the former definition after the refusal");
    assert_eq!(schema.send(&mut producer, UPLOADS, &waiting).await?, sent, "a repeated send after the refusal");

    sqlx::raw_sql("DROP EVENT TRIGGER refusing").execute(&inbox.admin).await?;
    deploy().await?;
    assert_eq!(schema.send(&mut producer, UPLOADS, &waiting).await?, sent, "a repeated send after the upgrade");
    running.complete(Outcome::Completed).await?;
    assert_eq!(handled(&worker, 1).await?, [2], "the job that waited through the upgrade");
    assert_eq!(recovered(RECOVER_BY_REQUEST).await?, None, "a function of the new definition by the worker");
    assert_eq!(sqlstate(sqlx::query(RECOVER_BY_REQUEST).execute(&mut producer).await)?.as_deref(), Some("42501"), "that function by the producer");
    producer.close().await?;
    Ok(())
}
