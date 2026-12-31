use core::assert_matches;
use core::error::Error;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use rstest::rstest;
use sqlx::postgres::PgConnectOptions;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;
use zirbana_faults::{Fault, sweep, wire};
use zirbana_jobs::postgres::ConflictResolution::{self, Discard, Requeue};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::restoration::{Conflict, Participant, SentMessage, conflicts};
use zirbana_jobs::postgres::schema::{History, QueueDefinition, QueueLocation, Schema};
use zirbana_jobs::{ErrorCode, JobsError, NewJob, Pause, PositiveDuration, Postgres, SignalResult, WorkerConfig};
use zirbana_jobs_tests::postgres::{created, installed, local, receiver, remote, trusted};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{Database, PASSWORD, SharedServer, replicated_server, sqlstate, until};

use self::Event::{Archived, Changed, Copied, Exchanged, Keyed, Resolved, Restored, Sent, Weeks};
use self::Side::{Receiver, Sender};
use crate::{decode, seconds};

// --- [FIXTURES] ------------------------------------------------------------------------

const MAIL: &str = "mail";
const TEXTS: &str = "texts";
const DELIVERED: &str = "NOT EXISTS (SELECT FROM jobs.outbox WHERE acknowledged_at IS NULL AND conflicted_at IS NULL)";

struct Pair {
    source: Database,
    target: Database,
}

impl Pair {
    async fn of(sent: &[QueueDefinition], stored: &[QueueDefinition]) -> Result<Self, Box<dyn Error>> {
        let server = SharedServer::of_this_run()?;
        Ok(Self { source: installed(&server, "source", sent).await?, target: installed(&server, "target", stored).await? })
    }

    async fn open() -> Result<Self, Box<dyn Error>> { Self::of(&[remote(MAIL)], &[local(MAIL)]).await }

    async fn send(&self, queue: &str, payload: &str) -> Result<Uuid, Box<dyn Error>> { send(&self.source.pool, queue, payload).await }

    async fn received(&self) -> Result<Vec<String>, sqlx::Error> { received(&self.target.pool).await }

    fn relay(&self) -> OutboxRelay { relay(&self.source.pool, &self.target.pool, self.source.server.port.get()) }

    async fn relayed(&self) -> Result<(), Box<dyn Error>> { relayed(&self.source.pool, &self.target.pool).await }

    async fn delivered(&self) -> Result<(), Box<dyn Error>> { until(&self.source.pool, DELIVERED).await }

    fn side(&self, side: Side) -> &Database {
        match side {
            Sender => &self.source,
            Receiver => &self.target,
        }
    }

    async fn copy(&self, side: Side) -> Result<(), sqlx::Error> {
        let Database { name, server, .. } = self.side(side);
        server.administer(format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false")).await?;
        server.administer(format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'")).await?;
        server.administer(format!("CREATE DATABASE {name}_point TEMPLATE {name}")).await?;
        server.administer(format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true")).await
    }

    async fn undergo(&self, event: Event) -> Result<Vec<String>, Box<dyn Error>> {
        const WEEKS: &str = "UPDATE jobs.installation SET recoverable_since = recoverable_since - interval '14 days';
            UPDATE jobs.queue SET recoverable_since = recoverable_since - interval '14 days';
            UPDATE jobs.outbox SET acknowledged_at = acknowledged_at - interval '14 days', accepted_position = accepted_position - 14 * 86400000000;
            UPDATE jobs.inbox_position SET accepted = accepted - 14 * 86400000000;
            SELECT jobs.delete_expired(ARRAY(SELECT name FROM jobs.queue), 1000)";
        const CHANGE: &str = r#"UPDATE jobs.outbox SET acknowledged_at = NULL, accepted_position = NULL, message = '"changed"',
            digest = jobs.digest(queue, id, signal, key, delay, '"changed"', headers) WHERE signal IS NULL"#;
        let (schema, sender, receiver) = (Schema::default(), &self.source.pool, &self.target.pool);
        let mail = schema.queue(MAIL);
        match event {
            Sent(text) => _ = self.send(MAIL, text).await?,
            Keyed(text) => _ = mail.typed().send(sender, &NewJob::new(&text)?.with_retained_key(text.to_owned(), PositiveDuration::week())).await?,
            Exchanged => {
                schema.define(receiver, &local(MAIL)).await?;
                mail.signal(sender, "exchanged", &1).await?;
                self.relayed().await?;
                return Ok(handled(receiver).await?);
            }
            Weeks =>
                for pool in [sender, receiver] {
                    sqlx::raw_sql(WEEKS).execute(pool).await?;
                },
            Archived(side) => {
                schema.record_recoverable_since(&mut *self.side(side).pool.acquire().await?, Some(Timestamp::now())).await?;
                self.copy(side).await?;
            }
            Copied(side) => self.copy(side).await?,
            Restored(side) => {
                let Database { name, server, .. } = self.side(side);
                server.administer(format!("DROP DATABASE {name} WITH (FORCE)")).await?;
                server.administer(format!("ALTER DATABASE {name}_point RENAME TO {name}")).await?;
            }
            Changed => _ = sqlx::raw_sql(CHANGE).execute(sender).await?,
            Resolved(resolution) =>
                for message in mail.conflicts(sender, NonZero::<u16>::MAX, None).await? {
                    let resolve = async || mail.resolve_conflict(sender, message.id, resolution).await;
                    assert_eq!([resolve().await?, resolve().await?], [true, false], "a conflict is resolved once");
                },
        }
        Ok(Vec::new())
    }
}

#[derive(Debug, Clone, Copy)]
enum Side {
    Sender,
    Receiver,
}

#[derive(Debug, Clone, Copy)]
enum Event {
    Sent(&'static str),
    Keyed(&'static str),
    Exchanged,
    Weeks,
    Archived(Side),
    Copied(Side),
    Restored(Side),
    Changed,
    Resolved(ConflictResolution),
}

fn reached(pool: &PgPool) -> PgConnectOptions { PgConnectOptions::clone(&pool.connect_options()) }

fn relay(source: &PgPool, target: &PgPool, port: u16) -> OutboxRelay {
    OutboxRelay::spawn(reached(source).port(port).into(), [MAIL, "post"].map(|app| (app.to_owned(), reached(target).port(port).into())))
}

async fn relayed(source: &PgPool, target: &PgPool) -> Result<(), Box<dyn Error>> {
    let relaying = relay(source, target, source.connect_options().get_port());
    let delivered = until(source, DELIVERED).await;
    drop(relaying.close().await);
    delivered
}

fn received_by(app: &str, queue: &str) -> QueueDefinition {
    QueueDefinition { location: QueueLocation::Remote { destination: Some(app.to_owned()), receiver: None, is_stream: false }, ..remote(queue) }
}

async fn replace_destination(source: &PgPool, app: &str) -> Result<(), Box<dyn Error>> {
    let (mut replacing, schema) = (source.begin().await?, Schema::default());
    let route = schema.queue(MAIL).find(&mut *replacing).await?.ok_or("a sender")?.route;
    schema.queue(MAIL).forget(&mut *replacing, route).await?;
    schema.define(&mut *replacing, &received_by(app, MAIL)).await?;
    Ok(replacing.commit().await?)
}

async fn handled(target: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query("SELECT jobs.finish(array_agg(id), array_agg('done'::jobs.job_outcome), array_agg(NULL::text)) FROM jobs.job HAVING count(*) > 0").execute(target).await?;
    sqlx::query_scalar("WITH gone AS (DELETE FROM jobs.job RETURNING *) SELECT message #>> '{}' FROM gone ORDER BY enqueued_at, id").fetch_all(target).await
}

async fn send(pool: &PgPool, queue: &str, payload: &str) -> Result<Uuid, Box<dyn Error>> { Ok(Schema::default().queue(queue).typed().send(pool, &NewJob::new(&payload)?).await?) }

async fn received(target: &PgPool) -> Result<Vec<String>, sqlx::Error> { sqlx::query_scalar("SELECT message #>> '{}' FROM jobs.job ORDER BY visible_at, id").fetch_all(target).await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DELIVERY]

#[rstest]
#[tokio::test]
async fn a_committed_send_arrives_once_whichever_answer_its_relay_loses(#[values(Fault::LostReply, Fault::CrashAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let swept = sweep(fault, 8, async |point| {
        let (pair, schema) = (Pair::open().await?, Schema::default());
        let mut undone = pair.source.pool.begin().await?;
        schema.queue(MAIL).typed().send(&mut *undone, &NewJob::new(&"rolled back")?).await?;
        undone.rollback().await?;
        pair.send(MAIL, "now").await?;
        let later = NewJob::new(&"later")?.with_key("order-7".to_owned()).with_delay(seconds(3_600)).with_deadline(seconds(7_200));
        let id = schema.queue(MAIL).typed().send(&pair.source.pool, &later).await?;
        schema.queue(MAIL).signal(&pair.source.pool, "paid", &1).await?;
        let (port, proxy) = wire::postgres(format!("127.0.0.1:{}", pair.source.server.port), point).await?;
        let relaying = relay(&pair.source.pool, &pair.target.pool, port);
        let ended = point.run(pair.delivered()).await.transpose()?;
        drop((relaying.close().await, proxy));
        if ended.is_none() {
            pair.relayed().await?;
        }
        assert_eq!(pair.received().await?, ["now", "later"], "{point}");
        let delayed = "SELECT count(*) FROM jobs.job WHERE least(visible_at - enqueued_at, deadline - visible_at) > interval '59 minutes'";
        let delayed = sqlx::query_scalar::<_, i64>(delayed).fetch_one(&pair.target.pool).await?;
        let signals = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.signal").fetch_one(&pair.target.pool).await?;
        assert_eq!((delayed, signals, schema.queue(MAIL).typed().send(&pair.target.pool, &later).await?), (1, 1, id), "jobs with their delay and deadline, signals and the holder of the key, {point}");
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

#[tokio::test]
async fn a_queue_that_met_its_destination_takes_another_once_it_forgets_the_first() -> Result<(), Box<dyn Error>> {
    let swept = sweep(Fault::CrashAfter, 8, async |point| {
        let (pair, schema, moved) = (Pair::open().await?, Schema::default(), received_by("post", MAIL));
        let Database { pool: next, .. } = &installed(&pair.source.server, "next", &[local(MAIL)]).await?;
        pair.send(MAIL, "receipt").await?;
        let (port, proxy) = wire::postgres(format!("127.0.0.1:{}", pair.source.server.port), point).await?;
        let relaying = relay(&pair.source.pool, &pair.target.pool, port);
        point.run(pair.delivered()).await.transpose()?;
        drop((relaying.close().await, proxy));
        let mut defining = pair.source.pool.begin().await?;
        let has_met = sqlx::query_scalar::<_, bool>("SELECT receiver IS NOT NULL FROM jobs.queue WHERE name = $1 FOR UPDATE").bind(MAIL).fetch_one(&mut *defining).await?;
        let refusal = schema.define(&mut *defining, &moved).await.err().and_then(|refusal| refusal.code());
        defining.rollback().await?;
        assert_eq!(refusal, has_met.then_some(ErrorCode::WrongQueueKind), "once the former destination may hold the message, {point}");
        pair.relayed().await?;
        pair.send(MAIL, "waiting").await?;
        let route = schema.queue(MAIL).find(&pair.source.pool).await?.ok_or("a sender")?.route;
        schema.queue(MAIL).forget(&pair.source.pool, route).await?;
        schema.define(&pair.source.pool, &moved).await?;
        relayed(&pair.source.pool, next).await?;
        assert_eq!([pair.received().await?, received(next).await?], [["receipt"], ["waiting"]], "the former and the next destination, {point}");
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
    let pair = Pair::open().await?;
    let Database { pool: next, .. } = &installed(&pair.source.server, "next", &[local(MAIL)]).await?;
    let former = receiver(&pair.source.pool, &pair.target.pool, MAIL).await?;
    let mut open = pair.source.pool.begin().await?;
    let first = Schema::default().queue(MAIL).typed().send(&mut *open, &NewJob::new(&"first")?).await?;
    pair.send(MAIL, "expires at the former destination").await?;
    pair.relayed().await?;
    open.commit().await?;
    sqlx::raw_sql("UPDATE jobs.outbox SET acknowledged_at = '-infinity' WHERE acknowledged_at IS NOT NULL; SELECT jobs.delete_expired('{mail}', 1000)").execute(&pair.source.pool).await?;
    let batch = sqlx::query_scalar::<_, String>("SELECT batch::text FROM jobs.next_batch($1, $2::json)").bind(MAIL).bind(former).fetch_one(&pair.source.pool).await?;
    let reply = sqlx::query_scalar::<_, String>("SELECT jobs.accept_messages($1::json)::text").bind(batch).fetch_one(&pair.target.pool).await?;
    replace_destination(&pair.source.pool, app).await?;
    let second = pair.send(MAIL, "second").await?;
    let stale = "SELECT coalesce(json_array_length(batch->'messages'), 0) FROM jobs.next_batch($1, $2::json)";
    let stale = sqlx::query_scalar::<_, i32>(stale).bind(MAIL).bind(reply).fetch_one(&pair.source.pool).await?;
    relayed(&pair.source.pool, next).await?;
    let delivered = sqlx::query_scalar::<_, Uuid>("SELECT id FROM jobs.job ORDER BY visible_at, id").fetch_all(next).await?;
    assert_eq!((stale, delivered), (0, vec![first, second]), "messages that follow the late reply, and what the replacement got");
    Ok(())
}

#[tokio::test]
async fn a_signal_sent_before_a_deadline_counts_when_an_outage_delivers_it_afterwards() -> Result<(), Box<dyn Error>> {
    let pair = Pair::open().await?;
    let worker = Postgres::new(pair.target.pool.clone(), Schema::default()).queue(MAIL.to_owned(), WorkerConfig::default());
    send(&pair.target.pool, MAIL, "waits").await?;
    assert_matches!(work(&worker).await?.wait("paid", PositiveDuration::week()).await, Err(Pause::Suspended));
    Schema::default().queue(MAIL).signal(&pair.source.pool, "paid", &1).await?;
    sqlx::query("UPDATE jobs.outbox SET sent_at = sent_at - interval '1 hour'").execute(&pair.source.pool).await?;
    sqlx::query("UPDATE jobs.workflow_step SET deadline = jobs.now() - interval '30 minutes'").execute(&pair.target.pool).await?;
    sqlx::query("UPDATE jobs.job SET visible_at = jobs.now()").execute(&pair.target.pool).await?;
    pair.relayed().await?;
    assert_matches!(work(&worker).await?.wait("paid", PositiveDuration::week()).await?, (_, SignalResult::Signal(_)));
    Ok(())
}

// --- [OBSTACLES]

#[tokio::test]
async fn a_relay_that_cannot_reach_one_destination_leaves_it_to_another_and_goes_on_with_the_rest() -> Result<(), Box<dyn Error>> {
    let pair = Pair::of(&[remote(MAIL), received_by(TEXTS, TEXTS)], &[local(MAIL)]).await?;
    let Database { pool: texts, .. } = &installed(&pair.source.server, "texts", &[local(TEXTS)]).await?;
    let relay = |password: &str| {
        OutboxRelay::spawn(reached(&pair.source.pool).into(), [(MAIL, reached(&pair.target.pool)), (TEXTS, reached(texts).password(password))].map(|(app, login)| (app.to_owned(), login.into())))
    };
    let first = relay("refused");
    pair.send(TEXTS, "held back").await?;
    let failed = first.failures().wait_for(|held| !held.is_empty()).await?.keys().cloned().collect::<Vec<_>>();
    assert_eq!(failed, [TEXTS], "destinations that failed, where one refuses its login");
    pair.send(MAIL, "beside it").await?;
    until(&pair.target.pool, "EXISTS (SELECT FROM jobs.job)").await?;
    let second = relay(PASSWORD);
    pair.delivered().await?;
    assert_eq!(
        (received(texts).await?, second.failures().borrow().len()),
        (vec!["held back".to_owned()], 0),
        "messages and failures of the relay with the right login, while the other one still runs"
    );
    drop(first.close().await);
    pair.send(MAIL, "after it").await?;
    pair.delivered().await?;
    assert_eq!(pair.received().await?, ["beside it", "after it"]);
    drop(second.close().await);
    Ok(())
}

#[tokio::test]
async fn messages_wait_while_their_destination_holds_them_back_and_arrive_once_it_lets_go() -> Result<(), Box<dyn Error>> {
    let pair = Pair::of(&[remote(MAIL), remote(TEXTS)], &[local(MAIL), local(TEXTS)]).await?;
    let relaying = pair.relay();
    pair.send(MAIL, "before").await?;
    pair.delivered().await?;
    let mut changing = pair.target.pool.begin().await?;
    sqlx::query("SELECT FROM jobs.queue WHERE name = $1 FOR UPDATE").bind(MAIL).execute(&mut *changing).await?;
    pair.send(MAIL, "meanwhile").await?;
    pair.send(TEXTS, "beside it").await?;
    until(&pair.target.pool, "EXISTS (SELECT FROM jobs.job WHERE queue = 'texts')").await?;
    assert_eq!(pair.received().await?, ["before", "beside it"], "while a change of one queue is open");
    changing.rollback().await?;
    pair.delivered().await?;
    let mut holding = pair.target.pool.begin().await?;
    Schema::default().hold_deliveries(&mut holding).await?;
    pair.send(MAIL, "held").await?;
    let refused = relaying.failures().wait_for(|held| !held.is_empty()).await?.values().map(JobsError::code).collect::<Vec<_>>();
    assert_eq!((refused, pair.received().await?.len()), (vec![Some(ErrorCode::Unavailable)], 3), "failures and messages while all deliveries are held back");
    holding.rollback().await?;
    pair.delivered().await?;
    assert_eq!(pair.received().await?, ["before", "beside it", "meanwhile", "held"]);
    drop(relaying.close().await);
    Ok(())
}

#[tokio::test]
async fn a_running_relay_names_the_login_or_queue_it_lacks_and_follows_a_queue_to_its_next_destination() -> Result<(), Box<dyn Error>> {
    let pair = Pair::of(&[received_by(TEXTS, MAIL)], &[]).await?;
    let relaying = pair.relay();
    let mut failures = relaying.failures();
    let is_unknown = |held: &BTreeMap<String, JobsError>| matches!(held.get(TEXTS), Some(JobsError::UnknownDestination { queues, .. }) if *queues == [MAIL]);
    failures.wait_for(is_unknown).await?;
    pair.send(MAIL, "waits for a login and a queue").await?;
    relaying.connect(TEXTS.to_owned(), reached(&pair.target.pool).into());
    failures.wait_for(|held| matches!(held.get(TEXTS), Some(JobsError::MissingQueues { queues, .. }) if *queues == [MAIL])).await?;
    Schema::default().define(&pair.target.pool, &local(MAIL)).await?;
    pair.delivered().await?;
    failures.wait_for(BTreeMap::is_empty).await?;
    relaying.disconnect(TEXTS);
    failures.wait_for(is_unknown).await?;
    for (app, message) in [(MAIL, "moved"), (MAIL, "again"), ("post", "elsewhere")] {
        replace_destination(&pair.source.pool, app).await?;
        pair.send(MAIL, message).await?;
        pair.delivered().await?;
    }
    assert_eq!(pair.received().await?, ["waits for a login and a queue", "moved", "again", "elsewhere"]);
    failures.wait_for(BTreeMap::is_empty).await?;
    drop(relaying.close().await);
    Ok(())
}

#[tokio::test]
async fn a_sender_that_met_no_receiver_stores_its_queue_itself_with_the_sends_that_waited() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let Database { pool: source, .. } = &installed(&server, "source", &[remote(MAIL)]).await?;
    send(source, MAIL, "before").await?;
    let mut changing = source.begin().await?;
    let changer = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut *changing).await?;
    schema.define(&mut *changing, &local(MAIL)).await?;
    let committing = async {
        until(source, format!("EXISTS (SELECT FROM pg_stat_activity WHERE {changer} = ANY(pg_blocking_pids(pid)))")).await?;
        Ok::<_, Box<dyn Error>>(changing.commit().await?)
    };
    let (sent, committed) = tokio::join!(send(source, MAIL, "during"), committing);
    committed?;
    sent?;
    let left = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.outbox").fetch_one(source).await?;
    assert_eq!((received(source).await?, left), (vec!["before".to_owned(), "during".to_owned()], 0), "jobs, and messages that still wait for a relay");
    Ok(())
}

// --- [IDENTITY]

#[tokio::test]
async fn a_database_forked_during_a_session_gets_no_message_until_its_sender_is_told() -> Result<(), Box<dyn Error>> {
    let pair = Pair::open().await?;
    let relaying = pair.relay();
    pair.send(MAIL, "handled").await?;
    pair.delivered().await?;
    let mut forking = pair.target.pool.begin().await?;
    Schema::default().fork(&mut forking, History::Keep).await?;
    forking.commit().await?;
    pair.send(MAIL, "waiting").await?;
    relaying.failures().wait_for(|held| matches!(held.get(MAIL), Some(JobsError::UnexpectedReceiver { queues, .. }) if *queues == [MAIL])).await?;
    assert_eq!(pair.received().await?, Vec::<String>::new(), "what the copy took for its original");
    replace_destination(&pair.source.pool, MAIL).await?;
    pair.send(MAIL, "later").await?;
    pair.delivered().await?;
    assert_eq!(pair.received().await?, ["waiting", "later"], "what the copy takes once it stands in place of the original");
    drop(relaying.close().await);
    Ok(())
}

#[tokio::test]
async fn a_standby_takes_no_message_and_has_none_sent_again() -> Result<(), Box<dyn Error>> {
    let [main, standby] = replicated_server()?;
    let (source, target, follower) = (created(main, "source", &remote(MAIL)).await?, created(main, "target", &local(MAIL)).await?, trusted(standby, "target"));
    send(&source, MAIL, "handled").await?;
    relayed(&source, &target).await?;
    until(&follower, "EXISTS (SELECT FROM jobs.job)").await?;
    assert_eq!(sqlstate(receiver(&source, &follower, MAIL).await)?.as_deref(), Some("25006"), "a standby asked what it stores");

    let relaying = OutboxRelay::spawn(reached(&source).into(), [(MAIL.to_owned(), reached(&follower).into())]);
    send(&source, MAIL, "waiting").await?;
    let refused = relaying.failures().wait_for(|held| !held.is_empty()).await?.values().map(JobsError::code).collect::<Vec<_>>();
    let open = sqlx::query_scalar::<_, String>("SELECT message #>> '{}' FROM jobs.outbox WHERE acknowledged_at IS NULL").fetch_all(&source).await?;
    assert_eq!((refused, open), (vec![Some(ErrorCode::Unavailable)], vec!["waiting".to_owned()]), "failures, and messages without an acceptance");
    relaying.connect(MAIL.to_owned(), reached(&target).into());
    until(&source, DELIVERED).await?;
    assert_eq!(received(&target).await?, ["handled", "waiting"], "once the name leads to the writer");
    drop(relaying.close().await);
    Ok(())
}

// --- [RESTORES]

#[rstest]
#[case::a_sender_repeats_nothing_that_its_archives_reach(&[Sent("paid"), Archived(Sender), Exchanged, Weeks, Exchanged, Restored(Sender), Exchanged], &["paid"], &[])]
#[case::an_older_sender_sets_it_aside(&[Sent("paid"), Copied(Sender), Sent("lost"), Exchanged, Weeks, Exchanged, Restored(Sender), Sent("later"), Exchanged], &["paid", "lost", "later"], &["paid"])]
#[case::a_sender_repeats_what_it_is_told_to(&[Sent("paid"), Copied(Sender), Exchanged, Weeks, Exchanged, Restored(Sender), Exchanged, Resolved(Requeue), Exchanged], &["paid", "paid"], &[])]
#[case::work_that_runs_again_repeats_what_has_no_key(&[Copied(Sender), Keyed("a"), Sent("b"), Exchanged, Restored(Sender), Keyed("a"), Sent("b"), Exchanged], &["a", "b", "b"], &[])]
#[case::a_receiver_gets_what_it_lost_alone(&[Sent("had"), Exchanged, Copied(Receiver), Sent("lost"), Exchanged, Restored(Receiver), Sent("later"), Exchanged], &["had", "lost", "lost", "later"], &[])]
#[case::a_receiver_gets_what_it_lost_with_its_queue(&[Copied(Receiver), Sent("lost"), Exchanged, Restored(Receiver), Exchanged], &["lost", "lost"], &[])]
#[case::a_receiver_gets_what_its_archives_can_lose(&[Archived(Receiver), Sent("lost"), Exchanged, Weeks, Restored(Receiver), Exchanged], &["lost", "lost"], &[])]
#[case::a_receiver_from_an_older_copy_gets_nothing_past_its_retention(&[Copied(Receiver), Sent("lost"), Exchanged, Weeks, Restored(Receiver), Exchanged], &["lost"], &[])]
#[case::a_message_unlike_its_receipt_blocks_no_other(&[Sent("sent"), Exchanged, Changed, Sent("later"), Exchanged], &["sent", "later"], &["changed"])]
#[case::a_message_unlike_its_receipt_can_be_dropped(&[Sent("sent"), Exchanged, Changed, Exchanged, Resolved(Discard), Exchanged], &["sent"], &[])]
#[tokio::test]
async fn messages_after_a_restore_or_a_conflict(#[case] events: &[Event], #[case] arrived: &[&str], #[case] aside: &[&str]) -> Result<(), Box<dyn Error>> {
    let (pair, mut received) = (Pair::of(&[remote(MAIL)], &[]).await?, Vec::new());
    for &event in events {
        received.extend(pair.undergo(event).await?);
    }
    let held = Schema::default().queue(MAIL).conflicts(&pair.source.pool, NonZero::<u16>::MAX, None).await?;
    let held = held.iter().map(|message| decode(message.payload.get())).collect::<Result<Vec<String>, _>>()?;
    assert_eq!(received, arrived, "messages in the order the receiver handled them");
    assert_eq!(held, aside, "messages that wait for a decision at the sender");
    Ok(())
}

#[tokio::test]
async fn a_failover_that_lacks_a_late_commit_tells_apart_who_knows_its_messages() -> Result<(), Box<dyn Error>> {
    let (pair, schema) = (Pair::open().await?, Schema::default());
    let progress = async |database: &Database| Ok::<_, Box<dyn Error>>(schema.relay_progress(&mut *database.pool.acquire().await?, None).await?.ok_or("a job schema")?);
    pair.send(MAIL, "before").await?;
    pair.relayed().await?;
    let mut open = pair.source.pool.begin().await?;
    let late = schema.queue(MAIL).typed().send(&mut *open, &NewJob::new(&"late")?).await?;
    let transaction = sqlx::query_scalar::<_, i64>("SELECT pg_current_xact_id()::xid::text::bigint").fetch_one(&mut *open).await?;
    let early = pair.send(MAIL, "early").await?;
    pair.relayed().await?;
    let copy = progress(&pair.source).await?;
    open.commit().await?;
    pair.relayed().await?;
    let (former, receiver) = (progress(&pair.source).await?, progress(&pair.target).await?);
    let homes = BTreeMap::from([(MAIL.to_owned(), "target")]);
    let replacing = |copy| BTreeMap::from([("source", Participant::Restored { former: Some(former.clone()), copy: Some(copy) }), ("target", Participant::Serving(receiver.clone()))]);
    let (behind, current) = (replacing(&copy), replacing(&former));
    assert_eq!(conflicts(&behind, &homes), [(&"source", Conflict::Unsent { queue: MAIL, receiver: &"target", positions: iter::once(2..=2).collect() })]);
    assert_eq!(conflicts(&current, &homes), [], "replacing the primary by one that has the message");

    let waiting = pair.send(MAIL, "waiting").await?;
    let sent = sqlx::query_scalar::<_, Json<SentMessage>>(AssertSqlSafe(schema.sent_since_statement(&[transaction.try_into()?]))).fetch_all(&pair.source.pool).await?;
    let sent = sent.into_iter().map(|Json(message)| message.id).collect::<Vec<_>>();
    assert_eq!(sent, [late, early, waiting], "messages that changed since that transaction began");
    let known = async |database: &Database| schema.known_messages(&mut *database.pool.acquire().await?, None, copy.origin, &sent).await;
    assert_eq!([known(&pair.target).await?, known(&pair.source).await?], [BTreeSet::from([late, early]), BTreeSet::from([late, early, waiting])].map(Some), "what the receiver and the sender know");
    Ok(())
}

// --- [CONFLICTS]

#[tokio::test]
async fn a_conflict_stays_in_sight_after_its_queue_moved_into_the_database_of_its_sender() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let Database { pool: source, .. } = &installed(&server, "source", &[remote(MAIL)]).await?;
    let id = send(source, MAIL, "refused").await?;
    sqlx::query("UPDATE jobs.outbox SET conflicted_at = now(), refusal = 'refused'").execute(source).await?;
    schema.define(source, &local(MAIL)).await?;
    let counted = schema.statistics(source).await?.outboxes.into_iter().map(|outbox| (outbox.queue, outbox.conflicts)).collect::<Vec<_>>();
    assert_eq!((counted, received(source).await?), (vec![(MAIL.to_owned(), 1)], Vec::new()), "conflicts in the statistics, and jobs");
    assert!(schema.queue(MAIL).resolve_conflict(source, id, Requeue).await?, "a conflict of a stored queue");
    assert_eq!((received(source).await?, schema.statistics(source).await?.outboxes.len()), (vec!["refused".to_owned()], 0), "jobs once it is resolved, and outboxes left");
    Ok(())
}
