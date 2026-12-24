use core::assert_matches;
use core::error::Error;
use core::future::ready;
use core::iter::once;
use core::time::Duration;

use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgPool};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_deployment::record::Instance;
use zirbana_deployment::{DeploymentError, DriverError};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::postgres::{OutboxRelay, RelayDestination};
use zirbana_jobs::statistics::ConsumerGroup;
use zirbana_jobs::{InitialPosition, Outcome, Postgres, Shutdown, WorkerConfig};
use zirbana_jobs_tests::{completed, work};
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::{Endpoints, PostgresError};

use super::server::{login, options, sqlstate};
use super::worker::{leased, relay};
use crate::support::services::{LocalServices, credential, driver, endpoints, shared};

// --- [VALUES] --------------------------------------------------------------------------

const UNNAMED_DESTINATION: &str = "ALTER TABLE jobs.queue DROP COLUMN remote_database";
const KEEP_OWNERSHIP: &str = "DO $$ BEGIN
    EXECUTE (SELECT format('COMMENT ON DATABASE api_restored IS %L', shobj_description(oid, 'pg_database')) FROM pg_database WHERE datname = 'api_db');
END $$";

// --- [FIXTURES] ------------------------------------------------------------------------

struct Database {
    app: PgPool,
    mover: PgPool,
}

impl Database {
    fn open(held: &Instance, database: &str) -> Result<Self, Box<dyn Error>> {
        let address = endpoints(held)?;
        let role = engine_role(database, EngineRole::Mover);
        let password = |login| credential(held, login, Generated::Password);
        let mover = Endpoints { administrator: &role, superuser: false, password: password(&role)?, ..address };
        Ok(Self {
            app: PgPoolOptions::new().max_connections(2).connect_lazy_with(options(address.server, database, password(database)?, database)),
            mover: PgPoolOptions::new().max_connections(1).connect_lazy_with(mover.options(database)?),
        })
    }

    async fn send(&self, queue: &str, number: i32) -> Result<Uuid, sqlx::Error> {
        sqlx::query_scalar("SELECT jobs.send($1, json_build_object('id', $2::int))").bind(queue).bind(number).fetch_one(&self.app).await
    }

    async fn receive(&self, queue: &str) -> Result<Vec<(Uuid, i32)>, sqlx::Error> {
        sqlx::query_as("SELECT id, (message->>'id')::int FROM jobs.lease($1, 5, 5, '10 min', NULL)").bind(queue).fetch_all(&self.app).await
    }

    async fn rows(&self) -> Result<Vec<(String, Value)>, sqlx::Error> {
        let stored = "SELECT 'queue', to_jsonb(q) FROM jobs.queue q UNION ALL SELECT 'outbox', to_jsonb(o) FROM jobs.outbox o
                      UNION ALL SELECT 'inbox', to_jsonb(r) FROM jobs.inbox r UNION ALL SELECT 'job', to_jsonb(j) FROM jobs.job j ORDER BY 1, 2";
        sqlx::query_as(stored).fetch_all(&self.mover).await
    }

    async fn route(&self) -> Result<Option<Value>, sqlx::Error> {
        let route = "SELECT jsonb_build_object('active', NOT retired, 'app', remote_app, 'database', remote_database->'name') FROM jobs.queue WHERE name = 'uploads'";
        sqlx::query_scalar(route).fetch_optional(&self.mover).await
    }

    fn relay(&self) -> OutboxRelay { OutboxRelay::new((*self.mover.connect_options()).clone(), Schema::default()) }
}

struct Queues {
    case: LocalServices,
    held: Instance,
    source: Database,
    media: Database,
    spare: Database,
    archive: Database,
}

impl Queues {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let case = LocalServices::new("host-queue-move").await?;
        place(&case, Some(("media", "db"))).await?;
        let held = case.stored(ServiceKind::RelationalDatabase).await?;
        let open = |database| Database::open(&held, database);
        let (source, media, spare, archive) = (open("api_db")?, open("media_db")?, open("media_spare")?, open("archive_db")?);
        Ok(Self { case, held, source, media, spare, archive })
    }

    async fn returned_from_spare() -> Result<Self, Box<dyn Error>> {
        let queues = Self::new().await?;
        for database in ["spare", "db"] {
            place(&queues.case, Some(("media", database))).await?;
        }
        Ok(queues)
    }

    async fn rows(&self) -> Result<[Vec<(String, Value)>; 4], sqlx::Error> { Ok([self.source.rows().await?, self.media.rows().await?, self.spare.rows().await?, self.archive.rows().await?]) }

    async fn leased_upload(&self) -> Result<(String, String), Box<dyn Error>> {
        let sent = self.source.send("uploads", 17).await?;
        assert_eq!(relay(&self.source.mover, &self.media.mover).await?, ["job"], "api_db forwards {sent}");
        let lease = leased(&self.media.app, "uploads", "10 min").await?;
        assert_eq!(lease.0, sent.to_string(), "media_db leases the upload from api_db");
        Ok(lease)
    }

    async fn refused(&self, receiver: (&str, &str), holder: &str) -> Result<(), Box<dyn Error>> {
        let before = self.rows().await?;
        let outcome = place(&self.case, Some(receiver)).await;
        assert_eq!(self.rows().await?, before, "api_db, media_db, media_spare and archive_db after requesting {receiver:?}, apply returned {outcome:?}");
        let failure = outcome.err().ok_or_else(|| format!("accepted {receiver:?} while {holder} holds uploads"))?.downcast::<DeploymentError>()?;
        let only_holder = format!("(uploads in main/{holder})");
        assert_matches!(&*failure, DeploymentError::Unsupported { target, reason } if target.as_ref() == "main" && reason.contains(&only_holder), "{receiver:?} is refused for {only_holder}");
        Ok(())
    }

    async fn move_to_archive(&self) -> Result<(), Box<dyn Error>> {
        place(&self.case, Some(("archive", "db"))).await?;
        let routes = [self.source.route().await?, self.media.route().await?, self.archive.route().await?];
        let home = |active| Some(json!({"active":active, "app":null, "database":null}));
        assert_eq!(routes, [Some(json!({"active":true, "app":"archive", "database":"archive_db"})), home(false), home(true)], "uploads at api_db, media_db and archive_db");
        Ok(())
    }
}

fn uploads() -> Value { json!({"name":"uploads","retention":"3d"}) }

async fn place(case: &LocalServices, receiver: Option<(&str, &str)>) -> Result<(), Box<dyn Error>> {
    let database = || json!({"postgres":{}});
    let inbox = |app| receiver.filter(|(selected, _)| *selected == app).map(|(_, key)| ("inbox", json!({"receive":{"queue":uploads(), "database":key}})));
    let copies = |key| ("copies", json!({"queue":{"retention":"3d", "database":key}}));
    let apps = json!({
        "api":Value::from_iter(once(("db", database())).chain(receiver.map(|_| ("uploads", json!({"queue":uploads()}))))),
        "media":Value::from_iter([("db", database()), ("spare", database()), copies("spare")].into_iter().chain(inbox("media"))),
        "archive":Value::from_iter([("db", database()), copies("db")].into_iter().chain(inbox("archive")))
    });
    case.apply(apps, shared(ResourceKind::Postgres, &[])).await
}

async fn until(pool: &PgPool, condition: &'static str) -> Result<(), Box<dyn Error>> {
    let answers = stream::repeat(()).then(|()| sqlx::query_scalar::<_, bool>(condition).fetch_one(pool));
    timeout(Duration::from_secs(30), answers.try_any(ready)).await.map_err(|_elapsed| format!("still false after 30 s: {condition}"))??;
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_cross_database_send_follows_the_source_commit_and_recovers_a_blocked_destination() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-queue").await?;
    let apps = json!({
        "api":{"db":{"postgres":{}}, "uploads":{"queue":uploads()}, "events":{"stream":{"retention":"5d"}}},
        "media":{"inbox":{"receive":{"queue":uploads()}}},
        "notify":{"uploads":{"queue":uploads()}}
    });
    case.apply(apps, shared(ResourceKind::Postgres, &[])).await?;
    let held = case.stored(ServiceKind::RelationalDatabase).await?;
    let (source, home, log) = (Database::open(&held, "api_db")?, Database::open(&held, "media_inbox")?, Database::open(&held, "api_events")?);
    sqlx::query("CREATE TABLE upload (id int PRIMARY KEY)").execute(&source.app).await?;
    let mut together = source.app.begin().await?;
    sqlx::query("INSERT INTO upload VALUES (17)").execute(&mut *together).await?;
    let committed = sqlx::query_scalar::<_, Uuid>("SELECT jobs.send('uploads', '{\"id\":17}'::json, 'receipt-17')").fetch_one(&mut *together).await?;
    let event = sqlx::query_scalar::<_, Uuid>("SELECT jobs.send('api_events', '{\"kind\":\"uploaded\",\"id\":17}'::json)").fetch_one(&mut *together).await?;
    let rows = || sqlx::query_scalar::<_, i32>("SELECT id FROM upload ORDER BY id").fetch_all(&source.app);
    assert_eq!(rows().await?, Vec::<i32>::new());
    assert_eq!((relay(&source.mover, &home.mover).await?, relay(&source.mover, &log.mover).await?), (Vec::new(), Vec::new()));
    together.commit().await?;
    let mut undone = source.app.begin().await?;
    sqlx::query("INSERT INTO upload VALUES (29)").execute(&mut *undone).await?;
    let aborted = sqlx::query_scalar::<_, Uuid>("SELECT jobs.send('uploads', '{\"id\":29}'::json)").fetch_one(&mut *undone).await?;
    undone.rollback().await?;
    assert_eq!(rows().await?, [17]);
    let outbox = sqlx::query_scalar::<_, Uuid>("SELECT id FROM jobs.outbox ORDER BY position").fetch_all(&source.mover).await?;
    assert_eq!(outbox, [committed, event], "only the committed transaction publishes work, excluding {aborted}");
    let mut notify = login(endpoints(&held)?.server, "notify_uploads", credential(&held, "notify_uploads", Generated::Password)?, "media_inbox").await?;
    let admitted = sqlx::query_scalar::<_, Uuid>("SELECT jobs.send('uploads', '{\"id\":31}'::json)").fetch_one(&mut notify).await?;
    let read = sqlstate(sqlx::query("SELECT count(*) FROM jobs.job").execute(&mut notify).await)?;
    let keyed = sqlstate(sqlx::query("SELECT jobs.idempotency_key(uuidv7(), 'a')").execute(&mut notify).await)?;
    assert_eq!((read.as_deref(), keyed.as_deref()), (Some("42501"), Some("42501")));
    notify.close().await?;

    let mut blocked = home.mover.begin().await?;
    sqlx::query("LOCK TABLE jobs.job IN ACCESS EXCLUSIVE MODE").execute(&mut *blocked).await?;
    let shutdown = CancellationToken::new();
    let run = async |relay: OutboxRelay, homes: &[RelayDestination]| {
        let _stop = shutdown.clone().drop_guard();
        relay.run(homes, shutdown.clone()).await
    };
    let homes = [home.relay().destination(["uploads"]), log.relay().destination(["api_events"])];
    let recovery = async {
        let _stop = shutdown.clone().drop_guard();
        until(&home.app, "SELECT EXISTS (SELECT FROM pg_locks WHERE relation = 'jobs.job'::regclass AND NOT granted)").await?;
        until(&log.mover, "SELECT EXISTS (SELECT FROM jobs.stream_record)").await?;
        until(&source.mover, "SELECT EXISTS (SELECT FROM jobs.outbox WHERE queue = 'api_events' AND acknowledged_at IS NOT NULL)").await?;
        let pending = sqlx::query_scalar::<_, Uuid>("SELECT id FROM jobs.outbox WHERE acknowledged_at IS NULL").fetch_all(&source.mover).await?;
        assert_eq!(pending, [committed], "the blocked home alone keeps its message at the source");
        blocked.rollback().await?;
        until(&source.mover, "SELECT NOT EXISTS (SELECT FROM jobs.outbox WHERE acknowledged_at IS NULL)").await
    };
    let (recovered, sent, streamed) = tokio::join!(shutdown.run_until_cancelled(Box::pin(recovery)), run(source.relay(), &homes), run(log.relay(), &[]));
    sent?;
    streamed?;
    recovered.ok_or("a relay stopped before its messages arrived")??;
    assert_eq!(sqlx::query("UPDATE jobs.outbox SET acknowledged_at = NULL, accepted_position = NULL WHERE id = $1").bind(committed).execute(&source.mover).await?.rows_affected(), 1);
    assert_eq!(relay(&source.mover, &home.mover).await?, ["duplicate"]);
    assert_eq!(home.receive("uploads").await?, [(admitted, 31), (committed, 17)]);
    let senders = sqlx::query_scalar::<_, Vec<String>>("SELECT senders FROM jobs.queue WHERE name = 'uploads'").fetch_one(&home.app).await?;
    assert_eq!(senders, ["notify_uploads"]);
    let reader = Postgres::new(log.app.clone(), Schema::default()).stream("api_events".to_owned(), "api/notifications".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let entry = work(&reader).await?;
    assert_eq!((entry.position, entry.decode::<Value>()?), (Some(0), json!({"kind":"uploaded","id":17})));
    completed(&reader, &entry, Outcome::Completed).await?;
    reader.close(Shutdown::default()).await?;
    let groups = Schema::default().statistics(&log.mover).await?.consumer_groups;
    assert_eq!(groups, [ConsumerGroup { stream: "api_events".to_owned(), name: "api/notifications".to_owned(), position: 1, lag: 0, dropped: 0, leased: 0 }]);
    let routes = sqlx::query_as::<_, (String, bool, Option<String>)>("SELECT name, stream, remote_app FROM jobs.queue ORDER BY name").fetch_all(&source.mover).await?;
    assert_eq!(routes, [("api_events".to_owned(), true, Some("api".to_owned())), ("uploads".to_owned(), false, Some("media".to_owned()))]);
    Ok(case.closed().await?)
}

#[rstest]
#[case::another_app("archive", "db")]
#[case::another_database_of_the_same_app("media", "spare")]
#[tokio::test]
async fn committed_work_keeps_its_last_home_through_refused_moves_and_withdrawal(#[case] app: &str, #[case] database: &str) -> Result<(), Box<dyn Error>> {
    let queues = Queues::returned_from_spare().await?;
    let first = queues.source.send("uploads", 17).await?;
    queues.refused((app, database), "api_db").await?;
    let second = queues.source.send("uploads", 29).await?;
    place(&queues.case, None).await?;
    queues.refused((app, database), "api_db").await?;
    place(&queues.case, Some(("media", "db"))).await?;
    let third = queues.source.send("uploads", 43).await?;
    assert_eq!(relay(&queues.source.mover, &queues.media.mover).await?, ["job"; 3], "api_db forwards every upload to media_db");
    assert_eq!(queues.media.receive("uploads").await?, [(first, 17), (second, 29), (third, 43)], "media_db after requesting {app}.{database}");
    Ok(queues.case.closed().await?)
}

#[tokio::test]
async fn work_sent_before_routes_named_a_database_stays_with_its_only_receiver() -> Result<(), Box<dyn Error>> {
    let queues = Queues::new().await?;
    let sent = queues.source.send("uploads", 17).await?;
    sqlx::query(UNNAMED_DESTINATION).execute(&queues.source.mover).await?;
    queues.refused(("media", "spare"), "api_db").await?;
    place(&queues.case, Some(("media", "db"))).await?;
    assert_eq!(queues.source.route().await?, Some(json!({"active":true, "app":"media", "database":"media_db"})), "api_db records the receiver of {sent}");
    assert_eq!(relay(&queues.source.mover, &queues.media.mover).await?, ["job"], "api_db forwards {sent}");
    assert_eq!(queues.media.receive("uploads").await?, [(sent, 17)], "media_db after the upgrade");
    Ok(queues.case.closed().await?)
}

#[tokio::test]
async fn work_sent_before_routes_named_a_database_is_never_assigned_between_two_receivers() -> Result<(), Box<dyn Error>> {
    let queues = Queues::returned_from_spare().await?;
    queues.source.send("uploads", 17).await?;
    sqlx::query(UNNAMED_DESTINATION).execute(&queues.source.mover).await?;
    for database in ["db", "spare"] {
        queues.refused(("media", database), "api_db").await?;
    }
    Ok(queues.case.closed().await?)
}

#[tokio::test]
async fn a_lease_blocks_a_move_after_receipts_expire_until_the_worker_finishes_and_the_queue_retires() -> Result<(), Box<dyn Error>> {
    let queues = Queues::new().await?;
    let (source, media, archive) = (&queues.source, &queues.media, &queues.archive);
    let (job, token) = queues.leased_upload().await?;
    sqlx::query("UPDATE jobs.outbox SET acknowledged_at = acknowledged_at - jobs.retention_horizon(NULL)").execute(&source.mover).await?;
    assert_eq!(sqlx::query_scalar::<_, i32>("SELECT deleted_messages FROM jobs.delete_expired()").fetch_one(&source.mover).await?, 1, "api_db expires its acknowledged upload");
    let (origin, positions) = sqlx::query_as::<_, (Uuid, Value)>("SELECT origin, jobs.relayed_positions() FROM jobs.installation").fetch_one(&source.mover).await?;
    let removed = sqlx::query_scalar::<_, i32>("SELECT jobs.delete_receipts($1, $2::json)").bind(origin).bind(&positions).fetch_one(&media.mover).await?;
    assert_eq!(removed, 1, "media_db prunes the receipt of {job}");
    sqlx::query("SELECT jobs.receipts_pruned($1::json)").bind(positions).execute(&source.mover).await?;

    queues.refused(("archive", "db"), "media_db").await?;
    assert!(Schema::default().complete(&media.app, &job, &token).await?, "original delivery {token} of {job}");
    queues.refused(("archive", "db"), "media_db").await?;
    place(&queues.case, None).await?;
    queues.move_to_archive().await?;
    let next = source.send("uploads", 29).await?;
    queues.refused(("media", "db"), "api_db").await?;
    assert_eq!(relay(&source.mover, &archive.mover).await?, ["job"], "api_db forwards {next} to its new home");
    assert_eq!(archive.receive("uploads").await?, [(next, 29)], "archive_db after the move");
    Ok(queues.case.closed().await?)
}

#[tokio::test]
async fn a_receipt_keeps_its_home_after_the_job_expires_and_the_source_is_restored_from_before_the_send() -> Result<(), Box<dyn Error>> {
    let queues = Queues::new().await?;
    let mut admin = endpoints(&queues.held)?.connect("postgres").await?;
    sqlx::query("CREATE DATABASE api_restored TEMPLATE api_db").execute(&mut admin).await?;
    let (job, token) = queues.leased_upload().await?;
    assert!(Schema::default().complete(&queues.media.app, &job, &token).await?, "delivery {token} of {job}");
    sqlx::query("UPDATE jobs.job j SET finished_at = finished_at - q.retention FROM jobs.queue q WHERE j.queue = q.name").execute(&queues.media.mover).await?;
    let expired = sqlx::query_scalar::<_, i32>("SELECT deleted_jobs FROM jobs.delete_expired()").fetch_one(&queues.media.mover).await?;
    assert_eq!(expired, 1, "media_db expires {job}");
    for statement in [KEEP_OWNERSHIP, "DROP DATABASE api_db WITH (FORCE)", "ALTER DATABASE api_restored RENAME TO api_db"] {
        sqlx::query(statement).execute(&mut admin).await?;
    }
    admin.close().await?;
    let queues = Queues { source: Database::open(&queues.held, "api_db")?, ..queues };
    queues.refused(("archive", "db"), "media_db").await?;
    Ok(queues.case.closed().await?)
}

#[tokio::test]
async fn an_unreachable_home_stops_a_move_until_postgres_accepts_connections_again() -> Result<(), Box<dyn Error>> {
    let queues = Queues::new().await?;
    let neighbor = queues.archive.send("archive_copies", 43).await?;
    let mut admin = endpoints(&queues.held)?.connect("postgres").await?;
    let before = queues.rows().await?;
    sqlx::query("ALTER DATABASE media_db ALLOW_CONNECTIONS false").execute(&mut admin).await?;
    let outcome = place(&queues.case, Some(("archive", "db"))).await;
    sqlx::query("ALTER DATABASE media_db ALLOW_CONNECTIONS true").execute(&mut admin).await?;
    admin.close().await?;
    assert_eq!(queues.rows().await?, before, "apply returned {outcome:?}");
    let errors = driver(outcome).ok_or("expected a database failure")?;
    assert_matches!(errors.split_first(), (DriverError::Postgres(PostgresError::Session { database, source, .. }), [])
        if database == "media_db" && source.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("55000"));
    queues.move_to_archive().await?;
    let sent = queues.source.send("uploads", 29).await?;
    assert_eq!(relay(&queues.source.mover, &queues.archive.mover).await?, ["job"], "api_db forwards {sent}");
    assert_eq!(queues.archive.receive("uploads").await?, [(sent, 29)], "archive_db after media_db returned");
    assert_eq!(queues.archive.receive("archive_copies").await?, [(neighbor, 43)], "the unrelated queue of archive_db");
    Ok(queues.case.closed().await?)
}
