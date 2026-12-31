use core::{assert_matches, error::Error, iter, num::NonZero, pin::pin, time::Duration};

use futures::StreamExt;
use rstest::rstest;
use sqlx::postgres::PgConnectOptions;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_jobs::postgres::schema::StreamStorage;
use zirbana_jobs::postgres::{Cursor, StreamPage};
use zirbana_jobs::{DeadLetterFilter, GroupChange, InitialPosition, JobsError, NewRecord, Outcome, Replay};
use zirbana_jobs_tests::postgres::{local, stream};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{sqlstate, until};

use super::{EVENTS, Jobs, MAIL, ORDERS, events};

// --- [FIXTURES] ------------------------------------------------------------------------

const STORED: &str = "jobs.append_records('events') = 0 AND NOT EXISTS (SELECT FROM jobs.stream_buffer)";

const fn partitioned(records: NonZero<u32>) -> StreamStorage { StreamStorage { partition_size: records, max_bytes: None } }

async fn send_keyed(jobs: &Jobs, number: u32) -> Result<Uuid, Box<dyn Error>> { Ok(jobs.events().typed().send(jobs.pool(), &NewRecord::new(&number)?.with_key("order-7".to_owned())).await?) }

async fn age(jobs: &Jobs, records: &str) -> Result<(), sqlx::Error> {
    let aging = format!(
        "UPDATE jobs.stream_record SET sent_at = sent_at - interval '1 year' WHERE {records};
         UPDATE jobs.stream_partition p SET newest_sent_at = (
             SELECT max(r.sent_at) FROM jobs.stream_record r WHERE r.stream = p.stream AND r.position >= p.first_position AND r.position < p.end_position)"
    );
    jobs.database.execute(aging).await
}

async fn read(jobs: &Jobs, after: &Cursor) -> Result<Result<Vec<u64>, (Option<u64>, Cursor)>, JobsError> {
    Ok(match jobs.events().records(jobs.pool(), after, NonZero::<u16>::MAX).await? {
        StreamPage::Records(records) => Ok(records.iter().map(|record| record.position).collect()),
        StreamPage::Gap { lost, resume } => Err((lost, resume)),
    })
}

async fn dropped(jobs: &Jobs) -> Result<u64, JobsError> { Ok(jobs.schema().statistics(jobs.pool()).await?.consumer_groups.iter().map(|group| group.dropped).sum()) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [GROUPS]

#[tokio::test]
async fn a_group_reads_on_from_where_it_is_told_once_its_handlers_are_done() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[events()]).await?;
    let (pool, reader) = (jobs.pool(), jobs.reader());
    jobs.send_all(EVENTS, 0..4).await?;
    let handling = work(&reader).await?;
    assert_eq!(jobs.events().seek_group(pool, MAIL, InitialPosition::End).await?, GroupChange::Busy, "while a handler has a record");
    handling.complete(Outcome::Completed).await?;
    for (target, position) in [(InitialPosition::At(2), 2), (InitialPosition::Start, 0), (InitialPosition::End, 6)] {
        assert_eq!(jobs.events().seek_group(pool, MAIL, target).await?, GroupChange::Applied);
        jobs.send(EVENTS, position).await?;
        let next = work(&reader).await?;
        assert_eq!(next.envelope().position, Some(position), "the first record from {target:?}");
        next.complete(Outcome::Completed).await?;
    }
    assert_eq!([jobs.events().delete_group(pool, MAIL).await?, jobs.events().delete_group(pool, MAIL).await?], [GroupChange::Applied, GroupChange::Absent]);
    Ok(())
}

#[tokio::test]
async fn a_new_group_begins_at_the_first_record_though_it_opens_while_that_one_is_being_stored() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[stream(EVENTS, partitioned(const { NonZero::new(10).unwrap() }))]).await?;
    jobs.send_all(EVENTS, 0..10).await?;
    let mut storing = jobs.pool().begin().await?;
    jobs.schema().maintain(&mut *storing).await?;
    let reader = jobs.reader();
    let opened = {
        let mut opening = pin!(work(&reader));
        tokio::select! {
            early = &mut opening => return Err(format!("{early:?} before the records were stored").into()),
            waiting = until(jobs.pool(), "EXISTS (SELECT FROM jobs.consumer_group)") => waiting?,
        }
        storing.commit().await?;
        jobs.send(EVENTS, 10).await?;
        opening.await?
    };
    assert_eq!((opened.envelope().position, dropped(&jobs).await?), (Some(0), 0), "the first position a new group reads, and what it counts as dropped");
    Ok(())
}

#[tokio::test]
async fn records_stored_between_the_plan_and_the_snapshot_of_a_statement_are_not_passed_over() -> Result<(), Box<dyn Error>> {
    const PLANNED_AT: &str = "CREATE FUNCTION jobs.planned_at() RETURNS timestamptz LANGUAGE plpgsql IMMUTABLE AS
        $$ BEGIN PERFORM pg_advisory_xact_lock_shared(1); RETURN clock_timestamp(); END $$;
        DO $$ BEGIN EXECUTE replace(pg_get_functiondef('jobs.feed_group'::regproc), 'jobs.now() as at', 'jobs.planned_at() as at'); END $$";
    const STORE: &str = "SELECT jobs.append_records('events')";
    const FEED: &str = "SELECT jobs.feed_group('events', 'mail', NULL, 1, true, NULL)";
    let jobs = Jobs::of(&[stream(EVENTS, partitioned(const { NonZero::new(10).unwrap() }))]).await?;
    jobs.send_all(EVENTS, 0..10).await?;
    jobs.database.execute(STORE).await?;
    jobs.database.execute("SELECT jobs.feed_group('events', 'mail', NULL, 1, false, 10)").await?;
    jobs.send_all(EVENTS, 10..20).await?;
    jobs.database.execute(PLANNED_AT).await?;
    let mut storing = jobs.pool().begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(1)").execute(&mut *storing).await?;
    sqlx::query(STORE).execute(&mut *storing).await?;
    jobs.blocked_by(&mut storing, "COMMIT", sqlx::query(FEED).execute(jobs.pool())).await??;
    sqlx::query(FEED).execute(jobs.pool()).await?;
    let read = "SELECT ARRAY(SELECT stream_position FROM jobs.job ORDER BY 1), (SELECT sum(dropped_records) FROM jobs.consumer_group)::bigint";
    assert_eq!(sqlx::query_as::<_, (Vec<i64>, i64)>(read).fetch_one(jobs.pool()).await?, ((10..20).collect(), 0), "positions read, and records counted as dropped");
    Ok(())
}

#[tokio::test]
async fn a_replayed_dead_letter_holds_its_reader_at_the_limit_until_it_ends() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS), stream(EVENTS, partitioned(const { NonZero::new(2).unwrap() }))]).await?;
    let (pool, events, reader) = (jobs.pool(), jobs.events(), jobs.reader());
    send_keyed(&jobs, 0).await?;
    jobs.send_all(EVENTS, 1..4).await?;
    let dead = work(&reader).await?;
    let id = dead.envelope().lease.id;
    dead.complete(Outcome::Failed { reason: None }).await?;
    for _ in 1..4 {
        work(&reader).await?.complete(Outcome::Completed).await?;
    }
    jobs.send_all(EVENTS, 4..6).await?;
    let letters = async |group: &str| {
        let filter = DeadLetterFilter { limit: NonZero::<u16>::MIN, key: Some("order-7".to_owned()), group: Some(group.to_owned()), .. };
        events.dead_letters(pool, filter).await
    };
    let matching = letters(MAIL).await?;
    let [letter] = matching.as_array().ok_or_else(|| format!("expected the failed order, got {matching:?}"))?;
    assert_eq!((letter.id, letter.key.as_deref()), (id, Some("order-7")));
    assert_matches!(letters("audit").await?.as_slice(), []);
    let changes = [events.seek_group(pool, MAIL, InitialPosition::Start).await?, events.delete_group(pool, MAIL).await?];
    assert_eq!(changes, [GroupChange::HeldDeadLetters; 2], "moving the group cannot erase an unreleased failure");
    let replays = [jobs.orders().replay(pool, letter.occurrence()).await?, events.replay(pool, letter.occurrence()).await?];
    assert_eq!(replays, [Replay::Unavailable, Replay::Queued], "only the stream can replay its dead letter");
    let again = work(&reader).await?;
    assert_eq!((again.envelope().lease.id, again.envelope().position), (id, Some(0)), "the dead letter replayed behind its reader");
    let stats = events.statistics(pool).await?;
    assert_matches!(stats.queues.as_slice(), []);
    assert_matches!(stats.consumer_groups.as_slice(), [group] if (group.position, group.oldest_unfinished, group.blocked, group.lag) == (4, Some(0), true, 3));
    let next = sqlx::query_scalar::<_, i64>("SELECT l.position FROM jobs.lease('events', ARRAY[uuidv7()], 5, '1 min', NULL, 'mail', true) l").fetch_optional(pool).await?;
    assert_eq!(next, None, "the reader cannot advance past its lookahead limit");
    again.complete(Outcome::Completed).await?;
    assert_eq!(work(&reader).await?.envelope().position, Some(4), "the next record once the replayed one ended");
    Ok(())
}

#[tokio::test]
async fn a_worker_with_one_slot_reads_on_beside_a_run_that_waits_for_another_version() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[events()]).await?;
    let lease = || sqlx::query_scalar::<_, i64>("SELECT position FROM jobs.lease('events', ARRAY[uuidv7()], 5, '1 min', 'v2', 'mail', true)").fetch_optional(jobs.pool());
    jobs.send(EVENTS, 0).await?;
    assert_eq!(lease().await?, Some(0));
    jobs.database.execute("UPDATE jobs.job SET delivery = NULL, visible_at = jobs.now(), run_version = 'v1', routed = true").await?;
    jobs.send(EVENTS, 1).await?;
    assert_eq!(lease().await?, Some(1), "the record behind a run that this worker cannot take");
    Ok(())
}

// --- [ORDER]

#[tokio::test]
async fn a_record_waits_for_an_earlier_one_of_its_key_whose_row_another_session_holds() -> Result<(), Box<dyn Error>> {
    const LEASE: &str = "SELECT id, delivery FROM jobs.lease('events', ARRAY[uuidv7()], 5, '1 min', NULL, 'mail', true)";
    let jobs = Jobs::of(&[events()]).await?;
    let lease = || sqlx::query_as::<_, (Uuid, Uuid)>(LEASE).fetch_optional(jobs.pool());
    send_keyed(&jobs, 0).await?;
    let (id, delivery) = lease().await?.ok_or("the first record")?;
    send_keyed(&jobs, 1).await?;
    let mut holding = jobs.pool().begin().await?;
    sqlx::query("SELECT FROM jobs.job WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *holding).await?;
    assert_eq!(lease().await?, None, "the second record while the first one runs");
    holding.rollback().await?;
    sqlx::query("SELECT jobs.complete($1, $2)").bind(id).bind(delivery).execute(jobs.pool()).await?;
    assert!(lease().await?.is_some(), "the second record once the first one ended");
    Ok(())
}

#[tokio::test]
async fn cancelling_a_record_beside_the_replay_of_an_earlier_one_of_its_key_ends_both() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[events()]).await?;
    let (pool, events, reader) = (jobs.pool(), jobs.events(), jobs.reader());
    for number in 0..2 {
        send_keyed(&jobs, number).await?;
    }
    work(&reader).await?.complete(Outcome::Failed { reason: None }).await?;
    let later = work(&reader).await?;
    let id = later.envelope().lease.id;
    later.complete(Outcome::Retry { delay: Some(Duration::from_hours(1)), reason: None }).await?;
    reader.close().await?;
    let letters = events.dead_letters(pool, NonZero::<u16>::MAX.into()).await?;
    let [letter] = letters.as_array().ok_or_else(|| format!("expected one failure, got {letters:?}"))?;
    let mut holding = pool.begin().await?;
    sqlx::query("SELECT FROM jobs.job WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *holding).await?;
    let releasing = async {
        until(pool, "(SELECT count(*) = 2 FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock')").await?;
        Ok::<_, Box<dyn Error>>(holding.rollback().await?)
    };
    let (cancelled, replayed, released) = tokio::join!(events.cancel(pool, id), events.replay(pool, letter.occurrence()), releasing);
    released?;
    assert_eq!((cancelled?, replayed?), (true, Replay::Queued));
    Ok(())
}

// --- [LIVE_READING]

#[tokio::test]
async fn a_client_follows_a_stream_and_learns_what_it_missed() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[stream(EVENTS, partitioned(const { NonZero::new(2).unwrap() }))]).await?;
    let (pool, events) = (jobs.pool(), jobs.events());
    let postgres = jobs.postgres.clone().with_notifications(PgConnectOptions::clone(&pool.connect_options()));
    jobs.send(EVENTS, 0).await?;
    let below = sqlx::query("SELECT jobs.stream_cursor('events', at_position => -1)").execute(pool).await;
    assert_eq!(sqlstate(below)?.as_deref(), Some("JB003"), "a position below the first one");
    let opened = events.cursor(pool, InitialPosition::End).await?;
    let mut following = pin!(postgres.follow(EVENTS.to_owned(), opened, const { NonZero::new(10).unwrap() }));
    let mut received = Vec::new();
    for number in 1..4 {
        let (page, sent) = tokio::join!(timeout(Duration::from_secs(30), following.next()), jobs.send(EVENTS, number));
        sent?;
        match page?.ok_or("the stream ended")?? {
            StreamPage::Records(records) => received.extend(records),
            gap @ StreamPage::Gap { .. } => return Err(format!("{gap:?} while nothing expired").into()),
        }
    }
    assert_eq!(received.iter().map(|record| (record.position, record.payload.get())).collect::<Vec<_>>(), [(1, "1"), (2, "2"), (3, "3")]);
    let last = received.last().map(|record| record.cursor.to_string()).ok_or("no record")?;
    assert_eq!(read(&jobs, &Cursor::from(last)).await?, Ok(Vec::new()), "behind the last record, from a cursor that a client saved as text");
    jobs.send_all(EVENTS, 4..7).await?;
    until(pool, STORED).await?;
    age(&jobs, "position < 6").await?;
    let behind = events.cursor(pool, InitialPosition::At(4)).await?;
    jobs.maintained().await?;
    let Err((lost, resume)) = read(&jobs, &behind).await? else { return Err("no gap after two records expired unread".into()) };
    assert_eq!((lost, read(&jobs, &resume).await?), (Some(2), Ok(vec![6])), "records that expired behind the cursor, and what follows them");
    jobs.database.execute("UPDATE jobs.stream SET generation = uuidv7()").await?;
    let Err((None, resume)) = read(&jobs, &resume).await? else { return Err("no gap for a cursor of a stream that was made again".into()) };
    assert_eq!(read(&jobs, &resume).await?, Ok(vec![6]));
    Ok(())
}

#[rstest]
#[case::short_of_the_cursor(0)]
#[case::past_the_cursor(4)]
#[tokio::test]
async fn a_client_of_a_restored_stream_goes_on_with_the_first_record_it_has_not_seen(#[case] sent_since: u32) -> Result<(), Box<dyn Error>> {
    const LATE: &str = "SELECT jobs.append_records('events');
        INSERT INTO jobs.stream_buffer (id, stream, payload, sent_at) VALUES (uuidv7(), 'events', '99', now() - interval '1 hour')";
    let jobs = Jobs::of(&[events()]).await?;
    jobs.send_all(EVENTS, 0..5).await?;
    let seen = jobs.events().cursor(jobs.pool(), InitialPosition::End).await?;
    jobs.database.execute("DELETE FROM jobs.stream_record WHERE position >= 3; UPDATE jobs.stream SET next_position = 3").await?;
    jobs.send_all(EVENTS, 10..10 + sent_since).await?;
    jobs.database.execute(LATE).await?;
    let Err((None, mut cursor)) = read(&jobs, &seen).await? else { return Err("the stream went on as if nothing had happened".into()) };
    let mut received = Vec::new();
    while let StreamPage::Records(records) = jobs.events().records(jobs.pool(), &cursor, NonZero::<u16>::MAX).await?
        && let Some(last) = records.last()
    {
        cursor = last.cursor.clone();
        received.append(&mut records.iter().map(|record| Ok((record.position, record.decode::<u32>()?))).collect::<Result<Vec<_>, Box<dyn Error>>>()?);
    }
    assert_eq!(received, iter::zip(3.., (10..10 + sent_since).chain([99])).collect::<Vec<_>>(), "also the one that a sender with an outage behind it delivers last");
    Ok(())
}

#[tokio::test]
async fn a_reader_behind_an_append_that_rolls_back_gets_the_record_all_the_same() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[events()]).await?;
    let start = jobs.events().cursor(jobs.pool(), InitialPosition::End).await?;
    jobs.send(EVENTS, 0).await?;
    let mut storing = jobs.pool().begin().await?;
    sqlx::query("SELECT jobs.append_records('events')").execute(&mut *storing).await?;
    assert_eq!(jobs.blocked_by(&mut storing, "ROLLBACK", read(&jobs, &start)).await??, Ok(vec![0]));
    Ok(())
}

// --- [EXPIRY]

#[tokio::test]
async fn a_stream_past_its_size_drops_its_oldest_records_and_tells_the_reader_how_many() -> Result<(), Box<dyn Error>> {
    let stored = |max_bytes| stream(EVENTS, StreamStorage { max_bytes, ..partitioned(const { NonZero::new(10).unwrap() }) });
    let jobs = Jobs::of(&[stored(None)]).await?;
    let (pool, reader) = (jobs.pool(), jobs.reader());
    jobs.send_all(EVENTS, 0..25).await?;
    let first = work(&reader).await?;
    until(pool, "NOT EXISTS (SELECT FROM jobs.stream_buffer)").await?;
    jobs.schema().define(pool, &stored(Some(NonZero::<u64>::MIN))).await?;
    while jobs.database.value::<i64>("SELECT min(position) FROM jobs.stream_record").await? < 20 {
        jobs.schema().maintain(pool).await?;
        jobs.schema().retire_partitions(&mut *pool.acquire().await?).await?;
    }
    first.complete(Outcome::Completed).await?;
    let mut positions = Vec::new();
    while positions.last() != Some(&24) {
        let next = work(&reader).await?;
        positions.extend(next.envelope().position);
        next.complete(Outcome::Completed).await?;
    }
    assert_eq!((dropped(&jobs).await?, positions), (10, (1..10).chain(20..25).collect()), "the records the group never read, and the positions it read after its first");
    Ok(())
}

#[tokio::test]
async fn records_expire_from_the_oldest_on_so_no_page_has_a_hole() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[stream(EVENTS, partitioned(const { NonZero::new(10).unwrap() }))]).await?;
    jobs.send_all(EVENTS, 0..16).await?;
    until(jobs.pool(), STORED).await?;
    age(&jobs, "position < 12 AND position <> 7").await?;
    jobs.maintained().await?;
    let start = jobs.events().cursor(jobs.pool(), InitialPosition::At(8)).await?;
    assert_eq!(read(&jobs, &start).await?, Ok((8..16).collect()));
    Ok(())
}

#[tokio::test]
async fn an_expired_partition_waits_for_an_open_dump_while_records_are_stored_and_read_beside_it() -> Result<(), Box<dyn Error>> {
    const HELD: &str = "SELECT count(*) FROM jobs.stream_record";
    let jobs = Jobs::of(&[stream(EVENTS, partitioned(const { NonZero::new(2).unwrap() }))]).await?;
    let (pool, schema) = (jobs.pool(), jobs.schema());
    jobs.send_all(EVENTS, 0..2).await?;
    jobs.database.execute("SELECT jobs.append_records('events')").await?;
    let mut dump = pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ").await?;
    assert_eq!(sqlx::query_scalar::<_, i64>(HELD).fetch_one(&mut *dump).await?, 2, "what the dump reads at first");
    age(&jobs, "true").await?;
    jobs.maintained().await?;
    let mut owner = pool.acquire().await?;
    sqlx::query("SET lock_timeout = '100ms'").execute(&mut *owner).await?;
    assert_matches!(schema.retire_partitions(&mut owner).await, Err(failure @ JobsError::Schema { .. }) if failure.is_transient(), "while the dump is open");
    jobs.send_all(EVENTS, 2..4).await?;
    let start = jobs.events().cursor(pool, InitialPosition::Start).await?;
    assert_eq!(read(&jobs, &start).await?, Ok(vec![2, 3]));
    assert_eq!(sqlx::query_scalar::<_, i64>(HELD).fetch_one(&mut *dump).await?, 2, "what the dump still reads");
    dump.rollback().await?;
    schema.retire_partitions(&mut owner).await?;
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT first_position FROM jobs.stream_partition ORDER BY 1").fetch_all(pool).await?, [2, 4]);
    Ok(())
}

#[tokio::test]
async fn a_group_has_nothing_left_to_read_once_its_records_expired_though_a_dump_holds_their_tables() -> Result<(), Box<dyn Error>> {
    let stored = |name, partition_size| stream(name, partitioned(partition_size));
    let jobs = Jobs::of(&[stored(EVENTS, const { NonZero::new(100).unwrap() }), stored("other", const { NonZero::new(10).unwrap() })]).await?;
    let (pool, schema) = (jobs.pool(), jobs.schema());
    for (name, records) in [(EVENTS, 5), ("other", 10)] {
        jobs.send_all(name, 0..records).await?;
    }
    schema.maintain(pool).await?;
    age(&jobs, "true").await?;
    let mut dump = pool.begin().await?;
    sqlx::query("LOCK TABLE jobs.stream_record IN ACCESS SHARE MODE").execute(&mut *dump).await?;
    schema.maintain(pool).await?;
    let reader = jobs.reader();
    tokio::select! {
        early = work(&reader) => return Err(format!("{early:?} though every record expired").into()),
        opened = until(pool, "EXISTS (SELECT FROM jobs.consumer_group)") => opened?,
    }
    let groups = schema.statistics(pool).await?.consumer_groups;
    assert_eq!(groups.iter().map(|group| (group.lag, group.dropped)).collect::<Vec<_>>(), [(0, 0)], "what the group still has to read, and what it counts as dropped");
    dump.rollback().await?;
    Ok(())
}
