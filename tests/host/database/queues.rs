use core::assert_matches;
use core::error::Error;
use core::iter;
use std::collections::BTreeMap;
use std::io;
use std::process::{Output, Stdio};

use itertools::Itertools;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool};
use sysexits::ExitCode;
use zirbana::decoding::read;
use zirbana_deployment::requests::queues::{DatabaseReport, QueueReport, QueueState};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::record::Instance;
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::schema::{Definition, Schema, StoredQueue};
use zirbana_jobs::{DeadLetter, InitialPosition, JobsError, NewJob, Occurrence, Outcome, Postgres, Worker, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::installation::LOCK_TIMEOUT;
use zirbana_postgres::schema::installation::{SchemaChange, reconcile};
use zirbana_postgres_tests::{login, options, sqlstate, until};

use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::services::{credential, database_server, postgres};
use crate::support::{signal_worker, succeeded};

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DATABASES]

const EXPORTS: &str = "exports";
const INBOX: &str = "media_inbox";
const JOBS: &str = "api_jobs";
const UPLOADS: &str = "uploads";

const EXPIRE: &str = "
UPDATE jobs.outbox SET acknowledged_at = acknowledged_at - interval '30 days';
UPDATE jobs.job SET finished_at = finished_at - interval '30 days';
SELECT jobs.delete_expired(ARRAY(SELECT name FROM jobs.queue), 1000);
";

struct Database {
    app: PgPool,
    admin: PgPool,
    mover: PgConnectOptions,
}

impl Database {
    fn recorded(state: &Snapshot, name: &str) -> Result<Self, Box<dyn Error>> {
        Self::at(state.services.instances.values().find(|server| server.shares.contains_key(name)).ok_or_else(|| format!("no server is recorded for {name}"))?, name)
    }

    fn at(held: &Instance, name: &str) -> Result<Self, Box<dyn Error>> {
        let (server, role) = (postgres(held)?, engine_role(name, EngineRole::Mover));
        let mover = zirbana_postgres::Connection { user: &role, password: credential(held, &role, Generated::Password)?, database: name, ..server.administrator };
        let pool = |login| PgPoolOptions::new().max_connections(2).connect_lazy_with(login);
        Ok(Self {
            app: pool(options(server.administrator.port, name, credential(held, name, Generated::Password)?, name)),
            admin: pool(server.options(name)?),
            mover: mover.maintenance_options(LOCK_TIMEOUT)?,
        })
    }

    async fn send(&self, queue: &str, number: i32) -> Result<(), JobsError> { Schema::default().queue(queue).typed().send(&self.app, &NewJob::new(&number)?).await.map(drop) }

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
            "SELECT split_part(destination, '/', 2), retired, ARRAY(
                 SELECT (message #>> '{}')::int FROM jobs.outbox WHERE acknowledged_at IS NULL
                 UNION ALL SELECT (message #>> '{}')::int FROM jobs.job WHERE finished_at IS NULL ORDER BY 1)
             FROM jobs.queue WHERE name = $1",
        );
        uploads.bind(UPLOADS).fetch_one(&self.admin).await
    }
}

async fn administrator(state: &Snapshot) -> Result<PgConnection, Box<dyn Error>> { Ok(PgConnection::connect_with(&postgres(database_server(state)?)?.options("postgres")?).await?) }

async fn handled(worker: &Worker, count: usize) -> Result<Vec<i32>, Box<dyn Error>> {
    let mut numbers = Vec::new();
    while numbers.len() < count {
        let delivery = work(worker).await?;
        numbers.push(delivery.envelope().decode()?);
        delivery.complete(Outcome::Completed).await?;
    }
    Ok(numbers)
}

// --- [DEFINITIONS]

fn app(name: &str, resources: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    json!({ "id": format!("app:{name}"), "source": { "node": { "path": format!("./{name}") } }, "resources": resources.into_iter().collect::<Value>() })
}

fn database() -> (&'static str, Value) { ("db", json!({ "postgres": {} })) }

fn sending(queue: &'static str) -> (&'static str, Value) { (queue, json!({ "queue": { "name": queue, "keep": "3d" } })) }

fn receiving(queue: &str) -> (&'static str, Value) { ("inbox", json!({ "receive": { "queue": { "name": queue, "keep": "3d" } } })) }

fn define(backend: &Checkout, apps: &[Value], servers: &[Value]) -> io::Result<()> {
    let main = json!({ "service": "postgres", "id": "instance:main" });
    backend.define(&json!({ "apps": apps, "local": { "instances": iter::once(&main).chain(servers).collect::<Vec<_>>() } }))
}

fn received_by(backend: &Checkout, receiver: Option<&str>) -> io::Result<()> {
    let home = |name: &str| app(name, iter::once(database()).chain(receiver.filter(|receiver| *receiver == name).map(|_| receiving(UPLOADS))));
    define(backend, &[app("api", iter::once(database()).chain(receiver.map(|_| sending(UPLOADS)))), home("media"), home("archive")], &[])
}

async fn received_from_notify(backend: &Checkout) -> Result<(Database, PgConnection), Box<dyn Error>> {
    define(backend, &[app("media", [receiving(UPLOADS)]), app("notify", [sending(UPLOADS)])], &[])?;
    backend.converge().await?;
    let state = backend.state().await?;
    let server = database_server(&state)?;
    let producer = login(postgres(server)?.administrator.port, "notify_uploads", credential(server, "notify_uploads", Generated::Password)?, INBOX).await?;
    Ok((Database::recorded(&state, INBOX)?, producer))
}

// --- [UPGRADES]

const FORMER: &str = "
drop function jobs.holds_records, jobs.recover_lease;
create function jobs.recover_lease(name text) returns timestamptz language sql as 'select null::timestamptz';
";

const REFUSE_GRANT: &str = "
GRANT EXECUTE ON FUNCTION jobs.recover_lease TO media_inbox;
CREATE SCHEMA observed;
CREATE FUNCTION observed.refuse() RETURNS event_trigger LANGUAGE plpgsql AS $$
BEGIN
    IF has_function_privilege('media_inbox', to_regprocedure('jobs.recover_lease(text, uuid[], interval, text)'), 'EXECUTE') THEN RAISE EXCEPTION 'granted too early'; END IF;
END $$;
CREATE EVENT TRIGGER refusing ON ddl_command_end WHEN TAG IN ('GRANT') EXECUTE FUNCTION observed.refuse();
";

const RECOVER: &str = "SELECT jobs.recover_lease('uploads')";
const RECOVER_BY_REQUEST: &str = "SELECT jobs.recover_lease('uploads', ARRAY[uuidv7()], '1 min')";

// --- [TESTS] ---------------------------------------------------------------------------

// --- [MOVES]

#[tokio::test]
async fn a_queue_goes_on_at_its_next_receiver_with_all_it_held_once_its_running_handler_is_done() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "moves")?;
    received_by(&backend, Some("media"))?;
    backend.converge().await?;
    let state = backend.state().await?;
    let [api, media] = [Database::recorded(&state, "api_db")?, Database::recorded(&state, "media_db")?];
    for number in 1..=3 {
        api.send(UPLOADS, number).await?;
    }
    api.relay(&media, UPLOADS).await?;
    let worker = media.worker(UPLOADS);
    let running = work(&worker).await?;

    received_by(&backend, Some("archive"))?;
    let finishing = async {
        until(&media.admin, "EXISTS (SELECT FROM jobs.queue WHERE name = 'uploads' AND moving IS NOT NULL)").await?;
        api.send(UPLOADS, 4).await?;
        running.complete(Outcome::Completed).await?;
        Ok::<_, Box<dyn Error>>(())
    };
    let (applied, finished) = tokio::join!(backend.converge(), finishing);
    finished.and(applied)?;
    drop(worker);

    let archive = Database::recorded(&backend.state().await?, "archive_db")?;
    let receiver = archive.worker(UPLOADS);
    assert_eq!(handled(&receiver, 3).await?, [2, 3, 4], "uploads that waited at the former home, and one sent while it closed");
    api.send(UPLOADS, 5).await?;
    api.relay(&archive, UPLOADS).await?;
    assert_eq!(handled(&receiver, 1).await?, [5], "an upload at the new home");
    backend.converge().await?;
    let moved = [(Some("archive_db".to_owned()), false, Vec::new()), (Some("archive_db".to_owned()), true, Vec::new()), (None, false, Vec::new())];
    assert_eq!([api.uploads().await?, media.uploads().await?, archive.uploads().await?], moved, "destination, retirement and open uploads at the sender, the former home and the new one");
    Ok(())
}

#[tokio::test]
async fn a_move_killed_while_the_queue_closes_and_again_after_the_copy_is_finished_by_the_next_apply() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "killed")?;
    received_by(&backend, Some("media"))?;
    backend.converge().await?;
    let state = backend.state().await?;
    let [api, media] = [Database::recorded(&state, "api_db")?, Database::recorded(&state, "media_db")?];
    for number in 1..=3 {
        api.send(UPLOADS, number).await?;
    }
    api.relay(&media, UPLOADS).await?;
    let worker = media.worker(UPLOADS);
    let running = work(&worker).await?;
    let kill_once_moving = async |home: &Database| {
        let mut applying = backend.engine(&["apply"])?.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        until(&home.admin, "EXISTS (SELECT FROM jobs.queue WHERE name = 'uploads' AND stored AND moving IS NOT NULL)").await?;
        signal_worker(&applying, Signal::KILL)?;
        applying.wait().await?;
        Ok::<_, Box<dyn Error>>(())
    };

    received_by(&backend, Some("archive"))?;
    kill_once_moving(&media).await?;
    api.send(UPLOADS, 4).await?;
    running.complete(Outcome::Completed).await?;
    drop(worker);

    let archive = Database::recorded(&backend.state().await?, "archive_db")?;
    let mut holding = media.admin.begin().await?;
    sqlx::query("SELECT FROM jobs.job WHERE queue = 'uploads' AND finished_at IS NULL FOR UPDATE").execute(&mut *holding).await?;
    kill_once_moving(&archive).await?;
    holding.rollback().await?;
    media.send(UPLOADS, 5).await?;

    backend.converge().await?;
    let uploads = handled(&archive.worker(UPLOADS), 4).await?.into_iter().sorted().collect_vec();
    assert_eq!(uploads, [2, 3, 4, 5], "uploads that waited, one sent while the queue closed and one sent at the former home after the copy");
    assert_eq!(archive.uploads().await?, (None, false, Vec::new()), "uploads that arrived twice");
    Ok(())
}

#[tokio::test]
async fn a_stream_goes_to_another_server_with_its_records_and_the_position_of_its_readers() -> Result<(), Box<dyn Error>> {
    const EVENTS: &str = "api_events";
    let backend = Checkout::new(&local_docker().await?, "streams")?;
    let api = || app("api", [database(), ("events", json!({ "stream": { "keep": "5d" } }))]);
    define(&backend, &[api()], &[])?;
    backend.converge().await?;
    let state = backend.state().await?;
    let [api_db, former] = [Database::recorded(&state, "api_db")?, Database::recorded(&state, EVENTS)?];
    let reader = |home: &Database| Postgres::new(home.app.clone(), Schema::default()).stream(EVENTS.to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    for number in 1..=2 {
        api_db.send(EVENTS, number).await?;
    }
    api_db.relay(&former, EVENTS).await?;
    assert_eq!(handled(&reader(&former), 1).await?, [1], "the first event at the former server");

    define(&backend, &[api()], &[json!({ "service": "stream", "id": "instance:vault", "serves": ["app:api"] })])?;
    backend.converge().await?;
    let state = backend.state().await?;
    let (_, vault) = state.services.instances.iter().find(|(name, _)| name.to_string() == "vault").ok_or("the server of the stream is recorded")?;
    let next = Database::at(vault, EVENTS)?;
    api_db.send(EVENTS, 3).await?;
    api_db.relay(&next, EVENTS).await?;
    assert_eq!(handled(&reader(&next), 2).await?, [2, 3], "the event its readers had not read, and one sent after the move");
    former.app.close().await;
    former.admin.close().await;
    backend.converge().await?;
    let left = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_database WHERE datname = 'api_events'").fetch_one(&api_db.admin).await?;
    assert_eq!(left, 0, "databases of the stream at its former server");
    Ok(())
}

#[tokio::test]
async fn a_withdrawn_queue_goes_to_no_other_database_while_the_one_with_its_job_cannot_be_read() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "unread")?;
    received_by(&backend, Some("media"))?;
    backend.converge().await?;
    let state = backend.state().await?;
    let [api, media] = [Database::recorded(&state, "api_db")?, Database::recorded(&state, "media_db")?];
    let mut server = administrator(&state).await?;
    api.send(UPLOADS, 1).await?;
    api.relay(&media, UPLOADS).await?;
    api.expire().await?;
    api.relay(&media, UPLOADS).await?;
    received_by(&backend, None)?;
    backend.converge().await?;

    sqlx::raw_sql("ALTER DATABASE media_db ALLOW_CONNECTIONS false").execute(&mut server).await?;
    received_by(&backend, Some("archive"))?;
    let report = backend.apply().await?;
    sqlx::raw_sql("ALTER DATABASE media_db ALLOW_CONNECTIONS true").execute(&mut server).await?;
    assert!(report.failures.iter().any(|failure| failure.contains("media_db")), "the database that admits nobody: {report:?}");
    let withdrawn = [(Some("media_db".to_owned()), true, Vec::new()), (None, true, vec![1])];
    assert_eq!([api.uploads().await?, media.uploads().await?], withdrawn, "destination, retirement and open uploads at the sender and at the home nobody could read: {report:?}");
    assert_eq!(handled(&media.worker(UPLOADS), 1).await?, [1], "the job that waited there");
    Ok(())
}

// --- [WITHDRAWAL]

#[tokio::test]
async fn a_withdrawn_queue_serves_its_workers_until_its_last_job_is_done_also_beside_an_app_that_fails() -> Result<(), Box<dyn Error>> {
    const EVENTS: &str = "api_events";
    let backend = Checkout::new(&local_docker().await?, "withdrawal")?;
    let events = || ("events", json!({ "stream": { "keep": "5d" } }));
    let api = app("api", [database(), events(), ("jobs", json!({ "queue": { "keep": "3d" } })), sending(UPLOADS)]);
    define(&backend, &[api, app("media", [database(), receiving(UPLOADS)])], &[])?;
    backend.converge().await?;
    let state = backend.state().await?;
    let [api, media, stream] = [Database::recorded(&state, "api_db")?, Database::recorded(&state, "media_db")?, Database::recorded(&state, EVENTS)?];
    for (queue, number) in [(UPLOADS, 1), (JOBS, 2), (JOBS, 3)] {
        api.send(queue, number).await?;
    }
    let publisher = api.worker(JOBS);
    let running = work(&publisher).await?;

    let withdrawn = || [app("api", [database(), events()]), app("media", [database()])];
    let draft = app("draft", [("db", json!({ "postgres": { "structure": "./absent" } }))]);
    define(&backend, &withdrawn().into_iter().chain([draft]).collect::<Vec<_>>(), &[])?;
    let report = backend.apply().await?;
    assert!(report.failures.iter().any(|failure| failure.contains("app:draft/database:db")), "the app whose schema is absent: {report:?}");
    let leasing = [api.access(JOBS).await?, media.access(UPLOADS).await?].map(|[_, lease]| lease);
    assert_eq!(leasing, ["00000"; 2], "leasing by the workers of both queues beside an app that failed");

    define(&backend, &withdrawn(), &[])?;
    backend.converge().await?;
    let access = [api.access(UPLOADS).await?, api.access(JOBS).await?, media.access(UPLOADS).await?];
    assert_eq!(access, [["JB006", "JB005"], ["JB006", "00000"], ["JB006", "00000"]], "sending and leasing with an upload still at api_db");
    api.relay(&media, UPLOADS).await?;
    let receiver = media.worker(UPLOADS);
    let late = work(&receiver).await?;
    backend.converge().await?;
    let decoded = [running.envelope().decode::<i32>()?, late.envelope().decode()?];
    running.complete(Outcome::Completed).await?;
    late.complete(Outcome::Completed).await?;
    assert_eq!((decoded, handled(&publisher, 1).await?), ([2, 1], vec![3]), "jobs that ran through a deployment, and the one that waited");
    drop((receiver, publisher));

    api.send(EVENTS, 4).await?;
    backend.converge().await?;
    assert_eq!([api.access(JOBS).await?, media.access(UPLOADS).await?], [["42501"; 2]; 2], "sending and leasing once each queue is drained");
    api.send(EVENTS, 5).await?;
    api.relay(&stream, EVENTS).await?;
    let reader = Postgres::new(stream.app.clone(), Schema::default()).stream(EVENTS.to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    assert_eq!(handled(&reader, 2).await?, [4, 5], "events of the same app before and after its queue closed");
    Ok(())
}

#[tokio::test]
async fn a_server_that_left_the_definition_runs_until_it_has_the_export_on_its_way_there() -> Result<(), Box<dyn Error>> {
    const VAULT: &str = "instance:vault";
    let backend = Checkout::new(&local_docker().await?, "awaited")?;
    let vault = json!({ "service": "postgres", "id": VAULT, "serves": ["app:archive"] });
    define(&backend, &[app("api", [database(), sending(EXPORTS)]), app("archive", [database(), receiving(EXPORTS)])], &[vault])?;
    backend.converge().await?;
    let state = backend.state().await?;
    let [api, archive] = [Database::recorded(&state, "api_db")?, Database::recorded(&state, "archive_db")?];
    let sessions = async || {
        let mut limits = Vec::new();
        for server in [&api, &archive] {
            let limit = sqlx::query_as::<_, (String, i32)>("SELECT rolname::text, rolconnlimit FROM pg_roles WHERE rolcanlogin AND rolname LIKE '%\\_mover' ORDER BY 1");
            limits.extend(limit.fetch_all(&server.admin).await?);
        }
        Ok::<_, sqlx::Error>(limits)
    };
    let serving = sessions().await?;
    api.send(EXPORTS, 1).await?;

    define(&backend, &[app("api", [database()])], &[])?;
    backend.converge().await?;
    assert_eq!(sessions().await?, serving, "sessions the relay of each database may open, with an export still at api_db");
    assert!(backend.components().await?.contains_key(VAULT), "the server that awaits it");
    api.relay(&archive, EXPORTS).await?;
    assert_eq!(handled(&archive.worker(EXPORTS), 1).await?, [1], "the export at a server without an app");

    backend.converge().await?;
    assert!(!backend.components().await?.contains_key(VAULT), "nothing is on its way to that server any more");
    Ok(())
}

#[tokio::test]
async fn the_relay_of_an_app_that_left_keeps_its_login_until_the_last_upload_has_arrived() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "sender")?;
    let media = || app("media", [database(), receiving(UPLOADS)]);
    define(&backend, &[app("api", [database(), sending(UPLOADS)]), media()], &[])?;
    backend.converge().await?;
    let state = backend.state().await?;
    let [api, home] = [Database::recorded(&state, "api_db")?, Database::recorded(&state, "media_db")?];
    api.send(UPLOADS, 1).await?;

    define(&backend, &[media()], &[])?;
    backend.converge().await?;
    api.relay(&home, UPLOADS).await?;
    assert_eq!(handled(&home.worker(UPLOADS), 1).await?, [1], "the upload an app left behind");
    api.expire().await?;
    api.relay(&home, UPLOADS).await?;
    backend.converge().await?;
    let refusal = sqlstate(PgConnection::connect_with(&api.mover).await)?;
    assert_matches!(refusal.as_deref(), Some("28000" | "28P01"), "the login of a relay with nothing left to carry");
    Ok(())
}

#[tokio::test]
async fn a_command_names_a_database_that_somebody_dropped_while_messages_could_leave_it() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "dropped")?;
    let media = || app("media", [database(), receiving(UPLOADS)]);
    define(&backend, &[app("api", [database(), sending(UPLOADS)]), media()], &[])?;
    backend.converge().await?;
    define(&backend, &[media()], &[])?;
    backend.converge().await?;
    let mut server = administrator(&backend.state().await?).await?;
    fs_err::create_dir(backend.root.path().join("media"))?;
    let named = async || -> Result<[bool; 2], Box<dyn Error>> {
        let Output { status, stderr, .. } = backend.engine(&["exec", "app:media", "--", "true"])?.env("ZIRBANA_LOG", "warn").output().await?;
        let told = String::from_utf8(stderr)?;
        status.exit_ok().map_err(|error| format!("{error}\n{told}"))?;
        Ok(["api_db", "media_db"].map(|name| told.contains(name)))
    };
    let whole = named().await?;
    sqlx::raw_sql("DROP DATABASE api_db WITH (FORCE)").execute(&mut server).await?;
    assert_eq!([whole, named().await?], [[false, false], [true, false]], "whether the command names api_db and media_db, before and after api_db was dropped");
    Ok(())
}

// --- [COMMANDS]

#[tokio::test]
async fn an_interrupted_queue_status_answers_with_the_databases_it_has_read() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "status")?;
    define(&backend, &[app("api", [database(), sending(UPLOADS)]), app("media", [receiving(UPLOADS)])], &[])?;
    backend.converge().await?;
    let state = backend.state().await?;
    let (inbox, sender) = (Database::recorded(&state, INBOX)?, Database::recorded(&state, "api_db")?);
    let (mut answering, mut silent) = (sender.admin.begin().await?, inbox.admin.begin().await?);
    let lock = "SELECT pg_backend_pid() FROM jobs.queue WHERE name = 'uploads' FOR UPDATE";
    let [first, last] = [sqlx::query_scalar::<_, i32>(lock).fetch_one(&mut *answering).await?, sqlx::query_scalar::<_, i32>(lock).fetch_one(&mut *silent).await?];
    let blocked = |blocker: i32| format!("EXISTS (SELECT FROM pg_stat_activity WHERE {blocker} = ANY(pg_blocking_pids(pid)))");

    let asking = backend.engine(&["queue", "status", "queue:uploads", "--json"])?.spawn()?;
    until(&inbox.admin, format!("{} AND {}", blocked(first), blocked(last))).await?;
    answering.rollback().await?;
    until(&inbox.admin, format!("NOT EXISTS (SELECT FROM pg_stat_activity WHERE datname = 'api_db' AND backend_type = 'client backend' AND pid <> {first})")).await?;
    kill_process(asking.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("`queue status` ended while the receiver was locked")?, Signal::INT)?;
    let interrupted = asking.wait_with_output().await?;
    silent.rollback().await?;
    let QueueReport { databases, .. } = read::<QueueReport<QueueState>>(&interrupted.stdout).map_err(|error| format!("{error}: {interrupted:?}"))?;
    let answered = databases.iter().map(|report| (report.database.name.as_str(), matches!(report.result, QueueState::Activity(_)))).collect::<Vec<_>>();
    assert_eq!((answered, interrupted.status.success()), (vec![("api_db", true)], false), "databases that answered before the interrupt");
    Ok(())
}

#[tokio::test]
async fn a_failed_job_is_found_by_the_key_of_its_sender_and_runs_again_with_its_id_and_payload() -> Result<(), Box<dyn Error>> {
    const ORDER: &str = "order-7";
    let backend = Checkout::new(&local_docker().await?, "dead")?;
    let (inbox, mut producer) = received_from_notify(&backend).await?;
    let (schema, worker) = (Schema::default(), inbox.worker(UPLOADS));
    let failed = schema.queue(UPLOADS).typed().send(&mut producer, &NewJob::new(&1)?.with_key(ORDER.to_owned())).await?;
    work(&worker).await?.complete(Outcome::Failed { reason: None }).await?;

    let found = succeeded(backend.engine(&["queue", "dead", "app:notify/queue:uploads", "--key", ORDER, "--json"])?.output().await?)?;
    let QueueReport { databases, .. } = serde_path_to_error::deserialize::<_, QueueReport<BTreeMap<Occurrence, DeadLetter>>>(&mut serde_json::Deserializer::from_str(&found))?;
    let [DatabaseReport { database, result }] = databases.as_slice() else { return Err(found.into()) };
    let (address, letter) = result.iter().exactly_one().map_err(|_| found.as_str())?;
    assert_eq!((database.name.as_str(), letter.id, letter.key.as_deref()), (INBOX, failed, Some(ORDER)), "the job a sender asks for by its key");
    succeeded(backend.engine(&["queue", "replay", "queue:uploads", "--letter", &address.to_string()])?.output().await?)?;
    let replayed = work(&worker).await?;
    assert_eq!((replayed.envelope().lease.id, replayed.envelope().decode::<i32>()?), (failed, 1), "the job after `queue replay`");
    replayed.complete(Outcome::Completed).await?;

    let conflicts = backend.engine(&["queue", "conflicts", "queue:uploads", "--instance", "main", "--database", INBOX])?.output().await?;
    assert_eq!(ExitCode::try_from(conflicts.status), Ok(ExitCode::DataErr), "messages set aside by a sender, asked of the receiver, which knows of none: {conflicts:?}");
    Ok(())
}

// --- [UPGRADES]

#[tokio::test]
async fn an_upgrade_that_stops_halfway_leaves_jobs_and_repeated_sends_as_they_were_and_the_next_one_finishes_it() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "upgrade")?;
    let (inbox, mut producer) = received_from_notify(&backend).await?;
    let (schema, worker) = (Schema::default(), inbox.worker(UPLOADS));
    let current = schema.definition();
    let former = Definition { declaration: format!("{}{FORMER}", current.declaration), ..current };
    let mut owner = PgConnection::connect_with(&inbox.mover).await?;
    assert_eq!(reconcile(&mut owner, &former.schema_objects()).await?, SchemaChange::Repaired, "installing the former definition");
    owner.close().await?;
    sqlx::raw_sql(REFUSE_GRANT).execute(&inbox.admin).await?;
    schema.queue(UPLOADS).typed().send(&mut producer, &NewJob::new(&1)?).await?;
    let running = work(&worker).await?;
    let waiting = NewJob::new(&2)?.with_key("receipt".to_owned());
    let sent = schema.queue(UPLOADS).typed().send(&mut producer, &waiting).await?;

    let refused = backend.apply().await?;
    assert!(refused.failures.iter().any(|failure| failure.contains(INBOX) && failure.contains("granted too early")), "{refused:?}");
    let recovered = async |statement: &'static str| sqlstate(sqlx::query(statement).execute(&inbox.app).await);
    assert_eq!([recovered(RECOVER).await?, recovered(RECOVER_BY_REQUEST).await?], [None, Some("42883".to_owned())], "functions of the former definition after the refusal");
    assert_eq!(schema.queue(UPLOADS).typed().send(&mut producer, &waiting).await?, sent, "a repeated send after the refusal");

    sqlx::raw_sql("DROP EVENT TRIGGER refusing").execute(&inbox.admin).await?;
    backend.converge().await?;
    assert_eq!(schema.queue(UPLOADS).typed().send(&mut producer, &waiting).await?, sent, "a repeated send after the upgrade");
    running.complete(Outcome::Completed).await?;
    assert_eq!(handled(&worker, 1).await?, [2], "the job that waited through the upgrade");
    assert_eq!(recovered(RECOVER_BY_REQUEST).await?, None, "a function of the new definition by the worker");
    assert_eq!(sqlstate(sqlx::query(RECOVER_BY_REQUEST).execute(&mut producer).await)?.as_deref(), Some("42501"), "that function by the producer");
    Ok(())
}
