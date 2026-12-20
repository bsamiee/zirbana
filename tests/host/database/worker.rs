use core::future::ready;
use core::num::ParseIntError;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use bollard::query_parameters::CreateContainerOptions;
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::{IntoNonEmptyIterator, NonEmptyIterator};
use rcgen::{CertifiedKey, generate_simple_self_signed};
use secrecy::{ExposeSecret, SecretString};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use zirbana_docker::container::{Gate, Wanted};
use zirbana_docker::endpoint::Docker;
use zirbana_docker::error::DockerError;
use zirbana_docker::project::{Project, labels};
use zirbana_docker::rollout::upload;
use zirbana_document::catalog::postgres::{PORT, USER};
use zirbana_document::catalog::{Member, ServiceMode, Upload, form};
use zirbana_document::category::Category;
use zirbana_document::error::Refusal;
use zirbana_document::names::Name;
use zirbana_document::process::Ready;
use zirbana_document::secret::Generated;
use zirbana_image::acquisition::{Image, acquire};
use zirbana_image::error::ImageError;
use zirbana_worker::error::{Code, WorkerError};
use zirbana_worker::postgres::maintenance::{Disposition, Swept, append, lift, reopen, retire, sweep, transfer, trim};
use zirbana_worker::postgres::schema::{Home, install, schema_current};
use zirbana_worker::postgres::sender::Sender;
use zirbana_worker::protocol::{Answer, Channel, Envelope, Lease, Open, Outcome, Poll, PositiveDuration, Reason, Send, Stop};
use zirbana_worker::worker::{Opened, Worker};
use zirbana_worker_tests::{ONE, Opening, Store, completed, decoded, work};

use super::server::sqlstate;
use crate::support::cleanup::Cleanup;
use crate::support::endpoint::local_docker;
use crate::support::unique;

#[derive(Debug, thiserror::Error)]
enum Failed {
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Refusal(#[from] Refusal),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Worker(#[from] WorkerError),
    #[error(transparent)]
    Case(#[from] zirbana_worker_tests::Failed),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Port(#[from] ParseIntError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Deadline(#[from] Elapsed),
}

const PASSWORD: &str = "zirbana-trial";

#[derive(serde::Deserialize)]
struct Numbered {
    #[serde(rename = "n")]
    number: i64,
}

struct Served {
    docker: Docker,
    name: String,
    port: u16,
}

impl Served {
    async fn pool(&self, user: &str, database: &str) -> Result<PgPool, sqlx::Error> {
        let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(self.port).username(user).password(PASSWORD).database(database).ssl_mode(PgSslMode::Disable);
        PgPoolOptions::new().max_connections(4).connect_with(options).await
    }

    fn url(&self, database: &str, query: &str) -> String { format!("postgres://postgres:{PASSWORD}@127.0.0.1:{}/{database}?{query}", self.port) }

    async fn database(&self, database: &str, homes: &[Home<'_>], senders: &[(&str, &str)]) -> Result<PgPool, WorkerError> {
        let admin = self.pool("postgres", "postgres").await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}"))).execute(&admin).await?;
        admin.close().await;
        let pool = self.pool("postgres", database).await?;
        install(&mut *pool.acquire().await?, homes.iter().copied()).await?;
        stream::iter(senders)
            .then(async |(queue, receiver)| {
                sqlx::query("INSERT INTO zirbana.queue (name, receiver) VALUES ($1, $2)").bind(queue).bind(receiver).execute(&pool).await?;
                Ok::<(), sqlx::Error>(())
            })
            .try_collect::<()>()
            .await?;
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

async fn on<T>(case: &str, run: impl AsyncFnOnce(&Served) -> Result<T, Failed>) -> Result<T, Failed> {
    let docker = local_docker().await?;
    let wanted = Image::resolve(Member::Postgres);
    let name = unique(&format!("host-pg-{case}"));
    let unstarted = Served { docker, name, port: 0 };
    let cleanup = Cleanup::containers(&unstarted.docker, vec![unstarted.name.clone()]);
    Box::pin(acquire(&unstarted.docker, &wanted)).await.map_err(|failures| io::Error::other(failures.into_nonempty_iter().reduce(|_, last| last)))?;
    let secrets = BTreeMap::from([(Generated::Password, SecretString::from(PASSWORD))]);
    let machined = form(Category::RelationalDatabase, Member::Postgres).ok_or_else(|| io::Error::other("no machine form of PostgreSQL"))?;
    let instance = unstarted.name.parse::<Name>()?;
    let formed = machined.services(&instance, ServiceMode::Deployed, &secrets).map_err(|missing| io::Error::other(format!("no secret {missing:?}")))?;
    let binding = format!("{PORT}/tcp");
    let published = [(binding.clone(), Some(vec![PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(String::new()) }]))].into();
    let label = unstarted.name.parse().map_err(io::Error::other)?;
    let trial = Project::Fixture { label, home: None, scope: None };
    let body = ContainerCreateBody {
        image: Some(wanted.name.clone()),
        labels: Some(labels(&trial)),
        cmd: Some(formed.first().command.iter().cloned().collect()),
        env: Some(formed.first().env.values().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
        host_config: Some(HostConfig { port_bindings: Some(published), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    unstarted.docker.create_container(Some(CreateContainerOptions { name: Some(unstarted.name.clone()), ..CreateContainerOptions::default() }), body.clone()).await?;
    unstarted.docker.start_container(&unstarted.name, None).await?;
    let inspected = unstarted.docker.inspect_container(&unstarted.name, None).await?;
    let port = inspected
        .network_settings
        .and_then(|settings| settings.ports)
        .and_then(|mut ports| ports.remove(&binding).flatten())
        .and_then(|bindings| bindings.into_iter().find_map(|binding| binding.host_port))
        .ok_or_else(|| io::Error::other("Docker published no port of 5432"))?
        .parse()?;
    let server = Served { port, ..unstarted };
    let gate = match &formed.first().ready {
        Ready::Probe { probe, within } => Some(Gate { within: *within, probe: probe.clone() }),
        Ready::Notify => None,
    };
    let expected = Wanted { name: server.name.clone(), body, started: true, gate, image: wanted.selector(), uploads: Vec::new() };
    Box::pin(zirbana_docker::readiness::ready(&server.docker, &expected)).await.map_err(|errors| errors.into_nonempty_iter().reduce(|first, _| first))?;
    let outcome = time::timeout(Duration::from_secs(120), run(&server)).await;
    let cleaned = cleanup.closed().await;
    cleaned?;
    outcome?
}

async fn count(pool: &PgPool, statement: &'static str) -> Result<i64, sqlx::Error> { sqlx::query_scalar::<_, i64>(statement).fetch_one(pool).await }

async fn leased(pool: &PgPool, queue: &str, lease: &str) -> Result<(String, String), sqlx::Error> {
    let leasing = sqlx::query_as::<_, (String, String)>("SELECT id, delivery FROM zirbana.lease($1, 5, 1, $2::interval, NULL)").bind(queue).bind(lease);
    leasing.fetch_one(pool).await
}

async fn crashed(source: &PgPool, home: &PgPool) -> Result<(), sqlx::Error> {
    let homed = sqlx::query_scalar::<_, String>("SELECT zirbana.homed()::text").fetch_one(home).await?;
    let taken = sqlx::query_scalar::<_, String>("SELECT zirbana.take($1::json)::text").bind(homed).fetch_one(source).await?;
    sqlx::query("SELECT zirbana.admit($1::json)").bind(taken).execute(home).await?;
    Ok(())
}

fn opened(url: &str, queue: &str, fields: &str) -> Result<Open, serde_path_to_error::Error<serde_json::Error>> {
    decoded(&format!(r#"{{"source":{{"queue":{{"store":"postgres","url":"{url}","name":"{queue}"}}}}{fields}}}"#))
}

fn worker(open: Open) -> Result<Worker, Failed> {
    match Worker::open(open)? {
        Opened::Postgres(opened) => Ok(opened),
        Opened::Memory(_, _) => Err(io::Error::other("a memory worker from an opening that names PostgreSQL").into()),
    }
}

fn cancelled(answer: Answer) -> Option<(String, Reason)> {
    match answer {
        Answer::Cancel(cancel) => Some((cancel.lease.id, cancel.reason)),
        Answer::Work(_) | Answer::Shutdown => None,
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

const UPLOADS: Home<'static> = {
    const WEEK: PositiveDuration = PositiveDuration::new(Duration::from_hours(168)).unwrap();
    Home { name: "uploads", channel: Channel::Queue, retention: WEEK, senders: &[] }
};
const TRANSCODED: Home<'static> = Home { name: "transcoded", ..UPLOADS };
const ACTIVITY: Home<'static> = Home { name: "activity", channel: Channel::Stream, ..UPLOADS };
const NONE: Poll = Poll { slots: 0 };

async fn pair(server: &Served, case: u8) -> Result<(PgPool, PgPool), WorkerError> {
    let api = server.database(&format!("api{case}"), &[TRANSCODED], &[("uploads", "media")]).await?;
    Ok((api, server.database(&format!("media{case}"), &[UPLOADS], &[("transcoded", "api")]).await?))
}

async fn stored<T>(server: &Served, case: &str, run: impl AsyncFnOnce(&PgPool, &str) -> Result<T, Failed>) -> Result<T, Failed> {
    let database = format!("case_{}", case.replace('-', "_"));
    let pool = server.database(&database, &[UPLOADS], &[("transcoded", "api")]).await?;
    let output = run(&pool, &server.url(&database, "sslmode=disable")).await;
    pool.close().await;
    output
}

// --- [SHARED_CASES]

struct Postgres<'case> {
    pool: &'case PgPool,
    url: &'case str,
}

struct Queued<'case> {
    pool: &'case PgPool,
    sender: Sender,
}

impl Store for Queued<'_> {
    async fn send(&self, send: Send) -> Result<String, WorkerError> { self.sender.send("uploads", send).await }

    async fn dead(&self) -> Result<Vec<Envelope>, WorkerError> {
        let statement =
            "SELECT id::text, attempt, to_char(enqueued_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), headers, message FROM zirbana.job WHERE state = 'dead' ORDER BY finished_at";
        let rows = sqlx::query_as::<_, (String, i32, String, sqlx::types::Json<BTreeMap<String, String>>, sqlx::types::Json<Box<serde_json::value::RawValue>>)>(statement).fetch_all(self.pool).await?;
        let enveloped = rows.into_iter().map(|(id, attempt, enqueued, sqlx::types::Json(headers), sqlx::types::Json(payload))| {
            let attempt = u32::try_from(attempt).ok().and_then(core::num::NonZero::new).ok_or_else(|| sqlx::Error::Decode(format!("dead job {id} holds attempt {attempt}").into()))?;
            let enqueued = enqueued.parse().map_err(|source: jiff::Error| sqlx::Error::Decode(Box::new(source)))?;
            Ok(Envelope { lease: Lease { id, delivery: String::new(), attempt }, enqueued, headers, payload })
        });
        enveloped.collect()
    }
}

impl<'case> Opening for Postgres<'case> {
    type Store = Queued<'case>;

    const QUEUE: &str = "uploads";

    fn opened(&self, fields: &str) -> impl Future<Output = Result<(Worker, Queued<'case>), zirbana_worker_tests::Failed>> {
        let opening = || {
            let opened = Worker::open(opened(self.url, "uploads", fields)?)?;
            match opened {
                Opened::Postgres(worker) => Ok((worker, Queued { pool: self.pool, sender: Sender::new(self.url)? })),
                Opened::Memory(..) => Err(zirbana_worker_tests::Failed::WrongStore),
            }
        };
        ready(opening())
    }
}

async fn ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent(server: &Served) -> Result<(), Failed> {
    stored(server, "ordered", async |pool, url| Ok(zirbana_worker_tests::ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent(&Postgres { pool, url }).await?)).await
}

async fn keyed_send_joins_the_work_its_key_holds_until_that_work_ends(server: &Served, outcome: Outcome) -> Result<(), Failed> {
    stored(server, &format!("keyed-{outcome:?}").to_lowercase(), async |pool, url| {
        Ok(zirbana_worker_tests::keyed_send_joins_the_work_its_key_holds_until_that_work_ends(&Postgres { pool, url }, outcome).await?)
    })
    .await
}

async fn completion_naming_a_delivery_no_lease_holds_is_refused_and_changes_nothing(server: &Served) -> Result<(), Failed> {
    stored(server, "stranger", async |pool, url| Ok(zirbana_worker_tests::completion_naming_a_delivery_no_lease_holds_is_refused_and_changes_nothing(&Postgres { pool, url }).await?)).await
}

async fn retry_reads_the_work_again_and_its_last_attempt_kills_it_with_cause_attempts(server: &Served) -> Result<(), Failed> {
    stored(server, "retry", async |pool, url| Ok(zirbana_worker_tests::retry_reads_the_work_again_and_its_last_attempt_kills_it_with_cause_attempts(&Postgres { pool, url }).await?)).await
}

async fn step_returns_its_first_result_to_its_replay_and_a_step_renamed_on_replay_diverges(server: &Served) -> Result<(), Failed> {
    stored(server, "replay", async |pool, url| Ok(zirbana_worker_tests::step_returns_its_first_result_to_its_replay_and_a_step_renamed_on_replay_diverges(&Postgres { pool, url }).await?)).await
}

async fn shutdown_answers_once_each_call_of_its_handlers_has_answered(server: &Served) -> Result<(), Failed> {
    stored(server, "calls-end", async |pool, url| Ok(zirbana_worker_tests::shutdown_answers_once_each_call_of_its_handlers_has_answered(&Postgres { pool, url }).await?)).await
}

async fn step_recorded_as_null_answers_null_to_its_replay(server: &Served) -> Result<(), Failed> {
    stored(server, "null", async |pool, url| Ok(zirbana_worker_tests::step_recorded_as_null_answers_null_to_its_replay(&Postgres { pool, url }).await?)).await
}

async fn wait_suspends_its_run_until_an_emission_of_its_name_wakes_it_with_the_event(server: &Served) -> Result<(), Failed> {
    stored(server, "wait", async |pool, url| Ok(zirbana_worker_tests::wait_suspends_its_run_until_an_emission_of_its_name_wakes_it_with_the_event(&Postgres { pool, url }).await?)).await
}

// --- [FENCES]

#[tokio::test]
async fn a_lapsed_lease_no_other_delivery_took_completes_nothing_in_its_callers_transaction() -> Result<(), Failed> {
    on("lapsed", async |server| {
        let media = server.database("lost_delivery", &[UPLOADS], &[]).await?;
        sqlx::query("CREATE TABLE charge (amount int PRIMARY KEY)").execute(&media).await?;
        let sent = sqlx::query_scalar::<_, String>("SELECT zirbana.send('uploads', '{\"amount\":17}')::text").fetch_one(&media).await?;
        let (id, delivery) = leased(&media, "uploads", "1 min").await?;
        assert_eq!(id, sent);
        sqlx::query("UPDATE zirbana.job SET lease_until = clock_timestamp() - interval '1 s', visible_at = clock_timestamp() - interval '1 s' WHERE id = $1::uuid").bind(&id).execute(&media).await?;
        let mut attempt = media.begin().await?;
        sqlx::query("INSERT INTO charge VALUES (17)").execute(&mut *attempt).await?;
        let rejected = zirbana_worker::postgres::complete(&mut *attempt, &id, &delivery).await;
        assert_matches!(rejected, Err(WorkerError::Store { code: Code::Lapsed, .. }));
        assert_eq!(sqlstate(sqlx::query("SELECT amount FROM charge").execute(&mut *attempt).await)?.as_deref(), Some("25P02"));
        attempt.rollback().await?;
        assert!(!sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM charge)").fetch_one(&media).await?);
        let (replayed, retry) = leased(&media, "uploads", "1 min").await?;
        assert_eq!(replayed, id);
        assert_ne!(retry, delivery);
        let mut attempt = media.begin().await?;
        sqlx::query("INSERT INTO charge VALUES (17)").execute(&mut *attempt).await?;
        zirbana_worker::postgres::complete(&mut *attempt, &id, &retry).await?;
        attempt.commit().await?;
        let completed = sqlx::query_as::<_, (i32, String, i32)>("SELECT charge.amount, job.state::text, job.attempt FROM charge CROSS JOIN zirbana.job").fetch_one(&media).await?;
        assert_eq!(completed, (17, "done".to_owned(), 2));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn fence_naming_no_delivery_or_no_token_is_refused_as_a_lapsed_lease() -> Result<(), Failed> {
    let refused = on("unnamed", async |server| {
        let pool = server.database("unnamed", &[UPLOADS, ACTIVITY], &[]).await?;
        let id = sqlx::query_scalar::<_, String>("SELECT zirbana.send('uploads', '{}')::text").fetch_one(&pool).await?;
        let completed = sqlstate(sqlx::query("SELECT zirbana.complete($1::uuid, NULL)").bind(&id).execute(&pool).await)?;
        let token = sqlx::query_scalar::<_, String>("SELECT zirbana.claim('activity', 'api/feed', true, '1 min')::text").fetch_one(&pool).await?;
        sqlx::query("SELECT zirbana.renew('activity', 'api/feed', $1::uuid, '0', NULL, NULL)").bind(&token).execute(&pool).await?;
        let renewed = sqlx::query_scalar::<_, String>("SELECT zirbana.renew('activity', 'api/feed', NULL, '1 min', NULL, NULL)::text").fetch_one(&pool).await?;
        let state = sqlx::query_scalar::<_, String>("SELECT state::text FROM zirbana.job").fetch_one(&pool).await?;
        Ok((completed, state, renewed))
    })
    .await?;
    assert_eq!(refused, (Some("ZW001".to_owned()), "waiting".to_owned(), "lost".to_owned()), "a completion of unleased work naming no delivery, and a renewal of a released group naming no token");
    Ok(())
}

async fn one_lapsed_delivery_among_fifty_settles_alone_as_lost_and_its_siblings_apply(server: &Served) -> Result<(), Failed> {
    let statuses = stored(server, "settle", async |pool, _| {
        sqlx::query("SELECT count(zirbana.send('uploads', json_build_object('n', g))) FROM generate_series(1, 50) g").execute(pool).await?;
        let leases = sqlx::query_as::<_, (String, String)>("SELECT id, delivery FROM zirbana.lease('uploads', 5, 50, '1 min', NULL)").fetch_all(pool).await?;
        let lapsed = leases.first().map(|(id, _)| id.clone()).ok_or_else(|| io::Error::other("no lease"))?;
        sqlx::query("UPDATE zirbana.job SET lease_until = clock_timestamp() - interval '1 s' WHERE id = $1::uuid").bind(&lapsed).execute(pool).await?;
        let (ids, deliveries) = leases.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        let nexts = vec!["done"; ids.len()];
        let settle = "SELECT zirbana.settle($1::uuid[], $2::uuid[], $3::text[], $4::interval[])::text";
        let apply = || sqlx::query_scalar::<_, String>(settle).bind(&ids).bind(&deliveries).bind(&nexts).bind(vec![None::<Duration>; ids.len()]);
        let first = apply().fetch_all(pool).await?;
        let repeated = apply().fetch_all(pool).await?;
        Ok((first, repeated, count(pool, "SELECT count(*) FROM zirbana.job WHERE state = 'done'").await?))
    })
    .await?;
    let want = iter::once("lost".to_owned()).chain(iter::repeat_n("applied".to_owned(), 49)).collect::<Vec<_>>();
    assert_eq!(statuses, (want.clone(), want, 49), "the lapsed first answers `lost`, and its 49 siblings complete in the same statement");
    Ok(())
}

async fn handler_holding_its_row_past_a_whole_lease_stalls_no_sibling_renewal(server: &Served) -> Result<(), Failed> {
    const SIBLINGS: i64 = 50;
    let (alive, own) = stored(server, "held", async |pool, url| {
        let queue = worker(opened(url, "uploads", "")?)?;
        let sends = Sender::new(url)?;
        stream::iter((0..=SIBLINGS).map(Ok))
            .try_for_each(async |index| {
                sends.send("uploads", decoded(&format!(r#"{{"payload":{{"n":{index}}}}}"#))?).await?;
                Ok::<(), Failed>(())
            })
            .await?;
        let held = stream::iter(0..=SIBLINGS).then(|_| work(&queue)).try_collect::<Vec<_>>().await?;
        let holder = held.first().ok_or_else(|| io::Error::other("no work"))?;
        let mut stepping = pool.begin().await?;
        sqlx::query("SELECT zirbana.step($1::uuid, $2::uuid, 'hold', NULL)").bind(&holder.lease.id).bind(&holder.lease.delivery).execute(&mut *stepping).await?;
        let polled = cancelled(time::timeout(Duration::from_secs(40), queue.poll(NONE)).await??);
        let alive =
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM zirbana.job WHERE lease_until > clock_timestamp() + interval '10 s' AND id <> $1::uuid").bind(&holder.lease.id).fetch_one(pool).await?;
        stepping.rollback().await?;
        Ok((alive, polled.map(|(id, reason)| (id == holder.lease.id, reason))))
    })
    .await?;
    assert_eq!((alive, own), (SIBLINGS, Some((true, Reason::Lost))), "50 siblings renewed through a 40 s hold of one job's row, and its holder alone lost its lease");
    Ok(())
}

async fn completion_whose_row_another_transaction_holds_lets_other_work_go_out(server: &Served) -> Result<(), Failed> {
    stored(server, "busy", async |pool, url| {
        let queue = worker(opened(url, "uploads", "")?)?;
        let sends = Sender::new(url)?;
        sends.send("uploads", decoded(r#"{"payload":{"n":1}}"#)?).await?;
        let held = work(&queue).await?;
        let mut stepping = pool.begin().await?;
        sqlx::query("SELECT zirbana.step($1::uuid, $2::uuid, 'hold', NULL)").bind(&held.lease.id).bind(&held.lease.delivery).execute(&mut *stepping).await?;
        let mut completing = core::pin::pin!(completed(&queue, &held, Outcome::Completed));
        let sibling = sends.send("uploads", decoded(r#"{"payload":{"n":2}}"#)?).await?;
        let handed = tokio::select! {
            result = &mut completing => panic!("completion returned while its transaction held the row: {result:?}"),
            handed = time::timeout(Duration::from_secs(20), work(&queue)) => handed??,
        };
        let state = "SELECT state::text FROM zirbana.job WHERE id = $1::uuid";
        assert_eq!(handed.lease.id, sibling);
        assert_eq!(sqlx::query_scalar::<_, String>(state).bind(&held.lease.id).fetch_one(pool).await?, "waiting");
        stepping.rollback().await?;
        completing.await?;
        assert_eq!(sqlx::query_scalar::<_, String>(state).bind(&held.lease.id).fetch_one(pool).await?, "done");
        Ok(())
    })
    .await
}

async fn renewal_refused_by_a_held_row_waits_a_second_while_other_work_goes_out(server: &Served) -> Result<(), Failed> {
    const DEADLINE: &str = "SELECT lease_until::text FROM zirbana.job WHERE id = $1::uuid";
    let other = stored(server, "renew-busy", async |pool, url| {
        let queue = worker(opened(url, "uploads", "")?)?;
        let sends = Sender::new(url)?;
        stream::iter((1..=2).map(Ok))
            .try_for_each(async |index| {
                sends.send("uploads", decoded(&format!(r#"{{"payload":{{"n":{index}}}}}"#))?).await?;
                Ok::<(), Failed>(())
            })
            .await?;
        let (holder, sibling) = (work(&queue).await?, work(&queue).await?);
        let first = sqlx::query_scalar::<_, String>(DEADLINE).bind(&sibling.lease.id).fetch_one(pool).await?;
        let mut stepping = pool.begin().await?;
        sqlx::query("SELECT zirbana.step($1::uuid, $2::uuid, 'hold', NULL)").bind(&holder.lease.id).bind(&holder.lease.delivery).execute(&mut *stepping).await?;
        stream::repeat(()).then(|()| sqlx::query_scalar::<_, String>(DEADLINE).bind(&sibling.lease.id).fetch_one(pool)).try_any(|deadline| ready(deadline > first)).await?;
        let id = sends.send("uploads", decoded(r#"{"payload":{"n":3}}"#)?).await?;
        let handed = time::timeout(Duration::from_secs(20), work(&queue)).await.map_err(|Elapsed { .. }| io::Error::other("no work within 20 s"))??;
        stepping.rollback().await?;
        Ok(handed.lease.id == id)
    })
    .await?;
    assert!(other, "work sent after the batch that renewed one lease and found its sibling's row held goes out while that row stays held");
    Ok(())
}

async fn work_leased_together_goes_out_in_the_order_it_grew_visible(server: &Served) -> Result<(), Failed> {
    let (handed, visible) = stored(server, "lease-order", async |pool, url| {
        let queue = worker(opened(url, "uploads", "")?)?;
        sqlx::query("SELECT count(zirbana.send('uploads', json_build_object('n', g))) FROM generate_series(1, 3) g").execute(pool).await?;
        let reversed = "UPDATE zirbana.job j SET visible_at = clock_timestamp() - interval '1 min' + s.n * interval '1 s' \
             FROM (SELECT id, row_number() OVER (ORDER BY message->>'n' DESC) AS n FROM zirbana.job) s WHERE j.id = s.id";
        sqlx::query(reversed).execute(pool).await?;
        let visible = sqlx::query_scalar::<_, String>("SELECT id::text FROM zirbana.job ORDER BY visible_at").fetch_all(pool).await?;
        let first = match queue.poll(Poll { slots: 3 }).await? {
            Answer::Work(first) => Ok(first.lease.id),
            Answer::Cancel(_) | Answer::Shutdown => Err(io::Error::other("a poll of three slots took no work")),
        }?;
        let handed = stream::once(ready(Ok(first))).chain(stream::iter(0..2).then(|_| work(&queue)).map_ok(|entry| entry.lease.id)).try_collect::<Vec<_>>().await?;
        Ok((handed, visible))
    })
    .await?;
    assert_eq!(handed, visible, "three jobs leased by one poll, sent in the reverse of the order they grew visible");
    Ok(())
}

async fn leases_are_sized_by_the_free_slots_a_poll_reports(server: &Served) -> Result<(), Failed> {
    let leased = stored(server, "slots", async |pool, url| {
        let queue = worker(opened(url, "uploads", "")?)?;
        let sends = Sender::new(url)?;
        stream::iter((0..5).map(Ok))
            .try_for_each(async |index| {
                sends.send("uploads", decoded(&format!(r#"{{"payload":{{"n":{index}}}}}"#))?).await?;
                Ok::<(), Failed>(())
            })
            .await?;
        queue.poll(Poll { slots: 3 }).await?;
        Ok(count(pool, "SELECT count(*) FROM zirbana.job WHERE delivery IS NOT NULL").await?)
    })
    .await?;
    assert_eq!(leased, 3, "a poll of 3 free slots leases 3 of 5 waiting jobs");
    Ok(())
}

async fn desired_work_schema_repairs_drift_without_reissuing_jobs_or_deliveries(server: &Served) -> Result<(), Failed> {
    stored(server, "schema", async |pool, _| {
        let mut connection = pool.acquire().await?;
        let (id, delivery) = {
            sqlx::query(r#"SELECT zirbana.send('uploads', '{"n":3}')"#).execute(pool).await?;
            leased(pool, "uploads", "1 day").await?
        };
        let origin = sqlx::query_scalar::<_, String>("SELECT origin::text FROM zirbana.self").fetch_one(pool).await?;
        sqlx::raw_sql(
            "DROP INDEX zirbana.job_ready; DROP TABLE zirbana.settlement; \
             ALTER TABLE zirbana.reader DROP COLUMN retry_at, DROP COLUMN retried; ALTER TABLE zirbana.job ALTER COLUMN attempt SET DEFAULT 9; \
             ALTER FUNCTION zirbana.send(text, json, text, interval, jsonb) IMMUTABLE; \
             CREATE TABLE zirbana.migrations (version bigint); INSERT INTO zirbana.migrations VALUES (5);",
        )
        .execute(&mut *connection)
        .await?;
        assert_eq!(schema_current(&mut connection).await?, Some(false));
        install(&mut connection, []).await?;
        install(&mut connection, []).await?;
        let objects = sqlx::query_as::<_, (bool, bool, String)>("SELECT to_regclass('zirbana.job_ready') IS NOT NULL, to_regclass('zirbana.migrations') IS NULL, origin::text FROM zirbana.self")
            .fetch_one(&mut *connection)
            .await?;
        let kept = sqlx::query_as::<_, (String, String, i32, String)>("SELECT id::text, delivery::text, attempt, message->>'n' FROM zirbana.job").fetch_one(&mut *connection).await?;
        let fresh = sqlx::query_scalar::<_, i32>(
            "WITH inserted AS (INSERT INTO zirbana.job(id, queue, message, visible_at, enqueued_at) VALUES (uuidv7(), 'uploads', '{}', now(), now()) RETURNING attempt) SELECT attempt FROM inserted",
        )
        .fetch_one(&mut *connection)
        .await?;
        assert_eq!((schema_current(&mut connection).await?, objects, kept, fresh), (Some(true), (true, true, origin), (id, delivery, 1, "3".to_owned()), 0));
        Ok(())
    })
    .await
}

async fn latest_code_version_rebinds_a_run_an_earlier_one_began_and_the_earlier_one_takes_it_no_more(server: &Served) -> Result<(), Failed> {
    const LEASE: &str = "SELECT id, delivery FROM zirbana.lease('uploads', 5, 1, '1 min', $1)";
    const LAPSED: &str = "UPDATE zirbana.job SET visible_at = now(), lease_until = now()";
    let taken = stored(server, "code", async |pool, _| {
        sqlx::query("SELECT zirbana.send('uploads', '{}')").execute(pool).await?;
        let (id, first) = sqlx::query_as::<_, (String, String)>(LEASE).bind("v1").fetch_one(pool).await?;
        sqlx::query("SELECT zirbana.step($1::uuid, $2::uuid, 'charge', '{\"id\":\"ch_1\"}')").bind(&id).bind(&first).execute(pool).await?;
        sqlx::query(LAPSED).execute(pool).await?;
        let (rebound, second) = sqlx::query_as::<_, (String, String)>(LEASE).bind("v2").fetch_one(pool).await?;
        let replayed = sqlx::query_scalar::<_, String>("SELECT zirbana.step($1::uuid, $2::uuid, 'charge', NULL)::text").bind(&id).bind(&second).fetch_one(pool).await?;
        sqlx::query(LAPSED).execute(pool).await?;
        let earlier = sqlx::query_as::<_, (String, String)>(LEASE).bind("v1").fetch_optional(pool).await?;
        Ok((rebound == id, replayed, earlier))
    })
    .await?;
    assert_eq!(taken, (true, r#"{"id": "ch_1"}"#.to_owned(), None), "a run v1 began, leased by v2's first lease and replayed from its journal, then a lease of v1 once v2 leased after it");
    Ok(())
}

// --- [TRANSFERS]

#[tokio::test]
async fn a_crash_after_the_home_commits_preserves_each_send_and_its_receipt() -> Result<(), Failed> {
    on("transfer-retry", async |server| {
        let (api, media) = pair(server, 1).await?;
        let (first, second) = sqlx::query_as::<_, (String, String)>("SELECT zirbana.send('uploads', '{\"n\":1}')::text, zirbana.send('uploads', '{\"n\":2}')::text").fetch_one(&api).await?;
        crashed(&api, &media).await?;
        let outbox = "SELECT id::text, acked_at IS NOT NULL FROM zirbana.outbox ORDER BY position";
        let headers = "SELECT id::text, job::text, disposition::text FROM zirbana.received ORDER BY sequence";
        assert_eq!(sqlx::query_as::<_, (String, bool)>(outbox).fetch_all(&api).await?, [(first.clone(), false), (second.clone(), false)]);
        let receipts = [(first.clone(), first.clone(), "job".to_owned()), (second.clone(), second.clone(), "job".to_owned())];
        assert_eq!(sqlx::query_as::<_, (String, String, String)>(headers).fetch_all(&media).await?, receipts);
        let again = transfer(&api, &media).await?;
        assert_eq!(again, [Disposition::Duplicate; 2]);
        assert_eq!(sqlx::query_as::<_, (String, String, String)>(headers).fetch_all(&media).await?, receipts);
        let jobs = sqlx::query_as::<_, (String, i32)>("SELECT id::text, (message->>'n')::int FROM zirbana.job ORDER BY (message->>'n')::int").fetch_all(&media).await?;
        assert_eq!(jobs, [(first.clone(), 1), (second.clone(), 2)]);
        assert_eq!(sqlx::query_as::<_, (String, bool)>(outbox).fetch_all(&api).await?, [(first, true), (second, true)]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn concurrent_movers_deliver_each_source_record_once() -> Result<(), Failed> {
    let moved = on("concurrent-transfer", async |server| {
        let (api, media) = pair(server, 2).await?;
        sqlx::query("SELECT count(zirbana.send('uploads', json_build_object('n', g))) FROM generate_series(1, 50000) g").execute(&api).await?;
        let drain = || stream::repeat(()).then(|()| transfer(&api, &media)).try_any(|moved| ready(moved.is_empty()));
        let (first, second) = tokio::join!(drain(), drain());
        first?;
        second?;
        let payloads = sqlx::query_scalar::<_, i32>("SELECT (message->>'n')::int FROM zirbana.job ORDER BY (message->>'n')::int").fetch_all(&media).await?;
        let differing = count(&media, "SELECT count(*) FROM zirbana.received r FULL JOIN zirbana.job j ON j.id = r.id WHERE j.id IS NULL OR r.id IS NULL OR r.job IS DISTINCT FROM j.id").await?;
        Ok((payloads, differing, count(&api, "SELECT count(*) FROM zirbana.outbox WHERE acked_at IS NULL").await?))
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
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":1}')").execute(&api).await?;
        crashed(&api, &media).await?;
        let unacknowledged = retire(&api, &media).await?;
        let retried = transfer(&api, &media).await?;
        let jobs = sqlx::query_scalar::<_, i32>("SELECT (message->>'n')::int FROM zirbana.job").fetch_all(&media).await?;
        sqlx::query("UPDATE zirbana.outbox SET acked_at = acked_at - interval '1 day'").execute(&api).await?;
        sweep(&api).await?;
        Ok((unacknowledged, retried, jobs, retire(&api, &media).await?))
    })
    .await?;
    assert_eq!(retired, (0, vec![Disposition::Duplicate], vec![1], 1), "the receipt survives until the source acknowledges the same payload and its recovery window closes");
    Ok(())
}

#[tokio::test]
async fn a_restored_home_reopens_what_it_lost_and_nothing_retired() -> Result<(), Failed> {
    let reopened = on("w4", async |server| {
        let (api, kept) = pair(server, 4).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":\"A\"}')").execute(&api).await?;
        transfer(&api, &kept).await?;
        sqlx::query("UPDATE zirbana.outbox SET acked_at = acked_at - interval '1 day'").execute(&api).await?;
        sweep(&api).await?;
        let retired = retire(&api, &kept).await?;
        sqlx::query("DELETE FROM zirbana.job").execute(&kept).await?;
        let pointed = server.point(kept, "media4").await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":\"B\"}')").execute(&api).await?;
        transfer(&api, &pointed).await?;
        let media = server.restore(pointed, "media4").await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":\"C\"}')").execute(&api).await?;
        let suspended = transfer(&api, &media).await?;
        let reopened = reopen(&api, &media).await?;
        let moved = transfer(&api, &media).await?;
        let jobs = sqlx::query_scalar::<_, String>("SELECT string_agg(message->>'n', ',' ORDER BY message->>'n') FROM zirbana.job").fetch_one(&media).await?;
        Ok((retired, suspended, reopened, moved, jobs))
    })
    .await?;
    assert_eq!(reopened, (1, Vec::new(), 1, vec![Disposition::Job; 2], "B,C".to_owned()), "transfer waits until the restored home's high-water reopens B, which then moves before C");
    Ok(())
}

#[tokio::test]
async fn a_receipt_outlives_the_send_a_restore_of_its_source_took_away() -> Result<(), Failed> {
    let kept = on("w5", async |server| {
        let (source, media) = pair(server, 5).await?;
        let pointed = server.point(source, "api5").await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":1}')").execute(&pointed).await?;
        transfer(&pointed, &media).await?;
        let api = server.restore(pointed, "api5").await?;
        let retired = retire(&api, &media).await?;
        Ok((retired, count(&media, "SELECT count(*) FROM zirbana.received").await?))
    })
    .await?;
    assert_eq!(kept, (0, 1), "a source restored to before its send holds no row of it, and the home keeps its receipt for a rerun's resend");
    Ok(())
}

async fn schedule_enqueues_an_occurrence_only_past_the_last_one_its_queue_fired(server: &Served) -> Result<(), Failed> {
    const OCCURRENCES: [(&str, &str); 5] =
        [("uploads", "2026-11-30T03:00:00Z"), ("uploads", "2026-11-30T03:00:00Z"), ("uploads", "2026-11-30T02:00:00Z"), ("nightly", "2026-11-30T03:00:00Z"), ("uploads", "2026-12-01T03:00:00Z")];
    let enqueued = stored(server, "fired", async |pool, _| {
        sqlx::query("SELECT zirbana.home('nightly', false, '7 days', '{}')").execute(pool).await?;
        let enqueued = stream::iter(OCCURRENCES)
            .then(async |(queue, due)| {
                sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.schedule($1, $2::timestamptz)::text").bind(queue).bind(due).fetch_one(pool).await.map(|due| due.is_some())
            })
            .try_collect::<Vec<_>>()
            .await?;
        Ok((enqueued, count(pool, "SELECT count(*) FROM zirbana.job").await?))
    })
    .await?;
    assert_eq!(enqueued, (vec![true, false, false, true, true], 3), "03:00 on `uploads`, again, 02:00 as a changed expression would name, 03:00 on `nightly`, and the next day's 03:00 on `uploads`");
    Ok(())
}

#[tokio::test]
async fn a_resend_whose_record_differs_from_its_receipt_parks_unacknowledged_and_is_taken_no_more() -> Result<(), Failed> {
    let parked = on("conflict", async |server| {
        let (api, media) = pair(server, 10).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":1}')").execute(&api).await?;
        transfer(&api, &media).await?;
        sqlx::query("UPDATE zirbana.outbox SET acked_at = NULL, accepted = NULL, message = '{\"n\":2}', digest = zirbana.digest(queue, id, event, key, NULL, '{\"n\":2}', headers)")
            .execute(&api)
            .await?;
        let conflicted = transfer(&api, &media).await?;
        let again = transfer(&api, &media).await?;
        let held = sqlx::query_as::<_, (bool, bool)>("SELECT acked_at IS NULL, parked_at IS NOT NULL FROM zirbana.outbox").fetch_one(&api).await?;
        Ok((conflicted, again, held, count(&media, "SELECT count(*) FROM zirbana.job").await?))
    })
    .await?;
    assert_eq!(parked, (vec![Disposition::Conflict], Vec::new(), (true, true), 1), "a changed record answers `conflict`, stays unacknowledged and parked, and no later take returns it");
    Ok(())
}

#[tokio::test]
async fn a_rerun_after_its_home_is_restored_sends_the_ids_of_its_first_run() -> Result<(), Failed> {
    let (sent, resent, first, moved, jobs, derived) = on("w6", async |server| {
        let api = server.database("api6", &[TRANSCODED], &[]).await?;
        let source = server.database("media6", &[UPLOADS], &[("transcoded", "api")]).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"u\":1}')").execute(&source).await?;
        let (id, delivery) = leased(&source, "uploads", "1 min").await?;
        let completed = async |pool: &PgPool, holder: &str| {
            let mut transaction = pool.begin().await?;
            zirbana_worker::postgres::complete(&mut *transaction, &id, holder).await?;
            let ids = vec![
                zirbana_worker::postgres::sender::send(&mut *transaction, "transcoded", &decoded(r#"{"payload":{"r":"720"}}"#)?).await?,
                zirbana_worker::postgres::sender::send(&mut *transaction, "transcoded", &decoded(r#"{"payload":{"r":"1080"}}"#)?).await?,
            ];
            transaction.commit().await?;
            Ok::<_, Failed>(ids)
        };
        let pointed = server.point(source, "media6").await?;
        let sent = completed(&pointed, &delivery).await?;
        let first = transfer(&pointed, &api).await?;
        let media = server.restore(pointed, "media6").await?;
        sqlx::query("UPDATE zirbana.job SET visible_at = now(), lease_until = now()").execute(&media).await?;
        let (_, again) = leased(&media, "uploads", "1 min").await?;
        let resent = completed(&media, &again).await?;
        let moved = transfer(&media, &api).await?;
        let derived = sqlx::query_scalar::<_, String>("SELECT md5($1 || '/0/' || n)::uuid::text FROM generate_series(1, 2) n ORDER BY n").bind(&id).fetch_all(&api).await?;
        Ok((sent, resent, first, moved, count(&api, "SELECT count(*) FROM zirbana.job").await?, derived))
    })
    .await?;
    assert_eq!((&sent, &resent), (&derived, &derived), "the first run and its rerun send the ids derived from the run's id and each send's position");
    assert_eq!((first, moved, jobs), (vec![Disposition::Job; 2], vec![Disposition::Duplicate; 2], 2), "the home answers the rerun's sends duplicate and holds two jobs");
    Ok(())
}

// --- [STEPS]

async fn answered(pool: &PgPool, call: &'static str, job: &str, delivery: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<String>>(call).bind(job).bind(delivery).fetch_one(pool).await
}

#[tokio::test]
async fn a_wait_and_an_emission_of_one_name_serialize_and_an_early_event_is_kept() -> Result<(), Failed> {
    const FIRST: &str = "SELECT zirbana.wait($1::uuid, $2::uuid, 'approved:1', '1 hour')::text";
    let waited = on("w7", async |server| {
        let media = server.database("media7", &[UPLOADS], &[]).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{}')").execute(&media).await?;
        let (id, delivery) = leased(&media, "uploads", "1 min").await?;
        let mut waiting = media.begin().await?;
        let suspended = sqlx::query_scalar::<_, Option<String>>(FIRST).bind(&id).bind(&delivery).fetch_one(&mut *waiting).await?;
        let emission = async { Ok::<_, Failed>(sqlx::query_scalar::<_, i32>("SELECT zirbana.emit('uploads', 'approved:1', '{\"by\":\"ana\"}')").fetch_one(&media).await?) };
        let releasing = async {
            await_lock(&media, "%zirbana.emit%", true).await?;
            waiting.commit().await?;
            Ok::<_, Failed>(())
        };
        let (woken, ()) = tokio::try_join!(emission, releasing)?;
        let visible = count(&media, "SELECT count(*) FROM zirbana.job WHERE visible_at <= clock_timestamp() AND delivery IS NULL").await?;
        let (_, again) = leased(&media, "uploads", "1 min").await?;
        let replayed = answered(&media, FIRST, &id, &again).await?;
        let attempt = count(&media, "SELECT attempt::bigint FROM zirbana.job").await?;
        sqlx::query("SELECT zirbana.emit('uploads', 'approved:2', '{\"by\":\"bo\"}')").execute(&media).await?;
        let early = answered(&media, "SELECT zirbana.wait($1::uuid, $2::uuid, 'approved:2', '1 hour')::text", &id, &again).await?;
        Ok((suspended, woken, visible, replayed, attempt, early))
    })
    .await?;
    let event = |by: &str| Some(format!(r#"{{"event": {{"by": "{by}"}}}}"#));
    assert_eq!(waited, (None, 1, 1, event("ana"), 1, event("bo")), "the emission wakes its run after the wait commits, and the early event is kept");
    Ok(())
}

#[tokio::test]
async fn a_replayed_sleep_keeps_its_first_deadline() -> Result<(), Failed> {
    const SLEEP: &str = "SELECT zirbana.sleep($1::uuid, $2::uuid, '3 s')::text";
    let slept = on("w8", async |server| {
        let jobs = server.database("media8", &[UPLOADS], &[]).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{}')").execute(&jobs).await?;
        let (job, first) = leased(&jobs, "uploads", "1 min").await?;
        let deadline = async || sqlx::query_scalar::<_, String>("SELECT deadline::text FROM zirbana.op").fetch_one(&jobs).await;
        let asleep = answered(&jobs, SLEEP, &job, &first).await?;
        let until = deadline().await?;
        sqlx::query("UPDATE zirbana.job SET visible_at = now()").execute(&jobs).await?;
        let (_, early) = leased(&jobs, "uploads", "1 min").await?;
        let at_one = answered(&jobs, SLEEP, &job, &early).await?;
        let kept = deadline().await? == until;
        sqlx::query("UPDATE zirbana.op SET deadline = clock_timestamp() - interval '1 s'").execute(&jobs).await?;
        sqlx::query("UPDATE zirbana.job SET visible_at = now()").execute(&jobs).await?;
        let (_, late) = leased(&jobs, "uploads", "1 min").await?;
        let past = answered(&jobs, SLEEP, &job, &late).await?;
        Ok((asleep, at_one, kept, past, count(&jobs, "SELECT attempt::bigint FROM zirbana.job").await?))
    })
    .await?;
    let (no, yes) = (Some("false".to_owned()), Some("true".to_owned()));
    assert_eq!(slept, (no.clone(), no, true, yes, 1), "replayed before its deadline it keeps it, past it it returns, and its suspensions gave back their attempts");
    Ok(())
}

async fn a_completion_short_of_its_journal_and_a_wait_with_no_timeout_are_refused_and_a_key_is_derived(server: &Served) -> Result<(), Failed> {
    let refused = stored(server, "journal", async |pool, _| {
        sqlx::query("SELECT zirbana.send('uploads', '{}')").execute(pool).await?;
        let (run, first) = leased(pool, "uploads", "1 min").await?;
        sqlx::query("SELECT zirbana.step($1::uuid, $2::uuid, 'charge', '{\"id\":\"ch_1\"}')").bind(&run).bind(&first).execute(pool).await?;
        sqlx::query("UPDATE zirbana.job SET visible_at = now(), lease_until = now()").execute(pool).await?;
        let (_, replay) = leased(pool, "uploads", "1 min").await?;
        let short = sqlstate(sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(&run).bind(&replay).execute(pool).await)?;
        let unbounded = sqlstate(answered(pool, "SELECT zirbana.wait($1::uuid, $2::uuid, 'approved', NULL)::text", &run, &replay).await)?;
        let key = sqlx::query_scalar::<_, String>("SELECT zirbana.key($1::uuid, 'post')::text").bind(&run).fetch_one(pool).await?;
        let core = match zirbana_worker::postgres::journal(pool, &decoded(&format!(r#"{{"key":{{"id":"{run}","name":"post"}}}}"#))?).await? {
            zirbana_worker::protocol::Reply::Key(text) => Some(text),
            zirbana_worker::protocol::Reply::Step { result: _ } | zirbana_worker::protocol::Reply::Sleep(_) | zirbana_worker::protocol::Reply::Wait(_) | zirbana_worker::protocol::Reply::Emit(_) =>
                None,
        };
        Ok((short, unbounded, Some(key) == core))
    })
    .await?;
    assert_eq!(refused, (Some("ZW004".to_owned()), Some("22004".to_owned()), true), "a completion that replayed none of its one step, a wait with no timeout, and the core's key against the schema's");
    Ok(())
}

// --- [STORE]

async fn store_cancels_at_a_timeout_and_a_shutdown_releases_what_runs_at_its_grace_end(server: &Served) -> Result<(), Failed> {
    let cancels = stored(server, "cancel", async |pool, url| {
        let queue = worker(opened(url, "uploads", r#","timeout":"10s""#)?)?;
        let sends = Sender::new(url)?;
        sends.send("uploads", decoded(r#"{"payload":{"n":4}}"#)?).await?;
        let leased_at = Instant::now();
        let running = work(&queue).await?.lease.id;
        sends.send("uploads", decoded(r#"{"payload":{"n":5}}"#)?).await?;
        let timed = cancelled(queue.poll(NONE).await?) == Some((running, Reason::Timeout));
        let before = leased_at.elapsed() >= Duration::from_secs(10);
        let last = work(&queue).await?.lease.id;
        let asked = Instant::now();
        queue.shutdown(decoded(r#"{"grace":"5s"}"#)?);
        let ended = cancelled(queue.poll(ONE).await?) == Some((last.clone(), Reason::Shutdown));
        let inside = asked.elapsed() >= Duration::from_secs(5);
        let last_poll = queue.poll(ONE).await?;
        let released = sqlx::query_scalar::<_, bool>("SELECT delivery IS NULL AND visible_at <= clock_timestamp() FROM zirbana.job WHERE id = $1::uuid").bind(&last).fetch_one(pool).await?;
        Ok((before, timed, inside, ended, released, last_poll))
    })
    .await?;
    assert_matches!(
        cancels,
        (true, true, true, true, true, Answer::Shutdown),
        "a poll of no slot hears its timeout no sooner than 10 s, and a shutdown cancels no sooner than its grace's end, releases, and ends"
    );
    Ok(())
}

#[tokio::test]
async fn sends_made_at_once_share_one_statement_and_a_refused_one_fails_alone() -> Result<(), Failed> {
    const GATHERED: usize = 50;
    let (ids, transactions, alone) = on("gathered", async |server| {
        let pool = server.database("gathered", &[UPLOADS, ACTIVITY], &[]).await?;
        let sends = Sender::new(&server.url("gathered", "sslmode=disable"))?;
        let messages = (0..GATHERED).map(|index| decoded::<Send>(&format!(r#"{{"payload":{{"n":{index}}}}}"#))).collect::<Result<Vec<_>, _>>()?;
        let receipts = futures::future::join_all(messages.into_iter().map(|message| sends.send("uploads", message))).await;
        let ids = receipts.iter().flat_map(Result::iter).collect::<BTreeSet<_>>().len();
        receipts.into_iter().find_map(Result::err).map_or(Ok(()), Err)?;
        let transactions = count(&pool, "SELECT count(DISTINCT xmin::text) FROM zirbana.job").await?;
        let three = [r#"{"payload":{"n":"a"}}"#, r#"{"payload":{"n":"b"},"key":"k"}"#, r#"{"payload":{"n":"c"}}"#].map(decoded::<Send>);
        let [first, keyed, last] = three;
        let (first, keyed, last) = tokio::join!(sends.send("activity", first?), sends.send("activity", keyed?), sends.send("activity", last?));
        let refused = keyed.err().and_then(|failure| failure.code());
        let (_, _) = (first?, last?);
        Ok((ids, transactions, (refused, count(&pool, "SELECT count(*) FROM zirbana.intake").await?)))
    })
    .await?;
    assert_eq!((ids, transactions), (GATHERED, 1), "one process's sends made at once are gathered into one statement");
    assert_eq!(alone, (Some(Code::Unfit), 2), "a refused send fails its own sender alone");
    Ok(())
}

#[tokio::test]
async fn sends_gathered_into_one_statement_fit_work_mem_by_their_encoded_bytes() -> Result<(), Failed> {
    let transactions = on("encoded", async |server| {
        let pool = server.database("encoded", &[UPLOADS], &[]).await?;
        sqlx::query("ALTER DATABASE encoded SET work_mem = '64kB'").execute(&pool).await?;
        let sends = Sender::new(&server.url("encoded", "sslmode=disable"))?;
        let quoted = || decoded::<Send>(&serde_json::json!({ "payload": {}, "headers": { "q": "\"".repeat(20_000) } }).to_string());
        let (first, second) = tokio::join!(sends.send("uploads", quoted()?), sends.send("uploads", quoted()?));
        let (_, _) = (first?, second?);
        Ok(count(&pool, "SELECT count(DISTINCT xmin::text) FROM zirbana.job").await?)
    })
    .await?;
    assert_eq!(transactions, 2, "two sends whose headers of 20,000 quotes encode to 40,002 bytes each, against 64 kB of `work_mem`");
    Ok(())
}

#[tokio::test]
async fn sender_role_sends_and_emits_to_the_queue_admitting_it_and_to_no_other() -> Result<(), Failed> {
    let sent = on("sender", async |server| {
        let admitting = Home { senders: &["sender"], ..UPLOADS };
        let owner = server.database("sending", &[admitting, Home { name: "private", ..TRANSCODED }], &[("transcoded", "api")]).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE ROLE sender LOGIN PASSWORD '{PASSWORD}'; GRANT USAGE ON SCHEMA zirbana TO sender; GRANT EXECUTE ON FUNCTION zirbana.send, zirbana.emit TO sender"
        )))
        .execute(&owner)
        .await?;
        let sender = server.pool("sender", "sending").await?;
        let sends = Sender::new(&format!("postgres://sender:{PASSWORD}@127.0.0.1:{}/sending?sslmode=disable", server.port))?;
        sends.send("uploads", decoded(r#"{"payload":{"n":1}}"#)?).await?;
        let emitted = sqlstate(sqlx::query("SELECT zirbana.emit('uploads', 'approved:1', '{}')").execute(&sender).await)?;
        let private = sqlstate(sqlx::query("SELECT zirbana.send('private', '{}')").execute(&sender).await)?;
        let elsewhere = sqlstate(sqlx::query("SELECT zirbana.send('transcoded', '{}')").execute(&sender).await)?;
        let raised = sqlstate(sqlx::query("SELECT zirbana.emit('private', 'approved:1', '{}')").execute(&sender).await)?;
        let read = sqlstate(sqlx::query("SELECT count(*) FROM zirbana.job").execute(&sender).await)?;
        let held =
            sqlx::query_as::<_, (i64, i64, i64)>("SELECT (SELECT count(*) FROM zirbana.job), (SELECT count(*) FROM zirbana.outbox), (SELECT count(*) FROM zirbana.event)").fetch_one(&owner).await?;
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
             FROM (SELECT zirbana.take($1::json) AS t) s";
        let (api, media) = pair(server, 9).await?;
        sqlx::query("SELECT count(zirbana.send('uploads', to_json(repeat('a', 100000)))) FROM generate_series(1, 200)").execute(&api).await?;
        let homed = sqlx::query_scalar::<_, String>("SELECT zirbana.homed()::text").fetch_one(&media).await?;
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
    const DEADLINE: &str = "SELECT lease_until::text FROM zirbana.job WHERE id = $1::uuid";
    let held = on("task", async |server| {
        let pool = server.database("store", &[UPLOADS], &[]).await?;
        let url = server.url("store", "sslmode=disable");
        let holder = worker(opened(&url, "uploads", "")?)?;
        let id = Sender::new(&url)?.send("uploads", decoded(r#"{"payload":{}}"#)?).await?;
        let taken = work(&holder).await?;
        let first = sqlx::query_scalar::<_, String>(DEADLINE).bind(&id).fetch_one(&pool).await?;
        let mut locking = pool.begin().await?;
        sqlx::query("LOCK TABLE zirbana.job IN ACCESS EXCLUSIVE MODE").execute(&mut *locking).await?;
        await_lock(&pool, "%zirbana.renew%", true).await?;
        await_lock(&pool, "%zirbana.renew%", false).await?;
        locking.rollback().await?;
        stream::repeat(()).then(|()| sqlx::query_scalar::<_, String>(DEADLINE).bind(&id).fetch_one(&pool)).try_any(|deadline| ready(deadline > first)).await?;
        let kept = sqlx::query_scalar::<_, bool>("SELECT attempt = 1 AND delivery = $2::uuid FROM zirbana.job WHERE id = $1::uuid").bind(&id).bind(&taken.lease.delivery).fetch_one(&pool).await?;
        completed(&holder, &taken, Outcome::Completed).await?;
        let done = sqlx::query_scalar::<_, String>("SELECT state::text FROM zirbana.job WHERE id = $1::uuid").bind(&id).fetch_one(&pool).await?;
        Ok((kept, done))
    })
    .await?;
    assert_eq!(held, (true, "done".to_owned()), "a renewal ended by its 1 s lock wait is retried, the lease keeps its first attempt and delivery, and its holder completes it");
    Ok(())
}

#[tokio::test]
async fn workers_on_one_url_share_one_pool_of_four_over_tls_where_its_sslmode_asks() -> Result<(), Failed> {
    const WORKERS: usize = 6;
    let (sessions, leased) = on("pool", async |server| {
        server.database("store", &[UPLOADS], &[]).await?;
        let admin = server.pool("postgres", "postgres").await?;
        let CertifiedKey { cert, signing_key } = generate_simple_self_signed(["localhost".to_owned(), "127.0.0.1".to_owned()]).map_err(io::Error::other)?;
        let (uid, gid) = USER;
        let files = [("/tmp/server.crt", cert.pem()), ("/tmp/server.key", signing_key.serialize_pem())].map(|(path, data)| Upload { path, uid, gid, bytes: data.into_bytes().into() });
        upload(&server.docker, &server.name, &files).await?;
        stream::iter(["ssl_cert_file = '/tmp/server.crt'", "ssl_key_file = '/tmp/server.key'", "ssl = on"])
            .then(async |setting| {
                sqlx::raw_sql(sqlx::AssertSqlSafe(format!("ALTER SYSTEM SET {setting}"))).execute(&admin).await?;
                Ok::<(), sqlx::Error>(())
            })
            .try_collect::<()>()
            .await?;
        sqlx::query("SELECT pg_reload_conf()").execute(&admin).await?;
        let active = stream::repeat(())
            .then(async |()| {
                time::sleep(Duration::from_millis(100)).await;
                sqlx::query_scalar::<_, bool>("SELECT current_setting('ssl')::bool").fetch_one(&admin).await
            })
            .try_any(ready);
        time::timeout(Duration::from(Ready::within()), active).await.map_err(io::Error::other)??;
        let url = server.url("store", "sslmode=require&application_name=zirbana-trial-pool");
        let workers = iter::repeat_with(|| worker(opened(&url, "uploads", "")?)).take(WORKERS).collect::<Result<Vec<_>, _>>()?;
        let sends = Sender::new(&server.url("store", "sslmode=disable"))?;
        stream::iter((0..WORKERS).map(Ok))
            .try_for_each(async |index| {
                sends.send("uploads", decoded(&format!(r#"{{"payload":{{"n":{index}}}}}"#))?).await?;
                Ok::<(), Failed>(())
            })
            .await?;
        let polls = futures::future::join_all(workers.iter().map(work)).await;
        let leased = polls.into_iter().map(|poll| Ok::<_, Failed>(poll?.lease.id)).collect::<Result<BTreeSet<_>, _>>()?.len();
        let sessions = sqlx::query_as::<_, (i64, bool)>(
            "SELECT count(*), coalesce(bool_and(s.ssl), false) FROM pg_stat_activity a JOIN pg_stat_ssl s USING (pid) WHERE a.application_name = 'zirbana-trial-pool'",
        )
        .fetch_one(&admin)
        .await?;
        Ok((sessions, leased))
    })
    .await?;
    assert_eq!(leased, WORKERS, "setup: each worker leased its own job at once");
    assert_matches!(sessions, (1..=4, true), "{WORKERS} workers on one URL hold at most four sessions, each over TLS: {sessions:?}");
    Ok(())
}

async fn schedule_copies_enqueue_each_slot_once_and_a_queue_homed_elsewhere_is_refused_at_its_lease(server: &Served) -> Result<(), Failed> {
    let slots = stored(server, "schedule", async |pool, url| {
        const CRON: &str = "0 3 * * *";
        let into = format!(r#"{{"store":"postgres","url":"{url}","name":"uploads"}}"#);
        let scheduled = || decoded::<Open>(&format!(r#"{{"source":{{"schedule":{{"cron":"{CRON}","into":{into}}}}}}}"#));
        let (first, copy) = (worker(scheduled()?)?, worker(scheduled()?)?);
        let today = jiff::tz::Offset::UTC.to_datetime(jiff::Timestamp::now()).date();
        let at_three = |date: jiff::civil::Date| jiff::tz::Offset::UTC.to_timestamp(date.at(3, 0, 0, 0));
        let (this, last) = (at_three(today)?, at_three(today.yesterday()?)?);
        let due = if this <= jiff::Timestamp::now() { this } else { last };
        copy.shutdown(Stop::default());
        let again = matches!(copy.poll(NONE).await?, Answer::Shutdown);
        let payload = work(&first).await?.payload.get().to_owned();
        let held = count(pool, "SELECT count(*) FROM zirbana.job").await?;
        let refused = worker(opened(url, "transcoded", "")?)?.poll(ONE).await.err().and_then(|failure| failure.code());
        Ok(((decoded::<jiff::Timestamp>(&payload)? == due, again, held), refused))
    })
    .await?;
    assert_eq!(
        slots,
        ((true, true, 1), Some(Code::Misdirected)),
        "two copies of a schedule enqueue its newest 03:00 slot once, as its timestamp, and a lease of a queue homed elsewhere fails with `ZW005`"
    );
    Ok(())
}

// --- [STREAMS]

async fn streamed<T>(case: &str, run: impl AsyncFnOnce(&PgPool, &Served, (Option<String>, usize, i32, i64)) -> Result<T, Failed>) -> Result<T, Failed> {
    on(case, async |server| {
        let events = server.database("events", &[ACTIVITY], &[]).await?;
        let api = server.database("api", &[], &[("activity", "events")]).await?;
        sqlx::query("UPDATE zirbana.queue SET stream = true WHERE name = 'activity'").execute(&api).await?;
        sqlx::query("UPDATE zirbana.head SET width = 10").execute(&events).await?;
        sqlx::query("SELECT count(zirbana.send('activity', json_build_object('n', g))) FROM generate_series(1, 15) g").execute(&api).await?;
        let keyed = sqlstate(sqlx::query("SELECT zirbana.send('activity', '{}', 'k')").execute(&api).await)?;
        let admitted = transfer(&api, &events).await?;
        sqlx::query("SELECT count(zirbana.send('activity', json_build_object('n', g))) FROM generate_series(16, 25) g").execute(&events).await?;
        let moved = append(&events, "activity").await?;
        let next = count(&events, "SELECT next FROM zirbana.head").await?;
        run(&events, server, (keyed, admitted.len(), moved, next)).await
    })
    .await
}

async fn hand<'pool>(reader: impl sqlx::PgExecutor<'pool>, token: &str, done: Option<(i64, &str)>, from: Option<i64>, size: i32) -> Result<Vec<(i64, String, i32)>, sqlx::Error> {
    const HAND: &str = "SELECT position, delivery::text, attempt FROM zirbana.hand('activity', 'api/feed', $1::uuid, $2, $3::uuid, $4, '1 min', $5)";
    let (want, delivery) = done.unzip();
    sqlx::query_as::<_, (i64, String, i32)>(HAND).bind(token).bind(want).bind(delivery).bind(from).bind(size).fetch_all(reader).await
}

#[tokio::test]
async fn stream_group_hands_windows_in_order_with_a_delivery_per_entry_attempt_and_parks_past_an_entry() -> Result<(), Failed> {
    let (moved, read) = streamed("stream-read", async |events, _, moved| {
        let claim = async || sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.claim('activity', 'api/feed', true, '1 min')::text").fetch_one(events).await;
        let token = claim().await?.ok_or_else(|| io::Error::other("no lease of the group"))?;
        let second = claim().await?;
        let first = hand(events, &token, None, None, 3).await?;
        let last = first.last().map(|(_, delivery, _)| delivery.clone()).ok_or_else(|| io::Error::other("an empty window"))?;
        let next = hand(events, &token, Some((3, &last)), None, 2).await?;
        let kept = next.first().map(|(_, delivery, _)| delivery.clone()).ok_or_else(|| io::Error::other("an empty window"))?;
        let again = hand(events, &token, None, Some(3), 1).await?;
        let retried = again.first().map(|(_, delivery, _)| delivery.clone()).ok_or_else(|| io::Error::other("an empty window"))?;
        let stale = sqlstate(hand(events, &token, Some((4, &kept)), None, 1).await)?;
        sqlx::query("SELECT zirbana.park('activity', 'api/feed', $1::uuid, NULL, NULL, 3, $2::uuid, 'failed')").bind(&token).bind(&retried).execute(events).await?;
        let after = hand(events, &token, None, None, 1).await?;
        let dead = sqlx::query_scalar::<_, String>("SELECT (headers->>'dead') || ' ' || (headers->>'position') FROM zirbana.job").fetch_one(events).await?;
        let positions = |window: &[(i64, String, i32)]| window.iter().map(|(position, _, attempt)| (*position, *attempt)).collect::<Vec<_>>();
        Ok((moved, (second, positions(&first), positions(&next), (positions(&again), kept != retried), (stale, positions(&after), dead))))
    })
    .await?;
    assert_eq!(moved, (Some("ZW003".to_owned()), 15, 25, 25), "outbox and intake reach one log, positions given once each, and a key is refused");
    assert_eq!(read.0, None, "a second claim while the first holds");
    assert_eq!((read.1, read.2), (vec![(0, 1), (1, 1), (2, 1)], vec![(3, 1), (4, 1)]), "windows in order, completing below each next window's `want`");
    assert_eq!(read.3, (vec![(3, 2)], true), "a second read of the kept entry counts its attempt, alone below the reach, under a fresh delivery");
    assert_eq!(
        read.4,
        (Some("ZW001".to_owned()), vec![(4, 2)], "failed 3".to_owned()),
        "the earlier attempt's delivery completes nothing, a park moves the group past its entry, and a read of the next entry its window issued counts a second attempt"
    );
    Ok(())
}

#[tokio::test]
async fn entries_past_the_first_of_a_window_settle_under_their_own_delivery_and_a_gap_counts_its_positions() -> Result<(), Failed> {
    const RENEW: &str = "SELECT zirbana.renew('activity', 'api/feed', $1::uuid, '1 min', $2, $3::uuid)::text";
    let read = streamed("stream-window", async |events, _, _| {
        let token = sqlx::query_scalar::<_, String>("SELECT zirbana.claim('activity', 'api/feed', true, '1 min')::text").fetch_one(events).await?;
        let unhanded = sqlx::query_scalar::<_, String>(RENEW)
            .bind(&token)
            .bind(1_i64)
            .bind(sqlx::query_scalar::<_, String>("SELECT zirbana.delivery($1::uuid, 0, 0)::text").bind(&token).fetch_one(events).await?)
            .fetch_one(events)
            .await?;
        let window = hand(events, &token, None, None, 3).await?;
        let delivery = |at: usize| window.get(at).map(|(_, handed, _)| handed.clone()).ok_or_else(|| io::Error::other("a short window"));
        let flushed = sqlx::query_scalar::<_, String>(RENEW).bind(&token).bind(1_i64).bind(delivery(0)?).fetch_one(events).await?;
        let parked = sqlstate(sqlx::query("SELECT zirbana.park('activity', 'api/feed', $1::uuid, NULL, NULL, 1, $2::uuid, 'failed')").bind(&token).bind(delivery(1)?).execute(events).await)?;
        let retried = hand(events, &token, None, Some(2), 1).await?;
        let again = retried.first().map(|(_, handed, _)| handed.clone()).ok_or_else(|| io::Error::other("an empty window"))?;
        let completed = sqlx::query_scalar::<_, String>(RENEW).bind(&token).bind(3_i64).bind(&again).fetch_one(events).await?;
        sqlx::query("DELETE FROM zirbana.log WHERE position BETWEEN 3 AND 5").execute(events).await?;
        let past = hand(events, &token, None, None, 1).await?;
        let dropped = count(events, "SELECT dropped FROM zirbana.reader").await?;
        let positions = |handed: &[(i64, String, i32)]| handed.iter().map(|(position, _, attempt)| (*position, *attempt)).collect::<Vec<_>>();
        Ok(((unhanded, flushed, parked), (positions(&retried), again != delivery(2)?, completed), (positions(&past), dropped)))
    })
    .await?;
    assert_eq!(read.0, ("lost".to_owned(), "applied".to_owned(), None), "no entry completes before it was handed, and the second entry of a window parks once the first completed");
    assert_eq!(read.1, (vec![(2, 2)], true, "applied".to_owned()), "a retry of the third entry counts a second attempt under a fresh delivery, which completes it");
    assert_eq!(read.2, (vec![(6, 1)], 3), "positions 3 to 5 gone past retention are skipped and counted where earlier entries stay");
    Ok(())
}

#[tokio::test]
async fn stream_past_its_allocation_drops_its_oldest_partitions_and_a_read_reports_the_gap() -> Result<(), Failed> {
    let trimmed = streamed("stream-trim", async |events, _, _| {
        let token = sqlx::query_scalar::<_, String>("SELECT zirbana.claim('activity', 'api/feed', true, '30 s')::text").fetch_one(events).await?;
        sqlx::query("UPDATE zirbana.reader SET position = 4").execute(events).await?;
        sqlx::query("UPDATE zirbana.head SET allocation = 1").execute(events).await?;
        let unread = trim(events).await?;
        let kept = sqlx::query_scalar::<_, i64>("SELECT position FROM zirbana.log ORDER BY position").fetch_all(events).await?;
        let read = sqlx::query_scalar::<_, i64>("SELECT position FROM zirbana.hand('activity', 'api/feed', $1::uuid, NULL, NULL, NULL, '30 s', 1)").bind(&token).fetch_one(events).await?;
        Ok((unread, count(events, "SELECT dropped FROM zirbana.head").await?, kept, read, count(events, "SELECT dropped FROM zirbana.reader").await?))
    })
    .await?;
    assert_eq!(trimmed, (16, 16, (20..25).collect(), 20, 16), "the two oldest whole partitions go counted unread, and the group's next read reports the 16 it never read");
    Ok(())
}

#[tokio::test]
async fn partition_detaches_while_a_group_reads_it_refusing_no_read_and_dropping_only_what_was_read() -> Result<(), Failed> {
    let read = streamed("stream-detach", async |events, _, _| {
        let token = sqlx::query_scalar::<_, String>("SELECT zirbana.claim('activity', 'api/feed', true, '1 min')::text").fetch_one(events).await?;
        let mut reading = events.begin().await?;
        let first = hand(&mut *reading, &token, None, None, 10).await?;
        let last = first.last().map(|(_, delivery, _)| delivery.clone()).ok_or_else(|| io::Error::other("an empty window"))?;
        sqlx::query("UPDATE zirbana.queue SET retention = '0 s' WHERE name = 'activity'").execute(events).await?;
        let trimmed = trim(events);
        let reading_on = async {
            await_lock(events, "%detach partition%", true).await?;
            let beside = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM zirbana.log").fetch_one(events).await?;
            let second = hand(&mut *reading, &token, Some((10, &last)), None, 10).await?;
            let end = second.last().map(|(_, delivery, _)| delivery.clone()).ok_or_else(|| io::Error::other("an empty window"))?;
            sqlx::query("SELECT zirbana.renew('activity', 'api/feed', $1::uuid, '1 min', 20, $2::uuid)").bind(&token).bind(&end).execute(&mut *reading).await?;
            reading.commit().await?;
            Ok::<_, Failed>((beside, second))
        };
        let (unread, read_on) = tokio::join!(trimmed, reading_on);
        let ((beside, second), unread) = (read_on?, unread?);
        let kept = sqlx::query_scalar::<_, i64>("SELECT position FROM zirbana.log ORDER BY position").fetch_all(events).await?;
        let positions = iter::chain(&first, &second).map(|(position, _, _)| *position).collect::<Vec<_>>();
        Ok((positions, beside, (unread, kept)))
    })
    .await?;
    let (reads, waits, trimmed) = read;
    assert_eq!(reads, (0..20).collect::<Vec<_>>(), "the reader's windows go on in order across the detach");
    assert_eq!(waits, 25, "another session reads the complete log while detach waits");
    assert_eq!(trimmed, (0, (20..25).collect()), "the two whole partitions past retention go, every entry of them read");
    Ok(())
}

#[tokio::test]
async fn stream_worker_hands_its_group_the_log_in_order_one_entry_at_a_time() -> Result<(), Failed> {
    let handed = streamed("stream-worker", async |events, server, _| {
        let url = server.url("events", "sslmode=disable");
        let opening = format!(r#"{{"source":{{"stream":{{"store":"postgres","url":"{url}","name":"activity","app":"api","worker":"feed"}}}}}}"#);
        let reader = worker(decoded(&opening)?)?;
        let payloads = stream::iter(1..=3)
            .then(async |position| {
                let entry = work(&reader).await?;
                let number = decoded::<Numbered>(entry.payload.get())?.number;
                completed(&reader, &entry, Outcome::Completed).await?;
                let committed = count(events, "SELECT position FROM zirbana.reader").await?;
                assert_eq!(committed, position, "completion acknowledged only after its position committed");
                Ok::<_, Failed>(number)
            })
            .try_collect::<Vec<_>>()
            .await?;
        reader.shutdown(Stop::default());
        let ended = reader.poll(NONE).await?;
        let kept = sqlx::query_as::<_, (i64, bool)>("SELECT position, token IS NULL FROM zirbana.reader").fetch_one(events).await?;
        Ok((payloads, matches!(ended, Answer::Shutdown), kept))
    })
    .await?;
    assert_eq!(handed, (vec![1, 2, 3], true, (3, true)), "the group's first three entries in log order, kept and released by its shutdown");
    Ok(())
}

#[tokio::test]
async fn stream_worker_losing_its_lease_resumes_at_the_group_s_committed_position() -> Result<(), Failed> {
    streamed("stream-takeover", async |events, server, _| {
        time::timeout(Duration::from_secs(15), async {
            let url = server.url("events", "sslmode=disable");
            let opening = format!(r#"{{"source":{{"stream":{{"store":"postgres","url":"{url}","name":"activity","app":"api","worker":"feed"}}}}}}"#);
            let reader = worker(decoded(&opening)?)?;
            let first = work(&reader).await?;
            let cursor = sqlx::query_as::<_, (i64, Option<i64>)>("SELECT position, reach FROM zirbana.reader WHERE stream = 'activity' AND \"group\" = 'api/feed'").fetch_one(events).await?;
            assert_eq!((decoded::<Numbered>(first.payload.get())?.number, cursor), (1, (0, Some(0))), "the handler holds exactly the first entry");

            let mut handoff = events.begin().await?;
            sqlx::query("UPDATE zirbana.reader SET until = clock_timestamp() WHERE stream = 'activity' AND \"group\" = 'api/feed'").execute(&mut *handoff).await?;
            let token = sqlx::query_scalar::<_, String>("SELECT zirbana.claim('activity', 'api/feed', true, '1 min')::text").fetch_one(&mut *handoff).await?;
            handoff.commit().await?;
            let (repeated, settled) = (hand(events, &token, None, None, 1).await?, completed(&reader, &first, Outcome::Completed).await);
            assert_eq!(settled.err().and_then(|error| error.code()), Some(Code::Lapsed), "only the replacement can settle the first entry");
            let [(0, retried, 2)] = repeated.as_slice() else { return Err(io::Error::other(format!("the replacement did not retry position zero: {repeated:?}")).into()) };
            let later = hand(events, &token, Some((1, retried)), None, 1).await?;
            let [(1, delivery, 1)] = later.as_slice() else { return Err(io::Error::other(format!("the replacement did not reach position one: {later:?}")).into()) };
            let released = sqlx::query_scalar::<_, String>("SELECT zirbana.renew('activity', 'api/feed', $1::uuid, '0 s', 2, $2::uuid)::text").bind(&token).bind(delivery).fetch_one(events).await?;
            assert_eq!(released, "applied", "the replacement commits both entries before releasing its lease");
            let third = work(&reader).await?;
            assert_eq!(decoded::<Numbered>(third.payload.get())?.number, 3, "the worker rejoins at the group's committed position");
            completed(&reader, &third, Outcome::Completed).await?;
            reader.shutdown(Stop::default());
            assert_matches!(reader.poll(NONE).await?, Answer::Shutdown);
            Ok::<_, Failed>(())
        })
        .await
        .map_err(|_| io::Error::other("stream lease takeover did not finish within its bound"))?
    })
    .await
}

// --- [RETENTION]

#[tokio::test]
async fn retention_removes_a_finished_job_with_its_operations_and_keeps_a_run_not_finished() -> Result<(), Failed> {
    let swept = on("retention", async |server| {
        let jobs = server.database("jobs", &[Home { retention: const { PositiveDuration::new(Duration::from_secs(1)).unwrap() }, ..UPLOADS }], &[]).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":1}'), zirbana.send('uploads', '{\"n\":2}')").execute(&jobs).await?;
        stream::iter(0..2)
            .then(async |_| {
                let (id, delivery) = leased(&jobs, "uploads", "1 min").await?;
                sqlx::query("SELECT zirbana.step($1::uuid, $2::uuid, 'one', '{}')").bind(&id).bind(&delivery).execute(&jobs).await?;
                Ok::<(), sqlx::Error>(())
            })
            .try_collect::<()>()
            .await?;
        sqlx::query("UPDATE zirbana.job SET state = 'done', finished_at = clock_timestamp() - interval '2 s', delivery = NULL, lease_until = NULL WHERE message->>'n' = '1'").execute(&jobs).await?;
        let removed = sweep(&jobs).await?;
        Ok((removed, sqlx::query_as::<_, (String, i64)>("SELECT (SELECT string_agg(message->>'n', ',') FROM zirbana.job), (SELECT count(*) FROM zirbana.op)").fetch_one(&jobs).await?))
    })
    .await?;
    let removed = Swept { jobs: 1, events: 0, outbox: 0, log: 0 };
    assert_eq!(swept, (removed, ("2".to_owned(), 1)), "the finished job past retention goes with its operation, and the unfinished run 2 keeps its own");
    Ok(())
}

#[tokio::test]
async fn a_lift_waits_on_an_open_writer_of_jobs_and_on_no_reader_so_a_lease_past_the_floor_takes_the_written_job() -> Result<(), Failed> {
    let (lifts, message) = on("lift", async |server| {
        let pool = server.database("lifted", &[UPLOADS], &[]).await?;
        let mut reading = pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ").execute(&mut *reading).await?;
        sqlx::query("SELECT count(*) FROM zirbana.job").execute(&mut *reading).await?;
        let mut writing = pool.begin().await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":\"C\"}')").execute(&mut *writing).await?;
        let recorded = lift(&pool).await?;
        let held = lift(&pool).await?;
        writing.commit().await?;
        let raised = lift(&pool).await?;
        let message = sqlx::query_scalar::<_, String>("SELECT message::text FROM zirbana.lease('uploads', 5, 1, '1 min', NULL)").fetch_one(&pool).await?;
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
    use core::pin::Pin;

    use futures::FutureExt;

    on("contracts", async |server| {
        type Case<'server> = (&'static str, Pin<Box<dyn Future<Output = Result<(), Failed>> + 'server>>);
        let cases: Vec<Case<'_>> = vec![
            (
                stringify!(ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent),
                Box::pin(ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent(server)),
            ),
            ("keyed_send_joins_the_work_its_key_holds_until_that_work_ends (completed)", Box::pin(keyed_send_joins_the_work_its_key_holds_until_that_work_ends(server, Outcome::Completed))),
            ("keyed_send_joins_the_work_its_key_holds_until_that_work_ends (failed)", Box::pin(keyed_send_joins_the_work_its_key_holds_until_that_work_ends(server, Outcome::Failed))),
            (stringify!(completion_naming_a_delivery_no_lease_holds_is_refused_and_changes_nothing), Box::pin(completion_naming_a_delivery_no_lease_holds_is_refused_and_changes_nothing(server))),
            (stringify!(retry_reads_the_work_again_and_its_last_attempt_kills_it_with_cause_attempts), Box::pin(retry_reads_the_work_again_and_its_last_attempt_kills_it_with_cause_attempts(server))),
            (
                stringify!(step_returns_its_first_result_to_its_replay_and_a_step_renamed_on_replay_diverges),
                Box::pin(step_returns_its_first_result_to_its_replay_and_a_step_renamed_on_replay_diverges(server)),
            ),
            (stringify!(shutdown_answers_once_each_call_of_its_handlers_has_answered), Box::pin(shutdown_answers_once_each_call_of_its_handlers_has_answered(server))),
            (stringify!(step_recorded_as_null_answers_null_to_its_replay), Box::pin(step_recorded_as_null_answers_null_to_its_replay(server))),
            (stringify!(wait_suspends_its_run_until_an_emission_of_its_name_wakes_it_with_the_event), Box::pin(wait_suspends_its_run_until_an_emission_of_its_name_wakes_it_with_the_event(server))),
            (stringify!(one_lapsed_delivery_among_fifty_settles_alone_as_lost_and_its_siblings_apply), Box::pin(one_lapsed_delivery_among_fifty_settles_alone_as_lost_and_its_siblings_apply(server))),
            (stringify!(handler_holding_its_row_past_a_whole_lease_stalls_no_sibling_renewal), Box::pin(handler_holding_its_row_past_a_whole_lease_stalls_no_sibling_renewal(server))),
            (stringify!(completion_whose_row_another_transaction_holds_lets_other_work_go_out), Box::pin(completion_whose_row_another_transaction_holds_lets_other_work_go_out(server))),
            (stringify!(renewal_refused_by_a_held_row_waits_a_second_while_other_work_goes_out), Box::pin(renewal_refused_by_a_held_row_waits_a_second_while_other_work_goes_out(server))),
            (stringify!(work_leased_together_goes_out_in_the_order_it_grew_visible), Box::pin(work_leased_together_goes_out_in_the_order_it_grew_visible(server))),
            (stringify!(leases_are_sized_by_the_free_slots_a_poll_reports), Box::pin(leases_are_sized_by_the_free_slots_a_poll_reports(server))),
            (stringify!(desired_work_schema_repairs_drift_without_reissuing_jobs_or_deliveries), Box::pin(desired_work_schema_repairs_drift_without_reissuing_jobs_or_deliveries(server))),
            (
                stringify!(latest_code_version_rebinds_a_run_an_earlier_one_began_and_the_earlier_one_takes_it_no_more),
                Box::pin(latest_code_version_rebinds_a_run_an_earlier_one_began_and_the_earlier_one_takes_it_no_more(server)),
            ),
            (stringify!(schedule_enqueues_an_occurrence_only_past_the_last_one_its_queue_fired), Box::pin(schedule_enqueues_an_occurrence_only_past_the_last_one_its_queue_fired(server))),
            (
                stringify!(a_completion_short_of_its_journal_and_a_wait_with_no_timeout_are_refused_and_a_key_is_derived),
                Box::pin(a_completion_short_of_its_journal_and_a_wait_with_no_timeout_are_refused_and_a_key_is_derived(server)),
            ),
            (
                stringify!(store_cancels_at_a_timeout_and_a_shutdown_releases_what_runs_at_its_grace_end),
                Box::pin(store_cancels_at_a_timeout_and_a_shutdown_releases_what_runs_at_its_grace_end(server)),
            ),
            (
                stringify!(schedule_copies_enqueue_each_slot_once_and_a_queue_homed_elsewhere_is_refused_at_its_lease),
                Box::pin(schedule_copies_enqueue_each_slot_once_and_a_queue_homed_elsewhere_is_refused_at_its_lease(server)),
            ),
        ];
        let failures = stream::iter(cases)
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
