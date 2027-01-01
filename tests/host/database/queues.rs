use core::time::Duration;
use core::{assert_matches, iter, slice};
use std::collections::BTreeMap;
use std::io;

use itertools::Itertools;
use rustix::process::Signal;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use sysexits::ExitCode;
use tokio::time::sleep;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, Instance, Queue, ResourceKind, Stream, Unnamed, app, image, instance, local, node, postgres, queue, receive, stream};
use zirbana_deployment::requests::databases::{DatabaseReport, QueueActivity, QueueReport};
use zirbana_deployment::state::{Snapshot, record};
use zirbana_jobs::Outcome::{Completed, Failed};
use zirbana_jobs::postgres::schema::{Definition, Schema};
use zirbana_jobs::{DeadLetter, InitialPosition, JobsError, NewJob, Occurrence, Postgres, Worker, WorkerConfig};
use zirbana_jobs_tests::postgres::{aged, relay};
use zirbana_jobs_tests::work;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::installation::LOCK_TIMEOUT;
use zirbana_postgres::schema::installation::SchemaChange;
use zirbana_postgres_tests::{login, options, sqlstate, until};

use crate::support::checkout::Checkout;
use crate::support::services::{self, credential, database_server};
use crate::support::{BUSYBOX, Invocation, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

const EVENTS: &str = "api_events";
const INBOX: &str = "media_inbox";
const UPLOADS: &str = "uploads";

// --- [TYPES] ---------------------------------------------------------------------------

struct Database {
    app: PgPool,
    admin: PgPool,
    mover: PgConnectOptions,
}

impl Database {
    fn recorded(state: &Snapshot, name: &str) -> Outcome<Self> {
        Self::at(state.services.instances.values().find(|server| server.logins.contains_key(name)).ok_or_else(|| format!("no server is recorded for {name}"))?, name)
    }

    fn at(held: &record::Instance, name: &str) -> Outcome<Self> {
        let (server, role) = (services::postgres(held)?, engine_role(name, EngineRole::Mover));
        let mover = zirbana_postgres::Connection { user: &role, password: credential(held, &role)?, database: name, ..server.administrator };
        let pool = |login| PgPoolOptions::new().max_connections(2).connect_lazy_with(login);
        Ok(Self { app: pool(options(server.administrator.port, name, credential(held, name)?, name)), admin: pool(server.options(name)?), mover: mover.maintenance_options(LOCK_TIMEOUT)? })
    }

    // --- [MESSAGES]

    async fn send(&self, queue: &str, numbers: impl IntoIterator<Item = i32>) -> Result<(), JobsError> {
        for number in numbers {
            Schema::default().queue(queue).typed().send(&self.app, &NewJob::new(&number)?).await?;
        }
        Ok(())
    }

    fn worker(&self, queue: &str) -> Worker { Postgres::new(self.app.clone(), Schema::default()).queue(queue.to_owned(), WorkerConfig::default()) }
    fn reader(&self) -> Worker { Postgres::new(self.app.clone(), Schema::default()).stream(EVENTS.to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default()) }

    async fn relay(&self, home: &Self, queue: &str) -> Outcome {
        let stored = Schema::default().queues(&self.admin).await?;
        let destination = stored.get(queue).and_then(|stored| stored.definition.destination()).ok_or("a queue of another database")?;
        relay(&self.mover, [(destination.to_owned(), home.mover.clone())]).await
    }

    async fn expire(&self, home: &Self, queue: &str) -> Outcome {
        sqlx::raw_sql(AssertSqlSafe(aged(Duration::from_hours(30 * 24)))).execute(&self.admin).await?;
        self.relay(home, queue).await
    }

    // --- [OBSERVATIONS]

    async fn access(&self, queue: &str) -> Outcome<[String; 2]> {
        let send = sqlx::query("SELECT jobs.send($1, '0')").bind(queue).execute(&self.app).await;
        let lease = sqlx::query("SELECT FROM jobs.lease($1, ARRAY[]::uuid[], 5, '1 min', NULL)").bind(queue).execute(&self.app).await;
        Ok([sqlstate(send)?, sqlstate(lease)?].map(|refusal| refusal.unwrap_or_else(|| "00000".to_owned())))
    }

    async fn uploads(&self) -> Outcome<(Option<String>, bool, Vec<i32>)> {
        let uploads = sqlx::query_as(
            "SELECT split_part(destination, '/', 2), retired, ARRAY(
                 SELECT (message #>> '{}')::int FROM jobs.outbox WHERE acknowledged_at IS NULL
                 UNION ALL SELECT (message #>> '{}')::int FROM jobs.job WHERE finished_at IS NULL ORDER BY 1)
             FROM jobs.queue WHERE name = $1",
        );
        Ok(uploads.bind(UPLOADS).fetch_one(&self.admin).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn administrator(state: &Snapshot) -> Outcome<PgConnection> { Ok(PgConnection::connect_with(&services::postgres(database_server(state)?)?.options("postgres")?).await?) }

async fn producer(state: &Snapshot) -> Outcome<PgConnection> {
    let server = database_server(state)?;
    Ok(login(services::postgres(server)?.administrator.port, "notify_uploads", credential(server, "notify_uploads")?, INBOX).await?)
}

async fn handled(worker: &Worker, count: usize) -> Outcome<Vec<i32>> {
    let mut numbers = Vec::new();
    while numbers.len() < count {
        let delivery = work(worker).await?;
        numbers.push(delivery.envelope().decode()?);
        delivery.complete(Completed).await?;
    }
    Ok(numbers)
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn with_database(name: &str) -> App { app(name, image(BUSYBOX)).resources("db", postgres()) }
fn uploads() -> Queue { queue(UPLOADS).keep("3d") }
fn events() -> Stream { stream().keep("5d") }
fn sender() -> App { with_database("api").resources("uploads", uploads()) }
fn receiver() -> App { with_database("media").resources("inbox", receive(uploads())) }

fn received_by(receiver: Option<&str>) -> [App; 3] {
    ["api", "media", "archive"].map(|name| match (name, receiver) {
        ("api", Some(_)) => sender(),
        (name, Some(receiver)) if name == receiver => with_database(name).resources("inbox", receive(uploads())),
        (name, _) => with_database(name),
    })
}

fn declare(trial: &Checkout, apps: &[App], beside: Option<Instance>) -> io::Result<()> {
    trial.declare(&trial.backend().apps(apps).local(local().instances(iter::chain([instance(ResourceKind::Postgres, "main")], beside))))
}

async fn deploy(trial: &Checkout, apps: &[App], beside: Option<Instance>) -> Outcome<Snapshot> {
    declare(trial, apps, beside)?;
    trial.converge().await?;
    trial.state().await
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [MOVES]

#[tokio::test]
async fn a_queue_goes_on_at_its_next_receiver_with_all_it_held_though_its_move_is_killed_while_it_closes_and_after_the_copy() -> Outcome {
    const WAITING: &str = "SELECT FROM jobs.job WHERE queue = 'uploads' AND finished_at IS NULL AND id <> $1 FOR UPDATE";
    let trial = Checkout::new("moves").await?;
    let state = deploy(&trial, &received_by(Some("media")), None).await?;
    let [api, media] = [Database::recorded(&state, "api_db")?, Database::recorded(&state, "media_db")?];
    api.send(UPLOADS, 1..=3).await?;
    api.relay(&media, UPLOADS).await?;
    let worker = media.worker(UPLOADS);
    let running = work(&worker).await?;
    let moving = async |home: &Database| until(&home.admin, "EXISTS (SELECT FROM jobs.queue WHERE name = 'uploads' AND stage IN ('closing', 'arrived'))").await;

    declare(&trial, &received_by(Some("archive")), None)?;
    let mut closing = trial.engine(&["apply"]).start()?;
    closing.until(moving(&media)).await??;
    closing.signal_worker(Signal::KILL)?;
    closing.ended(WITHIN).await?;
    api.send(UPLOADS, [4]).await?;

    let archive = Database::recorded(&trial.state().await?, "archive_db")?;
    let mut copying = trial.engine(&["apply"]).start()?;
    copying.until(sleep(Duration::from_secs(5))).await.map_err(|ended| format!("a move waits for the handler that runs: {ended}"))?;
    let mut holding = media.admin.begin().await?;
    sqlx::query(WAITING).bind(running.envelope().lease.id).execute(&mut *holding).await?;
    running.complete(Completed).await?;
    drop(worker);
    copying.until(moving(&archive)).await??;
    copying.signal_worker(Signal::KILL)?;
    copying.ended(WITHIN).await?;
    holding.rollback().await?;
    media.send(UPLOADS, [5]).await?;

    trial.converge().await?;
    let receiver = archive.worker(UPLOADS);
    let arrived = handled(&receiver, 4).await?.into_iter().sorted().collect_vec();
    assert_eq!(arrived, [2, 3, 4, 5], "uploads that waited, one sent while the queue closed and one sent at the former home after the copy");
    api.send(UPLOADS, [6]).await?;
    api.relay(&archive, UPLOADS).await?;
    assert_eq!(handled(&receiver, 1).await?, [6], "an upload at the new home");
    trial.converge().await?;
    let moved = [(Some("archive_db".to_owned()), false, Vec::new()), (Some("archive_db".to_owned()), true, Vec::new()), (None, false, Vec::new())];
    assert_eq!([api.uploads().await?, media.uploads().await?, archive.uploads().await?], moved, "destination, retirement and open uploads at the sender, the former home and the new one");
    Ok(())
}

#[tokio::test]
async fn a_stream_goes_to_another_server_with_its_records_and_the_position_of_its_readers() -> Outcome {
    let (trial, api) = (Checkout::new("streams").await?, [with_database("api").resources("events", events())]);
    let state = deploy(&trial, &api, None).await?;
    let [publisher, former] = [Database::recorded(&state, "api_db")?, Database::recorded(&state, EVENTS)?];
    publisher.send(EVENTS, 1..=2).await?;
    publisher.relay(&former, EVENTS).await?;
    assert_eq!(handled(&former.reader(), 1).await?, [1], "the first event at the former server");

    let state = deploy(&trial, &api, Some(instance(ResourceKind::Stream, "vault").serves(&api))).await?;
    let (_, vault) = state.services.instances.iter().find(|(name, _)| name.to_string() == "vault").ok_or("the server of the stream is recorded")?;
    let next = Database::at(vault, EVENTS)?;
    publisher.send(EVENTS, [3]).await?;
    publisher.relay(&next, EVENTS).await?;
    assert_eq!(handled(&next.reader(), 2).await?, [2, 3], "the event its readers had not read, and one sent after the move");
    former.app.close().await;
    former.admin.close().await;
    trial.converge().await?;
    let left = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_database WHERE datname = $1").bind(EVENTS).fetch_one(&publisher.admin).await?;
    assert_eq!(left, 0, "databases of the stream at its former server");
    Ok(())
}

#[tokio::test]
async fn a_withdrawn_queue_goes_to_no_other_database_while_the_one_with_its_job_cannot_be_read() -> Outcome {
    let trial = Checkout::new("unread").await?;
    let state = deploy(&trial, &received_by(Some("media")), None).await?;
    let [api, media] = [Database::recorded(&state, "api_db")?, Database::recorded(&state, "media_db")?];
    let mut server = administrator(&state).await?;
    api.send(UPLOADS, [1]).await?;
    api.relay(&media, UPLOADS).await?;
    api.expire(&media, UPLOADS).await?;
    deploy(&trial, &received_by(None), None).await?;

    sqlx::raw_sql("ALTER DATABASE media_db ALLOW_CONNECTIONS false").execute(&mut server).await?;
    declare(&trial, &received_by(Some("archive")), None)?;
    let report = trial.apply().await?;
    sqlx::raw_sql("ALTER DATABASE media_db ALLOW_CONNECTIONS true").execute(&mut server).await?;
    assert!(report.failures().iter().any(|failure| failure.contains("media_db")), "the database that admits nobody: {report:?}");
    let withdrawn = [(Some("media_db".to_owned()), true, Vec::new()), (None, true, vec![1])];
    assert_eq!([api.uploads().await?, media.uploads().await?], withdrawn, "destination, retirement and open uploads at the sender and at the home nobody could read: {report:?}");
    assert_eq!(handled(&media.worker(UPLOADS), 1).await?, [1], "the job that waited there");
    Ok(())
}

// --- [WITHDRAWAL]

#[tokio::test]
async fn a_withdrawn_queue_serves_its_workers_until_its_last_job_is_done_also_beside_an_app_that_fails() -> Outcome {
    const JOBS: &str = "api_jobs";
    let trial = Checkout::new("withdrawal").await?;
    let [api, media] = [with_database("api").resources("events", events()), with_database("media")];
    let state = deploy(&trial, &[api.clone().resources("jobs", queue(Unnamed).keep("3d")).resources("uploads", uploads()), receiver()], None).await?;
    let withdrawn = [api, media];
    let [api, media, events] = [Database::recorded(&state, "api_db")?, Database::recorded(&state, "media_db")?, Database::recorded(&state, EVENTS)?];
    api.send(UPLOADS, [1]).await?;
    api.send(JOBS, 2..=3).await?;
    let publisher = api.worker(JOBS);
    let running = work(&publisher).await?;

    let draft = app("draft", node("./draft")).resources("db", postgres().structure("./absent"));
    declare(&trial, &iter::chain(withdrawn.clone(), [draft]).collect_vec(), None)?;
    let report = trial.apply().await?;
    assert!(report.failures().iter().any(|failure| failure.contains("app:draft/database:db")), "the app whose schema is absent: {report:?}");
    let leasing = [api.access(JOBS).await?, media.access(UPLOADS).await?].map(|[_, lease]| lease);
    assert_eq!(leasing, ["00000"; 2], "leasing by the workers of both queues beside an app that failed");

    deploy(&trial, &withdrawn, None).await?;
    let access = [api.access(UPLOADS).await?, api.access(JOBS).await?, media.access(UPLOADS).await?];
    assert_eq!(access, [["JB006", "JB005"], ["JB006", "00000"], ["JB006", "00000"]], "sending and leasing with an upload still at api_db");
    api.relay(&media, UPLOADS).await?;
    let receiver = media.worker(UPLOADS);
    let late = work(&receiver).await?;
    trial.converge().await?;
    let decoded = [running.envelope().decode::<i32>()?, late.envelope().decode()?];
    running.complete(Completed).await?;
    late.complete(Completed).await?;
    assert_eq!((decoded, handled(&publisher, 1).await?), ([2, 1], vec![3]), "jobs that ran through a deployment, and the one that waited");
    drop((receiver, publisher));

    api.send(EVENTS, [4]).await?;
    trial.converge().await?;
    assert_eq!([api.access(JOBS).await?, media.access(UPLOADS).await?], [["42501"; 2]; 2], "sending and leasing once each queue is drained");
    api.send(EVENTS, [5]).await?;
    api.relay(&events, EVENTS).await?;
    assert_eq!(handled(&events.reader(), 2).await?, [4, 5], "events of the same app before and after its queue closed");
    Ok(())
}

#[tokio::test]
async fn a_server_and_the_relay_of_an_app_that_left_the_definition_stay_until_the_last_message_has_arrived() -> Outcome {
    const RECEIPTS: &str = "receipts";
    const VAULT: &str = "instance:vault";
    let (trial, vault) = (Checkout::new("awaited").await?, instance(ResourceKind::Postgres, "vault"));
    let archive = with_database("archive").resources("inbox", receive(uploads()));
    let (till, mail) = (with_database("till").resources("receipts", queue(RECEIPTS).keep("3d")), with_database("mail").resources("inbox", receive(queue(RECEIPTS).keep("3d"))));
    let vault = vault.serves(&archive);
    let state = deploy(&trial, &[sender(), archive, till, mail.clone()], Some(vault)).await?;
    let [api, archive, till, home] = ["api_db", "archive_db", "till_db", "mail_db"].try_map(|name| Database::recorded(&state, name))?;
    let sessions = async || -> Outcome<_> {
        let mut limits = Vec::new();
        for server in [&api, &archive] {
            let limit = sqlx::query_as::<_, (String, i32)>("SELECT rolname::text, rolconnlimit FROM pg_roles WHERE rolcanlogin AND rolname IN ('api_db_mover', 'archive_db_mover')");
            limits.extend(limit.fetch_all(&server.admin).await?);
        }
        Ok(limits)
    };
    let serving = sessions().await?;
    api.send(UPLOADS, [1]).await?;
    till.send(RECEIPTS, [2]).await?;

    deploy(&trial, &[with_database("api"), mail], None).await?;
    assert_eq!(sessions().await?, serving, "sessions the relay of each database may open, with an upload still at api_db");
    trial.docker.copy(VAULT).await.map_err(|failure| format!("the server that awaits it: {failure}"))?;
    api.relay(&archive, UPLOADS).await?;
    till.relay(&home, RECEIPTS).await?;
    let arrived = [handled(&archive.worker(UPLOADS), 1).await?, handled(&home.worker(RECEIPTS), 1).await?];
    assert_eq!(arrived, [[1], [2]], "the upload at a server without an app, and the receipt an app left behind");
    till.expire(&home, RECEIPTS).await?;

    trial.converge().await?;
    assert_eq!(trial.docker.newest(VAULT).await?, None, "nothing is on its way to that server any more");
    let refusal = sqlstate(PgConnection::connect_with(&till.mover).await)?;
    assert_matches!(refusal.as_deref(), Some("28000" | "28P01"), "the login of a relay with nothing left to carry");
    Ok(())
}

#[tokio::test]
async fn a_command_names_a_database_that_somebody_dropped_while_messages_could_leave_it() -> Outcome {
    let (trial, media) = (Checkout::new("dropped").await?, receiver());
    deploy(&trial, &[sender(), media.clone()], None).await?;
    let mut server = administrator(&deploy(&trial, slice::from_ref(&media), None).await?).await?;
    let named = async || -> Outcome<_> {
        let told = trial.engine(&["exec", &media.address(), "--", "true"]).env("ZIRBANA_LOG", "warn").refused(ExitCode::Ok).await?;
        Ok(["api_db", "media_db"].map(|name| told.contains(name)))
    };
    let whole = named().await?;
    sqlx::raw_sql("DROP DATABASE api_db WITH (FORCE)").execute(&mut server).await?;
    assert_eq!([whole, named().await?], [[false, false], [true, false]], "whether the command names api_db and media_db, before and after api_db was dropped");
    Ok(())
}

// --- [COMMANDS]

#[tokio::test]
async fn an_operator_sees_what_answered_before_an_interrupt_and_repeats_a_failed_job_and_an_upgrade_that_stops_halfway_is_finished_by_the_next() -> Outcome {
    const LOCK: &str = "SELECT pg_backend_pid() FROM jobs.queue WHERE name = 'uploads' FOR UPDATE";
    const ORDER: &str = "order-7";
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
    let trial = Checkout::new("operated").await?;
    let [media, notify] = ["media", "notify"].map(|name| app(name, image(BUSYBOX)));
    let state = deploy(&trial, &[sender(), media.resources("inbox", receive(uploads())), notify.resources("uploads", uploads())], None).await?;
    let (inbox, sender) = (Database::recorded(&state, INBOX)?, Database::recorded(&state, "api_db")?);
    let (mut answering, mut silent) = (sender.admin.begin().await?, inbox.admin.begin().await?);
    let [first, last] = [sqlx::query_scalar::<_, i32>(LOCK).fetch_one(&mut *answering).await?, sqlx::query_scalar::<_, i32>(LOCK).fetch_one(&mut *silent).await?];
    let blocked = |blocker: i32| format!("EXISTS (SELECT FROM pg_stat_activity WHERE {blocker} = ANY(pg_blocking_pids(pid)))");

    let mut asking = trial.engine(&["queue", "status", "queue:uploads", "--json"]).start()?;
    asking.until(until(&inbox.admin, format!("{} AND {}", blocked(first), blocked(last)))).await??;
    answering.rollback().await?;
    asking.until(until(&inbox.admin, format!("NOT EXISTS (SELECT FROM pg_stat_activity WHERE datname = 'api_db' AND backend_type = 'client backend' AND pid <> {first})"))).await??;
    asking.signal(Signal::INT)?;
    let (status, QueueReport { databases, .. }) = asking.answered::<QueueReport<QueueActivity>>().await?;
    silent.rollback().await?;
    let answered = databases.iter().map(|report| report.database.name.as_str()).collect_vec();
    assert_eq!((answered, status == ExitCode::Ok), (vec!["api_db"], false), "databases that answered before the interrupt");

    let (mut producer, worker, schema) = (producer(&state).await?, inbox.worker(UPLOADS), Schema::default());
    let failed = schema.queue(UPLOADS).typed().send(&mut producer, &NewJob::new(&1)?.with_key(ORDER.to_owned())).await?;
    work(&worker).await?.complete(Failed { reason: None }).await?;
    let found = trial.engine(&["queue", "dead", "app:notify/queue:uploads", "--key", ORDER, "--json"]).text().await?;
    let QueueReport { databases, .. } = serde_path_to_error::deserialize::<_, QueueReport<BTreeMap<Occurrence, DeadLetter>>>(&mut serde_json::Deserializer::from_str(&found))?;
    let [DatabaseReport { database, result }] = databases.as_slice() else { return Err(found.into()) };
    let (address, letter) = result.iter().exactly_one().map_err(|_| found.as_str())?;
    assert_eq!((database.name.as_str(), letter.id, letter.key.as_deref()), (INBOX, failed, Some(ORDER)), "the job a sender asks for by its key");
    trial.engine(&["queue", "replay", "queue:uploads", "--letter", &address.to_string()]).text().await?;
    let replayed = work(&worker).await?;
    assert_eq!((replayed.envelope().lease.id, replayed.envelope().decode::<i32>()?), (failed, 1), "the job after `queue replay`");
    replayed.complete(Completed).await?;
    let conflicts = trial.engine(&["queue", "conflicts", "queue:uploads", "--database", &format!("main/{INBOX}")]).refused(ExitCode::DataErr).await;
    conflicts.map_err(|failure| format!("messages set aside by a sender, asked of the receiver, which knows of none: {failure}"))?;

    let current = schema.definition();
    let former = Definition { declaration: format!("{}{FORMER}", current.declaration), ..current };
    let mut owner = PgConnection::connect_with(&inbox.mover).await?;
    assert_eq!(former.schema_objects().reconcile(&mut owner).await?, SchemaChange::Repaired, "installing the former definition");
    owner.close().await?;
    sqlx::raw_sql(REFUSE_GRANT).execute(&inbox.admin).await?;
    schema.queue(UPLOADS).typed().send(&mut producer, &NewJob::new(&1)?).await?;
    let running = work(&worker).await?;
    let waiting = NewJob::new(&2)?.with_key("receipt".to_owned());
    let mut repeated = async || schema.queue(UPLOADS).typed().send(&mut producer, &waiting).await;
    let sent = repeated().await?;

    let refused = trial.apply().await?;
    assert!(refused.failures().iter().any(|failure| failure.contains(INBOX) && failure.contains("granted too early")), "{refused:?}");
    let recovered = async |statement: &'static str| sqlstate(sqlx::query(statement).execute(&inbox.app).await);
    assert_eq!([recovered(RECOVER).await?, recovered(RECOVER_BY_REQUEST).await?], [None, Some("42883".to_owned())], "functions of the former definition after the refusal");
    assert_eq!(repeated().await?, sent, "a repeated send after the refusal");

    sqlx::raw_sql("DROP EVENT TRIGGER refusing").execute(&inbox.admin).await?;
    trial.converge().await?;
    assert_eq!(repeated().await?, sent, "a repeated send after the upgrade");
    running.complete(Completed).await?;
    assert_eq!(handled(&worker, 1).await?, [2], "the job that waited through the upgrade");
    assert_eq!(recovered(RECOVER_BY_REQUEST).await?, None, "a function of the new definition by the worker");
    assert_eq!(sqlstate(sqlx::query(RECOVER_BY_REQUEST).execute(&mut producer).await)?.as_deref(), Some("42501"), "that function by the producer");
    Ok(())
}
