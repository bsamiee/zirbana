use core::{assert_matches, error::Error, iter, num::NonZero, pin::pin, time::Duration};

use futures::StreamExt;
use rstest::rstest;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_jobs::postgres::schema::StreamStorage;
use zirbana_jobs::postgres::{Cursor, StreamPage};
use zirbana_jobs::{DeadLetterFilter, GroupChange, InitialPosition, JobsError, NewRecord, Outcome, Replay, WorkerConfig};
use zirbana_jobs_tests::postgres::{Jobs, local, stream};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{sqlstate, until};

use super::{EVENTS, MAIL, ORDERS, events};

// --- [VALUES] --------------------------------------------------------------------------

const STORED: &str = "jobs.append_records('events') = 0 AND NOT EXISTS (SELECT FROM jobs.stream_buffer)";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn send_keyed(jobs: &Jobs, number: u32) -> Result<Uuid, Box<dyn Error>> { Ok(jobs.stream(EVENTS).typed().send(jobs.pool(), &NewRecord::new(&number)?.with_key("order-7".to_owned())).await?) }
async fn age(jobs: &Jobs, records: &str) -> Result<(), sqlx::Error> { jobs.execute(format!("UPDATE jobs.stream_record SET sent_at = sent_at - interval '1 year' WHERE {records}")).await }

async fn read(jobs: &Jobs, after: &Cursor) -> Result<Result<Vec<u64>, (Option<u64>, Cursor)>, JobsError> {
    Ok(match jobs.stream(EVENTS).records(jobs.pool(), after, NonZero::<u16>::MAX).await? {
        StreamPage::Records(records) => Ok(records.iter().map(|record| record.position).collect()),
        StreamPage::Gap { lost, resume } => Err((lost, resume)),
    })
}

async fn dropped(jobs: &Jobs) -> Result<u64, JobsError> { Ok(jobs.schema().statistics(jobs.pool()).await?.consumer_groups.iter().map(|group| group.dropped).sum()) }

// --- [FIXTURES] ------------------------------------------------------------------------

const fn partitioned(records: NonZero<u32>) -> StreamStorage { StreamStorage { partition_size: records, max_bytes: None } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [GROUPS]

#[tokio::test]
async fn a_group_moves_and_ends_once_its_handlers_are_done_and_its_failures_released() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS), stream(EVENTS, partitioned(const { NonZero::new(2).unwrap() }))]).await?;
    let (pool, events, reader) = (jobs.pool(), jobs.stream(EVENTS), jobs.reader(EVENTS, MAIL));
    send_keyed(&jobs, 0).await?;
    jobs.send_all(EVENTS, 1..4).await?;
    let failing = work(&reader).await?;
    let id = failing.envelope().lease.id;
    let changes = async || Ok::<_, JobsError>([events.seek_group(pool, MAIL, InitialPosition::Start).await?, events.delete_group(pool, MAIL).await?]);
    assert_eq!(changes().await?, [GroupChange::Busy; 2], "while a handler has a record");
    failing.complete(Outcome::Failed { reason: None }).await?;
    for _ in 1..4 {
        work(&reader).await?.complete(Outcome::Completed).await?;
    }
    assert_eq!(changes().await?, [GroupChange::HeldDeadLetters; 2], "while a failure is unreleased");
    jobs.send_all(EVENTS, 4..6).await?;
    let letters = async |group: &str| {
        let filter = DeadLetterFilter { limit: NonZero::<u16>::MIN, key: Some("order-7".to_owned()), group: Some(group.to_owned()), .. };
        events.dead_letters(pool, filter).await
    };
    let matching = letters(MAIL).await?;
    let [letter] = matching.as_array().ok_or_else(|| format!("expected the failed order, got {matching:?}"))?;
    assert_eq!((letter.id, letter.key.as_deref(), letters("audit").await?.len()), (id, Some("order-7"), 0));
    let replays = [jobs.queue(ORDERS).replay(pool, letter.occurrence()).await?, events.replay(pool, letter.occurrence()).await?];
    assert_eq!(replays, [Replay::Unavailable, Replay::Queued], "only the stream can replay its dead letter");
    let again = work(&reader).await?;
    let groups = events.statistics(pool).await?.consumer_groups;
    assert_matches!(groups.as_slice(), [group] if (group.position, group.oldest_unfinished, group.blocked, group.lag) == (4, Some(0), true, 3), "behind its limit: {groups:?}");
    again.complete(Outcome::Completed).await?;
    for (target, position) in [(InitialPosition::At(2), 2), (InitialPosition::Start, 0), (InitialPosition::End, 8)] {
        assert_eq!(events.seek_group(pool, MAIL, target).await?, GroupChange::Applied);
        jobs.send(EVENTS, position).await?;
        let next = work(&reader).await?;
        assert_eq!(next.envelope().position, Some(position), "the first record from {target:?}");
        next.complete(Outcome::Completed).await?;
    }
    assert_eq!([events.delete_group(pool, MAIL).await?, events.delete_group(pool, MAIL).await?], [GroupChange::Applied, GroupChange::Absent]);
    Ok(())
}

#[tokio::test]
async fn a_new_group_begins_at_the_first_record_though_it_opens_while_that_one_is_being_stored() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[stream(EVENTS, partitioned(const { NonZero::new(10).unwrap() }))]).await?;
    jobs.send_all(EVENTS, 0..10).await?;
    let mut storing = jobs.pool().begin().await?;
    jobs.schema().maintain(&mut *storing).await?;
    let reader = jobs.reader(EVENTS, MAIL);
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
async fn a_worker_with_one_slot_reads_on_beside_a_run_that_waits_for_another_version() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[events()]).await?;
    let config = WorkerConfig { version: Some("v2".to_owned()), ..WorkerConfig::default() };
    jobs.send(EVENTS, 0).await?;
    let waiting = jobs.lease(EVENTS, Some(MAIL), &config).await?.ok_or("the first record")?;
    jobs.execute("UPDATE jobs.job SET delivery = NULL, visible_at = jobs.now(), run_version = 'v1', routed = true").await?;
    jobs.send(EVENTS, 1).await?;
    let next = jobs.lease(EVENTS, Some(MAIL), &config).await?.ok_or("the record behind a run that this worker cannot take")?;
    assert_ne!(next.id, waiting.id);
    Ok(())
}

// --- [ORDER]

#[tokio::test]
async fn a_record_waits_for_an_earlier_one_of_its_key_whose_row_another_session_holds() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[events()]).await?;
    let config = WorkerConfig::default();
    let lease = || jobs.lease(EVENTS, Some(MAIL), &config);
    send_keyed(&jobs, 0).await?;
    let first = lease().await?.ok_or("the first record")?;
    send_keyed(&jobs, 1).await?;
    let mut holding = jobs.pool().begin().await?;
    sqlx::query("SELECT FROM jobs.job WHERE id = $1 FOR UPDATE").bind(first.id).execute(&mut *holding).await?;
    assert_eq!(lease().await?, None, "the second record while the first one runs");
    holding.rollback().await?;
    jobs.schema().complete(jobs.pool(), &first).await?;
    assert!(lease().await?.is_some(), "the second record once the first one ended");
    Ok(())
}

#[tokio::test]
async fn cancelling_a_record_beside_the_replay_of_an_earlier_one_of_its_key_ends_both() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[events()]).await?;
    let (pool, events, reader) = (jobs.pool(), jobs.stream(EVENTS), jobs.reader(EVENTS, MAIL));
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
    let (pool, events) = (jobs.pool(), jobs.stream(EVENTS));
    let postgres = jobs.postgres.clone().with_notifications(jobs.login());
    jobs.send(EVENTS, 0).await?;
    let below = sqlx::query("SELECT jobs.stream_cursor('events', '-1')").execute(pool).await;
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
    jobs.execute("UPDATE jobs.stream SET generation = uuidv7()").await?;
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
        INSERT INTO jobs.stream_buffer (id, stream, payload, sent_at, buffered_at) VALUES (uuidv7(), 'events', '99', now() - interval '1 hour', jobs.now())";
    let jobs = Jobs::of(&[events()]).await?;
    jobs.send_all(EVENTS, 0..5).await?;
    let seen = jobs.stream(EVENTS).cursor(jobs.pool(), InitialPosition::End).await?;
    jobs.execute("DELETE FROM jobs.stream_record WHERE position >= 3; UPDATE jobs.stream SET next_position = 3").await?;
    jobs.send_all(EVENTS, 10..10 + sent_since).await?;
    jobs.execute(LATE).await?;
    let Err((None, mut cursor)) = read(&jobs, &seen).await? else { return Err("the stream went on as if nothing had happened".into()) };
    let mut received = Vec::new();
    while let StreamPage::Records(records) = jobs.stream(EVENTS).records(jobs.pool(), &cursor, NonZero::<u16>::MAX).await?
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
    let start = jobs.stream(EVENTS).cursor(jobs.pool(), InitialPosition::End).await?;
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
    let (pool, reader) = (jobs.pool(), jobs.reader(EVENTS, MAIL));
    jobs.send_all(EVENTS, 0..25).await?;
    let first = work(&reader).await?;
    until(pool, "NOT EXISTS (SELECT FROM jobs.stream_buffer)").await?;
    jobs.schema().define(pool, &stored(Some(NonZero::<u64>::MIN))).await?;
    while jobs.value::<i64>("SELECT min(position) FROM jobs.stream_record").await? < 24 {
        jobs.schema().maintain(pool).await?;
    }
    first.complete(Outcome::Completed).await?;
    let mut positions = Vec::new();
    while positions.last() != Some(&24) {
        let next = work(&reader).await?;
        positions.extend(next.envelope().position);
        next.complete(Outcome::Completed).await?;
    }
    assert_eq!((dropped(&jobs).await?, positions), (14, (1..10).chain([24]).collect()), "the records the group never read, and the positions it read after its first");
    Ok(())
}

#[tokio::test]
async fn records_expire_from_the_oldest_on_so_no_page_has_a_hole() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[stream(EVENTS, partitioned(const { NonZero::new(10).unwrap() }))]).await?;
    jobs.send_all(EVENTS, 0..16).await?;
    until(jobs.pool(), STORED).await?;
    age(&jobs, "position < 12 AND position <> 7").await?;
    jobs.maintained().await?;
    let start = jobs.stream(EVENTS).cursor(jobs.pool(), InitialPosition::At(8)).await?;
    assert_eq!(read(&jobs, &start).await?, Ok((8..16).collect()));
    Ok(())
}
