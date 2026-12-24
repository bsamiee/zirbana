use core::future::ready;
use core::iter;
use core::pin::pin;
use core::time::Duration;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Itertools, iproduct};
use jiff::tz::Offset;
use jiff::{RoundMode, SignedDuration, Timestamp, TimestampRound, Unit};
use rstest::rstest;
use sqlx::types::Json;
use sqlx::{PgConnection, PgExecutor, PgPool, Transaction};
use tokio::time;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, RemoteQueue, Schema, StreamStorage};
use zirbana_jobs::{Cron, ErrorCode, JobsError, MissedTimes, NewJob, Outcome, PositiveDuration, Postgres, Schedule, ScheduleError, Shutdown, Worker, WorkerConfig};
use zirbana_jobs_tests::{completed, work};

use super::worker::{Failed, leased, on, relay, stored};

// --- [VALUES] --------------------------------------------------------------------------

const EXPORTS: &str = "exports";
const UPLOADS: &str = "uploads";
const DIGEST: Identity = Identity { queue: UPLOADS, schedule: "digest" };
const UNNAMED: Identity = Identity { schedule: "", ..DIGEST };
const INVENTORY: Identity = Identity { schedule: "inventory", ..DIGEST };
const EXPORTED: Identity = Identity { queue: EXPORTS, ..DIGEST };
const SLOTS: [&str; 4] = ["2026-11-30T03:00:00Z", "2026-12-01T03:00:00Z", "2026-12-02T03:00:00Z", "2026-12-03T03:00:00Z"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Identity {
    queue: &'static str,
    schedule: &'static str,
}

#[derive(Debug, Clone, Copy)]
enum Ending {
    Commit,
    Rollback,
}

// --- [FIXTURES] ------------------------------------------------------------------------

impl Identity {
    async fn enqueue(self, executor: impl PgExecutor<'_>, due: &str, first: bool) -> Result<String, sqlx::Error> {
        sqlx::query_scalar::<_, Json<Timestamp>>("SELECT to_json(jobs.enqueue_scheduled($1, $2::timestamptz, $3, $4))")
            .bind(self.queue)
            .bind(due)
            .bind(first)
            .bind(self.schedule)
            .fetch_one(executor)
            .await
            .map(|Json(slot)| slot.to_string())
    }

    async fn enqueue_behind(self, pool: &PgPool, mut holder: Transaction<'_, sqlx::Postgres>, ending: Ending, due: &str) -> Result<String, Failed> {
        let mut contender = pool.acquire().await?;
        let (writer, reader) = (pid(&mut holder).await?, pid(&mut contender).await?);
        let mut replica = pin!(self.enqueue(&mut *contender, due, false));
        let early = tokio::select! {
            answer = &mut replica => Some(answer?),
            waited = blocked(pool, writer, reader) => { waited?; None },
        };
        assert_eq!(early, None, "{self:?} answered {due} before {ending:?}");
        match ending {
            Ending::Commit => holder.commit().await?,
            Ending::Rollback => holder.rollback().await?,
        }
        Ok(replica.await?)
    }
}

async fn pid(connection: &mut PgConnection) -> Result<i32, sqlx::Error> { sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(connection).await }

async fn blocked(pool: &PgPool, writer: i32, reader: i32) -> Result<(), Failed> {
    let waiting = stream::repeat(()).then(|()| sqlx::query_scalar::<_, bool>("SELECT $1 = ANY(pg_blocking_pids($2))").bind(writer).bind(reader).fetch_one(pool));
    time::timeout(Duration::from_secs(30), waiting.try_any(ready)).await??;
    Ok(())
}

fn local(name: &str) -> QueueDefinition { QueueDefinition { name: name.to_owned(), stream: None, location: QueueLocation::Local { retention: PositiveDuration::week(), senders: Vec::new() } } }

fn stream_storage() -> QueueDefinition { QueueDefinition { stream: Some(StreamStorage::default()), ..local(UPLOADS) } }

fn another_app() -> QueueDefinition {
    let destination = RemoteQueue { app: "media".to_owned(), database: None };
    QueueDefinition { location: QueueLocation::Remote { destination, senders: Vec::new() }, ..local(UPLOADS) }
}

async fn database<T>(case: &str, run: impl AsyncFnOnce(&PgPool) -> Result<T, Failed>) -> Result<T, Failed> {
    on(case, async |server| {
        stored(server, case, async |pool| {
            Schema::default().define(pool, &local(EXPORTS)).await?;
            run(pool).await
        })
        .await
    })
    .await
}

async fn sent(executor: impl PgExecutor<'_>) -> Result<Vec<(String, String)>, sqlx::Error> { sqlx::query_as("SELECT queue, message #>> '{}' FROM jobs.job ORDER BY 1, 2").fetch_all(executor).await }

fn occurrences<'slot>(expected: impl IntoIterator<Item = (Identity, &'slot str)>) -> Vec<(String, String)> {
    expected.into_iter().map(|(identity, slot)| (identity.queue.to_owned(), slot.to_owned())).sorted().collect()
}

async fn drain(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT id::text FROM jobs.lease($1, 5, 100, '10 min', NULL) WHERE jobs.complete(id, delivery) ORDER BY id").bind(UPLOADS).fetch_all(pool).await
}

async fn retained(pool: &PgPool) -> Result<Vec<String>, JobsError> {
    Ok(Schema::default().relay_work(pool).await?.queues.into_iter().filter(|(_, held)| held.retained && held.destination.is_none()).map(|(queue, _)| queue).collect())
}

async fn pending(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT id::text FROM jobs.job WHERE queue = $1 AND state = 'waiting' ORDER BY id").bind(UPLOADS).fetch_all(pool).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn replica_restarts_preserve_independent_cursors_in_either_arrival_order() -> Result<(), Failed> {
    let next = "2026-12-04T03:00:00Z";
    let [opening, early, middle, late] = SLOTS;
    let positions = [(DIGEST, late), (INVENTORY, early), (UNNAMED, middle), (EXPORTED, early)];
    database("schedule-order", async |pool| {
        let mut session = pool.acquire().await?;
        sqlx::query("SET TIME ZONE 'Asia/Kathmandu'").execute(&mut *session).await?;
        for (identity, due) in positions {
            let start = identity.enqueue(&mut *session, opening, true).await?;
            let advanced = identity.enqueue(&mut *session, due, false).await?;
            assert_eq!([start, advanced], [opening, due], "{identity:?} opening");
        }
        for (identity, due) in positions.into_iter().rev() {
            let equal = identity.enqueue(&mut *session, due, false).await?;
            let older = identity.enqueue(&mut *session, opening, false).await?;
            let resumed = identity.enqueue(&mut *session, next, true).await?;
            let advanced = identity.enqueue(&mut *session, next, false).await?;
            assert_eq!([equal, older, resumed, advanced], [due, due, due, next], "{identity:?} resuming in reverse");
        }
        let expected = occurrences(iproduct!(positions.map(|(identity, _)| identity), [opening, next]).chain(positions));
        assert_eq!(sent(&mut *session).await?, expected, "equal payloads from distinct schedules");
        Ok(())
    })
    .await
}

#[rstest]
#[case::unnamed(UNNAMED, INVENTORY, None)]
#[case::new_name(DIGEST, UNNAMED, None)]
#[case::existing_name(DIGEST, INVENTORY, Some(SLOTS[0]))]
#[tokio::test]
async fn concurrent_replicas_send_once_and_only_a_committed_lease_can_finish(
    #[case] identity: Identity,
    #[case] sibling: Identity,
    #[case] earlier: Option<&str>,
    #[values(Ending::Commit, Ending::Rollback)] ending: Ending,
) -> Result<(), Failed> {
    let [_, other, slot, _] = SLOTS;
    database("schedule-race", async |pool| {
        let prior = OptionFuture::from(earlier.map(|due| identity.enqueue(pool, due, false))).await.transpose()?;
        assert_eq!(prior.as_deref(), earlier, "prior slot of {identity:?}");
        let mut holder = pool.begin().await?;
        assert_eq!(identity.enqueue(&mut *holder, slot, false).await?, slot, "first replica of {identity:?}");
        let (id, delivery) = sqlx::query_as::<_, (String, String)>("SELECT id::text, delivery::text FROM jobs.lease($1, 5, 2, '10 min', NULL) WHERE message #>> '{}' = $2")
            .bind(identity.queue)
            .bind(slot)
            .fetch_one(&mut *holder)
            .await?;
        let independent = {
            let mut contender = pool.acquire().await?;
            let (writer, reader) = (pid(&mut holder).await?, pid(&mut contender).await?);
            tokio::select! {
                answer = sibling.enqueue(&mut *contender, other, false) => Some(answer?),
                waited = blocked(pool, writer, reader) => { waited?; None },
            }
        };
        assert_eq!(independent.as_deref(), Some(other), "{sibling:?} beside uncommitted {identity:?}");
        assert_eq!(identity.enqueue_behind(pool, holder, ending, slot).await?, slot, "waiting replica of {identity:?} after {ending:?}");
        let expected = occurrences(earlier.into_iter().map(|due| (identity, due)).chain([(identity, slot), (sibling, other)]));
        assert_eq!(sent(pool).await?, expected, "all jobs after {ending:?} of {identity:?}");
        let finished = Schema::default().complete(pool, &id, &delivery).await;
        match ending {
            Ending::Commit => assert!(finished?, "commit keeps delivery {delivery} of {id}"),
            Ending::Rollback => assert_eq!(finished.err().and_then(|error| error.code()), Some(ErrorCode::LeaseExpired), "rolled back delivery {delivery} of {id}"),
        }
        Ok(())
    })
    .await
}

#[rstest]
#[case::withdrawn(Ending::Commit, &SLOTS[..1])]
#[case::retained(Ending::Rollback, &SLOTS[..2])]
#[tokio::test]
async fn a_waiting_scheduler_observes_the_outcome_of_retirement(#[case] ending: Ending, #[case] slots: &[&str], #[values(DIGEST, UNNAMED)] identity: Identity) -> Result<(), Failed> {
    let [committed, disputed, ..] = SLOTS;
    let schema = Schema::default();
    database("schedule-withdraw", async |pool| {
        assert_eq!(identity.enqueue(pool, committed, false).await?, committed, "before retirement");
        let mut withdrawal = pool.begin().await?;
        assert!(schema.retire(&mut *withdrawal, UPLOADS).await?, "begin retirement");
        let reply = identity.enqueue_behind(pool, withdrawal, ending, disputed).await?;
        assert_eq!(sent(pool).await?, occurrences(slots.iter().map(|&due| (identity, due))), "{identity:?} after {ending:?} returned {reply}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn retirement_drains_committed_work_including_late_relay_deliveries_and_stops_new_occurrences() -> Result<(), Failed> {
    let [committed, during, after, _] = SLOTS;
    let schema = Schema::default();
    on("schedule-retire", async |server| {
        stored(server, "publisher", async |source| {
            schema.define(source, &another_app()).await?;
            let remote = schema.send(source, UPLOADS, &NewJob::new(&committed)?).await?;
            stored(server, "receiver", async |pool| {
                assert_eq!(DIGEST.enqueue(pool, committed, false).await?, committed, "local occurrence");
                let (id, delivery) = leased(pool, UPLOADS, "10 min").await?;
                assert_eq!(UNNAMED.enqueue(pool, committed, false).await?, committed, "unnamed occurrence");
                let waiting = pending(pool).await?;
                assert_eq!(sent(pool).await?, occurrences([(DIGEST, committed), (UNNAMED, committed)]), "jobs before retirement");
                assert!(schema.retire(pool, UPLOADS).await?, "retire with {id} leased");
                let attempted = stream::iter([DIGEST, UNNAMED, INVENTORY]).then(|identity| identity.enqueue(pool, during, false)).try_collect::<Vec<_>>().await?;
                assert_eq!(pending(pool).await?, waiting, "retired schedule replies {attempted:?}");
                assert_eq!(relay(source, pool).await?, ["job"], "forward {remote} after retirement");
                assert!(schema.complete(pool, &id, &delivery).await?, "finish original {delivery}");
                let unleased = waiting.into_iter().filter(|held| held != &id).chain([remote.clone()]).sorted().collect::<Vec<_>>();
                assert_eq!(drain(pool).await?, unleased, "committed uploads including {remote}");
                assert!(!schema.has_worker_work(pool).await?, "no work left after drain");
                let refused = schema.define(pool, &stream_storage()).await.err().and_then(|error| error.code());
                assert_eq!(refused, Some(ErrorCode::WrongQueueKind), "receipt of {remote} prevents a change of purpose");

                schema.define(pool, &local(UPLOADS)).await?;
                for identity in [DIGEST, UNNAMED] {
                    let retry = identity.enqueue(pool, committed, false).await?;
                    assert_eq!(pending(pool).await?, Vec::<String>::new(), "{identity:?} retries committed {committed} and returns {retry}");
                }
                for identity in [DIGEST, UNNAMED, INVENTORY] {
                    assert_eq!(identity.enqueue(pool, after, false).await?, after, "{identity:?} after reopening");
                }
                let expected = [committed, after].into_iter().flat_map(|due| iter::repeat_n((UPLOADS.to_owned(), due.to_owned()), 3)).collect::<Vec<_>>();
                assert_eq!(sent(pool).await?, expected, "three equal payloads before and after withdrawal");
                Ok(())
            })
            .await
        })
        .await
    })
    .await
}

#[rstest]
#[tokio::test]
async fn only_a_change_of_purpose_resets_the_drained_queue_schedules(#[values(stream_storage(), another_app())] purpose: QueueDefinition) -> Result<(), Failed> {
    let [opening, early, middle, late] = SLOTS;
    let schema = Schema::default();
    let positions = [(DIGEST, late), (UNNAMED, early), (INVENTORY, middle), (EXPORTED, late)];
    database("schedule-purpose", async |pool| {
        for (identity, due) in positions {
            assert_eq!(identity.enqueue(pool, due, false).await?, due, "{identity:?} before retirement");
        }
        let waiting = pending(pool).await?;
        assert!(schema.retire(pool, UPLOADS).await?, "retire uploads");
        let refused = schema.define(pool, &purpose).await.err().and_then(|error| error.code());
        assert_eq!(refused, Some(ErrorCode::WrongQueueKind), "{purpose:?} while scheduled jobs wait");
        assert_eq!(drain(pool).await?, waiting, "all original uploads drain after refusal");
        schema.define(pool, &local(UPLOADS)).await?;
        for (identity, due) in positions {
            assert_eq!(identity.enqueue(pool, opening, false).await?, due, "{identity:?} reopens at its own slot");
        }
        assert_eq!(sent(pool).await?, occurrences(positions), "same purpose preserves every cursor");
        assert!(schema.retire(pool, UPLOADS).await?, "retire drained uploads");
        schema.define(pool, &purpose).await?;
        assert!(schema.retire(pool, UPLOADS).await?, "retire {purpose:?}");
        schema.define(pool, &local(UPLOADS)).await?;
        let reset = [DIGEST, UNNAMED, INVENTORY];
        for identity in reset {
            assert_eq!(identity.enqueue(pool, opening, true).await?, opening, "{identity:?} restarts after {purpose:?}");
        }
        assert_eq!(EXPORTED.enqueue(pool, opening, false).await?, late, "digest on exports keeps its slot");
        assert_eq!(sent(pool).await?, occurrences(positions.into_iter().chain(reset.map(|identity| (identity, opening)))), "{purpose:?} resets uploads alone");
        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test]
async fn an_active_cursor_outlives_expired_jobs_and_prevents_repurposing(
    #[values(UNNAMED, DIGEST)] identity: Identity,
    #[values(stream_storage(), another_app())] purpose: QueueDefinition,
) -> Result<(), Failed> {
    let [slot, ..] = SLOTS;
    let schema = Schema::default();
    database("schedule-expire", async |pool| {
        assert_eq!(identity.enqueue(pool, slot, false).await?, slot, "first occurrence");
        let (id, delivery) = leased(pool, UPLOADS, "10 min").await?;
        assert!(schema.complete(pool, &id, &delivery).await?, "complete {id}");
        sqlx::query("UPDATE jobs.job j SET finished_at = finished_at - q.retention FROM jobs.queue q WHERE j.queue = q.name").execute(pool).await?;
        let deleted = sqlx::query_scalar::<_, i32>("SELECT deleted_jobs FROM jobs.delete_expired()").fetch_one(pool).await?;
        assert_eq!((deleted, sent(pool).await?), (1, Vec::new()), "expire {id}");
        assert_eq!(retained(pool).await?, [UPLOADS], "only {identity:?} retains uploads");
        let refused = schema.define(pool, &purpose).await.err().and_then(|error| error.code());
        assert_eq!(refused, Some(ErrorCode::WrongQueueKind), "{purpose:?} over {identity:?}");
        assert_eq!((identity.enqueue(pool, slot, false).await?, sent(pool).await?), (slot.to_owned(), Vec::new()), "{identity:?} repeats {slot}");
        assert!(schema.retire(pool, UPLOADS).await?, "retire the last cursor");
        assert_eq!(retained(pool).await?, [""; 0], "retirement releases uploads");
        schema.define(pool, &purpose).await?;
        Ok(())
    })
    .await
}

#[rstest]
#[case::every_missed_time(MissedTimes::All, &[4, 3, 2, 1])]
#[case::newest_only(MissedTimes::Newest, &[4, 1])]
#[case::skip_missed_times(MissedTimes::Skip, &[4])]
#[tokio::test]
async fn a_named_worker_resumes_under_a_changed_expression_and_drains_previous_work(#[case] missed: MissedTimes, #[case] hours: &[i64]) -> Result<(), Failed> {
    let now = Timestamp::now().round(TimestampRound::new().smallest(Unit::Hour).mode(RoundMode::Floor))?;
    let ago = |offset| now - SignedDuration::from_hours(offset);
    let expected = hours.iter().copied().map(ago).collect::<Vec<_>>();
    database("schedule-worker", async |pool| {
        let store = Postgres::new(pool.clone(), Schema::default());
        let open = |Identity { queue, schedule }, times: &[i64], policy| -> Result<Worker, ScheduleError> {
            let fields = times.iter().map(|&offset| Offset::UTC.to_datetime(ago(offset)).hour()).format(",");
            let cron = format!("0 {fields} * * *").parse::<Cron>()?;
            let schedule = Schedule { name: schedule.to_owned(), missed: policy, ..cron.into() };
            Ok(store.queue(queue.to_owned(), WorkerConfig { schedule: Some(schedule), ..WorkerConfig::default() }))
        };
        open(DIGEST, &[4], MissedTimes::Newest)?.close(Shutdown::default()).await?;
        let worker = open(DIGEST, &[3, 2, 1], missed)?;
        let deliveries = stream::iter(0..expected.len())
            .then(async |_| {
                let envelope = work(&worker).await?;
                let due = envelope.decode::<Timestamp>()?;
                completed(&worker, &envelope, Outcome::Completed).await?;
                Ok::<_, Failed>(due)
            })
            .try_collect::<Vec<_>>()
            .await;
        worker.close(Shutdown::default()).await?;
        assert_eq!(deliveries?.into_iter().sorted().collect::<Vec<_>>(), expected, "original job and {missed:?} occurrences");

        for (identity, offset) in [(DIGEST, 5), (INVENTORY, 1), (UNNAMED, 1), (EXPORTED, 5), (INVENTORY, 1)] {
            open(identity, &[offset], MissedTimes::Newest)?.close(Shutdown::default()).await?;
        }
        let jobs = expected.into_iter().map(|due| (DIGEST, due)).chain([(INVENTORY, ago(1)), (UNNAMED, ago(1)), (EXPORTED, ago(5))]);
        let messages = jobs.map(|(identity, due)| (identity.queue.to_owned(), due.to_string())).sorted().collect::<Vec<_>>();
        assert_eq!(sent(pool).await?, messages, "all jobs after {missed:?}, an older expression, independent names and a replica");
        Ok(())
    })
    .await
}
