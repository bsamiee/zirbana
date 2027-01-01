use core::assert_matches;
use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use rstest::rstest;
use sqlx::AssertSqlSafe;
use sqlx::types::Json;
use zirbana_faults::{Fault, sweep, wire};
use zirbana_jobs::postgres::ConflictResolution::{self, Discard, Requeue};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::restoration::{Conflict, Participant, SentMessage, conflicts};
use zirbana_jobs::postgres::schema::{History, Schema};
use zirbana_jobs::{CancellationReason, ErrorCode, JobsError, NewJob, PositiveDuration, SignalResult, WorkerConfig};
use zirbana_jobs_tests::postgres::{Jobs, local, relayed_to, remote, trusted};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{PASSWORD, replicated_server, until};

use self::Event::{Archived, Changed, Copied, Exchanged, Keyed, Resolved, Restored, Sent, Weeks};
use self::Side::{Receiver, Sender};
use super::{MAIL, code};
use crate::{decode, seconds};

// --- [VALUES] --------------------------------------------------------------------------

const TEXTS: &str = "texts";

// --- [TYPES] ---------------------------------------------------------------------------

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

struct Exchange {
    sender: Jobs,
    receiver: Jobs,
    copy: Option<Jobs>,
    handled: Vec<String>,
}

impl Exchange {
    async fn undergo(&mut self, event: Event) -> Result<(), Box<dyn Error>> {
        const CHANGE: &str = r#"UPDATE jobs.outbox SET acknowledged_at = NULL, accepted_position = NULL, message = '"changed"',
            digest = jobs.digest(queue, id, signal, key, delay, '"changed"', headers) WHERE signal IS NULL"#;
        let Self { sender, receiver, copy, handled } = self;
        match event {
            Sent(text) => _ = sender.send(MAIL, text).await?,
            Keyed(text) => {
                let keyed = NewJob::new(&text)?.with_retained_key(text.to_owned(), PositiveDuration::week());
                sender.queue(MAIL).typed().send(sender.pool(), &keyed).await?;
            }
            Exchanged => {
                receiver.schema().define(receiver.pool(), &local(MAIL)).await?;
                sender.queue(MAIL).signal(sender.pool(), "exchanged", &1).await?;
                sender.relay([(MAIL, &*receiver)]).await?;
                handled.append(&mut receiver.handled(MAIL).await?);
            }
            Weeks => {
                sender.age(Duration::from_hours(14 * 24)).await?;
                receiver.age(Duration::from_hours(14 * 24)).await?;
            }
            Archived(side) | Copied(side) => {
                let database = match side {
                    Sender => sender,
                    Receiver => receiver,
                };
                if matches!(event, Archived(_)) {
                    database.schema().record_recoverable_since(&mut *database.pool().acquire().await?, Some(Timestamp::now())).await?;
                }
                *copy = Some(database.copy().await?);
            }
            Restored(Sender) => *sender = copy.take().ok_or("a copy of the sender")?,
            Restored(Receiver) => *receiver = copy.take().ok_or("a copy of the receiver")?,
            Changed => sender.execute(CHANGE).await?,
            Resolved(resolution) => {
                let mail = sender.queue(MAIL);
                for message in mail.conflicts(sender.pool(), NonZero::<u16>::MAX, None).await? {
                    let resolve = async || mail.resolve_conflict(sender.pool(), message.id, resolution).await;
                    assert_eq!([resolve().await?, resolve().await?], [true, false], "a conflict is resolved once");
                }
            }
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn delivered(source: &Jobs) -> Result<(), Box<dyn Error>> { until(source.pool(), "NOT EXISTS (SELECT FROM jobs.outbox WHERE acknowledged_at IS NULL AND conflicted_at IS NULL)").await }

async fn replace_destination(source: &Jobs, app: &str) -> Result<(), Box<dyn Error>> {
    let (mut replacing, mail) = (source.pool().begin().await?, source.queue(MAIL));
    let route = mail.find(&mut *replacing).await?.ok_or("a sender")?.route;
    mail.forget(&mut *replacing, route).await?;
    source.schema().define(&mut *replacing, &relayed_to(app, MAIL)).await?;
    Ok(replacing.commit().await?)
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn pair() -> Result<(Jobs, Jobs), Box<dyn Error>> { Ok((Jobs::of(&[remote(MAIL)]).await?, Jobs::of(&[local(MAIL)]).await?)) }

fn relaying(source: &Jobs, target: &Jobs, port: u16) -> OutboxRelay {
    OutboxRelay::spawn(source.login().port(port).into(), [MAIL, "post"].map(|app| (app.to_owned(), target.login().port(port).into())))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DELIVERY]

#[rstest]
#[tokio::test]
async fn a_committed_send_arrives_once_whichever_answer_its_relay_loses(#[values(Fault::LostReply, Fault::CrashAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let swept = sweep(fault, 8, async |point| {
        let ((source, target), schema) = (pair().await?, Schema::default());
        let mail = schema.queue(MAIL);
        let mut undone = source.pool().begin().await?;
        mail.typed().send(&mut *undone, &NewJob::new(&"rolled back")?).await?;
        undone.rollback().await?;
        source.send(MAIL, "now").await?;
        let later = NewJob::new(&"later")?.with_key("order-7".to_owned()).with_delay(seconds(3_600)).with_deadline(seconds(7_200));
        let id = mail.typed().send(source.pool(), &later).await?;
        mail.signal(source.pool(), "paid", &1).await?;
        let (port, proxy) = wire::postgres(format!("127.0.0.1:{}", source.login().get_port()), point).await?;
        let relaying = relaying(&source, &target, port);
        let ended = point.run(delivered(&source)).await.transpose()?;
        drop((relaying.close().await, proxy));
        if ended.is_none() {
            source.relay([(MAIL, &target)]).await?;
        }
        assert_eq!(target.payloads(MAIL).await?, ["now", "later"], "{point}");
        let delayed = target.value::<i64>("SELECT count(*) FROM jobs.job WHERE least(visible_at - enqueued_at, deadline - visible_at) > interval '59 minutes'").await?;
        let signals = target.value::<i64>("SELECT count(*) FROM jobs.signal").await?;
        assert_eq!((delayed, signals, mail.typed().send(target.pool(), &later).await?), (1, 1, id), "jobs with their delay and deadline, signals and the holder of the key, {point}");
        Ok::<_, Box<dyn Error>>(())
    });
    Ok(swept.await.map_err(|broken| broken.to_string())?)
}

#[tokio::test]
async fn a_queue_that_met_its_destination_takes_another_once_it_forgets_the_first() -> Result<(), Box<dyn Error>> {
    let swept = sweep(Fault::CrashAfter, 8, async |point| {
        let ((source, target), next) = (pair().await?, Jobs::of(&[local(MAIL)]).await?);
        source.send(MAIL, "receipt").await?;
        let (port, proxy) = wire::postgres(format!("127.0.0.1:{}", source.login().get_port()), point).await?;
        let relaying = relaying(&source, &target, port);
        point.run(delivered(&source)).await.transpose()?;
        drop((relaying.close().await, proxy));
        let mut defining = source.pool().begin().await?;
        let has_met = sqlx::query_scalar::<_, bool>("SELECT peer IS NOT NULL FROM jobs.queue FOR UPDATE").fetch_one(&mut *defining).await?;
        let refusal = code(source.schema().define(&mut *defining, &relayed_to("post", MAIL)).await);
        defining.rollback().await?;
        assert_eq!(refusal, has_met.then_some(ErrorCode::WrongQueueKind), "once the former destination may hold the message, {point}");
        source.relay([(MAIL, &target)]).await?;
        source.send(MAIL, "waiting").await?;
        replace_destination(&source, "post").await?;
        source.relay([("post", &next)]).await?;
        assert_eq!([target.payloads(MAIL).await?, next.payloads(MAIL).await?], [["receipt"], ["waiting"]], "the former and the next destination, {point}");
        Ok::<_, Box<dyn Error>>(())
    });
    Ok(swept.await.map_err(|broken| broken.to_string())?)
}

#[tokio::test]
async fn a_reply_from_a_forgotten_destination_cannot_settle_or_take_a_send_to_its_replacement() -> Result<(), Box<dyn Error>> {
    let ((source, target), next) = (pair().await?, Jobs::of(&[local(MAIL)]).await?);
    let met = source.exchange(&target, MAIL, None).await?;
    let mut open = source.pool().begin().await?;
    source.queue(MAIL).typed().send(&mut *open, &NewJob::new(&"first")?).await?;
    source.send(MAIL, "expires at the former destination").await?;
    source.relay([(MAIL, &target)]).await?;
    open.commit().await?;
    source.execute("UPDATE jobs.outbox SET acknowledged_at = '-infinity' WHERE acknowledged_at IS NOT NULL; SELECT jobs.delete_expired('{mail}', 1000)").await?;
    let late = source.exchange(&target, MAIL, met).await?;
    assert_eq!(target.payloads(MAIL).await?.len(), 2, "the former destination has the first message too, and nobody read its reply");
    replace_destination(&source, MAIL).await?;
    source.send(MAIL, "second").await?;
    source.exchange(&next, MAIL, late).await?;
    source.relay([(MAIL, &next)]).await?;
    assert_eq!(next.payloads(MAIL).await?, ["first", "second"], "what the replacement got after the late reply");
    Ok(())
}

#[tokio::test]
async fn a_signal_sent_before_a_deadline_counts_when_an_outage_delivers_it_afterwards() -> Result<(), Box<dyn Error>> {
    let (source, target) = pair().await?;
    let worker = target.worker(MAIL, WorkerConfig::default());
    target.send(MAIL, "waits").await?;
    assert_matches!(work(&worker).await?.wait("paid", seconds(3_600)).await, Err(JobsError::Revoked { reason: CancellationReason::Suspended, .. }));
    source.queue(MAIL).signal(source.pool(), "paid", &1).await?;
    source.age(Duration::from_hours(1)).await?;
    target.execute("UPDATE jobs.workflow_step SET deadline = jobs.now() - interval '30 minutes'; UPDATE jobs.job SET visible_at = jobs.now()").await?;
    source.relay([(MAIL, &target)]).await?;
    assert_matches!(work(&worker).await?.wait("paid", seconds(3_600)).await?, (_, SignalResult::Signal(_)));
    Ok(())
}

// --- [OBSTACLES]

#[tokio::test]
async fn a_relay_that_cannot_reach_one_destination_leaves_it_to_another_and_goes_on_with_the_rest() -> Result<(), Box<dyn Error>> {
    let (source, mail, texts) = (Jobs::of(&[remote(MAIL), relayed_to(TEXTS, TEXTS)]).await?, Jobs::of(&[local(MAIL)]).await?, Jobs::of(&[local(TEXTS)]).await?);
    let relay = |password: &str| OutboxRelay::spawn(source.login().into(), [(MAIL, mail.login()), (TEXTS, texts.login().password(password))].map(|(app, login)| (app.to_owned(), login.into())));
    let first = relay("refused");
    source.send(TEXTS, "held back").await?;
    let failed = first.failures().wait_for(|held| !held.is_empty()).await?.keys().cloned().collect::<Vec<_>>();
    assert_eq!(failed, [TEXTS], "destinations that failed, where one refuses its login");
    source.send(MAIL, "beside it").await?;
    until(mail.pool(), "EXISTS (SELECT FROM jobs.job)").await?;
    let second = relay(PASSWORD);
    delivered(&source).await?;
    assert_eq!((texts.payloads(TEXTS).await?, second.failures().borrow().len()), (vec!["held back".to_owned()], 0), "with the right login, while the other relay still runs");
    drop(first.close().await);
    source.send(MAIL, "after it").await?;
    delivered(&source).await?;
    assert_eq!(mail.payloads(MAIL).await?, ["beside it", "after it"]);
    drop(second.close().await);
    Ok(())
}

#[tokio::test]
async fn messages_wait_while_their_destination_holds_them_back_and_arrive_once_it_lets_go() -> Result<(), Box<dyn Error>> {
    let (source, target) = (Jobs::of(&[remote(MAIL), remote(TEXTS)]).await?, Jobs::of(&[local(MAIL), local(TEXTS)]).await?);
    let relaying = relaying(&source, &target, source.login().get_port());
    source.send(MAIL, "before").await?;
    delivered(&source).await?;
    let mut changing = target.pool().begin().await?;
    sqlx::query("SELECT FROM jobs.queue WHERE name = $1 FOR UPDATE").bind(MAIL).execute(&mut *changing).await?;
    source.send(MAIL, "meanwhile").await?;
    source.send(TEXTS, "beside it").await?;
    until(target.pool(), "EXISTS (SELECT FROM jobs.job WHERE queue = 'texts')").await?;
    assert_eq!(target.payloads(MAIL).await?, ["before"], "while a change of one queue is open");
    changing.rollback().await?;
    delivered(&source).await?;
    let mut holding = target.pool().begin().await?;
    target.schema().hold_deliveries(&mut holding).await?;
    source.send(MAIL, "held").await?;
    let refused = relaying.failures().wait_for(|held| !held.is_empty()).await?.values().map(JobsError::code).collect::<Vec<_>>();
    assert_eq!((refused, target.payloads(MAIL).await?.len()), (vec![Some(ErrorCode::Unavailable)], 2), "failures and messages while all deliveries are held back");
    holding.rollback().await?;
    delivered(&source).await?;
    assert_eq!(target.payloads(MAIL).await?, ["before", "meanwhile", "held"]);
    drop(relaying.close().await);
    Ok(())
}

#[tokio::test]
async fn a_running_relay_names_the_login_or_queue_it_lacks_and_follows_a_queue_to_its_next_destination() -> Result<(), Box<dyn Error>> {
    let (source, target) = (Jobs::of(&[relayed_to(TEXTS, MAIL)]).await?, Jobs::of(&[]).await?);
    let relaying = relaying(&source, &target, source.login().get_port());
    let mut failures = relaying.failures();
    let is_unknown = |held: &BTreeMap<String, JobsError>| matches!(held.get(TEXTS), Some(JobsError::UnknownDestination { queues, .. }) if *queues == [MAIL]);
    failures.wait_for(is_unknown).await?;
    source.send(MAIL, "waits for a login and a queue").await?;
    relaying.connect(TEXTS.to_owned(), target.login().into());
    failures.wait_for(|held| matches!(held.get(TEXTS), Some(JobsError::MissingQueues { queues, .. }) if *queues == [MAIL])).await?;
    target.schema().define(target.pool(), &local(MAIL)).await?;
    delivered(&source).await?;
    failures.wait_for(BTreeMap::is_empty).await?;
    relaying.disconnect(TEXTS);
    failures.wait_for(is_unknown).await?;
    for (app, message) in [(MAIL, "moved"), (MAIL, "again"), ("post", "elsewhere")] {
        replace_destination(&source, app).await?;
        source.send(MAIL, message).await?;
        delivered(&source).await?;
    }
    assert_eq!(target.payloads(MAIL).await?, ["waits for a login and a queue", "moved", "again", "elsewhere"]);
    failures.wait_for(BTreeMap::is_empty).await?;
    drop(relaying.close().await);
    Ok(())
}

#[tokio::test]
async fn a_sender_that_met_no_receiver_stores_its_queue_itself_with_the_sends_that_waited() -> Result<(), Box<dyn Error>> {
    let source = Jobs::of(&[remote(MAIL)]).await?;
    source.send(MAIL, "before").await?;
    let mut changing = source.pool().begin().await?;
    source.schema().define(&mut *changing, &local(MAIL)).await?;
    source.blocked_by(&mut changing, "COMMIT", source.send(MAIL, "during")).await??;
    let left = source.value::<i64>("SELECT count(*) FROM jobs.outbox WHERE acknowledged_at IS NULL").await?;
    assert_eq!((source.payloads(MAIL).await?, left), (vec!["before".to_owned(), "during".to_owned()], 0), "jobs, and messages that still wait for a relay");
    Ok(())
}

// --- [IDENTITY]

#[tokio::test]
async fn a_database_forked_during_a_session_gets_no_message_until_its_sender_is_told() -> Result<(), Box<dyn Error>> {
    let (source, target) = pair().await?;
    let relaying = relaying(&source, &target, source.login().get_port());
    source.send(MAIL, "handled").await?;
    delivered(&source).await?;
    let mut forking = target.pool().begin().await?;
    target.schema().fork(&mut forking, History::Keep).await?;
    forking.commit().await?;
    source.send(MAIL, "waiting").await?;
    relaying.failures().wait_for(|held| matches!(held.get(MAIL), Some(JobsError::UnexpectedReceiver { queues, .. }) if *queues == [MAIL])).await?;
    assert_eq!(target.payloads(MAIL).await?, Vec::<String>::new(), "what the copy took for its original");
    replace_destination(&source, MAIL).await?;
    source.send(MAIL, "later").await?;
    delivered(&source).await?;
    assert_eq!(target.payloads(MAIL).await?, ["waiting", "later"], "what the copy takes once it stands in place of the original");
    drop(relaying.close().await);
    Ok(())
}

#[tokio::test]
async fn a_standby_takes_no_message_and_has_none_sent_again() -> Result<(), Box<dyn Error>> {
    let [main, standby] = replicated_server()?;
    let (source, target) = (Jobs::at(main, "source", &[remote(MAIL)]).await?, Jobs::at(main, "target", &[local(MAIL)]).await?);
    let follower = target.login().port(standby.get());
    source.send(MAIL, "handled").await?;
    source.relay([(MAIL, &target)]).await?;
    until(&trusted(standby, "target"), "EXISTS (SELECT FROM jobs.job)").await?;

    let relaying = OutboxRelay::spawn(source.login().into(), [(MAIL.to_owned(), follower.into())]);
    source.send(MAIL, "waiting").await?;
    let refused = relaying.failures().wait_for(|held| !held.is_empty()).await?.values().map(JobsError::code).collect::<Vec<_>>();
    let open = sqlx::query_scalar::<_, String>("SELECT message #>> '{}' FROM jobs.outbox WHERE acknowledged_at IS NULL").fetch_all(source.pool()).await?;
    assert_eq!((refused, open), (vec![Some(ErrorCode::Unavailable)], vec!["waiting".to_owned()]), "failures, and messages without an acceptance");
    relaying.connect(MAIL.to_owned(), target.login().into());
    delivered(&source).await?;
    assert_eq!(target.payloads(MAIL).await?, ["handled", "waiting"], "once the name leads to the writer");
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
    let mut exchange = Exchange { sender: Jobs::of(&[remote(MAIL)]).await?, receiver: Jobs::of(&[]).await?, copy: None, handled: Vec::new() };
    for &event in events {
        exchange.undergo(event).await?;
    }
    let held = exchange.sender.queue(MAIL).conflicts(exchange.sender.pool(), NonZero::<u16>::MAX, None).await?;
    let held = held.iter().map(|message| decode(message.payload.get())).collect::<Result<Vec<String>, _>>()?;
    assert_eq!(exchange.handled, arrived, "messages in the order the receiver handled them");
    assert_eq!(held, aside, "messages that wait for a decision at the sender");
    Ok(())
}

#[tokio::test]
async fn a_failover_that_lacks_a_late_commit_tells_apart_who_knows_its_messages() -> Result<(), Box<dyn Error>> {
    let ((source, target), schema) = (pair().await?, Schema::default());
    let progress = async |jobs: &Jobs| Ok::<_, Box<dyn Error>>(schema.relay_progress(&mut *jobs.pool().acquire().await?, None).await?.ok_or("a job schema")?);
    source.send(MAIL, "before").await?;
    source.relay([(MAIL, &target)]).await?;
    let mut open = source.pool().begin().await?;
    let late = source.queue(MAIL).typed().send(&mut *open, &NewJob::new(&"late")?).await?;
    let transaction = sqlx::query_scalar::<_, i64>("SELECT pg_current_xact_id()::xid::text::bigint").fetch_one(&mut *open).await?;
    let early = source.send(MAIL, "early").await?;
    source.relay([(MAIL, &target)]).await?;
    let copy = progress(&source).await?;
    open.commit().await?;
    source.relay([(MAIL, &target)]).await?;
    let (former, receiver) = (progress(&source).await?, progress(&target).await?);
    let homes = BTreeMap::from([(MAIL.to_owned(), "target")]);
    let replacing = |copy| BTreeMap::from([("source", Participant::Restored { former: Some(former.clone()), copy: Some(copy) }), ("target", Participant::Serving(receiver.clone()))]);
    let (behind, current) = (replacing(&copy), replacing(&former));
    assert_eq!(conflicts(&behind, &homes), [(&"source", Conflict::Unsent { queue: MAIL, receiver: &"target", positions: iter::once(2..=2).collect() })]);
    assert_eq!(conflicts(&current, &homes), [], "replacing the primary by one that has the message");

    let waiting = source.send(MAIL, "waiting").await?;
    let sent = sqlx::query_scalar::<_, Json<SentMessage>>(AssertSqlSafe(schema.sent_since_statement(&[transaction.try_into()?]))).fetch_all(source.pool()).await?;
    let sent = sent.into_iter().map(|Json(message)| message.id).collect::<Vec<_>>();
    assert_eq!(sent, [late, early, waiting], "messages that changed since that transaction began");
    let known = async |jobs: &Jobs| schema.known_messages(&mut *jobs.pool().acquire().await?, None, copy.origin, &sent).await;
    assert_eq!([known(&target).await?, known(&source).await?], [BTreeSet::from([late, early]), BTreeSet::from([late, early, waiting])].map(Some), "what the receiver and the sender know");
    Ok(())
}

// --- [CONFLICTS]

#[tokio::test]
async fn a_conflict_stays_in_sight_after_its_queue_moved_into_the_database_of_its_sender() -> Result<(), Box<dyn Error>> {
    let source = Jobs::of(&[remote(MAIL)]).await?;
    let id = source.send(MAIL, "refused").await?;
    source.execute("UPDATE jobs.outbox SET conflicted_at = now(), refusal = 'refused'").await?;
    source.schema().define(source.pool(), &local(MAIL)).await?;
    let conflicts = async || Ok::<_, JobsError>(source.schema().statistics(source.pool()).await?.outboxes.into_iter().map(|outbox| (outbox.queue, outbox.conflicts)).collect::<Vec<_>>());
    assert_eq!((conflicts().await?, source.payloads(MAIL).await?), (vec![(MAIL.to_owned(), 1)], Vec::new()), "conflicts in the statistics, and jobs");
    assert!(source.queue(MAIL).resolve_conflict(source.pool(), id, Requeue).await?, "a conflict of a stored queue");
    assert_eq!((conflicts().await?, source.payloads(MAIL).await?), (Vec::new(), vec!["refused".to_owned()]), "conflicts left, and jobs");
    Ok(())
}
