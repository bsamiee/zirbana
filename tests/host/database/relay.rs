use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;

use rstest::rstest;
use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use uuid::Uuid;
use zirbana_faults::{Fault, sweep, wire};
use zirbana_jobs::postgres::schema::{Destination, QueueDefinition, QueueLocation, RemoteQueue, Schema};
use zirbana_jobs::postgres::{ConflictResolution, OutboxRelay, RelayGroup};
use zirbana_jobs::{ErrorCode, JobsError, NewJob, Outcome, Postgres, WorkerConfig};

use super::queue::{installed, local, remote};
use super::server::until;
use crate::support::shared::{self, Shared};

// --- [FIXTURES] ------------------------------------------------------------------------

const MAIL: &str = "mail";
const ORDERS: &str = "orders";
const DELIVERED: &str = "NOT EXISTS (SELECT FROM jobs.outbox WHERE acknowledged_at IS NULL AND conflicted_at IS NULL)";

fn reached(pool: &PgPool) -> PgConnectOptions { PgConnectOptions::clone(&pool.connect_options()) }

fn relay(source: &PgPool, target: &PgPool, port: u16) -> OutboxRelay {
    let relay = OutboxRelay::new(reached(source).port(port), Schema::default());
    ["mail", "post"].into_iter().fold(relay, |relay, app| relay.with_destination(Destination::App(app.to_owned()), reached(target).port(port), Schema::default()))
}

fn received_by(app: &str, queue: &str) -> QueueDefinition {
    QueueDefinition { location: QueueLocation::Remote { destination: RemoteQueue { app: app.to_owned(), database: None }, is_stream: false }, ..remote(queue) }
}

async fn relayed(source: &PgPool, target: &PgPool) -> Result<(), Box<dyn Error>> {
    let mut relays = RelayGroup::default();
    relays.start("source", relay(source, target, source.connect_options().get_port())).await;
    let delivered = until(source, DELIVERED).await;
    drop(relays.close().await);
    delivered
}

async fn send(pool: &PgPool, queue: &str, payload: &str) -> Result<Uuid, Box<dyn Error>> { Ok(Schema::default().send(pool, queue, &NewJob::new(&payload)?).await?) }

async fn received(target: &PgPool) -> Result<Vec<String>, sqlx::Error> { sqlx::query_scalar("SELECT message #>> '{}' FROM jobs.job ORDER BY visible_at, id").fetch_all(target).await }

async fn taken_back(server: &Shared, pool: &PgPool, run: impl AsyncFnOnce() -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let name = pool.connect_options().get_database().unwrap_or_default().to_owned();
    server.administered(format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false")).await?;
    server.administered(format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'")).await?;
    server.administered(format!("CREATE DATABASE {name}_point TEMPLATE {name}")).await?;
    server.administered(format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true")).await?;
    run().await?;
    server.administered(format!("DROP DATABASE {name} WITH (FORCE)")).await?;
    Ok(server.administered(format!("ALTER DATABASE {name}_point RENAME TO {name}")).await?)
}

async fn pair(server: &Shared) -> Result<(PgPool, PgPool), Box<dyn Error>> {
    Ok((installed(server, "source", &[local(ORDERS), remote(MAIL)]).await?, installed(server, "target", &[local(MAIL)]).await?))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DELIVERY]

#[rstest]
#[tokio::test]
async fn a_committed_send_arrives_once_whichever_answer_its_relay_loses(#[values(Fault::Unanswered, Fault::KilledAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let upstream = format!("127.0.0.1:{}", server.port);
    let swept = sweep(fault, 8, async |line| {
        let (source, target) = pair(&server).await?;
        let mut undone = source.begin().await?;
        Schema::default().send(&mut *undone, MAIL, &NewJob::new(&"rolled back")?).await?;
        undone.rollback().await?;
        for payload in ["first", "second"] {
            send(&source, MAIL, payload).await?;
        }
        Schema::default().signal(&source, MAIL, "paid", &1).await?;
        let (port, proxy) = wire::postgres(upstream.clone(), line).await?;
        let mut relays = RelayGroup::default();
        relays.start("source", relay(&source, &target, port)).await;
        let ended = line.until_killed(until(&source, DELIVERED)).await.transpose()?;
        drop((relays.close().await, proxy));
        if ended.is_none() {
            relayed(&source, &target).await?;
        }
        assert_eq!(received(&target).await?, ["first", "second"], "{line}");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.signal").fetch_one(&target).await?, 1, "signals, {line}");
        server.dropped(&source).await?;
        server.dropped(&target).await?;
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

#[tokio::test]
async fn a_queue_keeps_its_destination_while_a_message_may_have_reached_it_and_takes_another_once_it_is_forgotten() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let upstream = format!("127.0.0.1:{}", server.port);
    let moved = received_by("post", MAIL);
    let swept = sweep(Fault::KilledAfter, 8, async |line| {
        let (source, former) = pair(&server).await?;
        let next = installed(&server, "next", &[local(MAIL)]).await?;
        send(&source, MAIL, "receipt").await?;
        let (port, proxy) = wire::postgres(upstream.clone(), line).await?;
        let mut relays = RelayGroup::default();
        relays.start("source", relay(&source, &former, port)).await;
        line.until_killed(until(&source, DELIVERED)).await.transpose()?;
        drop((relays.close().await, proxy));
        let refused = schema.define(&source, &moved).await;
        assert_eq!(refused.as_ref().err().and_then(JobsError::code), Some(ErrorCode::WrongQueueKind), "{refused:?} while the former destination may hold the message, {line}");
        relayed(&source, &former).await?;
        send(&source, MAIL, "waiting").await?;
        schema.forget_destination(&source, MAIL).await?;
        schema.define(&source, &moved).await?;
        relayed(&source, &next).await?;
        assert_eq!([received(&former).await?, received(&next).await?], [["receipt"], ["waiting"]], "the former and the next destination, {line}");
        for pool in [&source, &former, &next] {
            server.dropped(pool).await?;
        }
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

#[tokio::test]
async fn a_refused_destination_holds_back_its_own_messages_and_a_second_relay_takes_over() -> Result<(), Box<dyn Error>> {
    const TEXTS: &str = "texts";
    let server = shared::postgres().await?;
    let source = installed(&server, "source", &[remote(MAIL), received_by(TEXTS, TEXTS)]).await?;
    let (mail, texts) = (installed(&server, "mail", &[local(MAIL)]).await?, installed(&server, "texts", &[local(TEXTS)]).await?);
    let relay = |password: &str| {
        let relay = OutboxRelay::new(reached(&source).application_name("relay"), Schema::default());
        let relay = relay.with_destination(Destination::App(MAIL.to_owned()), reached(&mail), Schema::default());
        relay.with_destination(Destination::App(TEXTS.to_owned()), reached(&texts).password(password), Schema::default())
    };
    let (mut first, mut second) = (RelayGroup::default(), RelayGroup::default());
    first.start("source", relay("refused")).await;
    let mut failures = first.failures();
    send(&source, TEXTS, "held back").await?;
    let failed = failures.wait_for(|held| !held.is_empty()).await?.keys().map(|(_, database)| database.clone()).collect::<Vec<_>>();
    assert_eq!(failed, [TEXTS], "destinations that failed, where one refuses its login");
    send(&source, MAIL, "beside it").await?;
    until(&mail, "EXISTS (SELECT FROM jobs.job)").await?;

    second.start("source", relay(shared::PASSWORD)).await;
    until(&source, "(SELECT count(*) = 1 FROM pg_locks l JOIN pg_stat_activity a USING (pid) WHERE a.datname = current_database() AND l.locktype = 'advisory' AND NOT l.granted)").await?;
    let left = first.close().await;
    assert_eq!(left.len(), 1, "a closed relay returns what it could not deliver: {left:?}");
    until(&source, DELIVERED).await?;
    assert_eq!((received(&texts).await?, second.failures().borrow().len()), (vec!["held back".to_owned()], 0), "messages and failures after the second relay took over");
    drop(second.close().await);
    for pool in [&source, &mail, &texts] {
        server.dropped(pool).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_running_relay_reports_a_queue_without_a_login_and_follows_it_to_its_next_destination() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let (source, target) = (installed(&server, "source", &[received_by("texts", MAIL)]).await?, installed(&server, "target", &[local(MAIL)]).await?);
    let mut relays = RelayGroup::default();
    relays.start("source", relay(&source, &target, server.port.get())).await;
    let mut failures = relays.failures();
    let waiting = failures.wait_for(|held| !held.is_empty()).await?.iter().map(|((_, destination), failure)| (destination.clone(), failure.clone())).collect::<Vec<_>>();
    assert_matches!(waiting.as_slice(), [(destination, JobsError::UnknownDestination { queues, .. })] if destination == "texts" && *queues == [MAIL]);
    for app in ["mail", "post"] {
        schema.define(&source, &received_by(app, MAIL)).await?;
        send(&source, MAIL, app).await?;
        until(&source, DELIVERED).await?;
        schema.forget_destination(&source, MAIL).await?;
    }
    assert_eq!(received(&target).await?, ["mail", "post"]);
    failures.wait_for(BTreeMap::is_empty).await?;
    drop(relays.close().await);
    server.dropped(&source).await?;
    Ok(server.dropped(&target).await?)
}

// --- [RESTORES]

#[tokio::test]
async fn a_restored_destination_receives_what_it_lost_and_nothing_it_had_finished() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let (source, target) = pair(&server).await?;
    send(&source, MAIL, "finished").await?;
    relayed(&source, &target).await?;
    sqlx::query("DELETE FROM jobs.job").execute(&target).await?;
    taken_back(&server, &target, async || {
        send(&source, MAIL, "lost").await?;
        relayed(&source, &target).await
    })
    .await?;
    send(&source, MAIL, "later").await?;
    relayed(&source, &target).await?;
    until(&target, "(SELECT count(*) = 2 FROM jobs.job)").await?;
    assert_eq!(received(&target).await?, ["lost", "later"]);
    server.dropped(&source).await?;
    Ok(server.dropped(&target).await?)
}

#[tokio::test]
async fn a_job_run_again_after_its_database_was_restored_sends_its_messages_again() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let (source, target) = pair(&server).await?;
    send(&source, ORDERS, "order").await?;
    let handled = async || {
        let worker = Postgres::new(source.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig::default());
        let stop = tokio_util::sync::CancellationToken::new();
        let run = worker.run(NonZero::<u16>::MIN, stop.cancelled(), async |delivery| {
            let sent = delivery.complete_in_transaction(async |connection| {
                for payload in ["receipt", "invoice"] {
                    let job = NewJob::new(&payload).map_err(JobsError::from)?;
                    Schema::default().send(&mut *connection, MAIL, &job).await?;
                }
                Ok::<_, JobsError>(())
            });
            let outcome = sent.await.map_or(Outcome::Failed { reason: None }, |()| Outcome::Completed);
            stop.cancel();
            outcome
        });
        run.await?;
        relayed(&source, &target).await
    };
    taken_back(&server, &source, handled).await?;
    handled().await?;
    assert_eq!(received(&target).await?, ["receipt", "invoice", "receipt", "invoice"], "messages of both runs");
    server.dropped(&source).await?;
    Ok(server.dropped(&target).await?)
}

// --- [CONFLICTS]

#[rstest]
#[case::requeued(ConflictResolution::Requeue, &["sent", "later", "changed"])]
#[case::discarded(ConflictResolution::Discard, &["sent", "later"])]
#[tokio::test]
async fn a_message_changed_after_its_receipt_waits_for_its_resolution_and_blocks_no_other(#[case] resolution: ConflictResolution, #[case] arrived: &[&str]) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let ((source, target), schema) = (pair(&server).await?, Schema::default());
    let id = send(&source, MAIL, "sent").await?;
    relayed(&source, &target).await?;
    let kept = sqlx::query_scalar::<_, bool>("SELECT retention = interval '7 days' FROM jobs.outbox").fetch_all(&source).await?;
    assert_eq!(kept, [true], "a delivered message stays as long as its queue keeps the job");
    sqlx::query(r#"UPDATE jobs.outbox SET acknowledged_at = NULL, accepted_position = NULL, message = '"changed"', digest = jobs.digest(queue, id, signal, key, delay, '"changed"', headers)"#)
        .execute(&source)
        .await?;
    relayed(&source, &target).await?;
    send(&source, MAIL, "later").await?;
    relayed(&source, &target).await?;
    let conflicts = schema.conflicts(&source, MAIL, NonZero::<u16>::MAX).await?;
    let held = conflicts.iter().map(|held| (held.id, held.payload.get().to_owned())).collect::<BTreeMap<_, _>>();
    assert_eq!(held, BTreeMap::from([(id, r#""changed""#.to_owned())]), "messages whose content differs from their receipt");
    let unknown = schema.resolve_conflict(&source, "unknown", id, resolution).await;
    assert_eq!(unknown.err().and_then(|error| error.code()), Some(ErrorCode::UnknownQueue), "a conflict of a queue this database lacks");
    let resolved = [schema.resolve_conflict(&source, MAIL, id, resolution).await?, schema.resolve_conflict(&source, MAIL, id, resolution).await?];
    assert_eq!(resolved, [true, false], "a conflict is resolved once");
    relayed(&source, &target).await?;
    assert_eq!(received(&target).await?, arrived, "after {resolution:?}");
    server.dropped(&source).await?;
    Ok(server.dropped(&target).await?)
}

#[tokio::test]
async fn a_queue_defined_after_its_messages_receives_them() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let (source, target) = (installed(&server, "source", &[remote(MAIL)]).await?, installed(&server, "target", &[]).await?);
    let mut relays = RelayGroup::default();
    relays.start("source", relay(&source, &target, server.port.get())).await;
    send(&source, MAIL, "early").await?;
    until(&target, "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND query LIKE '%delete_receipts%')").await?;
    Schema::default().define(&target, &local(MAIL)).await?;
    until(&source, DELIVERED).await?;
    assert_eq!(received(&target).await?, ["early"]);
    drop(relays.close().await);
    server.dropped(&source).await?;
    Ok(server.dropped(&target).await?)
}
