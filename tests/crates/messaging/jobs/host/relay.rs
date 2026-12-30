use core::assert_matches;
use core::error::Error;
use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use sqlx::postgres::PgConnectOptions;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;
use zirbana_faults::{Fault, sweep, wire};
use zirbana_jobs::postgres::restoration::{Conflict, Participant, SentMessage, conflicts};
use zirbana_jobs::postgres::schema::{History, QueueDefinition, QueueLocation, Schema};
use zirbana_jobs::postgres::{ConflictResolution, OutboxRelay};
use zirbana_jobs::{ErrorCode, JobsError, NewJob, Outcome, Pause, PositiveDuration, Postgres, SignalResult, WorkerConfig};
use zirbana_jobs_tests::postgres::{created, installed, local, receiver, remote, trusted};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{PASSWORD, SharedServer, replicated_server, sqlstate, until};

// --- [FIXTURES] ------------------------------------------------------------------------

const MAIL: &str = "mail";
const ORDERS: &str = "orders";
const EXPIRE: &str = "SELECT jobs.delete_expired(ARRAY(SELECT name FROM jobs.queue), 1000)";
const DELIVERED: &str = "NOT EXISTS (SELECT FROM jobs.outbox WHERE acknowledged_at IS NULL AND conflicted_at IS NULL)";

fn reached(pool: &PgPool) -> PgConnectOptions { PgConnectOptions::clone(&pool.connect_options()) }

fn relay(source: &PgPool, target: &PgPool, port: u16) -> OutboxRelay {
    let relay = OutboxRelay::new(reached(source).port(port), Schema::default());
    [MAIL, "post"].into_iter().fold(relay, |relay, app| relay.with_destination(app.to_owned(), reached(target).port(port), Schema::default()))
}

fn received_by(app: &str, queue: &str) -> QueueDefinition {
    QueueDefinition { location: QueueLocation::Remote { destination: Some(app.to_owned()), receiver: None, is_stream: false }, ..remote(queue) }
}

async fn replace_destination(source: &PgPool, app: &str) -> Result<(), Box<dyn Error>> {
    let schema = Schema::default();
    let mut replacing = source.begin().await?;
    schema.queue(MAIL).forget_destination(&mut *replacing).await?;
    schema.define(&mut *replacing, &received_by(app, MAIL)).await?;
    Ok(replacing.commit().await?)
}

async fn expire_messages(source: &PgPool, queue: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE jobs.outbox SET acknowledged_at = '-infinity' WHERE acknowledged_at IS NOT NULL AND queue = $1").bind(queue).execute(source).await?;
    sqlx::query(EXPIRE).execute(source).await.map(drop)
}

async fn relayed(source: &PgPool, target: &PgPool) -> Result<(), Box<dyn Error>> {
    let relaying = relay(source, target, source.connect_options().get_port()).spawn();
    let delivered = until(source, DELIVERED).await;
    drop(relaying.close().await);
    delivered
}

async fn send(pool: &PgPool, queue: &str, payload: &str) -> Result<Uuid, Box<dyn Error>> { Ok(Schema::default().queue(queue).typed().send(pool, &NewJob::new(&payload)?).await?) }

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
async fn a_committed_send_arrives_once_whichever_answer_its_relay_loses(#[values(Fault::LostReply, Fault::CrashAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let upstream = format!("127.0.0.1:{}", server.port);
    let swept = sweep(fault, 8, async |point| {
        let (source, target) = pair(&server).await?;
        let mut undone = source.begin().await?;
        Schema::default().queue(MAIL).typed().send(&mut *undone, &NewJob::new(&"rolled back")?).await?;
        undone.rollback().await?;
        for payload in ["first", "second"] {
            send(&source, MAIL, payload).await?;
        }
        Schema::default().queue(MAIL).signal(&source, "paid", &1).await?;
        let (port, proxy) = wire::postgres(upstream.clone(), point).await?;
        let relaying = relay(&source, &target, port).spawn();
        let ended = point.run(until(&source, DELIVERED)).await.transpose()?;
        drop((relaying.close().await, proxy));
        if ended.is_none() {
            relayed(&source, &target).await?;
        }
        assert_eq!(received(&target).await?, ["first", "second"], "{point}");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.signal").fetch_one(&target).await?, 1, "signals, {point}");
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
    let swept = sweep(Fault::CrashAfter, 8, async |point| {
        let (source, former) = pair(&server).await?;
        let next = installed(&server, "next", &[local(MAIL)]).await?;
        send(&source, MAIL, "receipt").await?;
        let (port, proxy) = wire::postgres(upstream.clone(), point).await?;
        let relaying = relay(&source, &former, port).spawn();
        point.run(until(&source, DELIVERED)).await.transpose()?;
        drop((relaying.close().await, proxy));
        let mut defining = source.begin().await?;
        let has_met = sqlx::query_scalar::<_, bool>("SELECT receiver IS NOT NULL FROM jobs.queue WHERE name = $1 FOR UPDATE").bind(MAIL).fetch_one(&mut *defining).await?;
        let answer = schema.define(&mut *defining, &moved).await;
        match &answer {
            Ok(()) => defining.commit().await?,
            Err(_) => defining.rollback().await?,
        }
        assert_eq!(answer.as_ref().err().and_then(JobsError::code), has_met.then_some(ErrorCode::WrongQueueKind), "{answer:?} once the former destination may hold the message, {point}");
        relayed(&source, &former).await?;
        send(&source, MAIL, "waiting").await?;
        schema.queue(MAIL).forget_destination(&source).await?;
        schema.define(&source, &moved).await?;
        relayed(&source, &next).await?;
        assert_eq!([received(&former).await?, received(&next).await?], [["receipt"], ["waiting"]], "the former and the next destination, {point}");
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
    let old = receiver(&source, &former, MAIL).await?;
    let mut open = source.begin().await?;
    let first = schema.queue(MAIL).typed().send(&mut *open, &NewJob::new(&"first")?).await?;
    send(&source, MAIL, "expires at the former destination").await?;
    relayed(&source, &former).await?;
    open.commit().await?;
    expire_messages(&source, MAIL).await?;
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
async fn a_relay_that_cannot_reach_one_destination_leaves_it_to_another_and_goes_on_with_the_rest() -> Result<(), Box<dyn Error>> {
    const TEXTS: &str = "texts";
    let server = SharedServer::of_this_run()?;
    let source = installed(&server, "source", &[remote(MAIL), received_by(TEXTS, TEXTS)]).await?;
    let (mail, texts) = (installed(&server, "mail", &[local(MAIL)]).await?, installed(&server, "texts", &[local(TEXTS)]).await?);
    let relay = |password: &str| {
        let relay = OutboxRelay::new(reached(&source), Schema::default()).with_destination(MAIL.to_owned(), reached(&mail), Schema::default());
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
    until(&source, DELIVERED).await?;
    assert_eq!(
        (received(&texts).await?, second.failures().borrow().len()),
        (vec!["held back".to_owned()], 0),
        "messages and failures of the relay with the right login, while the other one still runs"
    );
    drop(first.close().await);
    send(&source, MAIL, "after it").await?;
    until(&source, DELIVERED).await?;
    assert_eq!(received(&mail).await?, ["beside it", "after it"]);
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
async fn a_running_relay_follows_a_queue_to_its_next_destination_and_learns_of_one_it_lacks() -> Result<(), Box<dyn Error>> {
    const TEXTS: &str = "texts";
    let server = SharedServer::of_this_run()?;
    let (source, target) = (installed(&server, "source", &[received_by(TEXTS, MAIL)]).await?, installed(&server, "target", &[local(MAIL)]).await?);
    let relaying = relay(&source, &target, server.port.get()).spawn();
    let mut failures = relaying.failures();
    let is_unknown = |held: &BTreeMap<String, JobsError>| matches!(held.get(TEXTS), Some(JobsError::UnknownDestination { queues, .. }) if *queues == [MAIL]);
    failures.wait_for(is_unknown).await?;
    send(&source, MAIL, "waits for a login").await?;
    relaying.connect(TEXTS.to_owned(), reached(&target), Schema::default());
    until(&source, DELIVERED).await?;
    failures.wait_for(BTreeMap::is_empty).await?;
    relaying.disconnect(TEXTS);
    failures.wait_for(is_unknown).await?;
    for (app, message) in [(MAIL, "moved"), (MAIL, "again"), ("post", "elsewhere")] {
        replace_destination(&source, app).await?;
        send(&source, MAIL, message).await?;
        until(&source, DELIVERED).await?;
    }
    assert_eq!(received(&target).await?, ["waits for a login", "moved", "again", "elsewhere"]);
    failures.wait_for(BTreeMap::is_empty).await?;
    drop(relaying.close().await);
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_batch_for_two_queues_reaches_the_free_one_and_says_that_the_other_is_busy() -> Result<(), Box<dyn Error>> {
    const TEXTS: &str = "texts";
    let server = SharedServer::of_this_run()?;
    let (source, target) = (installed(&server, "source", &[remote(MAIL), remote(TEXTS)]).await?, installed(&server, "target", &[local(MAIL), local(TEXTS)]).await?);
    for queue in [MAIL, TEXTS] {
        send(&source, queue, queue).await?;
    }
    let peer = receiver(&source, &target, MAIL).await?;
    let batch = sqlx::query_scalar::<_, String>("SELECT batch::text FROM jobs.next_batch($1::json, NULL)").bind(peer).fetch_one(&source).await?;
    let mut holding = target.begin().await?;
    sqlx::query("SELECT FROM jobs.queue WHERE name = $1 FOR UPDATE").bind(MAIL).execute(&mut *holding).await?;
    let is_busy = sqlx::query_scalar::<_, bool>("SELECT (jobs.accept_messages($1::json)->>'is_busy')::boolean").bind(&batch).fetch_one(&target).await?;
    assert_eq!((is_busy, received(&target).await?), (true, vec![TEXTS.to_owned()]), "while a change of the other queue is open");
    holding.rollback().await?;
    let is_busy = sqlx::query_scalar::<_, bool>("SELECT (jobs.accept_messages($1::json)->>'is_busy')::boolean").bind(&batch).fetch_one(&target).await?;
    assert_eq!((is_busy, received(&target).await?), (false, vec![TEXTS.to_owned(), MAIL.to_owned()]), "once it is over");
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_signal_sent_before_a_deadline_counts_when_an_outage_delivers_it_afterwards() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let ((source, target), schema) = (pair(&server).await?, Schema::default());
    let worker = Postgres::new(target.clone(), Schema::default()).queue(MAIL.to_owned(), WorkerConfig::default());
    send(&target, MAIL, "waits").await?;
    let suspended = work(&worker).await?.wait("paid", PositiveDuration::week()).await;
    assert_matches!(suspended.err(), Some(Pause::Suspended));
    schema.queue(MAIL).signal(&source, "paid", &1).await?;
    sqlx::query("UPDATE jobs.outbox SET sent_at = sent_at - interval '1 hour'").execute(&source).await?;
    sqlx::query("UPDATE jobs.workflow_step SET deadline = jobs.now() - interval '30 minutes'").execute(&target).await?;
    sqlx::query("UPDATE jobs.job SET visible_at = jobs.now()").execute(&target).await?;
    relayed(&source, &target).await?;
    let (_, answer) = work(&worker).await?.wait("paid", PositiveDuration::week()).await.map_err(|pause| format!("{pause:?}"))?;
    assert_matches!(answer, SignalResult::Signal(_));
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_sender_that_met_no_receiver_can_store_its_queue_itself_with_every_send_that_waits_for_the_change() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let source = installed(&server, "source", &[remote(MAIL)]).await?;
    send(&source, MAIL, "before").await?;
    let (mut changing, mut sending) = (source.begin().await?, source.acquire().await?);
    let pid = "SELECT pg_backend_pid()";
    let [changer, sender] = [sqlx::query_scalar::<_, i32>(pid).fetch_one(&mut *changing).await?, sqlx::query_scalar::<_, i32>(pid).fetch_one(&mut *sending).await?];
    schema.define(&mut *changing, &local(MAIL)).await?;
    let job = NewJob::new(&"during")?;
    let committing = async {
        until(&source, format!("{changer} = ANY(pg_blocking_pids({sender}))")).await?;
        Ok::<_, Box<dyn Error>>(changing.commit().await?)
    };
    let (sent, committed) = tokio::join!(schema.queue(MAIL).typed().send(&mut *sending, &job), committing);
    committed?;
    sent?;
    drop(sending);
    let left = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.outbox").fetch_one(&source).await?;
    assert_eq!((received(&source).await?, left), (vec!["before".to_owned(), "during".to_owned()], 0), "jobs, and messages that still wait for a relay");
    Ok(server.drop_database(&source).await?)
}

// --- [IDENTITY]

#[tokio::test]
async fn a_database_forked_during_a_session_gets_no_message_until_its_sender_is_told() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let ((source, target), schema) = (pair(&server).await?, Schema::default());
    let relaying = relay(&source, &target, server.port.get()).spawn();
    let mut failures = relaying.failures();
    send(&source, MAIL, "handled").await?;
    until(&source, DELIVERED).await?;
    let mut forking = target.begin().await?;
    schema.fork(&mut forking, History::Keep).await?;
    forking.commit().await?;
    send(&source, MAIL, "waiting").await?;
    failures.wait_for(|held| matches!(held.get(MAIL), Some(JobsError::UnexpectedReceiver { queues, .. }) if *queues == [MAIL])).await?;
    assert_eq!(received(&target).await?, Vec::<String>::new(), "what the copy took for its original");
    replace_destination(&source, MAIL).await?;
    send(&source, MAIL, "later").await?;
    until(&source, DELIVERED).await?;
    assert_eq!(received(&target).await?, ["waiting", "later"], "what the copy takes once it stands in place of the original");
    drop(relaying.close().await);
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_standby_takes_no_message_and_has_none_sent_again() -> Result<(), Box<dyn Error>> {
    let [main, standby] = replicated_server()?;
    let (source, target, follower) = (created(main, "source", &remote(MAIL)).await?, created(main, "target", &local(MAIL)).await?, trusted(standby, "target"));
    send(&source, MAIL, "handled").await?;
    relayed(&source, &target).await?;
    until(&follower, "EXISTS (SELECT FROM jobs.job)").await?;
    assert_eq!(sqlstate(receiver(&source, &follower, MAIL).await)?.as_deref(), Some("25006"), "a standby asked what it stores");

    let relaying = OutboxRelay::new(reached(&source), Schema::default()).with_destination(MAIL.to_owned(), reached(&follower), Schema::default()).spawn();
    let mut failures = relaying.failures();
    send(&source, MAIL, "waiting").await?;
    let refused = failures.wait_for(|held| !held.is_empty()).await?.values().map(JobsError::code).collect::<Vec<_>>();
    let open = sqlx::query_scalar::<_, String>("SELECT message #>> '{}' FROM jobs.outbox WHERE acknowledged_at IS NULL").fetch_all(&source).await?;
    assert_eq!((refused, open), (vec![Some(ErrorCode::Unavailable)], vec!["waiting".to_owned()]), "failures, and messages without an acceptance");
    relaying.connect(MAIL.to_owned(), reached(&target), Schema::default());
    until(&source, DELIVERED).await?;
    assert_eq!(received(&target).await?, ["handled", "waiting"], "once the name leads to the writer");
    drop(relaying.close().await);
    Ok(())
}

// --- [RESTORES]

#[tokio::test]
async fn an_archive_from_before_a_late_commit_names_the_message_only_the_receiver_knows() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let ((source, target), schema) = (pair(&server).await?, Schema::default());
    let progress = async |pool: &PgPool| Ok::<_, Box<dyn Error>>(schema.relay_progress(&mut *pool.acquire().await?, None).await?.ok_or("a job schema")?);
    let mut open = source.begin().await?;
    schema.queue(MAIL).typed().send(&mut *open, &NewJob::new(&"held")?).await?;
    send(&source, MAIL, "early").await?;
    relayed(&source, &target).await?;
    let archive = progress(&source).await?;
    open.commit().await?;
    relayed(&source, &target).await?;
    let (former, receiver) = (progress(&source).await?, progress(&target).await?);
    let homes = BTreeMap::from([(MAIL.to_owned(), "target")]);
    let restoring = |copy| BTreeMap::from([("source", Participant::Restored { former: Some(former.clone()), copy: Some(copy) }), ("target", Participant::Serving(receiver.clone()))]);
    let (archived, current) = (restoring(&archive), restoring(&former));
    assert_eq!(conflicts(&archived, &homes), [(&"source", Conflict::Unsent { queue: MAIL, receiver: &"target", positions: iter::once(1..=1).collect() })]);
    assert_eq!(conflicts(&current, &homes), [], "restoring what holds the message");
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn messages_since_a_transaction_are_told_apart_by_who_accepted_them() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let ((source, target), schema) = (pair(&server).await?, Schema::default());
    send(&source, MAIL, "before").await?;
    relayed(&source, &target).await?;
    let mut lost = source.begin().await?;
    let accepted = schema.queue(MAIL).typed().send(&mut *lost, &NewJob::new(&"accepted")?).await?;
    let transaction = sqlx::query_scalar::<_, i64>("SELECT pg_current_xact_id()::xid::text::bigint").fetch_one(&mut *lost).await?;
    lost.commit().await?;
    relayed(&source, &target).await?;
    let waiting = send(&source, MAIL, "waiting").await?;

    let sent = sqlx::query_scalar::<_, Json<SentMessage>>(AssertSqlSafe(schema.sent_since_statement(&[transaction.try_into()?]))).fetch_all(&source).await?;
    let sent = sent.into_iter().map(|Json(message)| message.id).collect::<Vec<_>>();
    assert_eq!(sent, [accepted, waiting], "messages of that transaction and of later ones");
    let origin = schema.relay_progress(&mut *source.acquire().await?, None).await?.ok_or("a job schema")?.origin;
    let known = async |pool: &PgPool| Ok::<_, Box<dyn Error>>(schema.known_messages(&mut *pool.acquire().await?, None, origin, &sent).await?.ok_or("a job schema")?);
    assert_eq!((known(&target).await?, known(&source).await?), ([accepted].into(), [accepted, waiting].into()), "what the receiver and the sender know");
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_sender_keeps_what_either_side_can_still_lose_in_a_restore() -> Result<(), Box<dyn Error>> {
    const DAY: SignedDuration = SignedDuration::from_hours(24);
    let server = SharedServer::of_this_run()?;
    let ((source, target), schema) = (pair(&server).await?, Schema::default());
    send(&source, MAIL, "old").await?;
    relayed(&source, &target).await?;
    let archived = Timestamp::now().checked_sub(DAY * 9)?;
    for (sender, receiver, is_kept) in [(None, Some(archived), true), (Some(archived), None, true), (None, None, false)] {
        schema.record_recoverable_since(&source, sender).await?;
        schema.record_recoverable_since(&target, receiver).await?;
        send(&source, MAIL, "carries the window").await?;
        relayed(&source, &target).await?;
        sqlx::query("UPDATE jobs.outbox SET acknowledged_at = now() - interval '8 days'").execute(&source).await?;
        sqlx::query(EXPIRE).execute(&source).await?;
        let kept = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM jobs.outbox WHERE message #>> '{}' = 'old')").fetch_one(&source).await?;
        assert_eq!(kept, is_kept, "with archives of the sender since {sender:?} and of the receiver since {receiver:?}");
    }
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_sender_rewound_past_pruned_receipts_leaves_the_repeat_for_resolution_and_gives_a_new_message_its_own_number() -> Result<(), Box<dyn Error>> {
    const TEXTS: &str = "texts";
    let server = SharedServer::of_this_run()?;
    let ((source, target), schema) = (pair(&server).await?, Schema::default());
    schema.define(&source, &remote(TEXTS)).await?;
    schema.define(&target, &local(TEXTS)).await?;
    send(&source, TEXTS, "accepted before").await?;
    relayed(&source, &target).await?;
    let original = send(&source, MAIL, "paid").await?;
    taken_back(&server, &source, async || {
        send(&source, MAIL, "lost with its number").await?;
        relayed(&source, &target).await?;
        sqlx::query("DELETE FROM jobs.job").execute(&target).await?;
        expire_messages(&source, MAIL).await?;
        let relaying = relay(&source, &target, server.port.get()).spawn();
        until(&target, "NOT EXISTS (SELECT FROM jobs.inbox WHERE queue = 'mail')").await?;
        drop(relaying.close().await);
        Ok(())
    })
    .await?;
    let later = send(&source, MAIL, "later").await?;
    expire_messages(&source, TEXTS).await?;
    relayed(&source, &target).await?;
    let held = schema.queue(MAIL).conflicts(&source, NonZero::<u16>::MAX, None).await?;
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
async fn a_queue_its_restored_destination_lacks_at_first_receives_what_was_lost_once_it_is_back() -> Result<(), Box<dyn Error>> {
    const TEXTS: &str = "texts";
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let (source, target) = pair(&server).await?;
    schema.define(&source, &remote(TEXTS)).await?;
    taken_back(&server, &target, async || {
        schema.define(&target, &local(TEXTS)).await?;
        send(&source, TEXTS, "lost with its queue").await?;
        relayed(&source, &target).await
    })
    .await?;
    let relaying = relay(&source, &target, server.port.get()).spawn();
    send(&source, MAIL, "beside it").await?;
    until(&target, "EXISTS (SELECT FROM jobs.job)").await?;
    schema.define(&target, &local(TEXTS)).await?;
    until(&target, "(SELECT count(*) = 2 FROM jobs.job)").await?;
    assert_eq!(received(&target).await?, ["beside it", "lost with its queue"]);
    drop(relaying.close().await);
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn restoring_the_sender_repeats_only_messages_without_a_retained_key() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (source, target) = pair(&server).await?;
    send(&source, ORDERS, "order").await?;
    let messages = [NewJob::new(&"receipt")?.with_retained_key("order".to_owned(), PositiveDuration::week()), NewJob::new(&"invoice")?];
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
    sqlx::query(r#"UPDATE jobs.outbox SET acknowledged_at = NULL, accepted_position = NULL, message = '"changed"', digest = jobs.digest(queue, id, signal, key, delay, '"changed"', headers)"#)
        .execute(&source)
        .await?;
    relayed(&source, &target).await?;
    send(&source, MAIL, "later").await?;
    relayed(&source, &target).await?;
    let conflicts = schema.queue(MAIL).conflicts(&source, NonZero::<u16>::MAX, None).await?;
    let held = conflicts.iter().map(|held| (held.id, held.payload.get().to_owned())).collect::<BTreeMap<_, _>>();
    assert_eq!(held, BTreeMap::from([(id, r#""changed""#.to_owned())]), "messages whose content differs from their receipt");
    let unknown = schema.queue("unknown").resolve_conflict(&source, id, resolution).await;
    assert_eq!(unknown.err().and_then(|error| error.code()), Some(ErrorCode::UnknownQueue), "a conflict of a queue this database lacks");
    let resolved = [schema.queue(MAIL).resolve_conflict(&source, id, resolution).await?, schema.queue(MAIL).resolve_conflict(&source, id, resolution).await?];
    assert_eq!(resolved, [true, false], "a conflict is resolved once");
    relayed(&source, &target).await?;
    assert_eq!(received(&target).await?, arrived, "after {resolution:?}");
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}

#[tokio::test]
async fn a_conflict_stays_in_sight_after_its_queue_moved_into_the_database_of_its_sender() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let source = installed(&server, "source", &[remote(MAIL)]).await?;
    let id = send(&source, MAIL, "refused").await?;
    sqlx::query("UPDATE jobs.outbox SET conflicted_at = now(), refusal = 'refused'").execute(&source).await?;
    schema.define(&source, &local(MAIL)).await?;
    let counted = schema.statistics(&source).await?.outboxes.into_iter().map(|outbox| (outbox.queue, outbox.conflicts)).collect::<Vec<_>>();
    assert_eq!((counted, received(&source).await?), (vec![(MAIL.to_owned(), 1)], Vec::new()), "conflicts in the statistics, and jobs");
    assert!(schema.queue(MAIL).resolve_conflict(&source, id, ConflictResolution::Requeue).await?, "a conflict of a stored queue");
    assert_eq!((received(&source).await?, schema.statistics(&source).await?.outboxes.len()), (vec!["refused".to_owned()], 0), "jobs once it is resolved, and outboxes left");
    Ok(server.drop_database(&source).await?)
}

#[tokio::test]
async fn a_queue_defined_after_its_messages_receives_them() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let (source, target) = (installed(&server, "source", &[remote(MAIL)]).await?, installed(&server, "target", &[]).await?);
    let relaying = relay(&source, &target, server.port.get()).spawn();
    send(&source, MAIL, "early").await?;
    relaying.failures().wait_for(|held| matches!(held.get(MAIL), Some(JobsError::MissingQueues { queues, .. }) if *queues == [MAIL])).await?;
    Schema::default().define(&target, &local(MAIL)).await?;
    until(&source, DELIVERED).await?;
    assert_eq!(received(&target).await?, ["early"]);
    drop(relaying.close().await);
    server.drop_database(&source).await?;
    Ok(server.drop_database(&target).await?)
}
