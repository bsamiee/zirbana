use core::assert_matches;
use core::fmt::Debug;
use core::pin::pin;

use futures::future::OptionFuture;
use jiff::Timestamp;
use rstest::rstest;
use sqlx::error::DatabaseError;
use sqlx::types::Json;
use sqlx::{Connection, PgConnection, PgPool, Postgres, Transaction};
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, RemoteDatabase, RemoteQueue, Schema, StreamStorage};
use zirbana_jobs::{ErrorCode, JobsError, NewJob, PositiveDuration};

use super::worker::{Failed, on, relay, stored};

// --- [VALUES] --------------------------------------------------------------------------

const QUEUE: &str = "renditions";
const OTHER: &str = "previews";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Ending {
    Commit,
    Rollback,
}

impl Ending {
    fn committed<T>(self, value: T) -> Option<T> {
        match self {
            Self::Commit => Some(value),
            Self::Rollback => None,
        }
    }

    async fn finish(self, transaction: Transaction<'_, Postgres>) -> Result<(), sqlx::Error> {
        match self {
            Self::Commit => transaction.commit().await,
            Self::Rollback => transaction.rollback().await,
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn queue(stream: Option<StreamStorage>) -> QueueDefinition {
    QueueDefinition { name: QUEUE.to_owned(), stream, location: QueueLocation::Local { retention: PositiveDuration::week(), senders: vec!["studio".to_owned()] } }
}

fn forwarded(app: &str, home: Option<(&str, &str)>) -> QueueDefinition {
    let database = home.map(|(instance, name)| RemoteDatabase { instance: instance.to_owned(), name: name.to_owned() });
    let destination = RemoteQueue { app: app.to_owned(), database };
    QueueDefinition { name: QUEUE.to_owned(), stream: None, location: QueueLocation::Remote { destination, senders: vec!["studio".to_owned()] } }
}

async fn session(pool: &PgPool) -> Result<PgConnection, sqlx::Error> {
    let mut session = pool.acquire().await?.detach();
    sqlx::query("SET lock_timeout = '10s'").execute(&mut session).await?;
    Ok(session)
}

async fn studio(pool: &PgPool) -> Result<PgConnection, sqlx::Error> {
    let mut publisher = session(pool).await?;
    sqlx::raw_sql("CREATE ROLE studio; GRANT USAGE ON SCHEMA jobs TO studio; GRANT EXECUTE ON FUNCTION jobs.send TO studio; SET SESSION AUTHORIZATION studio").execute(&mut publisher).await?;
    Ok(publisher)
}

async fn defined(held: &QueueDefinition, run: impl AsyncFnOnce(&PgPool, &mut PgConnection, &mut PgConnection) -> Result<(), Failed>) -> Result<(), Failed> {
    on("queue-controls", async |server| {
        stored(server, QUEUE, async |pool| {
            Schema::default().define(pool, held).await?;
            run(pool, &mut studio(pool).await?, &mut session(pool).await?).await
        })
        .await
    })
    .await
}

async fn after_send<T: Debug>(
    pool: &PgPool,
    publisher: &mut PgConnection,
    control: &mut PgConnection,
    ending: Ending,
    change: impl AsyncFnOnce(&mut PgConnection) -> Result<T, JobsError>,
) -> Result<(String, Result<T, JobsError>), Failed> {
    let schema = Schema::default();
    schema.define(pool, &QueueDefinition { name: OTHER.to_owned(), ..forwarded("gallery", None) }).await?;
    let pid = || sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()");
    let (sender, operator) = (pid().fetch_one(&mut *publisher).await?, pid().fetch_one(&mut *control).await?);
    let mut transaction = publisher.begin().await?;
    let receipt = schema.send(&mut *transaction, QUEUE, &NewJob::new(&17)?).await?;
    let contested = || {
        sqlx::query_scalar::<_, String>(
            "SELECT q.name FROM pg_locks l JOIN jobs.queue q ON q.ctid = format('(%s,%s)', l.page, l.tuple)::tid
             WHERE l.pid = $1 AND l.locktype = 'tuple' AND l.relation = 'jobs.queue'::regclass AND $2 = ANY(pg_blocking_pids(l.pid))",
        )
        .bind(operator)
        .bind(sender)
        .fetch_optional(pool)
    };
    let independent = async {
        while contested().await?.is_none() {}
        let other = schema.send(&mut session(pool).await?, OTHER, &NewJob::new(&29)?).await?;
        let committed = sqlx::query_scalar::<_, String>("SELECT id::text FROM jobs.outbox WHERE queue = $1").bind(OTHER).fetch_all(pool).await?;
        assert_eq!((committed, contested().await?.as_deref()), (vec![other], Some(QUEUE)), "{OTHER} commits while {operator} waits for {sender} to release {QUEUE}");
        Ok::<_, Failed>(())
    };
    let mut pending = pin!(change(control));
    let early = tokio::select! {
        answer = &mut pending => Some(answer),
        observed = independent => { observed?; None },
    };
    assert_matches!(early, None, "{operator} answered before {ending:?} of {receipt} on {sender} without waiting for {QUEUE}");
    ending.finish(transaction).await?;
    Ok((receipt, pending.await))
}

async fn drain(pool: &PgPool) -> Result<Vec<(String, i32, bool)>, sqlx::Error> {
    sqlx::query_as("SELECT id::text, message::jsonb::int, jobs.complete(id, delivery) FROM jobs.lease($1, 5, 5, '10 min', NULL)").bind(QUEUE).fetch_all(pool).await
}

async fn publications(pool: &PgPool) -> Result<Vec<(i32, String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT message::jsonb::int, id::text, 'job' FROM jobs.job WHERE queue = $1
         UNION ALL SELECT message::jsonb::int, id::text, 'outbox' FROM jobs.outbox WHERE queue = $1
         UNION ALL SELECT payload::jsonb::int, id::text, 'stream' FROM jobs.stream_buffer WHERE stream = $1 ORDER BY 1",
    )
    .bind(QUEUE)
    .fetch_all(pool)
    .await
}

#[track_caller]
fn assert_refused<T: Debug>(reply: Result<T, JobsError>, expected: ErrorCode, state: &str) {
    assert_matches!(
        reply,
        Err(JobsError::Store { code, source }) if code == expected && source.as_database_error().and_then(DatabaseError::code).as_deref() == Some(state),
        "{expected} ({state})"
    );
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn pause_and_resume_control_waiting_jobs_during_an_open_send(#[values(Ending::Commit, Ending::Rollback)] ending: Ending) -> Result<(), Failed> {
    defined(&queue(None), async |pool, publisher, control| {
        let schema = Schema::default();
        let waiting = schema.send(&mut *publisher, QUEUE, &NewJob::new(&11)?).await?;
        let mut transaction = publisher.begin().await?;
        let sent = schema.send(&mut *transaction, QUEUE, &NewJob::new(&17)?).await?;
        assert!(schema.pause(&mut *control, QUEUE, true).await?, "pause with {sent} open");
        assert_eq!(drain(pool).await?, [], "pause withholds {waiting}");
        assert!(schema.pause(control, QUEUE, false).await?, "resume with {sent} open");
        assert_eq!(drain(pool).await?, [(waiting, 11, true)], "resume releases only the earlier job");
        ending.finish(transaction).await?;
        assert_eq!(drain(pool).await?, ending.committed((sent, 17, true)).as_slice(), "drain after {ending:?}");
        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test]
async fn the_floor_reaches_the_sample_before_a_send_then_waits_for_its_transaction(#[values(Ending::Commit, Ending::Rollback)] ending: Ending) -> Result<(), Failed> {
    defined(&queue(None), async |pool, publisher, control| {
        let advance = || sqlx::query_scalar::<_, bool>("SELECT jobs.advance_visibility_floor()");
        assert!(!advance().fetch_one(&mut *control).await?, "sampling an empty queue");
        let Json(sampled) = sqlx::query_scalar::<_, Json<Timestamp>>("SELECT to_jsonb(floor_sampled_at) FROM jobs.installation").fetch_one(pool).await?;
        let floor = || sqlx::query_scalar::<_, Option<Json<Timestamp>>>("SELECT to_jsonb(nullif(visible_from, '-infinity')) FROM jobs.queue WHERE name = $1").bind(QUEUE).fetch_one(pool);
        let waiting = Schema::default().send(&mut *publisher, QUEUE, &NewJob::new(&11)?).await?;
        let mut transaction = publisher.begin().await?;
        let sent = Schema::default().send(&mut *transaction, QUEUE, &NewJob::new(&17)?).await?;
        assert!(advance().fetch_one(&mut *control).await?, "advance with {sent} open");
        assert_eq!(floor().await?, Some(Json(sampled)), "floor reaches pre-send sample");
        assert!(!advance().fetch_one(&mut *control).await?, "hold floor with {sent} open");
        assert_eq!(floor().await?, Some(Json(sampled)), "floor stays at pre-send sample");
        assert_eq!(drain(pool).await?, [(waiting, 11, true)], "drain beside {sent}");
        ending.finish(transaction).await?;
        assert!(advance().fetch_one(control).await?, "advance after {ending:?} of {sent}");
        let moved = floor().await?;
        assert!(moved > Some(Json(sampled)), "{moved:?} passes {sampled} after {ending:?}");
        assert_eq!(drain(pool).await?, ending.committed((sent, 17, true)).as_slice(), "drain after {ending:?}");
        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test]
async fn retirement_waits_for_a_send_and_reports_committed_work_until_drain(#[values(Ending::Commit, Ending::Rollback)] ending: Ending) -> Result<(), Failed> {
    defined(&queue(None), async |pool, publisher, control| {
        let schema = Schema::default();
        let mut retirement = control.begin().await?;
        let (receipt, retired) = after_send(pool, publisher, &mut retirement, ending, async |session| schema.retire(session, QUEUE).await).await?;
        assert!(retired?, "retire after {ending:?} of {receipt}");
        let remaining = schema.has_worker_work(&mut *retirement).await?;
        retirement.commit().await?;
        assert_refused(schema.send(publisher, QUEUE, &NewJob::new(&31)?).await, ErrorCode::QueueRetired, "JB006");
        let kept = ending.committed((receipt, 17, true));
        assert_eq!((remaining, drain(pool).await?.as_slice(), schema.has_worker_work(pool).await?), (kept.is_some(), kept.as_slice(), false), "work at retirement and after drain for {ending:?}");
        Ok(())
    })
    .await
}

#[rstest]
#[case::queue_to_stream(Ending::Commit, queue(None), queue(Some(StreamStorage::default())))]
#[case::stream_to_queue(Ending::Commit, queue(Some(StreamStorage::default())), queue(None))]
#[case::queue_to_another_app(Ending::Commit, queue(None), forwarded("media", None))]
#[case::back_to_local(Ending::Commit, forwarded("media", None), queue(None))]
#[case::destination_app(Ending::Commit, forwarded("media", None), forwarded("archive", None))]
#[case::explicit_database(Ending::Commit, forwarded("media", None), forwarded("media", Some(("main", "media_db"))))]
#[case::destination_database(Ending::Commit, forwarded("media", Some(("main", "media_db"))), forwarded("media", Some(("main", "media_spare"))))]
#[case::destination_instance(Ending::Commit, forwarded("media", Some(("main", "media_db"))), forwarded("media", Some(("standby", "media_db"))))]
#[case::stream_set(Ending::Rollback, queue(None), queue(Some(StreamStorage::default())))]
#[case::stream_cleared(Ending::Rollback, queue(Some(StreamStorage::default())), queue(None))]
#[case::destination_set(Ending::Rollback, queue(None), forwarded("media", Some(("main", "media_db"))))]
#[case::destination_cleared(Ending::Rollback, forwarded("media", Some(("main", "media_db"))), queue(None))]
#[case::database_cleared(Ending::Rollback, forwarded("media", Some(("main", "media_db"))), forwarded("media", None))]
#[tokio::test]
async fn replacing_a_route_waits_for_a_send_and_requires_an_empty_queue(#[case] ending: Ending, #[case] held: QueueDefinition, #[case] wanted: QueueDefinition) -> Result<(), Failed> {
    defined(&held, async |pool, publisher, control| {
        let schema = Schema::default();
        let (receipt, change) = after_send(pool, publisher, control, ending, async |session| schema.define(session, &wanted).await).await?;
        let definition = match ending {
            Ending::Commit => {
                assert_refused(change, ErrorCode::WrongQueueKind, "JB005");
                &held
            }
            Ending::Rollback => {
                change?;
                &wanted
            }
        };
        let current = schema.queues(pool).await?.into_iter().find(|queue| queue.name == QUEUE);
        assert_eq!(current.as_ref(), Some(definition), "changing {held:?} to {wanted:?} after {ending:?}");
        let (store, remote) = match (&definition.location, definition.stream) {
            (QueueLocation::Remote { destination, .. }, _) => ("outbox", Some(destination)),
            (QueueLocation::Local { .. }, Some(_)) => ("stream", None),
            (QueueLocation::Local { .. }, None) => ("job", None),
        };
        let retained = ending.committed((17, receipt, store.to_owned()));
        assert_eq!(publications(pool).await?, retained.as_slice(), "retained work on {definition:?} after {ending:?}");
        let next = schema.send(publisher, QUEUE, &NewJob::new(&31)?).await?;
        let expected = retained.into_iter().chain([(31, next, store.to_owned())]).collect::<Vec<_>>();
        let work = schema.relay_work(pool).await?;
        assert_eq!(
            (publications(pool).await?, work.queues.get(QUEUE).filter(|queued| queued.retained).and_then(|queued| queued.destination.as_ref())),
            (expected, remote),
            "publishing on {definition:?} after {ending:?}"
        );
        Ok(())
    })
    .await
}

#[rstest]
#[case::pending(None)]
#[case::acknowledged(Some("media"))]
#[tokio::test]
async fn an_earlier_outbox_entry_allows_new_senders_but_prevents_a_move_after_rollback(#[case] receiver: Option<&str>) -> Result<(), Failed> {
    on("outbox", async |server| {
        stored(server, QUEUE, async |pool| {
            let schema = Schema::default();
            let destination = RemoteQueue { app: "media".to_owned(), database: None };
            let original = QueueDefinition { name: QUEUE.to_owned(), stream: None, location: QueueLocation::Remote { destination: destination.clone(), senders: Vec::new() } };
            schema.define(pool, &original).await?;
            let earlier = schema.send(pool, QUEUE, &NewJob::new(&11)?).await?;
            let deliver = |name| {
                stored(server, name, async |target| {
                    schema.define(target, &queue(None)).await?;
                    Ok(relay(pool, target).await?)
                })
            };
            let delivered = OptionFuture::from(receiver.map(deliver)).await.transpose()?;
            assert_eq!(delivered, receiver.map(|_| vec!["accepted".to_owned()]), "relay {earlier}");
            let mut publisher = studio(pool).await?;
            assert_refused(schema.send(&mut publisher, QUEUE, &NewJob::new(&13)?).await, ErrorCode::Refused, "42501");
            let policy = forwarded("media", None);
            schema.define(pool, &policy).await?;
            let mut transaction = publisher.begin().await?;
            let aborted = schema.send(&mut *transaction, QUEUE, &NewJob::new(&17)?).await?;
            transaction.rollback().await?;
            assert_refused(schema.define(pool, &forwarded("archive", None)).await, ErrorCode::WrongQueueKind, "JB005");
            let retained = schema.queues(pool).await?.into_iter().find(|queue| queue.name == QUEUE);
            assert_eq!(retained, Some(policy), "retain sender and destination after rollback of {aborted}");
            let next = schema.send(&mut publisher, QUEUE, &NewJob::new(&31)?).await?;
            let messages = sqlx::query_as::<_, (String, i32, bool)>("SELECT id::text, message::jsonb::int, acknowledged_at IS NOT NULL FROM jobs.outbox WHERE queue = $1 ORDER BY position")
                .bind(QUEUE)
                .fetch_all(pool)
                .await?;
            assert_eq!(messages, [(earlier, 11, receiver.is_some()), (next, 31, false)], "outbox after rollback of {aborted}");
            assert_eq!(schema.relay_work(pool).await?.queues.get(QUEUE).and_then(|held| held.destination.as_ref()), Some(&destination), "deliver to the original app");
            Ok(())
        })
        .await
    })
    .await
}
