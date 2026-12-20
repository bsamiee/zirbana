use core::future::ready;
use core::num::{NonZero, ParseIntError};
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use futures::{StreamExt, TryStreamExt, stream};
use rcgen::{CertifiedKey, generate_simple_self_signed};
use secrecy::{ExposeSecret, SecretString};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use uuid::Uuid;
use zirbana_docker::container::{Gate, Wanted};
use zirbana_docker::endpoint::Docker;
use zirbana_docker::DockerError;
use zirbana_docker::project::{Project, labels};
use zirbana_docker::rollout::{Change, changed, upload};
use zirbana_document::catalog::postgres::{PORT, USER};
use zirbana_document::catalog::{Member, ServiceMode, Upload, form};
use zirbana_document::category::Category;
use zirbana_document::error::Refusal;
use zirbana_document::names::Name;
use zirbana_document::process::Ready;
use zirbana_document::secret::Generated;
use zirbana_image::acquisition::{Image, acquire};
use zirbana_worker::error::{Code, Fault};
use zirbana_worker::postgres::maintenance::{Disposition, Swept, append, lift, reopen, retire, sweep, transfer, trim};
use zirbana_worker::postgres::schema::{Home, install, current};
use zirbana_worker::postgres::{self, Postgres};
use zirbana_worker::protocol::{Answer, Channel, DeadCause, DeadLetter, InitialPosition, Outcome, Poll, PositiveDuration, Reason, Replay, Send, Stop, StreamCommit};
use zirbana_worker::worker::{Config, Worker};
use zirbana_worker_tests::{Case, ONE, Store, completed, decoded, work};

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
    Refusal(#[from] Refusal),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Worker(#[from] Fault),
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

    async fn database(&self, database: &str, homes: &[Home<'_>], senders: &[(&str, &str, Channel)]) -> Result<PgPool, Fault> {
        let admin = self.pool("postgres", "postgres").await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}"))).execute(&admin).await?;
        admin.close().await;
        let pool = self.pool("postgres", database).await?;
        install(&mut *pool.acquire().await?, homes.iter().copied()).await?;
        stream::iter(senders)
            .then(async |(queue, receiver, channel)| {
                sqlx::query("INSERT INTO zirbana.queue (name, receiver, stream) VALUES ($1, $2, $3)").bind(queue).bind(receiver).bind(*channel == Channel::Stream).execute(&pool).await?;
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
    let cleanup = Cleanup::containers(&docker, vec![name.clone()]);
    Box::pin(acquire(&docker, &wanted)).await.map_err(|failures| io::Error::other(format!("{failures:?}")))?;
    let secrets = BTreeMap::from([(Generated::Password, SecretString::from(PASSWORD))]);
    let machined = form(Category::RelationalDatabase, Member::Postgres).ok_or_else(|| io::Error::other("no machine form of PostgreSQL"))?;
    let instance = name.parse::<Name>()?;
    let services = machined.services(&instance, ServiceMode::Deployed, &secrets).map_err(|missing| io::Error::other(format!("no secret {missing:?}")))?;
    let database = services.first();
    let binding = format!("{PORT}/tcp");
    let published = [(binding.clone(), Some(vec![PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(String::new()) }]))].into();
    let label = name.parse().map_err(io::Error::other)?;
    let trial = Project::Fixture { label, home: None, scope: None };
    let body = ContainerCreateBody {
        image: Some(wanted.name.clone()),
        labels: Some(labels(&trial)),
        cmd: Some(database.command.iter().cloned().collect()),
        env: Some(database.env.values().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
        user: database.user.map(str::to_owned),
        host_config: Some(HostConfig { port_bindings: Some(published), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let gate = match &database.ready {
        Ready::Probe { probe, within } => Some(Gate { within: *within, probe: probe.clone() }),
        Ready::Notify => None,
    };
    let expected = Wanted { name: name.clone(), body, started: true, gate, image: wanted.selector(), uploads: database.uploads.clone() };
    Box::pin(changed(&docker, Change::Create(Box::new(expected)))).await.map_err(|failures| io::Error::other(format!("{failures:?}")))?;
    let inspected = docker.inspect_container(&name, None).await?;
    let port = inspected
        .network_settings
        .and_then(|settings| settings.ports)
        .and_then(|mut ports| ports.remove(&binding).flatten())
        .and_then(|bindings| bindings.into_iter().find_map(|binding| binding.host_port))
        .ok_or_else(|| io::Error::other(format!("Docker published no port for {binding}")))?
        .parse()?;
    let server = Served { docker, name, port };
    let outcome = time::timeout(Duration::from_secs(120), run(&server)).await;
    let cleaned = cleanup.closed().await;
    cleaned?;
    outcome?
}

async fn count(pool: &PgPool, statement: &'static str) -> Result<i64, sqlx::Error> { sqlx::query_scalar::<_, i64>(statement).fetch_one(pool).await }

async fn leased(pool: &PgPool, queue: &str, lease: &str) -> Result<(String, String), sqlx::Error> {
    let (id, delivery) = sqlx::query_as::<_, (Uuid, Uuid)>("SELECT id, delivery FROM zirbana.lease($1, 5, 1, $2::interval, NULL)").bind(queue).bind(lease).fetch_one(pool).await?;
    Ok((id.to_string(), delivery.to_string()))
}

async fn crashed(source: &PgPool, home: &PgPool) -> Result<(), sqlx::Error> {
    let homed = sqlx::query_scalar::<_, String>("SELECT zirbana.homed()::text").fetch_one(home).await?;
    let taken = sqlx::query_scalar::<_, String>("SELECT zirbana.take($1::json)::text").bind(homed).fetch_one(source).await?;
    sqlx::query("SELECT zirbana.admit($1::json)").bind(taken).execute(home).await?;
    Ok(())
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

async fn pair(server: &Served, case: u8) -> Result<(PgPool, PgPool), Fault> {
    let api = server.database(&format!("api{case}"), &[TRANSCODED], &[(UPLOADS.name, "media", Channel::Queue)]).await?;
    Ok((api, server.database(&format!("media{case}"), &[UPLOADS], &[(TRANSCODED.name, "api", Channel::Queue)]).await?))
}

async fn stored<T>(server: &Served, case: &str, run: impl AsyncFnOnce(&PgPool) -> Result<T, Failed>) -> Result<T, Failed> {
    let database = format!("case_{}", case.replace('-', "_"));
    let pool = server.database(&database, &[UPLOADS], &[(TRANSCODED.name, "api", Channel::Queue)]).await?;
    let output = run(&pool).await;
    pool.close().await;
    output
}

// --- [SHARED_CASES]

struct Queued<'case> {
    pool: &'case PgPool,
    database: Postgres,
}

impl Store for Queued<'_> {
    fn worker(&self, config: Config) -> Worker { self.database.queue(UPLOADS.name.to_owned(), config) }

    async fn send(&self, send: Send) -> Result<String, Fault> { self.database.send(UPLOADS.name, send).await }

    async fn emit(&self, name: &str, payload: &serde_json::value::RawValue) -> Result<usize, Fault> { self.database.emit(UPLOADS.name, name, &payload).await }

    async fn dead(&self, limit: NonZero<u16>) -> Result<Vec<DeadLetter>, Fault> { postgres::dead(self.pool, UPLOADS.name, limit).await }

    async fn replay(&self, id: &str) -> Result<Replay, Fault> { postgres::replay(self.pool, id).await }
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
        let rejected = postgres::complete(&mut *attempt, &id, &delivery).await;
        assert_matches!(rejected, Err(Fault::Store { code: Code::Lapsed, .. }));
        assert_eq!(sqlstate(sqlx::query("SELECT amount FROM charge").execute(&mut *attempt).await)?.as_deref(), Some("25P02"));
        attempt.rollback().await?;
        assert!(!sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM charge)").fetch_one(&media).await?);
        let (replayed, retry) = leased(&media, "uploads", "1 min").await?;
        assert_eq!(replayed, id);
        assert_ne!(retry, delivery);
        let settle = async |amount, commit| {
            let mut attempt = media.begin().await?;
            postgres::complete(&mut *attempt, &id, &retry).await?;
            sqlx::query("INSERT INTO charge VALUES ($1)").bind(amount).execute(&mut *attempt).await?;
            match commit {
                true => attempt.commit().await?,
                false => attempt.rollback().await?,
            }
            Ok::<(), Failed>(())
        };
        settle(29_i32, false).await?;
        let pending = sqlx::query_as::<_, (String, bool, bool)>("SELECT state::text, delivery = $1::uuid, NOT EXISTS (SELECT FROM charge) FROM zirbana.job").bind(&retry).fetch_one(&media).await?;
        assert_eq!(pending, ("waiting".to_owned(), true, true));
        settle(17, true).await?;
        postgres::complete(&media, &id, &retry).await?;
        assert_matches!(postgres::complete(&media, &id, &delivery).await, Err(Fault::Store { code: Code::Lapsed, .. }));
        let finished = sqlx::query_as::<_, (i32, String, i32, i64)>("SELECT charge.amount, job.state::text, job.attempt, (SELECT count(*) FROM zirbana.settlement) FROM charge CROSS JOIN zirbana.job")
            .fetch_all(&media)
            .await?;
        assert_eq!(finished, [(17, "done".to_owned(), 2, 1)]);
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
    let statuses = stored(server, "settle", async |pool| {
        sqlx::query("SELECT count(zirbana.send('uploads', json_build_object('n', g))) FROM generate_series(1, 50) g").execute(pool).await?;
        let leases = sqlx::query_as::<_, (Uuid, Uuid)>("SELECT id, delivery FROM zirbana.lease('uploads', 5, 50, '1 min', NULL)").fetch_all(pool).await?;
        let lapsed = leases.get(17).map(|&(id, _)| id).ok_or_else(|| io::Error::other("fewer than eighteen leases"))?;
        sqlx::query("UPDATE zirbana.job SET lease_until = clock_timestamp() - interval '1 s' WHERE id = $1").bind(lapsed).execute(pool).await?;
        let (ids, deliveries) = leases.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        let nexts = vec!["done"; ids.len()];
        let settle = "SELECT zirbana.settle($1::uuid[], $2::uuid[], $3::text[], $4::interval[])::text";
        let apply = || sqlx::query_scalar::<_, String>(settle).bind(&ids).bind(&deliveries).bind(&nexts).bind(vec![None::<Duration>; ids.len()]);
        let first = apply().fetch_all(pool).await?;
        let repeated = apply().fetch_all(pool).await?;
        let completed = sqlx::query_scalar::<_, Uuid>("SELECT id FROM zirbana.job WHERE state = 'done'").fetch_all(pool).await?.into_iter().collect::<BTreeSet<_>>();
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
        let sends = Postgres::new(pool.clone());
        let queue = sends.queue(UPLOADS.name.to_owned(), Config { lease: PositiveDuration::new(Duration::from_secs(8)), ..Config::default() });
        stream::iter((0..=SIBLINGS).map(Ok))
            .try_for_each(async |index| {
                sends.send("uploads", Send::new(&serde_json::json!({ "n": index }))?).await?;
                Ok::<(), Failed>(())
            })
            .await?;
        let held = stream::iter(0..=SIBLINGS).then(|_| work(&queue)).try_collect::<Vec<_>>().await?;
        let holder = held.first().ok_or_else(|| io::Error::other("no work"))?;
        let deadlines = "SELECT id::text, delivery::text, lease_until::text FROM zirbana.job WHERE lease_until > clock_timestamp() AND id <> $1::uuid ORDER BY id";
        let before = sqlx::query_as::<_, (String, String, String)>(deadlines).bind(&holder.lease.id).fetch_all(pool).await?;
        let mut stepping = pool.begin().await?;
        sqlx::query("SELECT zirbana.step($1::uuid, $2::uuid, 'hold', NULL)").bind(&holder.lease.id).bind(&holder.lease.delivery).execute(&mut *stepping).await?;
        let polled = cancelled(time::timeout(Duration::from_secs(16), queue.poll(NONE)).await??);
        let after = sqlx::query_as::<_, (String, String, String)>(deadlines).bind(&holder.lease.id).fetch_all(pool).await?;
        stepping.rollback().await?;
        assert_eq!(polled, Some((holder.lease.id.clone(), Reason::Lost)));
        assert_eq!((before.len(), after.len()), (SIBLINGS, SIBLINGS));
        assert!(
            before.iter().zip(&after).all(|((id, delivery, initial), (renewed, held, deadline))| id == renewed && delivery == held && deadline > initial),
            "each sibling renewed its original delivery"
        );
        Ok(())
    })
    .await
}

async fn completion_whose_row_another_transaction_holds_lets_other_work_go_out(server: &Served) -> Result<(), Failed> {
    stored(server, "busy", async |pool| {
        let sends = Postgres::new(pool.clone());
        let queue = sends.queue(UPLOADS.name.to_owned(), Config::default());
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
        tokio::select! {
            result = &mut completing => panic!("completion returned while its sibling settled separately: {result:?}"),
            result = time::timeout(Duration::from_secs(5), completed(&queue, &handed, Outcome::Completed)) => result??,
        }
        let waiting = sqlx::query_scalar::<_, String>(state).bind(&held.lease.id).fetch_one(pool).await?;
        let done = sqlx::query_scalar::<_, String>(state).bind(&handed.lease.id).fetch_one(pool).await?;
        assert_eq!((waiting.as_str(), done.as_str()), ("waiting", "done"));
        stepping.rollback().await?;
        completing.await?;
        assert_eq!(sqlx::query_scalar::<_, String>(state).bind(&held.lease.id).fetch_one(pool).await?, "done");
        Ok(())
    })
    .await
}

async fn renewal_refused_by_a_held_row_waits_a_second_while_other_work_goes_out(server: &Served) -> Result<(), Failed> {
    const DEADLINE: &str = "SELECT lease_until::text FROM zirbana.job WHERE id = $1::uuid";
    let other = stored(server, "renew-busy", async |pool| {
        let sends = Postgres::new(pool.clone());
        let queue = sends.queue(UPLOADS.name.to_owned(), Config::default());
        stream::iter((1..=2).map(Ok))
            .try_for_each(async |index| {
                sends.send("uploads", Send::new(&serde_json::json!({ "n": index }))?).await?;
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

async fn a_poll_leases_only_its_slots_and_hands_them_in_visibility_order(server: &Served) -> Result<(), Failed> {
    stored(server, "lease-order", async |pool| {
        let queue = Postgres::new(pool.clone()).queue(UPLOADS.name.to_owned(), Config::default());
        sqlx::query("SELECT count(zirbana.send('uploads', json_build_object('n', g))) FROM generate_series(1, 5) g").execute(pool).await?;
        let reversed = "UPDATE zirbana.job j SET visible_at = clock_timestamp() - interval '1 min' + s.n * interval '1 s' \
             FROM (SELECT id, row_number() OVER (ORDER BY message->>'n' DESC) AS n FROM zirbana.job) s WHERE j.id = s.id";
        sqlx::query(reversed).execute(pool).await?;
        let first = match queue.poll(Poll { slots: 3 }).await? {
            Answer::Work(first) => Ok(first),
            Answer::Cancel(_) | Answer::Shutdown => Err(io::Error::other("a poll of three slots took no work")),
        }?;
        let leased = sqlx::query_scalar::<_, i64>("SELECT (message->>'n')::bigint FROM zirbana.job WHERE delivery IS NOT NULL ORDER BY (message->>'n')::bigint DESC").fetch_all(pool).await?;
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

async fn desired_work_schema_repairs_drift_without_reissuing_jobs_or_deliveries(server: &Served) -> Result<(), Failed> {
    stored(server, "schema", async |pool| {
        let mut connection = pool.acquire().await?;
        let (id, delivery) = {
            sqlx::query(r#"SELECT zirbana.send('uploads', '{"n":3}')"#).execute(pool).await?;
            leased(pool, "uploads", "1 day").await?
        };
        sqlx::query("ALTER TABLE zirbana.job DROP COLUMN dead_cause").execute(&mut *connection).await?;
        let previous = sqlx::query_scalar::<_, String>(
            "INSERT INTO zirbana.job(id, queue, message, headers, state, attempt, visible_at, enqueued_at, finished_at)
             VALUES (uuidv7(), 'uploads', '{\"n\":19}', '{\"dead\":\"attempts\",\"job\":\"invoice\"}', 'dead', 3, now(), now(), now())
             RETURNING id::text",
        )
        .fetch_one(pool)
        .await?;
        let origin = sqlx::query_scalar::<_, String>("SELECT origin::text FROM zirbana.self").fetch_one(pool).await?;
        sqlx::raw_sql(
            "DROP INDEX zirbana.job_ready; DROP TABLE zirbana.settlement; \
             ALTER TABLE zirbana.reader DROP COLUMN retry_at, DROP COLUMN retried; ALTER TABLE zirbana.job ALTER COLUMN attempt SET DEFAULT 9; \
             ALTER FUNCTION zirbana.send(text, json, text, interval, jsonb) IMMUTABLE; \
             CREATE TABLE zirbana.migrations (version bigint); INSERT INTO zirbana.migrations VALUES (5);",
        )
        .execute(&mut *connection)
        .await?;
        assert_eq!(current(&mut connection).await?, Some(false));
        install(&mut connection, []).await?;
        install(&mut connection, []).await?;
        let objects = sqlx::query_as::<_, (bool, bool, bool, String)>(
            "SELECT to_regclass('zirbana.job_ready') IS NOT NULL, to_regclass('zirbana.migrations') IS NULL,
             (SELECT provolatile = 'v' FROM pg_proc WHERE oid = 'zirbana.send(text,json,text,interval,jsonb)'::regprocedure),
             origin::text FROM zirbana.self",
        )
        .fetch_one(&mut *connection)
        .await?;
        let kept =
            sqlx::query_as::<_, (String, String, i32, String)>("SELECT id::text, delivery::text, attempt, message->>'n' FROM zirbana.job WHERE state = 'waiting'").fetch_one(&mut *connection).await?;
        let fresh = sqlx::query_scalar::<_, i32>(
            "WITH inserted AS (INSERT INTO zirbana.job(id, queue, message, visible_at, enqueued_at) VALUES (uuidv7(), 'uploads', '{}', now(), now()) RETURNING attempt) SELECT attempt FROM inserted",
        )
        .fetch_one(&mut *connection)
        .await?;
        assert_eq!((current(&mut connection).await?, objects, kept, fresh), (Some(true), (true, true, true, origin), (id.clone(), delivery.clone(), 1, "3".to_owned()), 0));
        postgres::complete(&mut *connection, &id, &delivery).await?;
        postgres::complete(&mut *connection, &id, &delivery).await?;
        let receipts = sqlx::query_as::<_, (String, String, String)>("SELECT job::text, delivery::text, next FROM zirbana.settlement").fetch_all(&mut *connection).await?;
        assert_eq!(receipts, [(id, delivery, "done".to_owned())]);
        let dead = postgres::dead(&mut *connection, UPLOADS.name, NonZero::<u16>::MIN).await?;
        let [letter] = dead.as_slice() else { return Err(io::Error::other(format!("expected one dead letter, got {dead:?}")).into()) };
        assert_eq!((&letter.id, letter.attempt.get(), letter.cause, letter.stream.is_none()), (&previous, 3, DeadCause::Attempts, true));
        assert_eq!((letter.decode::<Numbered>()?.number, &letter.headers), (19, &BTreeMap::from([("job".to_owned(), "invoice".to_owned())])));
        Ok(())
    })
    .await
}

async fn latest_code_version_rebinds_a_run_an_earlier_one_began_and_the_earlier_one_takes_it_no_more(server: &Served) -> Result<(), Failed> {
    const LEASE: &str = "SELECT id, delivery FROM zirbana.lease('uploads', 5, 1, '1 min', $1)";
    const LAPSED: &str = "UPDATE zirbana.job SET visible_at = now(), lease_until = now()";
    let taken = stored(server, "code", async |pool| {
        sqlx::query("SELECT zirbana.send('uploads', '{}')").execute(pool).await?;
        let (id, first) = sqlx::query_as::<_, (Uuid, Uuid)>(LEASE).bind("v1").fetch_one(pool).await?;
        sqlx::query("SELECT zirbana.step($1, $2, 'charge', '{\"id\":\"ch_1\"}')").bind(id).bind(first).execute(pool).await?;
        sqlx::query(LAPSED).execute(pool).await?;
        let (rebound, second) = sqlx::query_as::<_, (Uuid, Uuid)>(LEASE).bind("v2").fetch_one(pool).await?;
        let stale = sqlstate(sqlx::query("SELECT zirbana.step($1, $2, 'charge', NULL)").bind(id).bind(first).execute(pool).await)?;
        let sqlx::types::Json(replayed) = sqlx::query_scalar::<_, sqlx::types::Json<serde_json::Value>>("SELECT zirbana.step($1, $2, 'charge', NULL)").bind(id).bind(second).fetch_one(pool).await?;
        sqlx::query(LAPSED).execute(pool).await?;
        let earlier = sqlx::query_as::<_, (Uuid, Uuid)>(LEASE).bind("v1").fetch_optional(pool).await?;
        Ok((rebound == id, first != second, stale, replayed, earlier))
    })
    .await?;
    assert_eq!(taken, (true, true, Some("ZW001".to_owned()), serde_json::json!({"id":"ch_1"}), None), "v2 replays v1's journal under a new delivery and v1 cannot lease the run again");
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
    let enqueued = stored(server, "fired", async |pool| {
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
        let original = sqlx::query_scalar::<_, String>("SELECT zirbana.send('uploads', '{\"n\":1}')::text").fetch_one(&api).await?;
        transfer(&api, &media).await?;
        sqlx::query("UPDATE zirbana.outbox SET acked_at = NULL, accepted = NULL, message = '{\"n\":2}', digest = zirbana.digest(queue, id, event, key, NULL, '{\"n\":2}', headers)")
            .execute(&api)
            .await?;
        let conflicted = transfer(&api, &media).await?;
        let held = sqlx::query_as::<_, (bool, bool)>("SELECT acked_at IS NULL, parked_at IS NOT NULL FROM zirbana.outbox WHERE id = $1::uuid").bind(&original).fetch_one(&api).await?;
        let after = sqlx::query_scalar::<_, String>("SELECT zirbana.send('uploads', '{\"n\":3}')::text").fetch_one(&api).await?;
        let continued = transfer(&api, &media).await?;
        let jobs = sqlx::query_as::<_, (String, i32)>("SELECT id::text, (message->>'n')::int FROM zirbana.job ORDER BY (message->>'n')::int").fetch_all(&media).await?;
        assert_eq!(jobs, [(original, 1), (after, 3)]);
        Ok((conflicted, continued, held))
    })
    .await?;
    assert_eq!(parked, (vec![Disposition::Conflict], vec![Disposition::Job], (true, true)), "later sends move while the changed record stays parked and unacknowledged");
    Ok(())
}

#[tokio::test]
async fn a_rerun_after_its_home_is_restored_sends_the_ids_of_its_first_run() -> Result<(), Failed> {
    let (sent, resent, first, moved, jobs) = on("w6", async |server| {
        let api = server.database("api6", &[TRANSCODED], &[]).await?;
        let source = server.database("media6", &[UPLOADS], &[(TRANSCODED.name, "api", Channel::Queue)]).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"u\":1}')").execute(&source).await?;
        let (id, delivery) = leased(&source, "uploads", "1 min").await?;
        let completed = async |pool: &PgPool, holder: &str| {
            let mut transaction = pool.begin().await?;
            postgres::complete(&mut *transaction, &id, holder).await?;
            let ids = vec![
                postgres::send(&mut *transaction, "transcoded", &decoded(r#"{"payload":{"r":"720"}}"#)?).await?,
                postgres::send(&mut *transaction, "transcoded", &decoded(r#"{"payload":{"r":"1080"}}"#)?).await?,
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
        let jobs = sqlx::query_as::<_, (String, i32)>("SELECT id::text, (message->>'r')::int FROM zirbana.job ORDER BY (message->>'r')::int").fetch_all(&api).await?;
        Ok((sent, resent, first, moved, jobs))
    })
    .await?;
    assert_eq!(sent, resent, "replaying the same application transaction reuses both send identities in order");
    assert_eq!((first, moved), (vec![Disposition::Job; 2], vec![Disposition::Duplicate; 2]));
    assert_eq!(jobs, sent.into_iter().zip([720, 1080]).collect::<Vec<_>>(), "the destination retains one original job for each send");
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
    let refused = stored(server, "journal", async |pool| {
        sqlx::query("SELECT zirbana.send('uploads', '{}')").execute(pool).await?;
        let (run, first) = leased(pool, "uploads", "1 min").await?;
        sqlx::query("SELECT zirbana.step($1::uuid, $2::uuid, 'charge', '{\"id\":\"ch_1\"}')").bind(&run).bind(&first).execute(pool).await?;
        sqlx::query("UPDATE zirbana.job SET visible_at = now(), lease_until = now()").execute(pool).await?;
        let (_, replay) = leased(pool, "uploads", "1 min").await?;
        let short = sqlstate(sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(&run).bind(&replay).execute(pool).await)?;
        let unbounded = sqlstate(answered(pool, "SELECT zirbana.wait($1::uuid, $2::uuid, 'approved', NULL)::text", &run, &replay).await)?;
        let key = sqlx::query_scalar::<_, String>("SELECT zirbana.key($1::uuid, 'post')::text").bind(&run).fetch_one(pool).await?;
        let core = match postgres::journal(pool, &decoded(&format!(r#"{{"key":{{"id":"{run}","name":"post"}}}}"#))?).await? {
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
    let cancels = stored(server, "cancel", async |pool| {
        let sends = Postgres::new(pool.clone());
        let queue = sends.queue(UPLOADS.name.to_owned(), Config { timeout: PositiveDuration::new(Duration::from_secs(10)), ..Config::default() });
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
        let sends = Postgres::new(pool.clone());
        let messages = (0..GATHERED).map(|index| Send::new(&serde_json::json!({ "n": index }))).collect::<Result<Vec<_>, _>>()?;
        let receipts = futures::future::join_all(messages.into_iter().map(|message| sends.send("uploads", message))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let saved = sqlx::query_scalar::<_, String>("SELECT id::text FROM zirbana.job ORDER BY (message->>'n')::int").fetch_all(&pool).await?;
        assert_eq!(receipts, saved, "each sender receives its own committed ID");
        let transactions = count(&pool, "SELECT count(DISTINCT xmin::text) FROM zirbana.job").await?;
        let three = [r#"{"payload":{"n":"a"}}"#, r#"{"payload":{"n":"b"},"key":"k"}"#, r#"{"payload":{"n":"c"}}"#].map(decoded::<Send>);
        let [first, keyed, last] = three;
        let (first, keyed, last) = tokio::join!(sends.send("activity", first?), sends.send("activity", keyed?), sends.send("activity", last?));
        let refused = keyed.err().and_then(|failure| failure.code());
        let accepted = sqlx::query_as::<_, (String, String)>("SELECT id::text, payload->>'n' FROM zirbana.intake ORDER BY payload->>'n'").fetch_all(&pool).await?;
        assert_eq!(accepted, [(first?, "a".to_owned()), (last?, "c".to_owned())]);
        Ok((receipts.len(), transactions, refused))
    })
    .await?;
    assert_eq!((ids, transactions), (GATHERED, 1), "one process's sends made at once are gathered into one statement");
    assert_eq!(alone, Some(Code::Unfit), "a refused send fails its own sender alone");
    Ok(())
}

#[tokio::test]
async fn sends_gathered_into_one_statement_fit_work_mem_by_their_encoded_bytes() -> Result<(), Failed> {
    let transactions = on("encoded", async |server| {
        let pool = server.database("encoded", &[UPLOADS], &[]).await?;
        sqlx::query("ALTER DATABASE encoded SET work_mem = '64kB'").execute(&pool).await?;
        let sends = Postgres::new(server.pool("postgres", "encoded").await?);
        let quoted = || Send::new(&serde_json::json!({})).map(|send| send.with_header("q".to_owned(), "\"".repeat(20_000)));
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
        let owner = server.database("sending", &[admitting, Home { name: "private", ..TRANSCODED }], &[(TRANSCODED.name, "api", Channel::Queue)]).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE ROLE sender LOGIN PASSWORD '{PASSWORD}'; GRANT USAGE ON SCHEMA zirbana TO sender; GRANT EXECUTE ON FUNCTION zirbana.send, zirbana.emit TO sender"
        )))
        .execute(&owner)
        .await?;
        let sender = server.pool("sender", "sending").await?;
        let sends = Postgres::new(sender.clone());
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
        let database = Postgres::new(pool.clone());
        let holder = database.queue(UPLOADS.name.to_owned(), Config::default());
        let id = database.send(UPLOADS.name, Send::new(&serde_json::json!({}))?).await?;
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
async fn six_workers_use_the_callers_two_connections_and_both_use_tls() -> Result<(), Failed> {
    const WORKERS: usize = 6;
    const CONNECTIONS: u32 = 2;
    let (sessions, leased) = on("pool", async |server| {
        server.database("store", &[UPLOADS], &[]).await?.close().await;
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
        let pool = PgPoolOptions::new()
            .max_connections(CONNECTIONS)
            .connect_with(
                PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(server.port)
                    .username("postgres")
                    .password(PASSWORD)
                    .database("store")
                    .ssl_mode(PgSslMode::Require)
                    .application_name("worker-contract"),
            )
            .await?;
        let checked_out = (pool.acquire().await?, pool.acquire().await?);
        let sends = Postgres::new(pool.clone());
        let workers = iter::repeat_with(|| sends.queue(UPLOADS.name.to_owned(), Config::default())).take(WORKERS).collect::<Vec<_>>();
        let sessions =
            sqlx::query_as::<_, (i64, bool)>("SELECT count(*), coalesce(bool_and(s.ssl), false) FROM pg_stat_activity a JOIN pg_stat_ssl s USING (pid) WHERE a.application_name = 'worker-contract'")
                .fetch_one(&admin)
                .await?;
        drop(checked_out);
        stream::iter((0..WORKERS).map(Ok))
            .try_for_each(async |index| {
                sends.send("uploads", Send::new(&serde_json::json!({ "n": index }))?).await?;
                Ok::<(), Failed>(())
            })
            .await?;
        let polls = futures::future::join_all(workers.iter().map(work)).await;
        let leased = polls.into_iter().map(|poll| Ok::<_, Failed>(poll?.lease.id)).collect::<Result<BTreeSet<_>, _>>()?.len();
        let working = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_stat_activity WHERE datname = 'store'").fetch_one(&admin).await?;
        assert_eq!(working, i64::from(CONNECTIONS), "all worker and sender operations used the caller's two connections");
        Ok((sessions, leased))
    })
    .await?;
    assert_eq!(leased, WORKERS, "setup: each worker leased its own job at once");
    assert_eq!(sessions, (i64::from(CONNECTIONS), true));
    Ok(())
}

async fn schedule_copies_enqueue_each_slot_once_and_a_queue_homed_elsewhere_is_refused_at_its_lease(server: &Served) -> Result<(), Failed> {
    let slots = stored(server, "schedule", async |pool| {
        let database = Postgres::new(pool.clone());
        let config = Config { schedule: Some("0 3 * * *".parse()?), ..Config::default() };
        let (first, copy) = (database.queue(UPLOADS.name.to_owned(), config.clone()), database.queue(UPLOADS.name.to_owned(), config));
        let today = jiff::tz::Offset::UTC.to_datetime(jiff::Timestamp::now()).date();
        let at_three = |date: jiff::civil::Date| jiff::tz::Offset::UTC.to_timestamp(date.at(3, 0, 0, 0));
        let (this, last) = (at_three(today)?, at_three(today.yesterday()?)?);
        let due = if this <= jiff::Timestamp::now() { this } else { last };
        copy.shutdown(Stop::default());
        let again = matches!(copy.poll(NONE).await?, Answer::Shutdown);
        let payload = work(&first).await?.payload.get().to_owned();
        let held = count(pool, "SELECT count(*) FROM zirbana.job").await?;
        let refused = database.queue(TRANSCODED.name.to_owned(), Config::default()).poll(ONE).await.err().and_then(|failure| failure.code());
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

async fn streamed<T>(case: &str, run: impl AsyncFnOnce(&PgPool, (Option<String>, usize, i32, i64)) -> Result<T, Failed>) -> Result<T, Failed> {
    on(case, async |server| {
        let events = server.database("events", &[ACTIVITY], &[]).await?;
        let api = server.database("api", &[], &[(ACTIVITY.name, "events", Channel::Stream)]).await?;
        sqlx::query("UPDATE zirbana.head SET width = 10").execute(&events).await?;
        sqlx::query("SELECT count(zirbana.send('activity', json_build_object('n', g))) FROM generate_series(1, 15) g").execute(&api).await?;
        let keyed = sqlstate(sqlx::query("SELECT zirbana.send('activity', '{}', 'k')").execute(&api).await)?;
        let admitted = transfer(&api, &events).await?;
        sqlx::query("SELECT count(zirbana.send('activity', json_build_object('n', g))) FROM generate_series(16, 25) g").execute(&events).await?;
        let moved = append(&events, "activity").await?;
        let next = count(&events, "SELECT next FROM zirbana.head").await?;
        run(&events, (keyed, admitted.len(), moved, next)).await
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
    let (moved, read) = streamed("stream-read", async |events, moved| {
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
        let dead = postgres::dead(events, ACTIVITY.name, NonZero::<u16>::MIN).await?;
        let [letter] = dead.as_slice() else { return Err(io::Error::other(format!("expected one dead letter, got {dead:?}")).into()) };
        let origin = letter.stream.as_ref().map(|entry| (entry.group.clone(), entry.position));
        let replay = postgres::replay(events, &letter.id).await?;
        let orphan = postgres::dead(events, UPLOADS.name, NonZero::<u16>::MIN).await?;
        let parked = (letter.cause, letter.attempt.get(), origin, letter.decode::<Numbered>()?.number, replay, orphan.len());
        let positions = |window: &[(i64, String, i32)]| window.iter().map(|(position, _, attempt)| (*position, *attempt)).collect::<Vec<_>>();
        Ok((moved, (second, positions(&first), positions(&next), (positions(&again), kept != retried), (stale, positions(&after), parked))))
    })
    .await?;
    assert_eq!(moved, (Some("ZW003".to_owned()), 15, 25, 25), "outbox and intake reach one log, positions given once each, and a key is refused");
    assert_eq!(read.0, None, "a second claim while the first holds");
    assert_eq!((read.1, read.2), (vec![(0, 1), (1, 1), (2, 1)], vec![(3, 1), (4, 1)]), "windows in order, completing below each next window's `want`");
    assert_eq!(read.3, (vec![(3, 2)], true), "a second read of the kept entry counts its attempt, alone below the reach, under a fresh delivery");
    assert_eq!(
        read.4,
        (Some("ZW001".to_owned()), vec![(4, 2)], (DeadCause::Failed, 2, Some(("api/feed".to_owned(), 3)), 4, Replay::Unavailable, 0)),
        "the stale delivery changes nothing, the failed stream entry remains inspectable under its original group and position, and the next entry is retried"
    );
    Ok(())
}

#[tokio::test]
async fn entries_past_the_first_of_a_window_settle_under_their_own_delivery_and_a_gap_counts_its_positions() -> Result<(), Failed> {
    const RENEW: &str = "SELECT zirbana.renew('activity', 'api/feed', $1::uuid, '1 min', $2, $3::uuid)::text";
    let read = streamed("stream-window", async |events, _| {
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
        let parked =
            sqlx::query_scalar::<_, String>("SELECT zirbana.park('activity', 'api/feed', $1::uuid, NULL, NULL, 1, $2::uuid, 'failed')::text").bind(&token).bind(delivery(1)?).fetch_one(events).await?;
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
    assert_eq!(read.0, ("lost".to_owned(), "applied".to_owned(), "applied".to_owned()), "no entry completes before it was handed, and the second entry of a window parks once the first completed");
    assert_eq!(read.1, (vec![(2, 2)], true, "applied".to_owned()), "a retry of the third entry counts a second attempt under a fresh delivery, which completes it");
    assert_eq!(read.2, (vec![(6, 1)], 3), "positions 3 to 5 gone past retention are skipped and counted where earlier entries stay");
    Ok(())
}

#[tokio::test]
async fn stream_past_its_allocation_drops_its_oldest_partitions_and_a_read_reports_the_gap() -> Result<(), Failed> {
    let trimmed = streamed("stream-trim", async |events, _| {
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
    let read = streamed("stream-detach", async |events, _| {
        let token = sqlx::query_scalar::<_, String>("SELECT zirbana.claim('activity', 'api/feed', true, '1 min')::text").fetch_one(events).await?;
        let mut reading = events.begin().await?;
        let first = hand(&mut *reading, &token, None, None, 10).await?;
        let last = first.last().map(|(_, delivery, _)| delivery.clone()).ok_or_else(|| io::Error::other("an empty window"))?;
        sqlx::query("UPDATE zirbana.queue SET retention = '0 s' WHERE name = 'activity'").execute(events).await?;
        let trimmed = trim(events);
        let reading_on = async {
            await_lock(events, "%detach partition%", true).await?;
            let beside = sqlx::query_scalar::<_, i64>("SELECT position FROM zirbana.log ORDER BY position").fetch_all(events).await?;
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
    let (reads, visible, trimmed) = read;
    assert_eq!(reads, (0..20).collect::<Vec<_>>(), "the reader's windows go on in order across the detach");
    assert_eq!(visible, (10..25).collect::<Vec<_>>(), "new snapshots exclude only the partition whose detach is already committed");
    assert_eq!(trimmed, (0, (20..25).collect()), "the two whole partitions past retention go, every entry of them read");
    Ok(())
}

#[tokio::test]
async fn stream_worker_hands_its_group_the_log_in_order_one_entry_at_a_time() -> Result<(), Failed> {
    let handed = streamed("stream-worker", async |events, _| {
        let reader = Postgres::new(events.clone()).stream(ACTIVITY.name.to_owned(), "api/feed".to_owned(), InitialPosition::Start, Config::default());
        let payloads = stream::iter(1..=3)
            .then(async |position| {
                let entry = work(&reader).await?;
                let number = entry.decode::<Numbered>()?.number;
                completed(&reader, &entry, Outcome::Completed).await?;
                let committed = count(events, "SELECT position FROM zirbana.reader").await?;
                assert_eq!((entry.position, committed), (Some(position - 1), position), "completion acknowledges the delivered position and commits the next cursor");
                Ok::<_, Failed>(number)
            })
            .try_collect::<Vec<_>>()
            .await?;
        reader.shutdown(Stop::default());
        let ended = reader.poll(NONE).await?;
        let kept = sqlx::query_as::<_, (i64, bool)>("SELECT position, token IS NULL FROM zirbana.reader").fetch_one(events).await?;
        let database = Postgres::new(events.clone());
        let resumed = database.stream(ACTIVITY.name.to_owned(), "api/feed".to_owned(), InitialPosition::At(8), Config::default());
        let audit = database.stream(ACTIVITY.name.to_owned(), "audit/feed".to_owned(), InitialPosition::At(8), Config { stream_commit: StreamCommit::Windowed, ..Config::default() });
        let next = work(&resumed).await?;
        let Answer::Work(selected) = audit.poll(Poll { slots: 2 }).await? else {
            return Err(io::Error::other("the explicitly positioned group received no entry").into());
        };
        assert_eq!((next.position, next.decode::<Numbered>()?.number), (Some(3), 4));
        assert_eq!((selected.position, selected.decode::<Numbered>()?.number), (Some(8), 9));
        tokio::try_join!(completed(&resumed, &next, Outcome::Completed), completed(&audit, &selected, Outcome::Completed))?;
        let cursors = "SELECT \"group\", position, token IS NULL FROM zirbana.reader ORDER BY \"group\"";
        assert_eq!(
            sqlx::query_as::<_, (String, i64, bool)>(cursors).fetch_all(events).await?,
            [("api/feed".to_owned(), 4, false), ("audit/feed".to_owned(), 8, false)],
            "immediate completion advances its group while the partial window remains pending"
        );
        resumed.shutdown(Stop::default());
        audit.shutdown(Stop::default());
        let (resumed, audit) = tokio::try_join!(resumed.poll(NONE), audit.poll(NONE))?;
        assert_matches!((resumed, audit), (Answer::Shutdown, Answer::Shutdown));
        assert_eq!(
            sqlx::query_as::<_, (String, i64, bool)>(cursors).fetch_all(events).await?,
            [("api/feed".to_owned(), 4, true), ("audit/feed".to_owned(), 9, true)],
            "shutdown flushes the completed prefix of the window and releases both group leases"
        );
        Ok((payloads, matches!(ended, Answer::Shutdown), kept))
    })
    .await?;
    assert_eq!(handed, (vec![1, 2, 3], true, (3, true)), "the group's first three entries in log order, kept and released by its shutdown");
    Ok(())
}

#[tokio::test]
async fn stream_worker_losing_its_lease_resumes_at_the_group_s_committed_position() -> Result<(), Failed> {
    streamed("stream-takeover", async |events, _| {
        time::timeout(Duration::from_secs(15), async {
            let reader = Postgres::new(events.clone()).stream(ACTIVITY.name.to_owned(), "api/feed".to_owned(), InitialPosition::Start, Config::default());
            let first = work(&reader).await?;
            let cursor = sqlx::query_as::<_, (i64, Option<i64>)>("SELECT position, reach FROM zirbana.reader WHERE stream = 'activity' AND \"group\" = 'api/feed'").fetch_one(events).await?;
            assert_eq!((first.decode::<Numbered>()?.number, first.position, cursor), (1, Some(0), (0, Some(0))), "the handler holds exactly the first entry");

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
            assert_eq!((third.decode::<Numbered>()?.number, third.position, third.lease.attempt.get()), (3, Some(2), 1), "the worker rejoins at the group's committed position");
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

    use futures::FutureExt;

    on("contracts", async |server| {
        let shared = Case::ALL.iter().map(|&case| {
            let trial = stored(server, case.name(), async move |pool| Ok(case.run(&Queued { pool, database: Postgres::new(pool.clone()) }).await?));
            (case.name(), trial.boxed_local())
        });
        let native = [
            (
                stringify!(one_lapsed_delivery_among_fifty_settles_alone_as_lost_and_its_siblings_apply),
                one_lapsed_delivery_among_fifty_settles_alone_as_lost_and_its_siblings_apply(server).boxed_local(),
            ),
            (stringify!(handler_holding_its_row_past_a_whole_lease_stalls_no_sibling_renewal), handler_holding_its_row_past_a_whole_lease_stalls_no_sibling_renewal(server).boxed_local()),
            (stringify!(completion_whose_row_another_transaction_holds_lets_other_work_go_out), completion_whose_row_another_transaction_holds_lets_other_work_go_out(server).boxed_local()),
            (stringify!(renewal_refused_by_a_held_row_waits_a_second_while_other_work_goes_out), renewal_refused_by_a_held_row_waits_a_second_while_other_work_goes_out(server).boxed_local()),
            (stringify!(a_poll_leases_only_its_slots_and_hands_them_in_visibility_order), a_poll_leases_only_its_slots_and_hands_them_in_visibility_order(server).boxed_local()),
            (stringify!(desired_work_schema_repairs_drift_without_reissuing_jobs_or_deliveries), desired_work_schema_repairs_drift_without_reissuing_jobs_or_deliveries(server).boxed_local()),
            (
                stringify!(latest_code_version_rebinds_a_run_an_earlier_one_began_and_the_earlier_one_takes_it_no_more),
                latest_code_version_rebinds_a_run_an_earlier_one_began_and_the_earlier_one_takes_it_no_more(server).boxed_local(),
            ),
            (stringify!(schedule_enqueues_an_occurrence_only_past_the_last_one_its_queue_fired), schedule_enqueues_an_occurrence_only_past_the_last_one_its_queue_fired(server).boxed_local()),
            (
                stringify!(a_completion_short_of_its_journal_and_a_wait_with_no_timeout_are_refused_and_a_key_is_derived),
                a_completion_short_of_its_journal_and_a_wait_with_no_timeout_are_refused_and_a_key_is_derived(server).boxed_local(),
            ),
            (
                stringify!(store_cancels_at_a_timeout_and_a_shutdown_releases_what_runs_at_its_grace_end),
                store_cancels_at_a_timeout_and_a_shutdown_releases_what_runs_at_its_grace_end(server).boxed_local(),
            ),
            (
                stringify!(schedule_copies_enqueue_each_slot_once_and_a_queue_homed_elsewhere_is_refused_at_its_lease),
                schedule_copies_enqueue_each_slot_once_and_a_queue_homed_elsewhere_is_refused_at_its_lease(server).boxed_local(),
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
