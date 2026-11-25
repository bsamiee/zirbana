//! Phase [W2] of `docs/research/work-model.md` section 09, slices [01] to [06]: the worker's work schema in databases of one PostgreSQL server on
//! the member's pinned image, its transfer between a source's outbox and a home (cases W1 to W4), its fenced leases and repeated identities (W5,
//! W6), its steps, sleeps, waits, and events (W7, W8), the `postgres` store's send, poll, complete, and schedule over it, and a stream's log
//! with its group, partitions, and retention (decisions 560 to 565, 571, 572, and 574), one process's sends gathered into one statement, a
//! running lease renewed on the real clock, and the task each opened worker runs over one pool per URL, over TLS where its `sslmode` asks
//! (decisions 97, 306, and 639).
//!
//! Each case runs the server `zirbana-trial-front-w2-postgres-<case>` from the image the planner pins, on the daemon of the `docker` program's
//! current context, publishes its port on `127.0.0.1`, and removes the container with its volume before it starts and before it asserts.
//! A restore is a template copy made at its point and renamed back, as section 05.2 made it.

use core::iter;
use core::num::{NonZero, ParseIntError};
use core::str::Utf8Error;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use bollard::Docker;
use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use bollard::query_parameters::{CreateContainerOptions, RemoveContainerOptions};
use futures::{StreamExt as _, stream};
use nonempty_collections::{IntoNonEmptyIterator as _, NonEmptyIterator as _};
use secrecy::{ExposeSecret as _, SecretString};
use serde::de::DeserializeOwned;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_catalog::{Category, Member, machine};
use zirbana_drivers::docker::{DriverError, changed, daemon, reached};
use zirbana_planner::docker::{Change, PartError, image};
use zirbana_types::{Generated, Name, Refusal};
use zirbana_worker::{
    Cron, Disposition, Home, Message, Open, Outcome, Poll, Postgres, PostgresError, Reason, Sender, Timestamp, Worker, WorkerError, install, log, reopen, retire, sweep, transfer, trim,
};

/// What a case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Failed {
    #[error(transparent)]
    Store(#[from] PostgresError),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Part(#[from] PartError),
    #[error(transparent)]
    Refusal(#[from] Refusal),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Worker(#[from] WorkerError),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Port(#[from] ParseIntError),
    #[error(transparent)]
    Text(#[from] Utf8Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The superuser's password of every case's server.
const PASSWORD: &str = "zirbana-trial";

/// Rows one transfer moves at most.
const BOUND: NonZero<u32> = NonZero::new(500).unwrap();

/// The server of one case and its published port.
struct Served {
    docker: Docker,
    name: String,
    port: u16,
}

impl Served {
    /// A pool of at most four sessions of the role `user` on `database` (decision 306).
    async fn pool(&self, user: &str, database: &str) -> Result<PgPool, sqlx::Error> {
        let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(self.port).username(user).password(PASSWORD).database(database).ssl_mode(PgSslMode::Disable);
        PgPoolOptions::new().max_connections(4).connect_with(options).await
    }

    /// The URL of `database` as the superuser, with the query `query`, as a binding sends it in a worker's link.
    fn url(&self, database: &str, query: &str) -> String { format!("postgres://postgres:{PASSWORD}@127.0.0.1:{}/{database}?{query}", self.port) }

    /// A fresh database `database` holding the work schema with `homes` homed there and each of `senders` an outbox row, sent to the app named
    /// beside it.
    async fn database(&self, database: &str, homes: &[Home<'_>], senders: &[(&str, &str)]) -> Result<PgPool, PostgresError> {
        let admin = self.pool("postgres", "postgres").await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}"))).execute(&admin).await?;
        admin.close().await;
        let pool = self.pool("postgres", database).await?;
        install(&pool, homes.iter().copied()).await?;
        for (queue, receiver) in senders {
            sqlx::query("INSERT INTO zirbana.queue (name, home, receiver) VALUES ($1, false, $2)").bind(queue).bind(receiver).execute(&pool).await?;
        }
        Ok(pool)
    }

    /// A template copy of `database` at this point, named `<database>_point`, its pool closed for the copy and opened again.
    async fn point(&self, pool: PgPool, database: &str) -> Result<PgPool, sqlx::Error> {
        pool.close().await;
        let admin = self.pool("postgres", "postgres").await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}_point TEMPLATE {database}"))).execute(&admin).await?;
        admin.close().await;
        self.pool("postgres", database).await
    }

    /// `database` restored to its point: dropped, and its copy renamed back.
    async fn restore(&self, pool: PgPool, database: &str) -> Result<PgPool, sqlx::Error> {
        pool.close().await;
        let admin = self.pool("postgres", "postgres").await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE {database} WITH (FORCE)"))).execute(&admin).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("ALTER DATABASE {database}_point RENAME TO {database}"))).execute(&admin).await?;
        admin.close().await;
        self.pool("postgres", database).await
    }

    /// Removes the container with its volume, nothing where Docker holds none.
    async fn removed(&self) -> Result<(), bollard::errors::Error> {
        match self.docker.remove_container(&self.name, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await {
            Ok(()) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// Starts the member's image as `zirbana-trial-front-w2-postgres-<case>` under the catalog's command and variable, its port published on
/// `127.0.0.1`, runs `run` over it once a session opens, and removes it whatever `run` returned.
async fn on<T>(case: &str, run: impl AsyncFnOnce(&Served) -> Result<T, Failed>) -> Result<T, Failed> {
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    let host = str::from_utf8(&output.stdout)?.trim_end().to_owned();
    let docker = reached(Path::new(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))?;
    let wanted = image(Member::Postgres, &daemon(&docker).await?)?;
    let name = format!("zirbana-trial-front-w2-postgres-{case}");
    let unstarted = Served { docker, name, port: 0 };
    unstarted.removed().await?;
    Box::pin(changed(&unstarted.docker, Change::Pull(wanted.clone()))).await.map_err(|failures| io::Error::other(failures.into_nonempty_iter().reduce(|_, last| last)))?;
    let secrets = BTreeMap::from([(Generated::Password, SecretString::from(PASSWORD))]);
    let formed = machine(Category::RelationalDatabase, Member::Postgres, &unstarted.name.parse::<Name>()?, &secrets).ok_or_else(|| io::Error::other("no machine form of PostgreSQL"))?;
    let published = iter::once(("5432/tcp".to_owned(), Some(vec![PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(String::new()) }]))).collect();
    let body = ContainerCreateBody {
        image: Some(wanted.name.clone()),
        cmd: Some(formed.server.command.iter().cloned().collect()),
        env: Some(formed.server.env.iter().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
        host_config: Some(HostConfig { port_bindings: Some(published), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    unstarted.docker.create_container(Some(CreateContainerOptions { name: Some(unstarted.name.clone()), ..CreateContainerOptions::default() }), body).await?;
    unstarted.docker.start_container(&unstarted.name, None).await?;
    let inspected = unstarted.docker.inspect_container(&unstarted.name, None).await?;
    let port = inspected
        .network_settings
        .and_then(|settings| settings.ports)
        .and_then(|ports| ports.get("5432/tcp").cloned().flatten())
        .and_then(|bindings| bindings.into_iter().find_map(|binding| binding.host_port))
        .ok_or_else(|| io::Error::other("Docker published no port of 5432"))?
        .parse()?;
    let server = Served { port, ..unstarted };
    let deadline = Instant::now() + Duration::from_mins(1);
    loop {
        let answered = match server.pool("postgres", "postgres").await {
            Ok(pool) => sqlx::query("SELECT 1").execute(&pool).await.map(|_| pool),
            Err(failure) => Err(failure),
        };
        match answered {
            Ok(pool) => break pool.close().await,
            // Refused while its port opens, and answered `57P03` while it starts
            Err(sqlx::Error::Io(_) | sqlx::Error::Database(_)) if Instant::now() < deadline => time::sleep(Duration::from_millis(250)).await,
            Err(failure) => return Err(failure.into()),
        }
    }
    let outcome = run(&server).await;
    server.removed().await?;
    outcome
}

/// The SQLSTATE of a refusal, none where the call succeeded.
fn code<T>(outcome: Result<T, sqlx::Error>) -> Result<Option<String>, sqlx::Error> {
    match outcome {
        Ok(_) => Ok(None),
        Err(sqlx::Error::Database(answer)) => Ok(answer.code().map(Cow::into_owned)),
        Err(other) => Err(other),
    }
}

/// A count `statement` answers.
async fn count(pool: &PgPool, statement: &'static str) -> Result<i64, sqlx::Error> { sqlx::query_scalar::<_, i64>(statement).fetch_one(pool).await }

/// The id and delivery of a lease of `queue` under `lease`, as text.
async fn leased(pool: &PgPool, queue: &str, lease: &str) -> Result<(String, String), sqlx::Error> {
    sqlx::query_as::<_, (String, String)>("SELECT id, delivery FROM zirbana.lease($1, 5, $2::interval)").bind(queue).bind(lease).fetch_one(pool).await
}

/// A crash between a home's commit and the source's acknowledgment: the source's rows taken and admitted, and no acknowledgment.
async fn crashed(source: &PgPool, home: &PgPool) -> Result<(), sqlx::Error> {
    let homed = sqlx::query_scalar::<_, String>("SELECT zirbana.homed()::text").fetch_one(home).await?;
    let taken = sqlx::query_scalar::<_, String>("SELECT zirbana.take($1::json, 500)::text").bind(homed).fetch_one(source).await?;
    sqlx::query("SELECT zirbana.admit($1::json)").bind(taken).execute(home).await?;
    Ok(())
}

const UPLOADS: Home<'static> = Home { name: "uploads", stream: false, retention: Duration::from_hours(168) };
const TRANSCODED: Home<'static> = Home { name: "transcoded", stream: false, retention: Duration::from_hours(168) };

/// The databases `api<n>`, home of `transcoded` and a sender of `uploads`, and `media<n>`, the reverse, as section 05.2 holds them.
async fn pair(server: &Served, case: u8) -> Result<(PgPool, PgPool), PostgresError> {
    let api = server.database(&format!("api{case}"), &[TRANSCODED], &[("uploads", "media")]).await?;
    Ok((api, server.database(&format!("media{case}"), &[UPLOADS], &[("transcoded", "api")]).await?))
}

#[tokio::test]
async fn w1_a_crash_after_the_home_commits_leaves_one_job_per_row() -> Result<(), Failed> {
    let (again, jobs, receipts, unacknowledged) = on("w1", async |server| {
        let (api, media) = pair(server, 1).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":1}'), zirbana.send('uploads', '{\"n\":2}')").execute(&api).await?;
        crashed(&api, &media).await?;
        let again = transfer(&api, &media, BOUND).await?;
        let receipts = sqlx::query_scalar::<_, String>("SELECT string_agg(disposition, ',') FROM zirbana.received").fetch_one(&media).await?;
        Ok((again, count(&media, "SELECT count(*) FROM zirbana.job").await?, receipts, count(&api, "SELECT count(*) FROM zirbana.outbox WHERE acked_at IS NULL").await?))
    })
    .await?;
    assert_eq!((again, jobs, receipts, unacknowledged), (vec![Disposition::Duplicate; 2], 2, "job,job".to_owned(), 0), "W1: the retry answers duplicate (decision 562)");
    Ok(())
}

/// Every row of `source` homed at `home` moved by one mover, a transfer of `BOUND` rows at a time until one moves none.
#[cfg_attr(dylint_lib = "rasm_lints", expect(single_reader, reason = "Case W2 runs two of it at once, and a closure there nests past clippy's depth"))]
async fn drained(source: &PgPool, home: &PgPool) -> Result<(), PostgresError> {
    while !transfer(source, home, BOUND).await?.is_empty() {}
    Ok(())
}

#[tokio::test]
async fn w2_two_movers_draining_one_source_at_once_move_each_row_once() -> Result<(), Failed> {
    let moved = on("w2", async |server| {
        let (api, media) = pair(server, 2).await?;
        sqlx::query("SELECT count(zirbana.send('uploads', json_build_object('n', g))) FROM generate_series(1, 50000) g").execute(&api).await?;
        let (first, second) = tokio::join!(drained(&api, &media), drained(&api, &media));
        first?;
        second?;
        Ok((
            count(&media, "SELECT count(DISTINCT id) FROM zirbana.job").await?,
            count(&media, "SELECT count(*) FROM zirbana.received").await?,
            count(&api, "SELECT count(*) FROM zirbana.outbox WHERE acked_at IS NULL").await?,
        ))
    })
    .await?;
    assert_eq!(moved, (50_000, 50_000, 0), "W2: two movers moved every row once, with no lock held (decision 562)");
    Ok(())
}

#[tokio::test]
async fn w3_a_receipt_outlives_an_acknowledgment_that_never_committed() -> Result<(), Failed> {
    let retired = on("w3", async |server| {
        let (api, media) = pair(server, 3).await?;
        sqlx::query("UPDATE zirbana.self SET restore_window = '2 s'").execute(&api).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":1}')").execute(&api).await?;
        crashed(&api, &media).await?;
        time::sleep(Duration::from_secs(3)).await;
        let unacknowledged = retire(&api, &media).await?;
        let retried = transfer(&api, &media, BOUND).await?;
        let jobs = count(&media, "SELECT count(*) FROM zirbana.job").await?;
        time::sleep(Duration::from_secs(3)).await;
        Ok((unacknowledged, retried, jobs, retire(&api, &media).await?))
    })
    .await?;
    assert_eq!(retired, (0, vec![Disposition::Duplicate], 1, 1), "W3: no receipt goes while its row is unacknowledged, and it goes once acknowledged past the window (decision 562)");
    Ok(())
}

#[tokio::test]
async fn w4_a_restored_home_reopens_what_it_lost_and_nothing_retired() -> Result<(), Failed> {
    let reopened = on("w4", async |server| {
        let (api, kept) = pair(server, 4).await?;
        sqlx::query("UPDATE zirbana.self SET restore_window = '1 s'").execute(&api).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":\"A\"}')").execute(&api).await?;
        transfer(&api, &kept, BOUND).await?;
        time::sleep(Duration::from_millis(1500)).await;
        let retired = retire(&api, &kept).await?;
        // A finished and left by retention
        sqlx::query("DELETE FROM zirbana.job").execute(&kept).await?;
        let pointed = server.point(kept, "media4").await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":\"B\"}')").execute(&api).await?;
        transfer(&api, &pointed, BOUND).await?;
        let media = server.restore(pointed, "media4").await?;
        let reopened = reopen(&api, &media).await?;
        let moved = transfer(&api, &media, BOUND).await?;
        let jobs = sqlx::query_scalar::<_, String>("SELECT string_agg(message->>'n', ',' ORDER BY message->>'n') FROM zirbana.job").fetch_one(&media).await?;
        Ok((retired, reopened, moved, jobs))
    })
    .await?;
    assert_eq!(reopened, (1, 1, vec![Disposition::Job], "B".to_owned()), "W4: the restored home's high-water reopens B alone (decision 562)");
    Ok(())
}

#[tokio::test]
async fn w5_a_lapsed_lease_no_other_delivery_took_completes_nothing() -> Result<(), Failed> {
    let lapsed = on("w5", async |server| {
        let media = server.database("media5", &[UPLOADS], &[]).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{}')").execute(&media).await?;
        let (id, delivery) = leased(&media, "uploads", "1 s").await?;
        time::sleep(Duration::from_millis(1500)).await;
        Ok(code(sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(&id).bind(&delivery).execute(&media).await)?)
    })
    .await?;
    assert_eq!(lapsed, Some("ZW001".to_owned()), "W5: a delivery whose lease lapsed completes nothing (decision 563)");
    Ok(())
}

#[tokio::test]
async fn w6_a_rerun_after_its_home_is_restored_sends_the_ids_of_its_first_run() -> Result<(), Failed> {
    let (sent, resent, first, moved, jobs, derived) = on("w6", async |server| {
        let api = server.database("api6", &[TRANSCODED], &[]).await?;
        let source = server.database("media6", &[UPLOADS], &[("transcoded", "api")]).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"u\":1}')").execute(&source).await?;
        let (id, delivery) = leased(&source, "uploads", "1 min").await?;
        // A completion that sends two renditions in its transaction, returning their ids
        let completed = async |pool: &PgPool, holder: &str| {
            let mut transaction = pool.begin().await?;
            sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(&id).bind(holder).execute(&mut *transaction).await?;
            let ids = sqlx::query_scalar::<_, String>("SELECT zirbana.send('transcoded', json_build_object('r', r))::text FROM unnest(array['720', '1080']) WITH ORDINALITY AS t (r, n) ORDER BY n")
                .fetch_all(&mut *transaction)
                .await?;
            transaction.commit().await?;
            Ok::<_, sqlx::Error>(ids)
        };
        let pointed = server.point(source, "media6").await?;
        let sent = completed(&pointed, &delivery).await?;
        let first = transfer(&pointed, &api, BOUND).await?;
        let media = server.restore(pointed, "media6").await?;
        sqlx::query("UPDATE zirbana.job SET visible_at = now(), lease_until = now()").execute(&media).await?;
        let (_, again) = leased(&media, "uploads", "1 min").await?;
        let resent = completed(&media, &again).await?;
        let moved = transfer(&media, &api, BOUND).await?;
        // The n-th send after `complete` is md5(<job>/<step>/<n>) as a uuid, the step empty (decision 561), by the server's own `md5`
        let derived = sqlx::query_scalar::<_, String>("SELECT md5($1 || '//' || n)::uuid::text FROM generate_series(1, 2) n ORDER BY n").bind(&id).fetch_all(&api).await?;
        Ok((sent, resent, first, moved, count(&api, "SELECT count(*) FROM zirbana.job").await?, derived))
    })
    .await?;
    assert_eq!((&sent, &resent), (&derived, &derived), "W6: the first run and its rerun send the ids decision 561 derives");
    assert_eq!((first, moved, jobs), (vec![Disposition::Job; 2], vec![Disposition::Duplicate; 2], 2), "W6: the home answers the rerun's sends duplicate and holds two jobs");
    Ok(())
}

/// What one of the step functions answers for job `job` under `delivery`, as text.
async fn answered(pool: &PgPool, call: &'static str, job: &str, delivery: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<String>>(call).bind(job).bind(delivery).fetch_one(pool).await
}

#[tokio::test]
async fn w7_a_wait_and_an_emission_of_one_name_meet_under_one_lock_and_an_early_event_is_kept() -> Result<(), Failed> {
    const FIRST: &str = "SELECT zirbana.wait($1::uuid, $2::uuid, 'approved:1', '1 hour')::text";
    let waited = on("w7", async |server| {
        let media = server.database("media7", &[UPLOADS], &[]).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{}')").execute(&media).await?;
        let (id, delivery) = leased(&media, "uploads", "1 min").await?;
        let mut waiting = media.begin().await?;
        let suspended = sqlx::query_scalar::<_, Option<String>>(FIRST).bind(&id).bind(&delivery).fetch_one(&mut *waiting).await?;
        let mut emission = Box::pin(sqlx::query_scalar::<_, i32>("SELECT zirbana.emit('uploads', 'approved:1', '{\"by\":\"ana\"}')").fetch_one(&media));
        // The emission still waits 700 ms on, its answer read once the wait commits, or as it came where it did not wait
        let unheld = time::timeout(Duration::from_millis(700), &mut emission).await.ok();
        let held = unheld.is_none();
        waiting.commit().await?;
        let woken = match unheld {
            Some(answered) => answered?,
            None => emission.await?,
        };
        let visible = count(&media, "SELECT count(*) FROM zirbana.job WHERE visible_at <= clock_timestamp() AND delivery IS NULL").await?;
        let (_, again) = leased(&media, "uploads", "1 min").await?;
        let replayed = answered(&media, FIRST, &id, &again).await?;
        let attempt = count(&media, "SELECT attempt::bigint FROM zirbana.job").await?;
        sqlx::query("SELECT zirbana.emit('uploads', 'approved:2', '{\"by\":\"bo\"}')").execute(&media).await?;
        let early = answered(&media, "SELECT zirbana.wait($1::uuid, $2::uuid, 'approved:2', '1 hour')::text", &id, &again).await?;
        Ok((suspended, held, woken, visible, replayed, attempt, early))
    })
    .await?;
    let event = |by: &str| Some(format!(r#"{{"event": {{"by": "{by}"}}}}"#));
    assert_eq!(waited, (None, true, 1, 1, event("ana"), 1, event("bo")), "W7: the emission waits on the wait's lock and wakes its run, and the early event is kept (decision 565)");
    Ok(())
}

#[tokio::test]
async fn w8_a_replayed_sleep_keeps_its_first_deadline() -> Result<(), Failed> {
    const SLEEP: &str = "SELECT zirbana.sleep($1::uuid, $2::uuid, '3 s')::text";
    let slept = on("w8", async |server| {
        let jobs = server.database("media8", &[UPLOADS], &[]).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{}')").execute(&jobs).await?;
        let (job, first) = leased(&jobs, "uploads", "1 min").await?;
        let deadline = async || sqlx::query_scalar::<_, String>("SELECT outcome->>'until' FROM zirbana.op").fetch_one(&jobs).await;
        let asleep = answered(&jobs, SLEEP, &job, &first).await?;
        let until = deadline().await?;
        time::sleep(Duration::from_secs(1)).await;
        sqlx::query("UPDATE zirbana.job SET visible_at = now()").execute(&jobs).await?;
        let (_, early) = leased(&jobs, "uploads", "1 min").await?;
        let at_one = answered(&jobs, SLEEP, &job, &early).await?;
        let kept = deadline().await? == until;
        time::sleep(Duration::from_millis(2500)).await;
        let (_, late) = leased(&jobs, "uploads", "1 min").await?;
        let past = answered(&jobs, SLEEP, &job, &late).await?;
        Ok((asleep, at_one, kept, past, count(&jobs, "SELECT attempt::bigint FROM zirbana.job").await?))
    })
    .await?;
    let (no, yes) = (Some("false".to_owned()), Some("true".to_owned()));
    assert_eq!(slept, (no.clone(), no, true, yes, 1), "W8: replayed at 1 s it keeps its deadline, past it it returns, and its suspensions gave back their attempts (decision 565)");
    Ok(())
}

#[tokio::test]
async fn a_step_returns_its_first_result_to_its_replay_and_a_renamed_step_diverges() -> Result<(), Failed> {
    let stepped = on("steps", async |server| {
        let steps = server.database("media9", &[UPLOADS], &[]).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{}')").execute(&steps).await?;
        let (run, first) = leased(&steps, "uploads", "1 min").await?;
        let unrecorded = answered(&steps, "SELECT zirbana.step($1::uuid, $2::uuid, 'charge', NULL)::text", &run, &first).await?;
        let recorded = answered(&steps, "SELECT zirbana.step($1::uuid, $2::uuid, 'charge', '{\"id\":\"ch_1\"}')::text", &run, &first).await?;
        sqlx::query("UPDATE zirbana.job SET visible_at = now(), lease_until = now()").execute(&steps).await?;
        let (_, replay) = leased(&steps, "uploads", "1 min").await?;
        let renamed = code(answered(&steps, "SELECT zirbana.step($1::uuid, $2::uuid, 'refund', NULL)::text", &run, &replay).await)?;
        let same = answered(&steps, "SELECT zirbana.step($1::uuid, $2::uuid, 'charge', '{\"id\":\"ch_2\"}')::text", &run, &replay).await?;
        let unbounded = code(answered(&steps, "SELECT zirbana.wait($1::uuid, $2::uuid, 'approved', NULL)::text", &run, &replay).await)?;
        let key = sqlx::query_scalar::<_, bool>("SELECT zirbana.key($1::uuid, 'post') = md5($1 || '/key:post')::uuid").bind(&run).fetch_one(&steps).await?;
        // The worker's own replay meets the renamed step, and its binding answers `diverged`, which the core ends in the dead place
        sqlx::query("UPDATE zirbana.job SET visible_at = now(), lease_until = now(), attempt = 0").execute(&steps).await?;
        let mut queue = Postgres::new(steps.clone(), opened("uploads")?)?;
        let (id, delivery, _, _) = work(queue.poll(Timestamp::now(), true).await?)?;
        let diverged = code(answered(&steps, "SELECT zirbana.step($1::uuid, $2::uuid, 'refund', NULL)::text", &id, &delivery).await)?;
        queue.complete(&id, &delivery, Outcome::Diverged).await?;
        let dead = sqlx::query_scalar::<_, String>("SELECT state || ' ' || (headers->>'dead') FROM zirbana.job").fetch_one(&steps).await?;
        Ok(((unrecorded, recorded, renamed, same, unbounded, key), (diverged, dead)))
    })
    .await?;
    let charged = Some(r#"{"id": "ch_1"}"#.to_owned());
    let refused = |code: &str| Some(code.to_owned());
    assert_eq!(
        stepped.0,
        (None, charged.clone(), refused("ZW004"), charged, refused("22004"), true),
        "decision 565: a step's first result is kept, a renamed step and a wait with no timeout are refused, and a key is derived"
    );
    assert_eq!(stepped.1, (refused("ZW004"), "dead diverged".to_owned()), "decision 565: a replay meeting a renamed step fails its run as `diverged`");
    Ok(())
}

/// `text` decoded as `T`, a refusal naming the path of the field it refuses.
fn decoded<T>(text: &str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: DeserializeOwned {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}

/// The opening message of a worker on queue `queue` of the store's database, with a timeout of 10 s and two attempts.
fn opened(queue: &str) -> Result<Open, serde_path_to_error::Error<serde_json::Error>> {
    decoded(&format!(r#"{{"source":{{"store":"postgres","url":"postgres://127.0.0.1/store","name":"{queue}"}},"timeout":"10s","retry":{{"attempts":2}}}}"#))
}

/// The id, delivery, attempt, and payload of a poll's work.
fn work(poll: Option<Poll>) -> Result<(String, String, u32, String), io::Error> {
    match poll {
        Some(Poll::Work(envelope)) => Ok((envelope.id, envelope.delivery, envelope.attempt.get(), envelope.payload.get().to_owned())),
        other @ (Some(Poll::Cancel { id: _, reason: _ } | Poll::Shutdown) | None) => Err(io::Error::other(format!("no work, but {other:?}"))),
    }
}

/// The id a cancel names and its reason, none for any other poll.
fn cancelled(poll: Option<Poll>) -> Option<(String, Reason)> {
    match poll {
        Some(Poll::Cancel { id, reason }) => Some((id, reason)),
        Some(Poll::Work(_) | Poll::Shutdown) | None => None,
    }
}

/// The store's database `store`, home of `uploads`, a sender of `transcoded`, at a new server named for `case`.
async fn stored<T>(case: &str, run: impl AsyncFnOnce(&PgPool) -> Result<T, Failed>) -> Result<T, Failed> {
    on(case, async |server| {
        let pool = server.database("store", &[UPLOADS], &[("transcoded", "api")]).await?;
        run(&pool).await
    })
    .await
}

#[tokio::test]
async fn install_again_changes_nothing_and_another_version_is_refused_by_its_number() -> Result<(), Failed> {
    let refused = stored("install", async |pool| {
        install(pool, [UPLOADS]).await?;
        sqlx::query("UPDATE zirbana.self SET version = 2").execute(pool).await?;
        match install(pool, [UPLOADS]).await {
            Ok(()) => Ok(None),
            Err(PostgresError::Version { installed }) => Ok(Some(installed)),
            Err(other @ (PostgresError::Sql(_) | PostgresError::Memory | PostgresError::Answer(_) | PostgresError::Headers(_) | PostgresError::Range(_) | PostgresError::Unanswered(_))) =>
                Err(other.into()),
        }
    })
    .await?;
    assert_eq!(refused, Some(2), "decision 560: a schema of another version is refused by its number");
    Ok(())
}

#[tokio::test]
async fn store_merges_a_key_keeps_a_payload_as_sent_and_a_late_delivery_changes_nothing() -> Result<(), Failed> {
    let (sends, ends) = stored("send", async |pool| {
        let now = Timestamp::now();
        let mut queue = Postgres::new(pool.clone(), opened("uploads")?)?;
        let sends = Sender::new(pool.clone());
        let held = sends.send("uploads", decoded(r#"{"payload":{ "b" : 1, "a" : [ 2 ] },"key":"k","headers":{"traceparent":"t"}}"#)?).await?;
        let merged = sends.send("uploads", decoded(r#"{"payload":{"n":2},"key":"k"}"#)?).await?;
        let (id, delivery, attempt, payload) = work(queue.poll(now, true).await?)?;
        queue.complete(&id, "01a2127a-0000-7000-8000-000000000000", Outcome::Failed).await?;
        let still = cancelled(queue.poll(now.checked_add(Duration::from_secs(10))?, true).await?) == Some((id.clone(), Reason::Timeout));
        sqlx::query("SELECT zirbana.complete($1::uuid, $2::uuid)").bind(&id).bind(&delivery).execute(pool).await?;
        queue.complete(&id, &delivery, Outcome::Completed).await?;
        let done = sqlx::query_scalar::<_, String>("SELECT state FROM zirbana.job WHERE id = $1::uuid").bind(&id).fetch_one(pool).await?;
        Ok(((held == merged, id == held, attempt, payload), (still, done, queue.poll(now, true).await?.is_none())))
    })
    .await?;
    assert_eq!(sends, (true, true, 1, r#"{ "b" : 1, "a" : [ 2 ] }"#.to_owned()), "decision 561: a key merges into its waiting job, whose payload is the text sent");
    assert_eq!(ends, (true, "done".to_owned(), true), "decision 563: a late delivery changes nothing its holder holds, and the handler's transaction completes it once");
    Ok(())
}

#[tokio::test]
async fn store_retries_after_a_delay_and_kills_at_the_last_attempt() -> Result<(), Failed> {
    let ended = stored("retry", async |pool| {
        let now = Timestamp::now();
        let mut queue = Postgres::new(pool.clone(), opened("uploads")?)?;
        let thrown = Sender::new(pool.clone()).send("uploads", decoded(r#"{"payload":{"n":3}}"#)?).await?;
        let (_, first, _, _) = work(queue.poll(now, true).await?)?;
        queue.complete(&thrown, &first, Outcome::Retry { delay: Some(Duration::from_secs(1)) }).await?;
        let hidden = queue.poll(now, true).await?.is_none();
        time::sleep(Duration::from_millis(1100)).await;
        let (_, second, attempt, _) = work(queue.poll(now, true).await?)?;
        queue.complete(&thrown, &second, Outcome::Retry { delay: None }).await?;
        let dead = sqlx::query_scalar::<_, String>("SELECT state || ' ' || (headers->>'dead') FROM zirbana.job WHERE id = $1::uuid").bind(&thrown).fetch_one(pool).await?;
        Ok((hidden, attempt, dead))
    })
    .await?;
    assert_eq!(ended, (true, 2, "dead attempts".to_owned()), "decisions 94, 95, and 390: a retry after its delay, then the dead place at the last attempt");
    Ok(())
}

#[tokio::test]
async fn store_cancels_at_a_timeout_and_a_shutdown_releases_what_runs_at_its_grace_end() -> Result<(), Failed> {
    let cancels = stored("cancel", async |pool| {
        let now = Timestamp::now();
        let mut queue = Postgres::new(pool.clone(), opened("uploads")?)?;
        let sends = Sender::new(pool.clone());
        sends.send("uploads", decoded(r#"{"payload":{"n":4}}"#)?).await?;
        let (running, _, _, _) = work(queue.poll(now, true).await?)?;
        sends.send("uploads", decoded(r#"{"payload":{"n":5}}"#)?).await?;
        // Decision 305: a poll that may not lease, as a worker whose handlers are all busy sends, takes no waiting job and still cancels
        let before = queue.poll(now.checked_add(Duration::from_secs(9))?, false).await?.is_none();
        let timed = cancelled(queue.poll(now.checked_add(Duration::from_secs(10))?, false).await?) == Some((running, Reason::Timeout));
        let (last, _, _, _) = work(queue.poll(now, true).await?)?;
        queue.shutdown(decoded(r#"{"grace":"5s"}"#)?, now);
        let inside = queue.poll(now, true).await?.is_none();
        let ended = cancelled(queue.poll(now.checked_add(Duration::from_secs(5))?, true).await?) == Some((last.clone(), Reason::Shutdown));
        let released = sqlx::query_scalar::<_, bool>("SELECT delivery IS NULL AND visible_at <= clock_timestamp() FROM zirbana.job WHERE id = $1::uuid").bind(&last).fetch_one(pool).await?;
        let last_poll = matches!(queue.poll(now.checked_add(Duration::from_secs(5))?, true).await?, Some(Poll::Shutdown));
        Ok((before, timed, inside, ended, released, last_poll))
    })
    .await?;
    assert_eq!(
        cancels,
        (true, true, true, true, true, true),
        "decisions 128, 305, and 321: a poll that may not lease takes nothing and a timeout cancels, and a shutdown cancels at its grace's end, releases, and ends"
    );
    Ok(())
}

#[tokio::test]
async fn sends_made_at_once_share_one_statement_and_a_refused_one_fails_alone() -> Result<(), Failed> {
    /// Sends of one process made at once.
    const GATHERED: usize = 50;
    let (ids, transactions, alone) = on("gathered", async |server| {
        let pool = server.database("gathered", &[UPLOADS, Home { name: "activity", stream: true, retention: Duration::from_hours(168) }], &[]).await?;
        let sends = Sender::new(pool.clone());
        let messages = (0..GATHERED).map(|index| decoded::<Message>(&format!(r#"{{"payload":{{"n":{index}}}}}"#))).collect::<Result<Vec<_>, _>>()?;
        let mut ids = BTreeSet::new();
        for sent in futures::future::join_all(messages.into_iter().map(|message| sends.send("uploads", message))).await {
            ids.insert(sent?);
        }
        let ids = ids.len();
        // Rows a statement inserts share its transaction's id
        let transactions = count(&pool, "SELECT count(DISTINCT xmin::text) FROM zirbana.job").await?;
        let three = [r#"{"payload":{"n":"a"}}"#, r#"{"payload":{"n":"b"},"key":"k"}"#, r#"{"payload":{"n":"c"}}"#].map(decoded::<Message>);
        let [first, keyed, last] = three;
        let (first, keyed, last) = tokio::join!(sends.send("activity", first?), sends.send("activity", keyed?), sends.send("activity", last?));
        let refused = match keyed {
            Err(PostgresError::Sql(failure)) => code::<()>(Err(failure))?,
            Ok(id) => return Err(io::Error::other(format!("a stream's keyed send answered {id}")).into()),
            Err(
                other @ (PostgresError::Version { installed: _ }
                | PostgresError::Memory
                | PostgresError::Answer(_)
                | PostgresError::Headers(_)
                | PostgresError::Range(_)
                | PostgresError::Unanswered(_)),
            ) => {
                return Err(other.into());
            }
        };
        // The sends beside it each answer their id, and the stream's intake holds both
        let (_, _) = (first?, last?);
        Ok((ids, transactions, (refused, count(&pool, "SELECT count(*) FROM zirbana.intake").await?)))
    })
    .await?;
    // The first send's statement runs alone, and every send made while it runs waits for the next one
    assert_eq!((ids, transactions), (GATHERED, 2), "decision 572: one process's sends made at once are gathered into one statement");
    assert_eq!(alone, (Some("ZW003".to_owned()), 2), "decision 572 and section 05.6: a refused send fails its own sender alone");
    Ok(())
}

#[tokio::test]
async fn sender_role_with_no_table_grant_sends_and_emits_through_the_schema_alone() -> Result<(), Failed> {
    let sent = on("sender", async |server| {
        let owner = server.database("sending", &[UPLOADS], &[("transcoded", "api")]).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE ROLE sender LOGIN PASSWORD '{PASSWORD}'; GRANT USAGE ON SCHEMA zirbana TO sender"))).execute(&owner).await?;
        let sender = server.pool("sender", "sending").await?;
        // A send into the queue homed here, one into the outbox of a queue homed elsewhere, and an emission, each by the role's own session
        let sends = Sender::new(sender.clone());
        sends.send("uploads", decoded(r#"{"payload":{"n":1}}"#)?).await?;
        sends.send("transcoded", decoded(r#"{"payload":{"n":2}}"#)?).await?;
        let emitted = code(sqlx::query("SELECT zirbana.emit('uploads', 'approved:1', '{}')").execute(&sender).await)?;
        let read = code(sqlx::query("SELECT count(*) FROM zirbana.job").execute(&sender).await)?;
        let held =
            sqlx::query_as::<_, (i64, i64, i64)>("SELECT (SELECT count(*) FROM zirbana.job), (SELECT count(*) FROM zirbana.outbox), (SELECT count(*) FROM zirbana.event)").fetch_one(&owner).await?;
        Ok((emitted, held, read))
    })
    .await?;
    assert_eq!(sent, (None, (1, 1, 1), Some("42501".to_owned())), "decision 283: a sender role granted the schema alone sends and emits, reading no table of it");
    Ok(())
}

#[tokio::test]
async fn store_renews_a_running_lease_on_the_real_clock_past_its_length() -> Result<(), Failed> {
    let renewed = stored("renew", async |pool| {
        let opening = r#"{"source":{"store":"postgres","url":"postgres://127.0.0.1/store","name":"uploads"}}"#;
        let (mut queue, mut rival) = (Postgres::new(pool.clone(), decoded(opening)?)?, Postgres::new(pool.clone(), decoded(opening)?)?);
        Sender::new(pool.clone()).send("uploads", decoded(r#"{"payload":{}}"#)?).await?;
        let (id, _, _, _) = work(queue.poll(Timestamp::now(), true).await?)?;
        let start = Instant::now();
        // A binding whose one handler runs polls once a second and may not lease, its rival on the same queue polls to lease, for 40 s
        let mut taken = Vec::new();
        while start.elapsed() < Duration::from_secs(40) {
            time::sleep(Duration::from_secs(1)).await;
            let (mine, theirs) = (queue.poll(Timestamp::now(), false).await?, rival.poll(Timestamp::now(), true).await?);
            taken.extend(iter::chain(mine, theirs).map(|poll| format!("{poll:?}")));
        }
        let held = sqlx::query_scalar::<_, bool>("SELECT lease_until > clock_timestamp() + interval '10 s' AND attempt = 1 FROM zirbana.job WHERE id = $1::uuid").bind(&id).fetch_one(pool).await?;
        Ok((taken, held))
    })
    .await?;
    assert_eq!(renewed, (Vec::new(), true), "decisions 97 and 309: polls on the process clock renew a lease every 15 s past its 30 s, and no rival reads its job");
    Ok(())
}

/// The opening message of a worker on queue `uploads` of the database `url` names, stating no `timeout`.
fn opening(url: &str) -> Result<Open, serde_path_to_error::Error<serde_json::Error>> { decoded(&format!(r#"{{"source":{{"store":"postgres","url":"{url}","name":"uploads"}}}}"#)) }

#[tokio::test]
async fn task_renews_a_lease_no_poll_asks_for_past_a_failed_renewal_and_no_rival_reads_its_job() -> Result<(), Failed> {
    let (mine, rivals, held) = on("task", async |server| {
        let pool = server.database("store", &[UPLOADS], &[]).await?;
        sqlx::query("ALTER SYSTEM SET track_functions = 'pl'").execute(&pool).await?;
        sqlx::query("SELECT pg_reload_conf()").execute(&pool).await?;
        let url = server.url("store", "sslmode=disable");
        let (worker, rival, second) = (Worker::open(opening(&url)?)?, Worker::open(opening(&url)?)?, Worker::open(opening(&url)?)?);
        let id = Sender::new(pool.clone()).send("uploads", decoded(r#"{"payload":{}}"#)?).await?;
        let (taken, delivery, _, _) = work(Some(worker.poll(true).await?))?;
        // The worker's one handler runs for 40 s, its binding polling nothing, while `zirbana.renew` is gone from 5 s to 20 s and from 28 s to
        // 33 s, so the renewals due at 15 s and 30 s each fail, and the lease, 30 s from its read, holds only by a renewal retried at once
        let start = Instant::now();
        let definition = sqlx::query_scalar::<_, String>("SELECT pg_get_functiondef('zirbana.renew(uuid, uuid, interval)'::regprocedure)").fetch_one(&pool).await?;
        let end = start + Duration::from_secs(40);
        // Each answer of a rival's polls that lease until the end, and each as the poll it hands out or the SQLSTATE of a failure
        let answers = async |reader: &Worker| stream::repeat(()).then(|()| reader.poll(true)).take_until(time::sleep_until(end)).collect::<Vec<_>>().await;
        let coded = |heard: Vec<Result<Poll, WorkerError>>| {
            let each = heard.into_iter().map(|answer| match answer {
                Ok(handed) => Ok(Some(format!("{handed:?}"))),
                Err(WorkerError::Postgres(PostgresError::Sql(failure))) => Ok(code::<()>(Err(failure))?),
                Err(
                    other @ (WorkerError::Fields { expression: _, count: _ }
                    | WorkerError::Cron { expression: _, source: _ }
                    | WorkerError::Runtime { source: _ }
                    | WorkerError::Postgres(
                        PostgresError::Version { installed: _ } | PostgresError::Memory | PostgresError::Answer(_) | PostgresError::Headers(_) | PostgresError::Range(_) | PostgresError::Unanswered(_),
                    )
                    | WorkerError::Shared
                    | WorkerError::Ended),
                ) => Err(Failed::from(other)),
            });
            each.collect::<Result<Vec<_>, Failed>>().map(|codes| codes.into_iter().flatten().collect::<Vec<_>>())
        };
        let at = |offset| time::sleep_until(start + Duration::from_secs(offset));
        let gone = || sqlx::query("DROP FUNCTION zirbana.renew(uuid, uuid, interval)").execute(&pool);
        let back = || sqlx::raw_sql(sqlx::AssertSqlSafe(definition.clone())).execute(&pool);
        let window = async {
            at(5).await;
            gone().await?;
            at(20).await;
            back().await?;
            at(28).await;
            gone().await?;
            at(33).await;
            back().await?;
            Ok::<_, sqlx::Error>(())
        };
        let (dropped, rival, second) = tokio::join!(window, answers(&rival), answers(&second));
        dropped?;
        let mine = coded(vec![worker.poll(false).await])?;
        let held = sqlx::query_scalar::<_, bool>("SELECT lease_until > clock_timestamp() + interval '10 s' AND attempt = 1 AND delivery = $2::uuid FROM zirbana.job WHERE id = $1::uuid")
            .bind(&id)
            .bind(&delivery)
            .fetch_one(&pool)
            .await?;
        let reads = sqlx::query_scalar::<_, i64>("SELECT coalesce(sum(calls), 0)::bigint FROM pg_stat_user_functions WHERE schemaname = 'zirbana' AND funcname = 'lease'").fetch_one(&pool).await?;
        worker.complete(taken, delivery, Outcome::Completed).await?;
        let done = sqlx::query_scalar::<_, String>("SELECT state FROM zirbana.job WHERE id = $1::uuid").bind(&id).fetch_one(&pool).await?;
        Ok((mine, ([coded(rival)?, coded(second)?].concat(), (60..=83).contains(&reads)), (held, done)))
    })
    .await?;
    // Each renewal fails from 15 s to 20 s and from 30 s to 33 s, the last failure held for the next poll, and the lease holds past them
    assert_eq!(mine, ["42883".to_owned()], "decisions 97 and 639: the first poll after hears the failed renewal, and no cancel");
    // Each rival reads at once and then a second after each read that returned none, 41 reads in 40 s, beside the worker's one, and a
    // server that counts each backend's calls at its next flush may lag by a few
    assert_eq!(rivals, (Vec::new(), true), "decisions 305 and 639: no rival reads the job its task kept renewing, and each reads once a second, no more and no less");
    assert_eq!(held, (true, "done".to_owned()), "decision 563: the lease holds at its first attempt under its first delivery, and its holder completes it");
    Ok(())
}

#[tokio::test]
async fn workers_on_one_url_share_one_pool_of_four_over_tls_where_its_sslmode_asks() -> Result<(), Failed> {
    /// Workers opened on one URL, each leasing at once.
    const WORKERS: usize = 6;
    let (sessions, leased) = on("pool", async |server| {
        let pool = server.database("store", &[UPLOADS], &[]).await?;
        let admin = server.pool("postgres", "postgres").await?;
        let snakeoil = ["ssl_cert_file = '/etc/ssl/certs/ssl-cert-snakeoil.pem'", "ssl_key_file = '/etc/ssl/private/ssl-cert-snakeoil.key'", "ssl = on"];
        for setting in snakeoil {
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!("ALTER SYSTEM SET {setting}"))).execute(&admin).await?;
        }
        sqlx::query("SELECT pg_reload_conf()").execute(&admin).await?;
        // The server takes the setting on its signal, read back once it holds
        while sqlx::query_scalar::<_, String>("SELECT setting FROM pg_settings WHERE name = 'ssl'").fetch_one(&admin).await? != "on" {
            time::sleep(Duration::from_millis(100)).await;
        }
        let url = server.url("store", "sslmode=require&application_name=zirbana-trial-pool");
        let workers = iter::repeat_with(|| Ok::<_, Failed>(Worker::open(opening(&url)?)?)).take(WORKERS).collect::<Result<Vec<_>, _>>()?;
        let sends = Sender::new(pool.clone());
        for index in 0..WORKERS {
            sends.send("uploads", decoded(&format!(r#"{{"payload":{{"n":{index}}}}}"#))?).await?;
        }
        let polls = futures::future::join_all(workers.iter().map(|worker| worker.poll(true))).await;
        let leased = polls.into_iter().map(|poll| Ok::<_, Failed>(work(Some(poll?))?.0)).collect::<Result<BTreeSet<_>, _>>()?.len();
        let sessions = sqlx::query_as::<_, (i64, bool)>(
            "SELECT count(*), coalesce(bool_and(s.ssl), false) FROM pg_stat_activity a JOIN pg_stat_ssl s USING (pid) WHERE a.application_name = 'zirbana-trial-pool'",
        )
        .fetch_one(&admin)
        .await?;
        Ok((sessions, leased))
    })
    .await?;
    assert_eq!(leased, WORKERS, "setup: each worker leased its own job at once");
    assert!(matches!(sessions, (1..=4, true)), "decisions 306 and 639: {WORKERS} workers on one URL hold at most four sessions, each over TLS: {sessions:?}");
    Ok(())
}

#[tokio::test]
async fn schedule_copies_enqueue_each_slot_once_and_a_queue_homed_elsewhere_is_refused_at_its_lease() -> Result<(), Failed> {
    let slots = stored("schedule", async |pool| {
        let cron = "0 3 * * *".parse::<Cron>()?;
        let at = "2026-11-25T05:00:00Z".parse::<Timestamp>()?;
        let mut taken = Vec::new();
        for copy in [Postgres::new(pool.clone(), opened("uploads")?)?, Postgres::new(pool.clone(), opened("uploads")?)?] {
            taken.push(copy.schedule(&cron, at).await?.is_some());
        }
        let payload = sqlx::query_scalar::<_, String>("SELECT message::text FROM zirbana.job WHERE message::text LIKE '\"%'").fetch_one(pool).await?;
        let refused = match Postgres::new(pool.clone(), opened("transcoded")?)?.poll(at, true).await {
            Ok(polled) => return Err(io::Error::other(format!("a lease of a queue homed elsewhere: {polled:?}")).into()),
            Err(PostgresError::Sql(failure)) => code::<()>(Err(failure))?,
            Err(
                other @ (PostgresError::Version { installed: _ }
                | PostgresError::Memory
                | PostgresError::Answer(_)
                | PostgresError::Headers(_)
                | PostgresError::Range(_)
                | PostgresError::Unanswered(_)),
            ) => {
                return Err(other.into());
            }
        };
        Ok((taken, payload, refused))
    })
    .await?;
    assert_eq!(slots, (vec![true, false], r#""2026-11-25T03:00:00Z""#.to_owned(), Some("ZW005".to_owned())), "decisions 98, 304, and 564");
    Ok(())
}

/// The stream `activity` homed in database `events`, partitions of 10 entries, 15 entries sent through the outbox of database `api` and 10 into
/// its intake, then logged; with `run` over `events`.
async fn streamed<T>(case: &str, run: impl AsyncFnOnce(&PgPool, (Option<String>, usize, i32, i64)) -> Result<T, Failed>) -> Result<T, Failed> {
    on(case, async |server| {
        let activity = Home { name: "activity", stream: true, retention: Duration::from_hours(168) };
        let events = server.database("events", &[activity], &[]).await?;
        let api = server.database("api", &[], &[("activity", "events")]).await?;
        sqlx::query("UPDATE zirbana.queue SET stream = true WHERE name = 'activity'").execute(&api).await?;
        sqlx::query("UPDATE zirbana.head SET width = 10").execute(&events).await?;
        sqlx::query("SELECT count(zirbana.send('activity', json_build_object('n', g))) FROM generate_series(1, 15) g").execute(&api).await?;
        let keyed = code(sqlx::query("SELECT zirbana.send('activity', '{}', 'k')").execute(&api).await)?;
        let admitted = transfer(&api, &events, BOUND).await?;
        sqlx::query("SELECT count(zirbana.send('activity', json_build_object('n', g))) FROM generate_series(16, 25) g").execute(&events).await?;
        let moved = log(&events, "activity", BOUND).await?;
        let next = count(&events, "SELECT next FROM zirbana.head").await?;
        run(&events, (keyed, admitted.len(), moved, next)).await
    })
    .await
}

#[tokio::test]
async fn stream_takes_its_outbox_and_intake_into_one_log_and_one_replica_of_a_group_reads_it_in_order() -> Result<(), Failed> {
    let (moved, read) = streamed("stream-read", async |events, moved| {
        let claim = async || sqlx::query_scalar::<_, Option<String>>("SELECT zirbana.claim('activity', 'api/feed', true, '30 s')::text").fetch_one(events).await;
        let token = claim().await?.ok_or_else(|| io::Error::other("no lease of the group"))?;
        let second = claim().await?;
        let entries =
            async |bound: i32| sqlx::query_scalar::<_, i64>("SELECT position FROM zirbana.entries('activity', 'api/feed', $1::uuid, $2, '30 s')").bind(&token).bind(bound).fetch_all(events).await;
        let batch = entries(4).await?;
        sqlx::query("SELECT zirbana.advance('activity', 'api/feed', $1::uuid, 3)").bind(&token).execute(events).await?;
        Ok((moved, (second, batch, entries(2).await?)))
    })
    .await?;
    assert_eq!(moved, (Some("ZW003".to_owned()), 15, 25, 25), "decisions 561 and 572: outbox and intake reach one log, positions given once each, and a key is refused");
    assert_eq!(read, (None, vec![0, 1, 2, 3], vec![4, 5]), "decision 572: one replica of a group reads in order past its kept position");
    Ok(())
}

#[tokio::test]
async fn stream_past_its_allocation_drops_its_oldest_partitions_counting_what_no_group_read() -> Result<(), Failed> {
    let trimmed = streamed("stream-trim", async |events, _| {
        sqlx::query("SELECT zirbana.claim('activity', 'api/feed', true, '30 s')").execute(events).await?;
        sqlx::query("UPDATE zirbana.reader SET position = 4").execute(events).await?;
        sqlx::query("UPDATE zirbana.head SET allocation = 1").execute(events).await?;
        let unread = trim(events).await?;
        let kept = sqlx::query_scalar::<_, i64>("SELECT position FROM zirbana.log ORDER BY position").fetch_all(events).await?;
        Ok((unread, count(events, "SELECT dropped FROM zirbana.head").await?, kept))
    })
    .await?;
    assert_eq!(trimmed, (16, 16, (20..25).collect()), "decision 574: the two oldest whole partitions go, their entries past the group's position counted unread");
    Ok(())
}

#[tokio::test]
async fn partition_detaches_while_a_group_reads_it_refusing_no_read_and_dropping_only_what_was_read() -> Result<(), Failed> {
    let read = streamed("stream-detach", async |events, _| {
        let token = sqlx::query_scalar::<_, String>("SELECT zirbana.claim('activity', 'api/feed', true, '1 min')::text").fetch_one(events).await?;
        let entries = "SELECT position FROM zirbana.entries('activity', 'api/feed', $1::uuid, $2, '1 min')";
        // A reader's transaction holds the oldest partition open across the detach
        let mut reading = events.begin().await?;
        let first = sqlx::query_scalar::<_, i64>(entries).bind(&token).bind(10).fetch_all(&mut *reading).await?;
        sqlx::query("SELECT zirbana.advance('activity', 'api/feed', $1::uuid, 9)").bind(&token).execute(&mut *reading).await?;
        let mut trimmed = Box::pin(async {
            sqlx::query("UPDATE zirbana.queue SET retention = '0 s' WHERE name = 'activity'").execute(events).await?;
            trim(events).await
        });
        let early = time::timeout(Duration::from_millis(700), &mut trimmed).await.ok();
        let waited = early.is_none();
        // The detach waits on the open read, and a read of another session goes on beside it
        let beside = time::timeout(Duration::from_secs(5), sqlx::query_scalar::<_, i64>("SELECT count(*) FROM zirbana.log").fetch_one(events)).await.ok().transpose()?;
        let again = sqlx::query_scalar::<_, i64>(entries).bind(&token).bind(10).fetch_all(&mut *reading).await?;
        sqlx::query("SELECT zirbana.advance('activity', 'api/feed', $1::uuid, 19)").bind(&token).execute(&mut *reading).await?;
        reading.commit().await?;
        let unread = match early {
            Some(answered) => answered?,
            None => trimmed.await?,
        };
        let kept = sqlx::query_scalar::<_, i64>("SELECT position FROM zirbana.log ORDER BY position").fetch_all(events).await?;
        Ok(((first, again), (waited, beside.is_some()), (unread, kept)))
    })
    .await?;
    let (reads, waits, trimmed) = read;
    assert_eq!(reads, ((0..10).collect(), (10..20).collect()), "decision 571: the reader's reads go on in order across the detach");
    assert_eq!(waits, (true, true), "decision 571: the detach waits on the open read, which another session's read never does");
    assert_eq!(trimmed, (0, (20..25).collect()), "decisions 571 and 574: the two whole partitions past retention go, every entry of them read");
    Ok(())
}

#[tokio::test]
async fn retention_removes_a_finished_job_with_its_operations_and_keeps_a_run_not_finished() -> Result<(), Failed> {
    let swept = on("retention", async |server| {
        let jobs = server.database("jobs", &[Home { name: "uploads", stream: false, retention: Duration::from_secs(1) }], &[]).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"n\":1}'), zirbana.send('uploads', '{\"n\":2}')").execute(&jobs).await?;
        for _ in 0..2 {
            let (id, delivery) = leased(&jobs, "uploads", "1 min").await?;
            sqlx::query("SELECT zirbana.step($1::uuid, $2::uuid, 'one', '{}')").bind(&id).bind(&delivery).execute(&jobs).await?;
        }
        sqlx::query("UPDATE zirbana.job SET state = 'done', finished_at = clock_timestamp() WHERE message->>'n' = '1'").execute(&jobs).await?;
        time::sleep(Duration::from_millis(1100)).await;
        let removed = sweep(&jobs, BOUND).await?;
        Ok((removed, sqlx::query_as::<_, (i64, i64)>("SELECT (SELECT count(*) FROM zirbana.job), (SELECT count(*) FROM zirbana.op)").fetch_one(&jobs).await?))
    })
    .await?;
    assert_eq!(swept, (1, (1, 1)), "decision 571: a finished job past retention goes with its operation, and an unfinished run keeps its own");
    Ok(())
}
