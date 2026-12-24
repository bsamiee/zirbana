use core::assert_matches;
use core::future::{pending, ready};
use core::net::Ipv4Addr;
use core::num::{NonZero, ParseIntError};
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;

use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NonEmptyArrayExt;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions, PgSslMode};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::time;
use tokio::time::error::Elapsed;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::projects::plan::Change;
use zirbana_docker::projects::replacement::Retention;
use zirbana_docker::{ContainerSpec, DockerError, ImageReference, Project};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, RemoteQueue, Schema, StreamStorage};
use zirbana_jobs::{
    CancellationReason, DeadLetter, DeadLetterCause, ErrorCode, HandlerResponse, InitialPosition, JobsError, NewJob, Outcome, Poll, PositiveDuration, Postgres, Replay, ScheduleError, Shutdown,
    Worker, WorkerConfig, WorkerEvent,
};
use zirbana_jobs_tests::{Case, ONE, Store, completed, decoded, work};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::postgres::PORT;
use zirbana_registry::PinnedImage;

use super::server::sqlstate;
use crate::support::cleanup::Cleanup;
use crate::support::endpoint::local_docker;
use crate::support::unique;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(super) enum Failed {
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Refusal(#[from] InvalidValue),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Worker(#[from] JobsError),
    #[error(transparent)]
    Postgres(#[from] zirbana_postgres::PostgresError),
    #[error(transparent)]
    Schedule(#[from] ScheduleError),
    #[error(transparent)]
    Case(#[from] zirbana_jobs_tests::Failed),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Port(#[from] ParseIntError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Deadline(#[from] Elapsed),
}

pub(super) const PASSWORD: &str = "zirbana-trial";

#[derive(serde::Deserialize)]
struct Numbered {
    #[serde(rename = "n")]
    number: i64,
}

#[derive(Clone, Copy)]
pub(super) struct Local<'name> {
    name: &'name str,
    stream: Option<StreamStorage>,
    retention: PositiveDuration,
    senders: &'name [&'name str],
}

pub(super) struct Served {
    pub(super) container: String,
    pub(super) port: u16,
}

impl Served {
    async fn pool(&self, user: &str, database: &str) -> Result<PgPool, sqlx::Error> {
        let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(self.port).username(user).password(PASSWORD).database(database).ssl_mode(PgSslMode::Disable);
        PgPoolOptions::new().max_connections(4).connect_with(options).await
    }

    async fn database(&self, database: &str, queues: &[Local<'_>], remote: &[(&str, &str, Option<StreamStorage>)]) -> Result<PgPool, JobsError> {
        let admin = self.pool("postgres", "postgres").await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}"))).execute(&admin).await?;
        admin.close().await;
        let pool = self.pool("postgres", database).await?;
        let schema = Schema::default();
        schema.install(&mut *pool.acquire().await?).await?;
        let local = queues.iter().map(|&Local { name, stream, retention, senders }| {
            let location = QueueLocation::Local { retention, senders: senders.iter().map(|&sender| sender.to_owned()).collect() };
            QueueDefinition { name: name.to_owned(), stream, location }
        });
        let remote = remote.iter().map(|&(name, app, stream)| QueueDefinition {
            name: name.to_owned(),
            stream,
            location: QueueLocation::Remote { destination: RemoteQueue { app: app.to_owned(), database: None }, senders: Vec::new() },
        });
        for queue in local.chain(remote) {
            schema.define(&pool, &queue).await?;
        }
        Ok(pool)
    }

    async fn point(&self, pool: PgPool, database: &str) -> Result<PgPool, sqlx::Error> {
        pool.close().await;
        let admin = self.pool("postgres", "postgres").await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}_point TEMPLATE {database}"))).execute(&admin).await?;
        admin.close().await;
        self.pool("postgres", database).await
    }

    async fn restore(&self, pool: PgPool, database: &str) -> Result<PgPool, sqlx::Error> {
        pool.close().await;
        let admin = self.pool("postgres", "postgres").await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE {database} WITH (FORCE)"))).execute(&admin).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("ALTER DATABASE {database}_point RENAME TO {database}"))).execute(&admin).await?;
        admin.close().await;
        self.pool("postgres", database).await
    }
}

pub(super) async fn on<T>(case: &str, run: impl AsyncFnOnce(&Served) -> Result<T, Failed>) -> Result<T, Failed> {
    let docker = local_docker().await?;
    let image = ServiceEngine::Postgres.image();
    let image = PinnedImage::new(&image.reference, image.digest.clone(), None);
    let name = unique(&format!("host-pg-{case}"));
    let cleanup = Cleanup::containers(&docker, vec![name.clone()]);
    Box::pin(docker.acquire(&image, None)).await?;
    let binding = format!("{PORT}/tcp");
    let published = [(binding.clone(), Some(vec![PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(String::new()) }]))].into();
    let project = Project::new(NAMESPACE, name.clone());
    let body = ContainerCreateBody {
        cmd: Some(["postgres", "-c", "listen_addresses=*"].map(str::to_owned).into()),
        env: Some(vec![format!("POSTGRES_PASSWORD={PASSWORD}")]),
        host_config: Some(HostConfig { port_bindings: Some(published), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let command = ["pg_isready", "--host=127.0.0.1", "--username=postgres"].map(str::to_owned).into_nonempty_vec();
    let probe = Probe { check: Some(Check::Command(command)), within: Duration::from_mins(1) };
    let spec = ContainerSpec { project: project.clone(), name: name.clone(), identity: format!("instance:{name}"), image: ImageReference::from(&image), body, probe, .. };
    Box::pin(docker.apply_change(&project, Change::Create(Box::new(spec)), Retention::Remove)).await.map_err(|failures| io::Error::other(format!("{failures:?}")))?;
    let inspected = docker.api().inspect_container(&name, None).await?;
    let port = inspected
        .network_settings
        .and_then(|settings| settings.ports)
        .and_then(|mut ports| ports.remove(&binding).flatten())
        .and_then(|bindings| bindings.into_iter().find_map(|bound| bound.host_port))
        .ok_or_else(|| io::Error::other(format!("Docker published no port for {binding}")))?
        .parse()?;
    let server = Served { container: name, port };
    let outcome = time::timeout(Duration::from_secs(120), run(&server)).await;
    let cleaned = cleanup.closed().await;
    cleaned?;
    outcome?
}

async fn count(pool: &PgPool, statement: &'static str) -> Result<i64, sqlx::Error> { sqlx::query_scalar::<_, i64>(statement).fetch_one(pool).await }

pub(super) async fn leased(pool: &PgPool, queue: &str, lease: &str) -> Result<(String, String), sqlx::Error> {
    let (id, delivery) = sqlx::query_as::<_, (Uuid, Uuid)>("SELECT id, delivery FROM jobs.lease($1, 5, 1, $2::interval, NULL)").bind(queue).bind(lease).fetch_one(pool).await?;
    Ok((id.to_string(), delivery.to_string()))
}

fn store(pool: &PgPool) -> Postgres { Postgres::new(pool.clone(), Schema::default()) }

pub(super) async fn relay(source: &PgPool, target: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    let receipts = accepted(source, target).await?;
    sqlx::query("SELECT jobs.acknowledge($1::json)").bind(&receipts).execute(source).await?;
    sqlx::query_scalar("SELECT value->>'outcome' FROM json_array_elements($1::json)").bind(receipts).fetch_all(source).await
}

async fn accepted(source: &PgPool, target: &PgPool) -> Result<String, sqlx::Error> {
    let queues = sqlx::query_scalar::<_, String>("SELECT jobs.local_queues()::text").fetch_one(target).await?;
    let batch = sqlx::query_scalar::<_, String>("SELECT jobs.read_outbox($1::json)::text").bind(queues).fetch_one(source).await?;
    sqlx::query_scalar("SELECT jobs.accept_messages($1::json)::text").bind(batch).fetch_one(target).await
}

async fn delete_receipts(source: &PgPool, target: &PgPool) -> Result<i32, sqlx::Error> {
    let (origin, relayed) = sqlx::query_as::<_, (Uuid, String)>("SELECT origin, jobs.relayed_positions()::text FROM jobs.installation").fetch_one(source).await?;
    sqlx::query_scalar("SELECT jobs.delete_receipts($1, $2::json)").bind(origin).bind(relayed).fetch_one(target).await
}

fn cancelled(answer: WorkerEvent) -> Option<(String, CancellationReason)> {
    match answer {
        WorkerEvent::Cancel(cancel) => Some((cancel.lease.id, cancel.reason)),
        WorkerEvent::Work(_) | WorkerEvent::Shutdown => None,
    }
}

async fn await_lock(pool: &PgPool, statement: &str, blocked: bool) -> Result<(), Failed> {
    const WAITING: &str = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND wait_event_type = 'Lock' AND query ILIKE $1)";
    time::timeout(Duration::from_secs(30), async {
        stream::repeat(()).then(|()| sqlx::query_scalar::<_, bool>(WAITING).bind(statement).fetch_one(pool)).try_any(|found| ready(found == blocked)).await
    })
    .await??;
    Ok(())
}

pub(super) const UPLOADS: Local<'static> = {
    const WEEK: PositiveDuration = PositiveDuration::new(Duration::from_hours(168)).unwrap();
    Local { name: "uploads", stream: None, retention: WEEK, senders: &[] }
};
const TRANSCODED: Local<'static> = Local { name: "transcoded", ..UPLOADS };
const ACTIVITY: Local<'static> = Local { name: "activity", stream: Some(StreamStorage { partition_size: NonZero::new(10).unwrap(), max_bytes: None }), ..UPLOADS };
const NONE: Poll = Poll { slots: 0 };

async fn pair(server: &Served, case: u8) -> Result<(PgPool, PgPool), JobsError> {
    let api = server.database(&format!("api{case}"), &[TRANSCODED], &[(UPLOADS.name, "media", None)]).await?;
    Ok((api, server.database(&format!("media{case}"), &[UPLOADS], &[(TRANSCODED.name, "api", None)]).await?))
}

pub(super) async fn stored<T>(server: &Served, case: &str, run: impl AsyncFnOnce(&PgPool) -> Result<T, Failed>) -> Result<T, Failed> {
    let database = format!("case_{}", case.replace('-', "_"));
    let pool = server.database(&database, &[UPLOADS], &[(TRANSCODED.name, "api", None)]).await?;
    let output = run(&pool).await;
    pool.close().await;
    output
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SHARED_CASES]

struct Queued<'case> {
    pool: &'case PgPool,
    database: Postgres,
}

impl Store for Queued<'_> {
    fn worker(&self, config: WorkerConfig) -> Worker { self.database.queue(UPLOADS.name.to_owned(), config) }

    async fn send(&self, job: NewJob) -> Result<String, JobsError> { Schema::default().send(self.pool, UPLOADS.name, &job).await }

    async fn signal(&self, name: &str, payload: &serde_json::value::RawValue) -> Result<usize, JobsError> { Schema::default().signal(self.pool, UPLOADS.name, name, &payload).await }

    async fn dead_letters(&self, limit: NonZero<u16>) -> Result<Vec<DeadLetter>, JobsError> { Schema::default().dead_letters(self.pool, UPLOADS.name, limit).await }

    async fn replay(&self, id: &str) -> Result<Replay, JobsError> { Schema::default().replay(self.pool, id).await }
}

// --- [FENCES]

#[tokio::test]
async fn a_lapsed_lease_no_other_delivery_took_completes_nothing_in_its_callers_transaction() -> Result<(), Failed> {
    on("lapsed", async |server| {
        let media = server.database("lost_delivery", &[UPLOADS], &[]).await?;
        sqlx::query("CREATE TABLE charge (amount int PRIMARY KEY)").execute(&media).await?;
        let sent = sqlx::query_scalar::<_, String>("SELECT jobs.send('uploads', '{\"amount\":17}')::text").fetch_one(&media).await?;
        let (id, delivery) = leased(&media, "uploads", "1 min").await?;
        assert_eq!(id, sent);
        sqlx::query("UPDATE jobs.job SET lease_until = clock_timestamp() - interval '1 s', visible_at = clock_timestamp() - interval '1 s' WHERE id = $1::uuid").bind(&id).execute(&media).await?;
        let mut attempt = media.begin().await?;
        sqlx::query("INSERT INTO charge VALUES (17)").execute(&mut *attempt).await?;
        let rejected = Schema::default().complete(&mut *attempt, &id, &delivery).await;
        assert_matches!(rejected, Err(JobsError::Store { code: ErrorCode::LeaseExpired, .. }));
        assert_eq!(sqlstate(sqlx::query("SELECT amount FROM charge").execute(&mut *attempt).await)?.as_deref(), Some("25P02"));
        attempt.rollback().await?;
        assert!(!sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM charge)").fetch_one(&media).await?);
        let (replayed, retry) = leased(&media, "uploads", "1 min").await?;
        assert_eq!(replayed, id);
        assert_ne!(retry, delivery);
        let settle = async |amount, commit| {
            let mut settling = media.begin().await?;
            Schema::default().complete(&mut *settling, &id, &retry).await?;
            sqlx::query("INSERT INTO charge VALUES ($1)").bind(amount).execute(&mut *settling).await?;
            if commit {
                settling.commit().await?
            } else {
                settling.rollback().await?
            }
            Ok::<(), Failed>(())
        };
        settle(29_i32, false).await?;
        let pending = sqlx::query_as::<_, (String, bool, bool)>("SELECT state::text, delivery = $1::uuid, NOT EXISTS (SELECT FROM charge) FROM jobs.job").bind(&retry).fetch_one(&media).await?;
        assert_eq!(pending, ("waiting".to_owned(), true, true));
        settle(17, true).await?;
        Schema::default().complete(&media, &id, &retry).await?;
        assert_matches!(Schema::default().complete(&media, &id, &delivery).await, Err(JobsError::Store { code: ErrorCode::LeaseExpired, .. }));
        let finished = sqlx::query_as::<_, (i32, String, i32, i64)>("SELECT charge.amount, job.state::text, job.attempt, (SELECT count(*) FROM jobs.attempt_result) FROM charge CROSS JOIN jobs.job")
            .fetch_all(&media)
            .await?;
        assert_eq!(finished, [(17, "done".to_owned(), 2, 1)]);
        Ok(())
    })
    .await
}

async fn one_lapsed_delivery_among_fifty_settles_alone_as_lost_and_its_siblings_apply(server: &Served) -> Result<(), Failed> {
    let statuses = stored(server, "settle", async |pool| {
        sqlx::query("SELECT count(jobs.send('uploads', json_build_object('n', g))) FROM generate_series(1, 50) g").execute(pool).await?;
        let leases = sqlx::query_as::<_, (Uuid, Uuid)>("SELECT id, delivery FROM jobs.lease('uploads', 5, 50, '1 min', NULL)").fetch_all(pool).await?;
        let lapsed = leases.get(17).map(|&(id, _)| id).ok_or_else(|| io::Error::other("fewer than eighteen leases"))?;
        sqlx::query("UPDATE jobs.job SET lease_until = clock_timestamp() - interval '1 s' WHERE id = $1").bind(lapsed).execute(pool).await?;
        let (ids, deliveries) = leases.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        let nexts = vec!["done"; ids.len()];
        let settle = "SELECT jobs.settle($1::uuid[], $2::uuid[], $3::text[], $4::interval[])::text";
        let apply = || sqlx::query_scalar::<_, String>(settle).bind(&ids).bind(&deliveries).bind(&nexts).bind(vec![None::<Duration>; ids.len()]);
        let first = apply().fetch_all(pool).await?;
        let repeated = apply().fetch_all(pool).await?;
        let completed = sqlx::query_scalar::<_, Uuid>("SELECT id FROM jobs.job WHERE state = 'done'").fetch_all(pool).await?.into_iter().collect::<BTreeSet<_>>();
        assert_eq!(completed, ids.into_iter().filter(|id| *id != lapsed).collect(), "only the expired delivery's job remains unfinished");
        Ok((first, repeated))
    })
    .await?;
    let want = (0..50)
        .map(|index| {
            match index {
                17 => "lost",
                _ => "applied",
            }
            .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(statuses, (want.clone(), want), "only the expired middle delivery answers `lost` on the first batch or replay");
    Ok(())
}

async fn handler_holding_its_row_past_a_whole_lease_stalls_no_sibling_renewal(server: &Served) -> Result<(), Failed> {
    const SIBLINGS: usize = 50;
    stored(server, "held", async |pool| {
        let sends = store(pool);
        let queue = sends.queue(UPLOADS.name.to_owned(), WorkerConfig { lease: const { PositiveDuration::new(Duration::from_secs(8)).unwrap() }, ..WorkerConfig::default() });
        stream::iter((0..=SIBLINGS).map(Ok))
            .try_for_each(async |index| {
                Schema::default().send(pool, "uploads", &NewJob::new(&serde_json::json!({ "n": index }))?).await?;
                Ok::<(), Failed>(())
            })
            .await?;
        let held = stream::iter(0..=SIBLINGS).then(|_| work(&queue)).try_collect::<Vec<_>>().await?;
        let holder = held.first().ok_or_else(|| io::Error::other("no work"))?;
        let deadlines = "SELECT id::text, delivery::text, lease_until::text FROM jobs.job WHERE lease_until > clock_timestamp() AND id <> $1::uuid ORDER BY id";
        let before = sqlx::query_as::<_, (String, String, String)>(deadlines).bind(&holder.lease.id).fetch_all(pool).await?;
        let mut stepping = pool.begin().await?;
        sqlx::query("SELECT jobs.step($1::uuid, $2::uuid, 'hold', NULL)").bind(&holder.lease.id).bind(&holder.lease.delivery).execute(&mut *stepping).await?;
        let polled = cancelled(time::timeout(Duration::from_secs(16), queue.poll(NONE)).await??);
        let after = sqlx::query_as::<_, (String, String, String)>(deadlines).bind(&holder.lease.id).fetch_all(pool).await?;
        stepping.rollback().await?;
        assert_eq!(polled, Some((holder.lease.id.clone(), CancellationReason::Lost)), "the held lease alone is lost");
        assert_eq!((before.len(), after.len()), (SIBLINGS, SIBLINGS), "every sibling keeps a live lease");
        assert!(
            before.iter().zip(&after).all(|((id, delivery, initial), (renewed, kept, deadline))| id == renewed && delivery == kept && deadline > initial),
            "each sibling renewed its original delivery"
        );
        Ok(())
    })
    .await
}

async fn completion_whose_row_another_transaction_holds_lets_other_work_go_out(server: &Served) -> Result<(), Failed> {
    stored(server, "busy", async |pool| {
        let sends = store(pool);
        let queue = sends.queue(UPLOADS.name.to_owned(), WorkerConfig::default());
        Schema::default().send(pool, "uploads", &decoded(r#"{"payload":{"n":1}}"#)?).await?;
        let held = work(&queue).await?;
        let mut stepping = pool.begin().await?;
        sqlx::query("SELECT jobs.step($1::uuid, $2::uuid, 'hold', NULL)").bind(&held.lease.id).bind(&held.lease.delivery).execute(&mut *stepping).await?;
        let mut completing = core::pin::pin!(completed(&queue, &held, Outcome::Completed));
        let sibling = Schema::default().send(pool, "uploads", &decoded(r#"{"payload":{"n":2}}"#)?).await?;
        let handed = tokio::select! {
            result = &mut completing => return Err(io::Error::other(format!("completion returned while its transaction held the row: {result:?}")).into()),
            handed = time::timeout(Duration::from_secs(20), work(&queue)) => handed??,
        };
        let state = "SELECT state::text FROM jobs.job WHERE id = $1::uuid";
        assert_eq!(handed.lease.id, sibling, "the sibling goes out");
        tokio::select! {
            result = &mut completing => return Err(io::Error::other(format!("completion returned while its sibling settled separately: {result:?}")).into()),
            result = time::timeout(Duration::from_secs(5), completed(&queue, &handed, Outcome::Completed)) => result??,
        }
        let waiting = sqlx::query_scalar::<_, String>(state).bind(&held.lease.id).fetch_one(pool).await?;
        let done = sqlx::query_scalar::<_, String>(state).bind(&handed.lease.id).fetch_one(pool).await?;
        assert_eq!((waiting.as_str(), done.as_str()), ("waiting", "done"), "the held completion waits alone");
        stepping.rollback().await?;
        completing.await?;
        assert_eq!(sqlx::query_scalar::<_, String>(state).bind(&held.lease.id).fetch_one(pool).await?, "done", "the completion follows the rollback");
        Ok(())
    })
    .await
}

async fn a_poll_leases_only_its_slots_and_hands_them_in_visibility_order(server: &Served) -> Result<(), Failed> {
    stored(server, "lease-order", async |pool| {
        let queue = store(pool).queue(UPLOADS.name.to_owned(), WorkerConfig::default());
        sqlx::query("SELECT count(jobs.send('uploads', json_build_object('n', g))) FROM generate_series(1, 5) g").execute(pool).await?;
        let reversed = "UPDATE jobs.job j SET visible_at = clock_timestamp() - interval '1 min' + s.n * interval '1 s' \
             FROM (SELECT id, row_number() OVER (ORDER BY message->>'n' DESC) AS n FROM jobs.job) s WHERE j.id = s.id";
        sqlx::query(reversed).execute(pool).await?;
        let first = match queue.poll(Poll { slots: 3 }).await? {
            WorkerEvent::Work(first) => Ok(first),
            WorkerEvent::Cancel(_) | WorkerEvent::Shutdown => Err(io::Error::other("a poll of three slots took no work")),
        }?;
        let leased = sqlx::query_scalar::<_, i64>("SELECT (message->>'n')::bigint FROM jobs.job WHERE delivery IS NOT NULL ORDER BY (message->>'n')::bigint DESC").fetch_all(pool).await?;
        assert_eq!(leased, [5, 4, 3], "the first three visible jobs occupy the three available slots");
        let handed = stream::once(ready(Ok(first)))
            .chain(stream::iter(1..5).then(|_| work(&queue)))
            .map_err(Failed::from)
            .and_then(async |entry| {
                let number = entry.decode::<Numbered>()?.number;
                completed(&queue, &entry, Outcome::Completed).await?;
                Ok(number)
            })
            .try_collect::<Vec<_>>()
            .await?;
        assert_eq!(handed, [5, 4, 3, 2, 1], "the first batch drains before jobs visible later");
        Ok(())
    })
    .await
}

// --- [TRANSFERS]

#[tokio::test]
async fn a_send_wakes_the_relay_and_the_workers_of_its_queue_alone() -> Result<(), Failed> {
    Box::pin(on("wake", async |server| {
        let (api, media) = pair(server, 20).await?;
        let [source, target] = [&api, &media].map(|pool| PgConnectOptions::clone(&pool.connect_options()));
        let config = WorkerConfig { poll_interval: const { PositiveDuration::new(Duration::from_hours(1)).unwrap() }, ..WorkerConfig::default() };
        let worker = store(&media).with_notifications(target.clone()).queue(UPLOADS.name.to_owned(), config);
        let mut other = PgListener::connect_with(&media).await?;
        let channel = sqlx::query_scalar::<_, String>("SELECT jobs.channel('transcoded')").fetch_one(&media).await?;
        other.listen(&channel).await?;
        let shutdown = CancellationToken::new();
        let relay = OutboxRelay::new(source, Schema::default());
        let targets = [OutboxRelay::new(target, Schema::default()).destination([UPLOADS.name])];
        let sending = async {
            let _stopped = shutdown.clone().drop_guard();
            for number in 1..=3 {
                time::sleep(Duration::from_secs(2)).await;
                sqlx::query("SELECT jobs.send('uploads', json_build_object('n', $1))").bind(number).execute(&api).await?;
                let received = time::timeout(Duration::from_secs(2), work(&worker)).await??;
                assert_eq!(received.decode::<Numbered>()?.number, i64::from(number), "an idle relay and an idle worker take the send without a poll");
                completed(&worker, &received, Outcome::Completed).await?;
            }
            Ok::<_, Failed>(())
        };
        let (relayed, sent) = tokio::join!(relay.run(&targets, shutdown.clone()), sending);
        sent?;
        relayed?;
        assert_matches!(other.next_buffered(), None, "another queue's channel stays silent");
        assert_matches!(time::timeout(Duration::from_millis(100), other.recv()).await, Err(Elapsed { .. }), "another queue's channel stays silent");
        let snapshot = Schema::default().statistics(&media).await?;
        assert_matches!(snapshot.queues.as_slice(), [queue] if queue.name == UPLOADS.name && (queue.ready, queue.leased, queue.oldest_ready) == (0, 0, None));
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn concurrent_relays_deliver_each_source_record_once() -> Result<(), Failed> {
    let moved = on("concurrent-transfer", async |server| {
        let (api, media) = pair(server, 2).await?;
        sqlx::query("SELECT count(jobs.send('uploads', json_build_object('n', g))) FROM generate_series(1, 50000) g").execute(&api).await?;
        let drain = || stream::repeat(()).then(|()| relay(&api, &media)).try_any(|moved| ready(moved.is_empty()));
        let (first, second) = tokio::join!(drain(), drain());
        first?;
        second?;
        let payloads = sqlx::query_scalar::<_, i32>("SELECT (message->>'n')::int FROM jobs.job ORDER BY (message->>'n')::int").fetch_all(&media).await?;
        let differing = count(&media, "SELECT count(*) FROM jobs.inbox r FULL JOIN jobs.job j ON j.id = r.id WHERE j.id IS NULL OR r.id IS NULL OR r.job IS DISTINCT FROM j.id").await?;
        Ok((payloads, differing, count(&api, "SELECT count(*) FROM jobs.outbox WHERE acknowledged_at IS NULL").await?))
    })
    .await?;
    assert!(moved.0.iter().copied().eq(1..=50_000), "each payload occurs exactly once in the destination");
    assert_eq!((moved.1, moved.2), (0, 0), "every destination job matches its receipt and every source row is acknowledged");
    Ok(())
}

#[tokio::test]
async fn a_receipt_outlives_an_acknowledgment_that_never_committed() -> Result<(), Failed> {
    let retired = on("w3", async |server| {
        let (api, media) = pair(server, 3).await?;
        sqlx::query("SELECT jobs.send('uploads', '{\"n\":1}')").execute(&api).await?;
        accepted(&api, &media).await?;
        let unacknowledged = delete_receipts(&api, &media).await?;
        let retried = relay(&api, &media).await?;
        let jobs = sqlx::query_scalar::<_, i32>("SELECT (message->>'n')::int FROM jobs.job").fetch_all(&media).await?;
        sqlx::query("UPDATE jobs.outbox SET acknowledged_at = acknowledged_at - interval '1 day'").execute(&api).await?;
        sqlx::query("SELECT jobs.delete_expired()").execute(&api).await?;
        Ok((unacknowledged, retried, jobs, delete_receipts(&api, &media).await?))
    })
    .await?;
    assert_eq!(retired, (0, vec!["duplicate".to_owned()], vec![1], 1), "the receipt survives until the source acknowledges the same payload and its recovery window closes");
    Ok(())
}

#[tokio::test]
async fn a_restored_destination_requeues_what_it_lost_and_nothing_deleted() -> Result<(), Failed> {
    let reopened = on("w4", async |server| {
        let (api, kept) = pair(server, 4).await?;
        sqlx::query("SELECT jobs.send('uploads', '{\"n\":\"A\"}')").execute(&api).await?;
        relay(&api, &kept).await?;
        sqlx::query("UPDATE jobs.outbox SET acknowledged_at = acknowledged_at - interval '1 day'").execute(&api).await?;
        sqlx::query("SELECT jobs.delete_expired()").execute(&api).await?;
        let retired = delete_receipts(&api, &kept).await?;
        sqlx::query("DELETE FROM jobs.job").execute(&kept).await?;
        let pointed = server.point(kept, "media4").await?;
        sqlx::query("SELECT jobs.send('uploads', '{\"n\":\"B\"}')").execute(&api).await?;
        relay(&api, &pointed).await?;
        let media = server.restore(pointed, "media4").await?;
        sqlx::query("SELECT jobs.send('uploads', '{\"n\":\"C\"}')").execute(&api).await?;
        let suspended = relay(&api, &media).await?;
        let local = sqlx::query_scalar::<_, String>("SELECT jobs.local_queues()::text").fetch_one(&media).await?;
        let reopened = sqlx::query_scalar::<_, i32>("SELECT jobs.requeue_after_restore($1::json)").bind(local).fetch_one(&api).await?;
        let moved = relay(&api, &media).await?;
        let jobs = sqlx::query_scalar::<_, String>("SELECT string_agg(message->>'n', ',' ORDER BY message->>'n') FROM jobs.job").fetch_one(&media).await?;
        Ok((retired, suspended, reopened, moved, jobs))
    })
    .await?;
    assert_eq!(reopened, (1, Vec::new(), 1, vec!["job".to_owned(); 2], "B,C".to_owned()), "transfer waits until the restored home's high-water reopens B, which then moves before C");
    Ok(())
}

#[tokio::test]
async fn a_receipt_outlives_the_send_a_restore_of_its_source_took_away() -> Result<(), Failed> {
    let kept = on("w5", async |server| {
        let (source, media) = pair(server, 5).await?;
        let pointed = server.point(source, "api5").await?;
        sqlx::query("SELECT jobs.send('uploads', '{\"n\":1}')").execute(&pointed).await?;
        relay(&pointed, &media).await?;
        let api = server.restore(pointed, "api5").await?;
        let retired = delete_receipts(&api, &media).await?;
        Ok((retired, count(&media, "SELECT count(*) FROM jobs.inbox").await?))
    })
    .await?;
    assert_eq!(kept, (0, 1), "a source restored to before its send holds no row of it, and the home keeps its receipt for a rerun's resend");
    Ok(())
}

async fn schedule_enqueues_an_occurrence_only_past_the_last_one_its_queue_enqueued(server: &Served) -> Result<(), Failed> {
    const OCCURRENCES: [(&str, &str); 5] =
        [("uploads", "2026-11-30T03:00:00Z"), ("uploads", "2026-11-30T03:00:00Z"), ("uploads", "2026-11-30T02:00:00Z"), ("nightly", "2026-11-30T03:00:00Z"), ("uploads", "2026-12-01T03:00:00Z")];
    let enqueued = stored(server, "fired", async |pool| {
        sqlx::query("SELECT jobs.define_queue('nightly', false, '7 days', '{}')").execute(pool).await?;
        let enqueued = stream::iter(OCCURRENCES)
            .then(async |(queue, due)| sqlx::query_scalar::<_, bool>("SELECT jobs.enqueue_scheduled($1, $2::timestamptz, false) = $2::timestamptz").bind(queue).bind(due).fetch_one(pool).await)
            .try_collect::<Vec<_>>()
            .await?;
        Ok((enqueued, count(pool, "SELECT count(*) FROM jobs.job").await?))
    })
    .await?;
    assert_eq!(enqueued, (vec![true, true, false, true, true], 3), "03:00 on `uploads`, again, 02:00 as a changed expression would name, 03:00 on `nightly`, and the next day's 03:00 on `uploads`");
    Ok(())
}

#[tokio::test]
async fn a_resend_whose_record_differs_from_its_receipt_conflicts_unacknowledged_and_is_taken_no_more() -> Result<(), Failed> {
    let parked = on("conflict", async |server| {
        let (api, media) = pair(server, 10).await?;
        let original = sqlx::query_scalar::<_, String>("SELECT jobs.send('uploads', '{\"n\":1}')::text").fetch_one(&api).await?;
        relay(&api, &media).await?;
        sqlx::query("UPDATE jobs.outbox SET acknowledged_at = NULL, accepted_position = NULL, message = '{\"n\":2}', digest = jobs.digest(queue, id, signal, key, NULL, '{\"n\":2}', headers)")
            .execute(&api)
            .await?;
        let conflicted = relay(&api, &media).await?;
        let held = sqlx::query_as::<_, (bool, bool)>("SELECT acknowledged_at IS NULL, conflicted_at IS NOT NULL FROM jobs.outbox WHERE id = $1::uuid").bind(&original).fetch_one(&api).await?;
        let after = sqlx::query_scalar::<_, String>("SELECT jobs.send('uploads', '{\"n\":3}')::text").fetch_one(&api).await?;
        let continued = relay(&api, &media).await?;
        let jobs = sqlx::query_as::<_, (String, i32)>("SELECT id::text, (message->>'n')::int FROM jobs.job ORDER BY (message->>'n')::int").fetch_all(&media).await?;
        assert_eq!(jobs, [(original, 1), (after, 3)]);
        Ok((conflicted, continued, held))
    })
    .await?;
    assert_eq!(parked, (vec!["conflict".to_owned()], vec!["job".to_owned()], (true, true)), "later sends move while the changed record stays parked and unacknowledged");
    Ok(())
}

#[tokio::test]
async fn a_rerun_after_its_destination_is_restored_sends_the_ids_of_its_first_run() -> Result<(), Failed> {
    let (sent, resent, first, moved, jobs) = on("w6", async |server| {
        let api = server.database("api6", &[TRANSCODED], &[]).await?;
        let source = server.database("media6", &[UPLOADS], &[(TRANSCODED.name, "api", None)]).await?;
        sqlx::query("SELECT jobs.send('uploads', '{\"u\":1}')").execute(&source).await?;
        let (id, delivery) = leased(&source, "uploads", "1 min").await?;
        let completed = async |pool: &PgPool, holder: &str| {
            let mut transaction = pool.begin().await?;
            Schema::default().complete(&mut *transaction, &id, holder).await?;
            let ids = vec![
                Schema::default().send(&mut *transaction, "transcoded", &decoded(r#"{"payload":{"r":"720"}}"#)?).await?,
                Schema::default().send(&mut *transaction, "transcoded", &decoded(r#"{"payload":{"r":"1080"}}"#)?).await?,
            ];
            transaction.commit().await?;
            Ok::<_, Failed>(ids)
        };
        let pointed = server.point(source, "media6").await?;
        let sent = completed(&pointed, &delivery).await?;
        let first = relay(&pointed, &api).await?;
        let media = server.restore(pointed, "media6").await?;
        sqlx::query("UPDATE jobs.job SET visible_at = now(), lease_until = now()").execute(&media).await?;
        let (_, again) = leased(&media, "uploads", "1 min").await?;
        let resent = completed(&media, &again).await?;
        let moved = relay(&media, &api).await?;
        let jobs = sqlx::query_as::<_, (String, i32)>("SELECT id::text, (message->>'r')::int FROM jobs.job ORDER BY (message->>'r')::int").fetch_all(&api).await?;
        Ok((sent, resent, first, moved, jobs))
    })
    .await?;
    assert_eq!(sent, resent, "replaying the same application transaction reuses both send identities in order");
    assert_eq!((first, moved), (vec!["job".to_owned(); 2], vec!["duplicate".to_owned(); 2]));
    assert_eq!(jobs, sent.into_iter().zip([720, 1080]).collect::<Vec<_>>(), "the destination retains one original job for each send");
    Ok(())
}

// --- [STEPS]

async fn answered(pool: &PgPool, call: &'static str, job: &str, delivery: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<String>>(call).bind(job).bind(delivery).fetch_one(pool).await
}

#[tokio::test]
async fn a_wait_and_a_signal_of_one_name_serialize_and_an_early_signal_is_kept() -> Result<(), Failed> {
    const FIRST: &str = "SELECT jobs.wait($1::uuid, $2::uuid, 'approved:1', '1 hour')::text";
    let waited = on("w7", async |server| {
        let media = server.database("media7", &[UPLOADS], &[]).await?;
        sqlx::query("SELECT jobs.send('uploads', '{}')").execute(&media).await?;
        let (id, delivery) = leased(&media, "uploads", "1 min").await?;
        let mut waiting = media.begin().await?;
        let suspended = sqlx::query_scalar::<_, Option<String>>(FIRST).bind(&id).bind(&delivery).fetch_one(&mut *waiting).await?;
        let emission = async { Ok::<_, Failed>(sqlx::query_scalar::<_, i32>("SELECT jobs.signal('uploads', 'approved:1', '{\"by\":\"ana\"}')").fetch_one(&media).await?) };
        let releasing = async {
            await_lock(&media, "%jobs.signal%", true).await?;
            waiting.commit().await?;
            Ok::<_, Failed>(())
        };
        let (woken, released) = tokio::join!(emission, releasing);
        let ((), woken) = (released?, woken?);
        let visible = count(&media, "SELECT count(*) FROM jobs.job WHERE visible_at <= clock_timestamp() AND delivery IS NULL").await?;
        let (_, again) = leased(&media, "uploads", "1 min").await?;
        let replayed = answered(&media, FIRST, &id, &again).await?;
        let attempt = count(&media, "SELECT attempt::bigint FROM jobs.job").await?;
        sqlx::query("SELECT jobs.signal('uploads', 'approved:2', '{\"by\":\"bo\"}')").execute(&media).await?;
        let early = answered(&media, "SELECT jobs.wait($1::uuid, $2::uuid, 'approved:2', '1 hour')::text", &id, &again).await?;
        Ok((suspended, woken, visible, replayed, attempt, early))
    })
    .await?;
    let event = |by: &str| Some(format!(r#"{{"signal": {{"by": "{by}"}}}}"#));
    assert_eq!(waited, (None, 1, 1, event("ana"), 1, event("bo")), "the signal wakes its run after the wait commits, and the early signal is kept");
    Ok(())
}

#[tokio::test]
async fn a_replayed_sleep_keeps_its_first_deadline() -> Result<(), Failed> {
    const SLEEP: &str = "SELECT jobs.sleep($1::uuid, $2::uuid, '3 s')::text";
    let slept = on("w8", async |server| {
        let jobs = server.database("media8", &[UPLOADS], &[]).await?;
        sqlx::query("SELECT jobs.send('uploads', '{}')").execute(&jobs).await?;
        let (job, first) = leased(&jobs, "uploads", "1 min").await?;
        let deadline = async || sqlx::query_scalar::<_, String>("SELECT deadline::text FROM jobs.workflow_step").fetch_one(&jobs).await;
        let asleep = answered(&jobs, SLEEP, &job, &first).await?;
        let until = deadline().await?;
        sqlx::query("UPDATE jobs.job SET visible_at = now()").execute(&jobs).await?;
        let (_, early) = leased(&jobs, "uploads", "1 min").await?;
        let at_one = answered(&jobs, SLEEP, &job, &early).await?;
        let kept = deadline().await? == until;
        sqlx::query("UPDATE jobs.workflow_step SET deadline = clock_timestamp() - interval '1 s'").execute(&jobs).await?;
        sqlx::query("UPDATE jobs.job SET visible_at = now()").execute(&jobs).await?;
        let (_, late) = leased(&jobs, "uploads", "1 min").await?;
        let past = answered(&jobs, SLEEP, &job, &late).await?;
        Ok((asleep, at_one, kept, past, count(&jobs, "SELECT attempt::bigint FROM jobs.job").await?))
    })
    .await?;
    let (no, yes) = (Some("false".to_owned()), Some("true".to_owned()));
    assert_eq!(slept, (no.clone(), no, true, yes, 1), "replayed before its deadline it keeps it, past it it returns, and its suspensions gave back their attempts");
    Ok(())
}

async fn a_completion_short_of_its_journal_and_a_wait_with_no_timeout_are_refused_and_a_key_is_derived(server: &Served) -> Result<(), Failed> {
    let refused = stored(server, "journal", async |pool| {
        sqlx::query("SELECT jobs.send('uploads', '{}')").execute(pool).await?;
        let (run, first) = leased(pool, "uploads", "1 min").await?;
        sqlx::query("SELECT jobs.step($1::uuid, $2::uuid, 'charge', '{\"id\":\"ch_1\"}')").bind(&run).bind(&first).execute(pool).await?;
        sqlx::query("UPDATE jobs.job SET visible_at = now(), lease_until = now()").execute(pool).await?;
        let (_, replay) = leased(pool, "uploads", "1 min").await?;
        let short = sqlstate(sqlx::query("SELECT jobs.complete($1::uuid, $2::uuid)").bind(&run).bind(&replay).execute(pool).await)?;
        let unbounded = sqlstate(answered(pool, "SELECT jobs.wait($1::uuid, $2::uuid, 'approved', NULL)::text", &run, &replay).await)?;
        let key = sqlx::query_scalar::<_, String>("SELECT jobs.idempotency_key($1::uuid, 'post')::text").bind(&run).fetch_one(pool).await?;
        let core = match Schema::default().handle(pool, &decoded(&format!(r#"{{"key":{{"id":"{run}","name":"post"}}}}"#))?).await? {
            HandlerResponse::Key(text) => Some(text),
            HandlerResponse::Step { result: _ } | HandlerResponse::Sleep(_) | HandlerResponse::Wait(_) | HandlerResponse::Signal(_) => None,
        };
        Ok((short, unbounded, Some(key) == core))
    })
    .await?;
    assert_eq!(refused, (Some("JB004".to_owned()), Some("22004".to_owned()), true), "a completion that replayed none of its one step, a wait with no timeout, and the core's key against the schema's");
    Ok(())
}

// --- [STORE]

#[tokio::test]
async fn sender_role_sends_and_emits_to_the_queue_admitting_it_and_to_no_other() -> Result<(), Failed> {
    let sent = on("sender", async |server| {
        let admitting = Local { senders: &["sender"], ..UPLOADS };
        let owner = server.database("sending", &[admitting, Local { name: "private", ..TRANSCODED }], &[(TRANSCODED.name, "api", None)]).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE ROLE sender LOGIN PASSWORD '{PASSWORD}'; GRANT USAGE ON SCHEMA jobs TO sender; GRANT EXECUTE ON FUNCTION jobs.send, jobs.signal TO sender")))
            .execute(&owner)
            .await?;
        let sender = server.pool("sender", "sending").await?;
        Schema::default().send(&sender, "uploads", &decoded(r#"{"payload":{"n":1}}"#)?).await?;
        let emitted = sqlstate(sqlx::query("SELECT jobs.signal('uploads', 'approved:1', '{}')").execute(&sender).await)?;
        let private = sqlstate(sqlx::query("SELECT jobs.send('private', '{}')").execute(&sender).await)?;
        let elsewhere = sqlstate(sqlx::query("SELECT jobs.send('transcoded', '{}')").execute(&sender).await)?;
        let raised = sqlstate(sqlx::query("SELECT jobs.signal('private', 'approved:1', '{}')").execute(&sender).await)?;
        let read = sqlstate(sqlx::query("SELECT count(*) FROM jobs.job").execute(&sender).await)?;
        let held = sqlx::query_as::<_, (i64, i64, i64)>("SELECT (SELECT count(*) FROM jobs.job), (SELECT count(*) FROM jobs.outbox), (SELECT count(*) FROM jobs.signal)").fetch_one(&owner).await?;
        Ok(((emitted, held, read), (private, elsewhere, raised)))
    })
    .await?;
    let refused = Some("42501".to_owned());
    assert_eq!(sent.0, (None, (1, 0, 1), refused.clone()), "a role the row of `uploads` admits sends and emits there, reading no table");
    assert_eq!(sent.1, (refused.clone(), refused.clone(), refused), "no other queue takes its send or its emission");
    Ok(())
}

#[tokio::test]
async fn transfer_of_compressible_messages_takes_no_more_bytes_than_work_mem_allows() -> Result<(), Failed> {
    let taken = on("compressible", async |server| {
        const PASS: &str = "SELECT json_array_length(t->'rows'), octet_length(t::text), pg_size_bytes(current_setting('work_mem')) \
             FROM (SELECT jobs.read_outbox($1::json) AS t) s";
        let (api, media) = pair(server, 9).await?;
        sqlx::query("SELECT count(jobs.send('uploads', to_json(repeat('a', 100000)))) FROM generate_series(1, 200)").execute(&api).await?;
        let homed = sqlx::query_scalar::<_, String>("SELECT jobs.local_queues()::text").fetch_one(&media).await?;
        Ok(sqlx::query_as::<_, (i32, i32, i64)>(PASS).bind(homed).fetch_one(&api).await?)
    })
    .await?;
    let (rows, bytes, budget) = taken;
    assert!((1..200).contains(&rows), "a pass of 100 KB messages of one repeated character stops before all 200, taking {rows}");
    assert!(i64::from(bytes) <= budget + 4096, "a pass's {bytes} bytes stay within the {budget} bytes of `work_mem` and one envelope");
    Ok(())
}

#[tokio::test]
async fn task_renews_a_lease_past_a_renewal_its_lock_wait_ended_and_keeps_its_delivery() -> Result<(), Failed> {
    const DEADLINE: &str = "SELECT lease_until::text FROM jobs.job WHERE id = $1::uuid";
    let held = on("task", async |server| {
        let pool = server.database("store", &[UPLOADS], &[]).await?;
        let database = store(&pool);
        let holder = database.queue(UPLOADS.name.to_owned(), WorkerConfig::default());
        let id = Schema::default().send(&pool, UPLOADS.name, &NewJob::new(&serde_json::json!({}))?).await?;
        let taken = work(&holder).await?;
        let first = sqlx::query_scalar::<_, String>(DEADLINE).bind(&id).fetch_one(&pool).await?;
        let mut locking = pool.begin().await?;
        sqlx::query("LOCK TABLE jobs.job IN ACCESS EXCLUSIVE MODE").execute(&mut *locking).await?;
        await_lock(&pool, "%jobs.renew%", true).await?;
        await_lock(&pool, "%jobs.renew%", false).await?;
        locking.rollback().await?;
        stream::repeat(()).then(|()| sqlx::query_scalar::<_, String>(DEADLINE).bind(&id).fetch_one(&pool)).try_any(|deadline| ready(deadline > first)).await?;
        let kept = sqlx::query_scalar::<_, bool>("SELECT attempt = 1 AND delivery = $2::uuid FROM jobs.job WHERE id = $1::uuid").bind(&id).bind(&taken.lease.delivery).fetch_one(&pool).await?;
        completed(&holder, &taken, Outcome::Completed).await?;
        let done = sqlx::query_scalar::<_, String>("SELECT state::text FROM jobs.job WHERE id = $1::uuid").bind(&id).fetch_one(&pool).await?;
        Ok((kept, done))
    })
    .await?;
    assert_eq!(held, (true, "done".to_owned()), "a renewal ended by its 1 s lock wait is retried, the lease keeps its first attempt and delivery, and its holder completes it");
    Ok(())
}

async fn schedule_copies_enqueue_each_slot_once_and_a_queue_stored_elsewhere_is_refused_at_its_lease(server: &Served) -> Result<(), Failed> {
    let slots = stored(server, "schedule", async |pool| {
        let database = store(pool);
        let config = WorkerConfig { schedule: Some("0 3 * * *".parse()?), ..WorkerConfig::default() };
        let (first, copy) = (database.queue(UPLOADS.name.to_owned(), config.clone()), database.queue(UPLOADS.name.to_owned(), config));
        let today = jiff::tz::Offset::UTC.to_datetime(jiff::Timestamp::now()).date();
        let at_three = |date: jiff::civil::Date| jiff::tz::Offset::UTC.to_timestamp(date.at(3, 0, 0, 0));
        let (this, last) = (at_three(today)?, at_three(today.yesterday()?)?);
        let due = if this <= jiff::Timestamp::now() { this } else { last };
        copy.shutdown(Shutdown::default());
        let again = matches!(copy.poll(NONE).await?, WorkerEvent::Shutdown);
        let payload = work(&first).await?.payload.get().to_owned();
        let held = count(pool, "SELECT count(*) FROM jobs.job").await?;
        let refused = database.queue(TRANSCODED.name.to_owned(), WorkerConfig::default()).poll(ONE).await.err().and_then(|failure| failure.code());
        Ok(((decoded::<jiff::Timestamp>(&payload)? == due, again, held), refused))
    })
    .await?;
    assert_eq!(
        slots,
        ((true, true, 1), Some(ErrorCode::WrongQueueKind)),
        "two copies of a schedule enqueue its newest 03:00 slot once, as its timestamp, and a lease of a queue stored elsewhere fails with `JB005`"
    );
    Ok(())
}

// --- [STREAMS]

async fn streamed<T>(case: &str, run: impl AsyncFnOnce(&PgPool) -> Result<T, Failed>) -> Result<T, Failed> {
    on(case, async |server| {
        let events = server.database("events", &[ACTIVITY], &[]).await?;
        let api = server.database("api", &[], &[(ACTIVITY.name, "events", ACTIVITY.stream)]).await?;
        sqlx::query("SELECT count(jobs.send('activity', json_build_object('n', g), CASE WHEN g <= 3 THEN 'cart' END)) FROM generate_series(1, 15) g").execute(&api).await?;
        relay(&api, &events).await?;
        sqlx::query("SELECT count(jobs.send('activity', json_build_object('n', g))) FROM generate_series(16, 25) g").execute(&events).await?;
        assert_eq!(count(&events, "SELECT jobs.append_records('activity')::bigint").await?, 25, "the outbox and the stream buffer reach one stream");
        run(&events).await
    })
    .await
}

fn feed(pool: &PgPool) -> Worker { store(pool).stream(ACTIVITY.name.to_owned(), "api/feed".to_owned(), InitialPosition::Start, WorkerConfig::default()) }

#[tokio::test]
async fn replicas_of_a_group_share_a_stream_and_records_of_one_key_stay_in_order() -> Result<(), Failed> {
    streamed("stream-replicas", async |events| {
        let (one, two) = (feed(events), feed(events));
        let first = work(&one).await?;
        let other = work(&two).await?;
        assert_eq!((first.position, other.position), (Some(0), Some(3)), "the second replica passes the two records held back by the first one's key");
        completed(&one, &first, Outcome::Failed).await?;
        let next = time::timeout(Duration::from_secs(5), async {
            loop {
                let entry = work(&one).await?;
                match entry.position {
                    Some(1) => break Ok::<_, Failed>(entry),
                    _ => completed(&one, &entry, Outcome::Completed).await?,
                }
            }
        })
        .await??;
        assert_eq!(next.decode::<Numbered>()?.number, 2, "a dead letter lets its key continue");
        let dead = Schema::default().dead_letters(events, ACTIVITY.name, NonZero::<u16>::MIN).await?;
        let [letter] = dead.as_slice() else { return Err(io::Error::other(format!("expected one dead letter, got {dead:?}")).into()) };
        let origin = letter.stream.as_ref().map(|entry| (entry.group.as_str(), entry.position));
        assert_eq!((&letter.id, letter.cause, origin), (&first.lease.id, DeadLetterCause::Failed, Some(("api/feed", 0))));
        completed(&two, &other, Outcome::Completed).await?;
        one.close(Shutdown::default()).await?;
        let snapshot = Schema::default().statistics(events).await?;
        assert_matches!(snapshot.consumer_groups.as_slice(), [group] if (group.position, group.leased) == (1, 0), "shutdown gives back the record in hand");
        assert!(Schema::default().seek(events, ACTIVITY.name, "api/feed", InitialPosition::At(24)).await?, "a group with no record in hand moves while a worker waits");
        let last = time::timeout(Duration::from_secs(5), work(&two)).await??;
        assert_eq!(last.position, Some(24));
        assert!(!Schema::default().seek(events, ACTIVITY.name, "api/feed", InitialPosition::Start).await?, "a group with a record in hand stays");
        completed(&two, &last, Outcome::Completed).await?;
        assert_matches!(Schema::default().replay(events, &letter.id).await?, Replay::Queued);
        assert_eq!(time::timeout(Duration::from_secs(5), work(&two)).await??.lease.id, first.lease.id, "a replayed record returns to its group");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_record_whose_lease_lapses_goes_to_another_replica_under_a_fresh_delivery() -> Result<(), Failed> {
    streamed("stream-takeover", async |events| {
        let (one, two) = (feed(events), feed(events));
        let first = work(&one).await?;
        sqlx::query("UPDATE jobs.job SET lease_until = clock_timestamp(), visible_at = clock_timestamp()").execute(events).await?;
        let taken = work(&two).await?;
        assert_eq!((&taken.lease.id, taken.position, taken.lease.attempt.get()), (&first.lease.id, Some(0), 2));
        assert_eq!(completed(&one, &first, Outcome::Completed).await.err().and_then(|error| error.code()), Some(ErrorCode::LeaseExpired), "only the replacement can settle the record");
        completed(&two, &taken, Outcome::Completed).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_stream_past_its_allocation_drops_its_oldest_partitions_and_a_read_reports_the_gap() -> Result<(), Failed> {
    Box::pin(streamed("stream-trim", async |events| {
        let reader = feed(events);
        let first = work(&reader).await?;
        let location = QueueLocation::Local { retention: ACTIVITY.retention, senders: Vec::new() };
        let limited = QueueDefinition { name: ACTIVITY.name.to_owned(), stream: ACTIVITY.stream.map(|storage| StreamStorage { max_bytes: Some(NonZero::<u64>::MIN), ..storage }), location };
        Schema::default().define(events, &limited).await?;
        assert_eq!(Schema::default().queues(events).await?, [limited], "a changed limit is updated in place");
        let options = PgConnectOptions::clone(&events.connect_options());
        let shutdown = CancellationToken::new();
        let relaying = OutboxRelay::new(options, Schema::default());
        let trimmed = async {
            while count(events, "SELECT min(position) FROM jobs.stream_record").await? < 20 {
                time::sleep(Duration::from_millis(50)).await;
            }
            shutdown.cancel();
            Ok::<_, Failed>(())
        };
        let (relayed, trimmed) = tokio::join!(relaying.run(&[], shutdown.clone()), trimmed);
        relayed?;
        trimmed?;
        completed(&reader, &first, Outcome::Completed).await?;
        assert_eq!(work(&reader).await?.position, Some(20));
        assert_eq!(count(events, "SELECT dropped_records FROM jobs.consumer_group").await?, 19, "the group's next read reports the records it never read");
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn a_group_opened_again_after_its_removal_reads_the_stream_from_its_start() -> Result<(), Failed> {
    streamed("stream-reopen", async |events| {
        let former = feed(events);
        let first = work(&former).await?;
        completed(&former, &first, Outcome::Failed).await?;
        former.close(Shutdown::default()).await?;
        assert!(Schema::default().delete_group(events, ACTIVITY.name, "api/feed").await?, "a group with no record in hand goes");
        assert_matches!(Schema::default().replay(events, &first.lease.id).await?, Replay::Unavailable, "its dead letters go with it");
        for _ in 0..2 {
            sqlx::query("SELECT jobs.advance_visibility_floor()").execute(events).await?;
        }
        let again = time::timeout(Duration::from_secs(5), work(&feed(events))).await??;
        assert_eq!((again.position, again.lease.attempt.get()), (Some(0), 1));
        Ok(())
    })
    .await
}

// --- [WAKING]

async fn proxied(port: u16, silent: CancellationToken) -> io::Result<u16> {
    let entrance = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let published = entrance.local_addr()?.port();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = entrance.accept().await {
            let lost = if silent.is_cancelled() { CancellationToken::new() } else { silent.clone() };
            tokio::spawn(async move {
                let mut server = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
                match lost.run_until_cancelled(copy_bidirectional(&mut client, &mut server)).await {
                    Some(copied) => copied,
                    None => pending().await,
                }
            });
        }
    });
    Ok(published)
}

#[tokio::test]
async fn a_worker_whose_connections_fall_silent_takes_the_next_job_over_new_ones() -> Result<(), Failed> {
    on("silent", async |server| {
        let pool = server.database("silent", &[UPLOADS], &[]).await?;
        let silent = CancellationToken::new();
        let through = PgConnectOptions::clone(&pool.connect_options()).port(proxied(server.port, silent.clone()).await?);
        let working = PgPoolOptions::new().max_connections(1).connect_with(through.clone()).await?;
        let config = WorkerConfig { lease: const { PositiveDuration::new(Duration::from_secs(4)).unwrap() }, ..WorkerConfig::default() };
        let worker = store(&working).with_notifications(through).queue(UPLOADS.name.to_owned(), config);
        let mut receiving = core::pin::pin!(worker.poll(ONE));
        assert!(time::timeout(Duration::from_secs(3), &mut receiving).await.is_err(), "the queue is empty");
        silent.cancel();
        let sent = Schema::default().send(&pool, UPLOADS.name, &NewJob::new(&serde_json::json!({ "n": 1 }))?).await?;
        assert_matches!(time::timeout(Duration::from_secs(90), receiving).await??, WorkerEvent::Work(received) if received.lease.id == sent);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_listening_worker_sleeps_until_the_next_job_is_due() -> Result<(), Failed> {
    on("due", async |server| {
        let pool = server.database("due", &[UPLOADS], &[]).await?;
        let direct = PgConnectOptions::clone(&pool.connect_options());
        let working = PgPoolOptions::new().max_connections(1).connect_with(direct.clone().application_name("worker")).await?;
        let worker = store(&working).with_notifications(direct).queue(UPLOADS.name.to_owned(), WorkerConfig::default());
        let delay = const { PositiveDuration::new(Duration::from_secs(8)).unwrap() };
        let sent = Schema::default().send(&pool, UPLOADS.name, &NewJob::new(&serde_json::json!({ "n": 1 }))?.with_delay(delay)).await?;
        let asked = async || sqlx::query_scalar::<_, String>("SELECT query_start::text FROM pg_stat_activity WHERE application_name = 'worker'").fetch_one(&pool).await;
        let started = time::Instant::now();
        let mut receiving = core::pin::pin!(work(&worker));
        assert!(time::timeout(Duration::from_secs(2), &mut receiving).await.is_err(), "the job is not due");
        let before = asked().await?;
        assert!(time::timeout(Duration::from_secs(4), &mut receiving).await.is_err(), "the job is not due");
        assert_eq!(asked().await?, before, "an idle worker asks nothing before the next job is due");
        let received = receiving.await?;
        assert_eq!(received.lease.id, sent);
        assert!((7..10).contains(&started.elapsed().as_secs()), "the job comes when it is due");
        completed(&worker, &received, Outcome::Completed).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_queue_defined_after_its_messages_receives_them_at_once() -> Result<(), Failed> {
    Box::pin(on("late-queue", async |server| {
        let api = server.database("late_api", &[], &[(UPLOADS.name, "media", None)]).await?;
        let media = server.database("late_media", &[TRANSCODED], &[]).await?;
        sqlx::query("SELECT jobs.send('uploads', '{\"n\":1}')").execute(&api).await?;
        let [source, target] = [&api, &media].map(|pool| OutboxRelay::new(PgConnectOptions::clone(&pool.connect_options()), Schema::default()));
        let shutdown = CancellationToken::new();
        let targets = [target.destination([UPLOADS.name])];
        let defining = async {
            let _stopped = shutdown.clone().drop_guard();
            time::sleep(Duration::from_secs(3)).await;
            let location = QueueLocation::Local { retention: UPLOADS.retention, senders: Vec::new() };
            Schema::default().define(&media, &QueueDefinition { name: UPLOADS.name.to_owned(), stream: None, location }).await?;
            let received = time::timeout(Duration::from_secs(3), async {
                while count(&media, "SELECT count(*) FROM jobs.job").await? == 0 {
                    time::sleep(Duration::from_millis(50)).await;
                }
                Ok::<_, Failed>(())
            })
            .await;
            received?
        };
        let (relayed, received) = tokio::join!(source.run(&targets, shutdown.clone()), defining);
        relayed?;
        received
    }))
    .await
}

// --- [RETENTION]

#[tokio::test]
async fn retention_removes_a_finished_job_with_its_operations_and_keeps_a_run_not_finished() -> Result<(), Failed> {
    let swept = on("retention", async |server| {
        let jobs = server.database("jobs", &[Local { retention: const { PositiveDuration::new(Duration::from_secs(1)).unwrap() }, ..UPLOADS }], &[]).await?;
        sqlx::query("SELECT jobs.send('uploads', '{\"n\":1}'), jobs.send('uploads', '{\"n\":2}')").execute(&jobs).await?;
        stream::iter(0..2)
            .then(async |_| {
                let (id, delivery) = leased(&jobs, "uploads", "1 min").await?;
                sqlx::query("SELECT jobs.step($1::uuid, $2::uuid, 'one', '{}')").bind(&id).bind(&delivery).execute(&jobs).await?;
                Ok::<(), sqlx::Error>(())
            })
            .try_collect::<()>()
            .await?;
        sqlx::query("UPDATE jobs.job SET state = 'done', finished_at = clock_timestamp() - interval '2 s', delivery = NULL, lease_until = NULL WHERE message->>'n' = '1'").execute(&jobs).await?;
        let removed = sqlx::query_as::<_, (i32, i32, i32, i32)>("SELECT * FROM jobs.delete_expired()").fetch_one(&jobs).await?;
        Ok((removed, sqlx::query_as::<_, (String, i64)>("SELECT (SELECT string_agg(message->>'n', ',') FROM jobs.job), (SELECT count(*) FROM jobs.workflow_step)").fetch_one(&jobs).await?))
    })
    .await?;
    assert_eq!(swept, ((1, 0, 0, 0), ("2".to_owned(), 1)), "the finished job past retention goes with its operation, and the unfinished run 2 keeps its own");
    Ok(())
}

#[tokio::test]
async fn the_visibility_floor_waits_on_an_open_writer_of_jobs_and_on_no_reader_so_a_lease_past_the_floor_takes_the_written_job() -> Result<(), Failed> {
    let (lifts, message) = on("lift", async |server| {
        let pool = server.database("lifted", &[UPLOADS], &[]).await?;
        let mut reading = pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ").execute(&mut *reading).await?;
        sqlx::query("SELECT count(*) FROM jobs.job").execute(&mut *reading).await?;
        let mut writing = pool.begin().await?;
        sqlx::query("SELECT jobs.send('uploads', '{\"n\":\"C\"}')").execute(&mut *writing).await?;
        let recorded = sqlx::query_scalar::<_, bool>("SELECT jobs.advance_visibility_floor()").fetch_one(&pool).await?;
        let held = sqlx::query_scalar::<_, bool>("SELECT jobs.advance_visibility_floor()").fetch_one(&pool).await?;
        writing.commit().await?;
        let raised = sqlx::query_scalar::<_, bool>("SELECT jobs.advance_visibility_floor()").fetch_one(&pool).await?;
        let message = sqlx::query_scalar::<_, String>("SELECT message::text FROM jobs.lease('uploads', 5, 1, '1 min', NULL)").fetch_one(&pool).await?;
        reading.rollback().await?;
        Ok(((recorded, held, raised), message))
    })
    .await?;
    assert_eq!(lifts, (false, false, true), "the first lift records, a lift while a recorded writer of jobs is open raises nothing, and a lift past it raises with a reader still open");
    assert_eq!(message, r#"{"n":"C"}"#, "the job its writer held open through the lifts sits at or past the raised floor");
    Ok(())
}

// --- [COMPOSITION] ---------------------------------------------------------------------

#[tokio::test]
async fn worker_contracts_share_postgresql_with_separate_databases() -> Result<(), Failed> {
    use core::panic::AssertUnwindSafe;

    use futures::FutureExt;

    on("contracts", async |server| {
        let shared = Case::ALL.iter().map(|&case| {
            let trial = stored(server, case.name(), async move |pool| Ok(case.run(&Queued { pool, database: store(pool) }).await?));
            (case.name(), trial.boxed_local())
        });
        let native = [
            (
                stringify!(one_lapsed_delivery_among_fifty_settles_alone_as_lost_and_its_siblings_apply),
                one_lapsed_delivery_among_fifty_settles_alone_as_lost_and_its_siblings_apply(server).boxed_local(),
            ),
            (stringify!(handler_holding_its_row_past_a_whole_lease_stalls_no_sibling_renewal), handler_holding_its_row_past_a_whole_lease_stalls_no_sibling_renewal(server).boxed_local()),
            (stringify!(completion_whose_row_another_transaction_holds_lets_other_work_go_out), completion_whose_row_another_transaction_holds_lets_other_work_go_out(server).boxed_local()),
            (stringify!(a_poll_leases_only_its_slots_and_hands_them_in_visibility_order), a_poll_leases_only_its_slots_and_hands_them_in_visibility_order(server).boxed_local()),
            (stringify!(schedule_enqueues_an_occurrence_only_past_the_last_one_its_queue_enqueued), schedule_enqueues_an_occurrence_only_past_the_last_one_its_queue_enqueued(server).boxed_local()),
            (
                stringify!(a_completion_short_of_its_journal_and_a_wait_with_no_timeout_are_refused_and_a_key_is_derived),
                a_completion_short_of_its_journal_and_a_wait_with_no_timeout_are_refused_and_a_key_is_derived(server).boxed_local(),
            ),
            (
                stringify!(schedule_copies_enqueue_each_slot_once_and_a_queue_stored_elsewhere_is_refused_at_its_lease),
                schedule_copies_enqueue_each_slot_once_and_a_queue_stored_elsewhere_is_refused_at_its_lease(server).boxed_local(),
            ),
        ];
        let failures = stream::iter(shared.chain(native))
            .map(async |(name, case)| match AssertUnwindSafe(case).catch_unwind().await {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(format!("{name}: {error}")),
                Err(panic) => Some(format!("{name}: {}", panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied()).unwrap_or("panic"))),
            })
            .buffered(2)
            .filter_map(ready)
            .collect::<Vec<_>>()
            .await;
        failures.is_empty().then_some(()).ok_or_else(|| io::Error::other(failures.join("\n")).into())
    })
    .await
}
