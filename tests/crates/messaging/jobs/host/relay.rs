use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;

use rstest::rstest;
use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use uuid::Uuid;
use zirbana_faults::{Fault, sweep, wire};
use zirbana_jobs::postgres::restoration::{Conflict, Participant, conflicts};
use zirbana_jobs::postgres::schema::{History, QueueDefinition, QueueLocation, Schema};
use zirbana_jobs::postgres::{ConflictResolution, OutboxRelay};
use zirbana_jobs::{ErrorCode, JobsError, NewJob, Outcome, PositiveDuration, Postgres, WorkerConfig};
use zirbana_jobs_tests::postgres::{destination, installed, local, remote};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{PASSWORD, SharedServer, until};

// --- [FIXTURES] ------------------------------------------------------------------------

const MAIL: &str = "mail";
const ORDERS: &str = "orders";
const DELIVERED: &str = "NOT EXISTS (SELECT FROM jobs.outbox WHERE acknowledged_at IS NULL AND conflicted_at IS NULL)";

fn reached(pool: &PgPool) -> PgConnectOptions { PgConnectOptions::clone(&pool.connect_options()) }

fn relay(source: &PgPool, target: &PgPool, port: u16) -> OutboxRelay {
    let relay = OutboxRelay::new(reached(source).port(port), Schema::default());
    [MAIL, "post"].into_iter().fold(relay, |relay, app| relay.with_destination(app.to_owned(), reached(target).port(port), Schema::default()))
}

fn received_by(app: &str, queue: &str) -> QueueDefinition { QueueDefinition { location: QueueLocation::Remote { app: app.to_owned(), database: None, is_stream: false }, ..remote(queue) } }

async fn replace_destination(source: &PgPool, app: &str) -> Result<(), Box<dyn Error>> {
    let schema = Schema::default();
    let mut replacing = source.begin().await?;
    schema.forget_destination(&mut *replacing, MAIL).await?;
    schema.define(&mut *replacing, &received_by(app, MAIL)).await?;
    Ok(replacing.commit().await?)
}

async fn expire_messages(source: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE jobs.outbox SET acknowledged_at = '-infinity' WHERE acknowledged_at IS NOT NULL").execute(source).await?;
    sqlx::query("SELECT jobs.delete_expired()").execute(source).await.map(drop)
}

async fn relayed(source: &PgPool, target: &PgPool) -> Result<(), Box<dyn Error>> {
    let relaying = relay(source, target, source.connect_options().get_port()).spawn();
    let delivered = until(source, DELIVERED).await;
    drop(relaying.close().await);
    delivered
}

async fn send(pool: &PgPool, queue: &str, payload: &str) -> Result<Uuid, Box<dyn Error>> { Ok(Schema::default().send(pool, queue, &NewJob::new(&payload)?).await?) }

async fn received(target: &PgPool) -> Result<Vec<String>, sqlx::Error> { sqlx::query_scalar("SELECT message #>> '{}' FROM jobs.job ORDER BY visible_at, id").fetch_all(target).await }

async fn taken_back(server: &SharedServer, pool: &PgPool, run: impl AsyncFnOnce() -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let name = pool.connect_options().get_database().unwrap_or_default().to_owned();
    server.administer(format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false")).await?;
    server.administer(format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'")).await?;
    server.administer(format!("CREATE DATABASE {name}_point TEMPLATE {name}")).await?;
    server.administer(format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true")).await?;
    run().await?;
    server.administer(format!("DROP DATABASE {name} WITH (FORCE)")).await?;
    Ok(server.administer(format!("ALTER DATABASE {name}_point RENAME TO {name}")).await?)
}

async fn pair(server: &SharedServer) -> Result<(PgPool, PgPool), Box<dyn Error>> {
    Ok((installed(server, "source", &[local(ORDERS), remote(MAIL)]).await?, installed(server, "target", &[local(MAIL)]).await?))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DELIVERY]

#[rstest]
#[tokio::test]
async fn a_committed_send_arrives_once_whichever_answer_its_relay_loses(#[values(Fault::Unanswered, Fault::KilledAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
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
        let relaying = relay(&source, &target, port).spawn();
        let ended = line.until_killed(until(&source, DELIVERED)).await.transpose()?;
        drop((relaying.close().await, proxy));
        if ended.is_none() {
            relayed(&source, &target).await?;
        }
        assert_eq!(received(&target).await?, ["first", "second"], "{line}");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.signal").fetch_one(&target).await?, 1, "signals, {line}");
        server.drop_database(&source).await?;
        server.drop_database(&target).await?;
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

#[tokio::test]
async fn a_queue_keeps_its_destination_while_a_message_may_have_reached_it_and_takes_another_once_it_is_forgotten() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let upstream = format!("127.0.0.1:{}", server.port);
    let moved = received_by("post", MAIL);
    let swept = sweep(Fault::KilledAfter, 8, async |line| {
        let (source, former) = pair(&server).await?;
        let next = installed(&server, "next", &[local(MAIL)]).await?;
        send(&source, MAIL, "receipt").await?;
        let (port, proxy) = wire::postgres(upstream.clone(), line).await?;
        let relaying = relay(&source, &former, port).spawn();
        line.until_killed(until(&source, DELIVERED)).await.transpose()?;
        drop((relaying.close().await, proxy));
        let refused = schema.define(&source, &moved).await;
        assert_eq!(refused.as_ref().err().and_then(JobsError::code), Some(ErrorCode::WrongQueueKind), "{refused:?} while the former destination may hold the message, {line}");
        relayed(&source, &former).await?;
        send(&source, MAIL, "waiting").await?;
        schema.forget_destination(&source, MAIL).await?;
        schema.define(&source, &moved).await?;
        relayed(&source, &next).await?;
        assert_eq!([received(&former).await?, received(&next).await?], [["receipt"], ["waiting"]], "the former and the next destination, {line}");
        for pool in [&source, &former, &next] {
            server.drop_database(pool).await?;
        }
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

#[rstest]
#[case::same_name(MAIL)]
#[case::new_name("post")]
#[tokio::test]
async fn a_reply_from_a_forgotten_destination_cannot_settle_or_take_a_send_to_its_replacement(#[case] app: &str) -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let ((source, former), schema) = (pair(&server).await?, Schema::default());
    let next = installed(&server, "next", &[local(MAIL)]).await?;
    let old = destination(&source, &former, MAIL).await?;
    let mut open = source.begin().await?;
    let first = schema.send(&mut *open, MAIL, &NewJob::new(&"first")?).await?;
    send(&source, MAIL, "expires at the former destination").await?;
    relayed(&source, &former).await?;
    open.commit().await?;
    expire_messages(&source).await?;
    let batch = sqlx::query_scalar::<_, String>("SELECT batch::text FROM jobs.next_batch($1::json, NULL)").bind(&old).fetch_one(&source).await?;
    let reply = sqlx::query_scalar::<_, String>("SELECT jobs.accept_messages($1::json)::text").bind(batch).fetch_one(&former).await?;
    replace_destination(&source, app).await?;
    let second = send(&source, MAIL, "second").await?;
    let stale = sqlx::query_scalar::<_, Option<String>>("SELECT batch::text FROM jobs.next_batch($1::json, $2::json)").bind(old).bind(reply).fetch_one(&source).await?;
    relayed(&source, &next).await?;
    let delivered = sqlx::query_scalar::<_, Uuid>("SELECT id FROM jobs.job ORDER BY visible_at, id").fetch_all(&next).await?;
    assert_eq!((stale, delivered), (None, vec![first, second]));
    for pool in [&source, &former, &next] {
        server.drop_database(pool).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_refused_destination_holds_back_its_own_messages_and_a_second_relay_takes_over() -> Result<(), Box<dyn Error>> {
    const TEXTS: &str = "texts";
    let server = SharedServer::of_this_run()?;
    let source = installed(&server, "source", &[remote(MAIL), received_by(TEXTS, TEXTS)]).await?;
    let (mail, texts) = (installed(&server, "mail", &[local(MAIL)]).await?, installed(&server, "texts", &[local(TEXTS)]).await?);
    let relay = |password: &str| {
        let relay = OutboxRelay::new(reached(&source).application_name("relay"), Schema::default());
        let relay = relay.with_destination(MAIL.to_owned(), reached(&mail), Schema::default());
        relay.with_destination(TEXTS.to_owned(), reached(&texts).password(password), Schema::default())
    };
    let first = relay("refused").spawn();
    let mut failures = first.failures();
    send(&source, TEXTS, "held back").await?;
    let failed = failures.wait_for(|held| !held.is_empty()).await?.keys().cloned().collect::<Vec<_>>();
    assert_eq!(failed, [TEXTS], "destinations that failed, where one refuses its login");
    send(&source, MAIL, "beside it").await?;
    until(&mail, "EXISTS (SELECT FROM jobs.job)").await?;

    let second = relay(PASSWORD).spawn();
    until(&source, "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND query LIKE 'SELECT pg_try_advisory_lock%')").await?;
    let left = first.close().await;
    assert_eq!(left.len(), 1, "a closed relay returns what it could not deliver: {left:?}");
    until(&source, DELIVERED).await?;
    assert_eq!((received(&texts).await?, second.failures().borrow().len()), (vec!["held back".to_owned()], 0), "messages and failures after the second relay took over");
    drop(second.close().await);
    for pool in [&source, &mail, &texts] {
        server.drop_database(pool).await?;
    }
    Ok(())
}

#[tokio::test]
async fn messages_wait_while_their_destination_holds_deliveries_back_and_arrive_once_it_lets_go() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (source, target) = pair(&server).await?;
    let relaying = relay(&source, &target, server.port.get()).spawn();
    let mut failures = relaying.failures();
    send(&source, MAIL, "before").await?;
    until(&source, DELIVERED).await?;
    let mut holding = target.begin().await?;
    Schema::default().hold_deliveries(&mut holding).await?;
    send(&source, MAIL, "meanwhile").await?;
    let refused = failures.wait_for(|held| !held.is_empty()).await?.values().map(JobsError::code).collect::<Vec<_>>();
    assert_eq!((refused, received(&target).await?), (vec![Some(ErrorCode::Unavailable)], vec!["before".to_owned()]), "failures and messages while deliveries are held back");
    holding.rollback().await?;
    until(&source, DELIVERED).await?;
    assert_eq!(received(&target).await?, ["before", "meanwhile"]);
    drop(relaying.close().await);
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_running_relay_reports_a_queue_without_a_login_and_follows_it_to_its_next_destination() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (source, target) = (installed(&server, "source", &[received_by("texts", MAIL)]).await?, installed(&server, "target", &[local(MAIL)]).await?);
    let relaying = relay(&source, &target, server.port.get()).spawn();
    let mut failures = relaying.failures();
    let waiting = failures.wait_for(|held| !held.is_empty()).await?.clone().into_iter().collect::<Vec<_>>();
    assert_matches!(waiting.as_slice(), [(destination, JobsError::UnknownDestination { queues, .. })] if destination == "texts" && *queues == [MAIL]);
    for (app, message) in [(MAIL, "original"), (MAIL, "replacement"), ("post", "moved")] {
        replace_destination(&source, app).await?;
        send(&source, MAIL, message).await?;
        until(&source, DELIVERED).await?;
    }
    assert_eq!(received(&target).await?, ["original", "replacement", "moved"]);
    failures.wait_for(BTreeMap::is_empty).await?;
    drop(relaying.close().await);
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

// --- [RESTORES]

#[tokio::test]
async fn a_later_receipt_cannot_cover_an_earlier_acknowledgment_on_another_receiver_history() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let ((source, target), schema) = (pair(&server).await?, Schema::default());
    let job = NewJob::new(&"paid")?.with_key("order".to_owned());
    let first = schema.send(&source, MAIL, &job).await?;
    schema.send(&source, MAIL, &job).await?;
    relayed(&source, &target).await?;
    let sender = schema.relay_progress(&mut *source.acquire().await?).await?;
    let live = schema.relay_progress(&mut *target.acquire().await?).await?;
    sqlx::query("DELETE FROM jobs.inbox WHERE id = $1").bind(first).execute(&target).await?;
    let receiver = schema.relay_progress(&mut *target.acquire().await?).await?;
    let [complete, lacking] = [&live, &receiver]
        .map(|restored| BTreeMap::from([("source".to_owned(), Participant { live: sender.clone(), restored: None }), (MAIL.to_owned(), Participant { live: live.clone(), restored: Some(restored) })]));
    assert_matches!(conflicts(&complete).as_slice(), [], "restoring the receiver with both receipts for one job");
    assert_eq!(conflicts(&lacking), [(MAIL, Conflict::Outdated), ("source", Conflict::Unreconciled { queue: MAIL })], "restoring it without the receipt of {first}");
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_late_commit_excludes_an_earlier_archive_but_can_recover_its_own_lost_reply() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let ((source, target), schema) = (pair(&server).await?, Schema::default());
    let mut open = source.begin().await?;
    let delayed = schema.send(&mut *open, MAIL, &NewJob::new(&"held")?).await?;
    let early = send(&source, MAIL, "early").await?;
    relayed(&source, &target).await?;
    expire_messages(&source).await?;
    let archive = schema.relay_progress(&mut *source.acquire().await?).await?;
    let peer = destination(&source, &target, MAIL).await?;
    let next = || sqlx::query_scalar::<_, Option<String>>("SELECT batch::text FROM jobs.next_batch($1::json, NULL)").bind(&peer).fetch_one(&source);
    let pruning = next().await?;
    sqlx::query("SELECT jobs.accept_messages($1::json) WHERE $1::json IS NOT NULL").bind(pruning).execute(&target).await?;
    open.commit().await?;
    let sender = schema.relay_progress(&mut *source.acquire().await?).await?;
    let batch = next().await?.ok_or("the late commit was not forwarded")?;
    sqlx::query("SELECT jobs.accept_messages($1::json)").bind(batch).execute(&target).await?;
    let receiver = schema.relay_progress(&mut *target.acquire().await?).await?;
    let [archived, current] = [&archive, &sender].map(|restored| {
        BTreeMap::from([("source".to_owned(), Participant { live: sender.clone(), restored: Some(restored) }), (MAIL.to_owned(), Participant { live: receiver.clone(), restored: None })])
    });
    assert_eq!(conflicts(&archived), [("source", Conflict::Unreconciled { queue: MAIL })], "only the receiver saw {delayed} reach its destination");
    assert_matches!(conflicts(&current).as_slice(), [], "restoring what holds {delayed} without its reply");
    relayed(&source, &target).await?;
    let delivered = sqlx::query_scalar::<_, Uuid>("SELECT id FROM jobs.job ORDER BY visible_at, id").fetch_all(&target).await?;
    assert_eq!(delivered, [early, delayed]);
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_sender_rewound_past_a_pruned_receipt_leaves_the_repeat_for_resolution() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let ((source, target), schema) = (pair(&server).await?, Schema::default());
    let original = send(&source, MAIL, "paid").await?;
    taken_back(&server, &source, async || {
        relayed(&source, &target).await?;
        sqlx::query("DELETE FROM jobs.job").execute(&target).await?;
        expire_messages(&source).await?;
        let relaying = relay(&source, &target, server.port.get()).spawn();
        until(&target, "NOT EXISTS (SELECT FROM jobs.inbox)").await?;
        drop(relaying.close().await);
        Ok(())
    })
    .await?;
    let later = send(&source, MAIL, "later").await?;
    relayed(&source, &target).await?;
    let held = schema.conflicts(&source, MAIL, NonZero::<u16>::MAX, None).await?;
    let delivered = sqlx::query_scalar::<_, Uuid>("SELECT id FROM jobs.job").fetch_all(&target).await?;
    assert_eq!((held.iter().map(|message| message.id).collect::<Vec<_>>(), delivered), (vec![original], vec![later]));
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_restored_destination_receives_what_it_lost_and_nothing_it_had_finished() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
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
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_copy_in_place_of_a_receiver_takes_what_waits_and_nothing_its_predecessor_handled() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (source, former) = pair(&server).await?;
    send(&source, MAIL, "handled").await?;
    relayed(&source, &former).await?;
    send(&source, MAIL, "waiting").await?;
    let copy = installed(&server, "copy", &[local(MAIL)]).await?;
    let mut forking = copy.begin().await?;
    Schema::default().fork(&mut forking, History::Keep).await?;
    forking.commit().await?;
    relayed(&source, &copy).await?;
    send(&source, MAIL, "later").await?;
    relayed(&source, &copy).await?;
    assert_eq!(received(&copy).await?, ["waiting", "later"]);
    server.drop_database(&source).await?;
    server.drop_database(&former).await?;
    server.drop_database(&copy).await?;
    Ok(())
}

#[tokio::test]
async fn restoring_the_sender_repeats_only_messages_without_a_retained_key() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (source, target) = pair(&server).await?;
    send(&source, ORDERS, "order").await?;
    let messages = [NewJob::new(&"receipt")?.with_key("order".to_owned()).with_key_retention(PositiveDuration::week()), NewJob::new(&"invoice")?];
    let handled = async || {
        let worker = Postgres::new(source.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig::default());
        let stop = tokio_util::sync::CancellationToken::new();
        let run = worker.run(NonZero::<u16>::MIN, stop.cancelled(), async |delivery| {
            let sent = delivery.complete_in_transaction(async |connection| Schema::default().send_batch(connection, messages.iter().map(|job| (MAIL, job))).await.map(drop));
            let outcome = sent.await.map_or(Outcome::Failed { reason: None }, |()| Outcome::Completed);
            stop.cancel();
            outcome
        });
        run.await?;
        relayed(&source, &target).await
    };
    taken_back(&server, &source, handled).await?;
    let receiver = Postgres::new(target.clone(), Schema::default()).queue(MAIL.to_owned(), WorkerConfig::default());
    for _ in &messages {
        work(&receiver).await?.complete(Outcome::Completed).await?;
    }
    handled().await?;
    let mut delivered = received(&target).await?;
    delivered.sort_unstable();
    assert_eq!(delivered, ["invoice", "invoice", "receipt"], "the receiver held the key after completing the first batch");
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

// --- [CONFLICTS]

#[rstest]
#[case::requeued(ConflictResolution::Requeue, &["sent", "later", "changed"])]
#[case::discarded(ConflictResolution::Discard, &["sent", "later"])]
#[tokio::test]
async fn a_message_changed_after_its_receipt_waits_for_its_resolution_and_blocks_no_other(#[case] resolution: ConflictResolution, #[case] arrived: &[&str]) -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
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
    let conflicts = schema.conflicts(&source, MAIL, NonZero::<u16>::MAX, None).await?;
    let held = conflicts.iter().map(|held| (held.id, held.payload.get().to_owned())).collect::<BTreeMap<_, _>>();
    assert_eq!(held, BTreeMap::from([(id, r#""changed""#.to_owned())]), "messages whose content differs from their receipt");
    let unknown = schema.resolve_conflict(&source, "unknown", id, resolution).await;
    assert_eq!(unknown.err().and_then(|error| error.code()), Some(ErrorCode::UnknownQueue), "a conflict of a queue this database lacks");
    let resolved = [schema.resolve_conflict(&source, MAIL, id, resolution).await?, schema.resolve_conflict(&source, MAIL, id, resolution).await?];
    assert_eq!(resolved, [true, false], "a conflict is resolved once");
    relayed(&source, &target).await?;
    assert_eq!(received(&target).await?, arrived, "after {resolution:?}");
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_queue_defined_after_its_messages_receives_them() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (source, target) = (installed(&server, "source", &[remote(MAIL)]).await?, installed(&server, "target", &[]).await?);
    let relaying = relay(&source, &target, server.port.get()).spawn();
    send(&source, MAIL, "early").await?;
    until(&target, "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND query LIKE 'SELECT missing, receiver FROM jobs.receiver%')").await?;
    Schema::default().define(&target, &local(MAIL)).await?;
    until(&source, DELIVERED).await?;
    assert_eq!(received(&target).await?, ["early"]);
    drop(relaying.close().await);
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}
