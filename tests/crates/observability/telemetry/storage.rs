use core::{iter, num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, sync::nonpoison::Mutex};

use axum::{Router, body::Bytes, extract::State, routing::post};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use proptest::collection::vec;
use proptest::sample::{select, subsequence};
use proptest::{option, prop_oneof, property_test, strategy::Strategy};
use rstest::rstest;
use sqlx::{AssertSqlSafe, Connection};
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use uuid::Uuid;
use zirbana_faults::{block_on, cancel_after, wire::served};
use zirbana_telemetry::{
    Batch, OtlpExporter, Protocol, ServiceIdentity, Signal, TelemetryStore,
    export::Destination,
    storage::{BatchFilter, ErrorFilter, JournalEntry, Query, QueueFilter, Retention, StoreError},
};

use crate::fixtures::{Failure, RECEIVERS, at, attributes, empty_store, everything, line, logs, temporary_store};

// --- [VALUES] --------------------------------------------------------------------------

const AGE: u64 = 60;
const NOW: u64 = 1_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Step {
    Record { identity: Option<u128>, text: &'static str, receivers: Vec<&'static str> },
    Wait(u64),
    Deliver(&'static str),
    Abandon(&'static str),
}

#[derive(Debug)]
struct BatchState {
    identity: Option<u128>,
    text: &'static str,
    received: u64,
    asked: BTreeSet<&'static str>,
    owed: BTreeMap<&'static str, usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn texts(batch: &Batch) -> Vec<String> { batch.log_records().filter_map(|(_, record)| record.body.as_ref()).map(|body| format!("{body:?}")).collect() }

async fn stored(store: &TelemetryStore) -> Result<Vec<Vec<String>>, Failure> {
    let query = Query { until: Some(at(10 * NOW)), limit: NonZero::new(1_000), ..everything(BatchFilter::default()) };
    Ok(store.read(&query, at(10 * NOW)).await?.records.iter().rev().map(|held| texts(&held.batch)).collect())
}

fn expire(held: &mut Vec<BatchState>, now: u64) { held.retain(|batch| batch.received + AGE >= now); }

// --- [FIXTURES] ------------------------------------------------------------------------

fn note(text: &str) -> Batch { logs(&[], vec![line(NOW, text), line(NOW, "beside it")]) }
fn entry(position: &str, text: &str) -> JournalEntry { JournalEntry { position: Some(position.to_owned()), record: Some((ServiceIdentity::default(), line(NOW, text))) } }

fn incompressible(seed: u64, words: usize) -> String {
    let states = iter::successors(Some(seed), |state| Some(state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407)));
    states.skip(1).take(words).format_with("", |state, out| out(&format_args!("{state:016x}"))).to_string()
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let record = (option::of(0..2_u128), select(vec!["first", "second"]), subsequence(RECEIVERS.to_vec(), 0..=2)).prop_map(|(identity, text, receivers)| Step::Record { identity, text, receivers });
    let wait = select(vec![1, AGE / 2, AGE, AGE + 1]).prop_map(Step::Wait);
    let [deliver, abandon] = [Step::Deliver, Step::Abandon].map(|step| select(RECEIVERS.to_vec()).prop_map(step));
    vec(prop_oneof![4 => record, 2 => wait, 2 => deliver, 1 => abandon], 1..12)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RETENTION]

#[tokio::test]
async fn journal_progress_and_export_debt_follow_the_retained_batches() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let write = async |position: &str, second| store.record_journal("journal", &[entry(position, "record")], at(second), &["collector"]).await;
    write("first", NOW).await?;
    let queue = async || store.read(&Query::from(QueueFilter::default()), at(NOW + 1)).await.map(|page| page.records);
    let bytes = queue().await?.first().ok_or("missing initial export queue")?.bytes;
    let policy = |limit, backlog| [(Signal::Logs, Retention { age: Duration::from_secs(AGE), bytes: limit, backlog })];
    store.apply_retention(policy(None, NonZero::new(bytes)), at(NOW)).await?;
    write("second", NOW + 1).await?;
    write("second", NOW + 1).await?;
    let queues = queue().await?;
    let debt = queues.first().ok_or("missing retained export queue")?;
    assert_eq!((debt.bytes, debt.pending, debt.dropped, debt.oldest), (bytes, 1, 1, Some(at(NOW + 1))));
    let of_another = Query { origin: ServiceIdentity { name: Some("another".to_owned()), ..ServiceIdentity::default() }, ..Query::from(QueueFilter::default()) };
    assert_eq!(store.read(&of_another, at(NOW + 1)).await?.records.iter().map(|queue| queue.pending).collect::<Vec<_>>(), [0], "nothing of another service waits");
    let record = texts(&logs(&[], vec![line(NOW, "record")]));
    assert_eq!(stored(&store).await?, [record.clone(), record]);
    store.apply_retention(policy(NonZero::new(1), None), at(NOW + 1)).await?;
    write("third", NOW + 2).await?;
    assert_eq!(store.position("journal").await?.as_deref(), Some("third"), "the journal moves on where not even the notice fits");
    assert_eq!(queue().await?.first().ok_or("missing final export queue")?.dropped, 2);
    core::assert_matches!(stored(&store).await?.as_slice(), []);
    Ok(())
}

#[tokio::test]
async fn entries_that_exceed_the_limit_together_are_stored_apart_and_one_alone_leaves_a_notice() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    store.apply_retention([(Signal::Logs, Retention { age: Duration::from_secs(AGE), bytes: NonZero::new(2_500), .. })], at(NOW)).await?;
    let [first, second, fourth, fifth] = [1, 2, 4, 5].map(|seed| incompressible(seed, 50));
    let entries = [entry("1", &first), entry("2", &second), entry("3", &incompressible(3, 400)), entry("4", &fourth), entry("5", &fifth)];
    for read in [&entries[..4], &entries[1..]] {
        store.record_journal("journal", read, at(NOW), &[]).await?;
    }
    assert_eq!(store.position("journal").await?.as_deref(), Some("5"));
    let want = [vec![first, second], vec![StoreError::Oversized { signal: Signal::Logs, limit: 2_500 }.to_string()], vec![fourth], vec![fifth]];
    let want = want.map(|lines| texts(&logs(&[], lines.iter().map(|text| line(NOW, text)).collect())));
    assert_eq!(stored(&store).await?, want, "entries read again after a restart are stored once");
    Ok(())
}

#[tokio::test]
async fn entries_read_before_a_failure_are_stored_and_reading_goes_on_behind_them() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let (first, second) = (entry("1", "first"), entry("2", "second"));
    let failed = store.follow_journal::<Failure>("journal", stream::iter([Ok(first.clone()), Err("the reader ended".into())]), &[]).await;
    assert_eq!(failed.map_err(|failure| failure.to_string()), Err("the reader ended".to_owned()));
    assert_eq!(store.position("journal").await?.as_deref(), Some("1"));
    store.follow_journal::<Failure>("journal", stream::iter([Ok(first), Ok(second)]), &[]).await?;
    let want = ["first", "second"].map(|text| texts(&logs(&[], vec![line(NOW, text)])));
    assert_eq!(stored(&store).await?, want);
    Ok(())
}

#[property_test]
fn a_batch_is_stored_once_and_expires_even_while_owed(#[strategy = steps()] steps: Vec<Step>) {
    block_on(async {
        let arrived = Arc::<Mutex<Vec<Batch>>>::default();
        let answer = async |State(taken): State<Arc<Mutex<Vec<Batch>>>>, body: Bytes| {
            Batch::decode(Signal::Logs, Protocol::HttpProtobuf, &body).map(|batch| taken.lock().push(batch)).map_err(|failure| failure.to_string())
        };
        let (endpoint, _serving) = served(Router::new().route("/v1/logs", post(answer)).with_state(Arc::clone(&arrived))).await?;
        let exporter = OtlpExporter::new(&Destination { endpoint: endpoint.parse()?, protocol: None }.into(), [])?;
        let store = empty_store().await?;
        store.apply_retention([(Signal::Logs, Retention { age: Duration::from_secs(AGE), .. })], at(0)).await?;
        let (mut now, mut held) = (NOW, Vec::<BatchState>::new());
        for (turn, step) in steps.iter().enumerate() {
            match step {
                Step::Wait(seconds) => {
                    now += seconds;
                    store.expire(at(now)).await?;
                }
                Step::Record { identity, text, receivers } => {
                    let sequence = store.record(&note(text), at(now), identity.map(Uuid::from_u128), receivers).await?;
                    let repeated = held.iter_mut().find(|batch| (batch.identity, batch.text) == (*identity, *text));
                    assert_eq!(sequence.is_none(), repeated.is_some(), "{step:?}");
                    if let Some(batch) = repeated {
                        batch.owed.extend(receivers.iter().filter(|receiver| !batch.asked.contains(*receiver)).map(|receiver| (*receiver, turn)));
                        batch.asked.extend(receivers);
                        batch.received = now;
                    } else {
                        held.retain(|batch| identity.is_none() || batch.identity != *identity);
                        let (asked, owed) = (receivers.iter().copied().collect(), receivers.iter().map(|receiver| (*receiver, turn)).collect());
                        held.push(BatchState { identity: *identity, text, received: now, asked, owed });
                    }
                }
                Step::Deliver(receiver) => {
                    let export = store.deliver(&exporter, receiver, at(now)).await?;
                    let owed = held.iter_mut().filter_map(|batch| Some((batch.owed.remove(receiver)?, texts(&note(batch.text))))).collect::<BTreeMap<_, _>>().into_values().collect::<Vec<_>>();
                    let sent = arrived.lock().drain(..).map(|batch| texts(&batch)).collect::<Vec<_>>();
                    assert_eq!((export.accepted, sent), (owed.len() as u64, owed), "{receiver} is sent what it is owed, oldest first");
                }
                Step::Abandon(receiver) => {
                    store.abandon(receiver, at(now)).await?;
                    for batch in &mut held {
                        if batch.owed.remove(receiver).is_some() {
                            batch.asked.remove(receiver);
                        }
                    }
                }
            }
            expire(&mut held, now);
            assert_eq!(stored(&store).await?, held.iter().map(|batch| texts(&note(batch.text))).collect::<Vec<_>>(), "after {step:?}");
        }
        Ok(())
    })?;
}

#[rstest]
#[case::with_a_time(1, 1)]
#[case::without_a_time(0, 2)]
#[tokio::test]
async fn a_batch_that_arrives_again_is_a_repeat_where_its_records_state_a_time(#[case] second: u64, #[case] copies: usize) -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    for arrival in [NOW, NOW + 1] {
        store.record(&logs(&[], vec![line(second, "started")]), at(arrival), None, &[]).await?;
    }
    assert_eq!(stored(&store).await?.len(), copies);
    Ok(())
}

#[tokio::test]
async fn a_correction_takes_the_place_of_a_batch_that_waits_and_drops_it_where_it_is_not_sent() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    for (text, receivers) in [("first", &RECEIVERS[..]), ("corrected", &RECEIVERS[..1])] {
        store.record(&note(text), at(NOW), Some(Uuid::nil()), receivers).await?;
    }
    let queues = store.read(&Query::from(QueueFilter::default()), at(NOW)).await?.records;
    let read = queues.iter().map(|queue| (queue.destination.as_str(), queue.pending, queue.dropped)).collect::<Vec<_>>();
    assert_eq!(read, [("archive", 0, 1), ("collector", 1, 0)]);
    Ok(())
}

// --- [RECOVERY]

#[tokio::test]
async fn cancelling_a_write_leaves_the_batch_whole_or_absent() -> Result<(), Failure> {
    let ((folder, store), batch) = (temporary_store()?, note("written"));
    for text in ["first", "second", "third"] {
        store.record(&note(text), at(NOW), None, &[]).await?;
    }
    let whole = [stored(&store).await?, vec![texts(&batch)]].concat();
    let mut kept = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("history.sqlite"))).await?;
    sqlx::raw_sql("PRAGMA wal_checkpoint(TRUNCATE)").execute(&mut kept).await?;
    let mut stops = pin!(
        stream::iter(0..)
            .map(async |polls| -> Result<bool, Failure> {
                let (copied, next) = temporary_store()?;
                let path = copied.path().join("history.sqlite");
                fs_err::copy(folder.path().join("history.sqlite"), &path)?;
                let is_written = cancel_after(polls, TelemetryStore::new(&path).record(&batch, at(NOW), Some(Uuid::nil()), &RECEIVERS)).await.is_some();
                assert!([whole.get(..3), whole.get(..)].contains(&Some(&*stored(&next).await?)), "half a batch after {polls} polls");
                next.record(&batch, at(NOW), Some(Uuid::nil()), &RECEIVERS).await?;
                assert_eq!(stored(&next).await?, whole, "repeated after {polls} polls");

                let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
                sqlx::raw_sql("DROP TABLE telemetry_record").execute(&mut file).await?;
                file.close().await?;
                let is_indexed = cancel_after(polls, stored(&TelemetryStore::new(&path))).await.is_some();
                let next = TelemetryStore::new(&path);
                assert_eq!(stored(&next).await?, whole, "written and indexed again after {polls} polls");
                let found = next.read(&everything(BatchFilter { contains: Some("second".to_owned()), ..BatchFilter::default() }), at(NOW)).await?;
                assert_eq!(found.records.len(), 1, "words are found after {polls} polls");
                assert!(polls > 3 || !(is_written && is_indexed), "nothing was stopped");
                Ok(is_written && is_indexed)
            })
            .buffered(8)
    );
    while !stops.try_next().await?.ok_or("polls without an end")? {}
    Ok(())
}

#[tokio::test]
async fn an_open_store_answers_whole_after_another_process_emptied_its_index() -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    let failed = |second, text| LogRecord { severity_number: 17, ..line(second, text) };
    for batch in [note("first"), logs(&[], vec![failed(NOW, "declined"), line(NOW, "paid"), failed(NOW + 1, "expired")]), note("third")] {
        store.record(&batch, at(NOW), None, &[]).await?;
    }
    let failures = async || Ok::<_, Failure>(store.read(&everything(ErrorFilter::default()), at(10 * NOW)).await?.records.into_iter().filter_map(|group| group.exception.message).collect::<Vec<_>>());
    let whole = stored(&store).await?;
    assert_eq!(failures().await?, ["expired", "declined"], "a batch has more than one failure");
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("history.sqlite"))).await?;
    for table in ["source", "text", "record", "error", "resource", "usage"] {
        sqlx::raw_sql(AssertSqlSafe(format!("DELETE FROM telemetry_{table}"))).execute(&mut file).await?;
    }
    assert_eq!((stored(&store).await?, failures().await?), (whole, vec!["expired".to_owned(), "declined".to_owned()]));
    Ok(())
}

#[tokio::test]
async fn reading_a_history_that_is_absent_creates_none() -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    assert_eq!(stored(&store).await?, Vec::<Vec<String>>::new());
    assert!(!fs_err::exists(folder.path().join("history.sqlite"))?);
    Ok(())
}

#[rstest]
#[case::without_a_table_of_the_index("DROP TABLE telemetry_record", None)]
#[case::without_a_view("DROP VIEW telemetry_latest", None)]
#[case::without_a_column_that_may_be_absent("ALTER TABLE telemetry_exception DROP COLUMN deployment", None)]
#[case::without_a_column_every_row_has("ALTER TABLE telemetry_exception DROP COLUMN first", Some("telemetry_exception.first"))]
#[case::with_an_empty_column("ALTER TABLE telemetry_batch ADD COLUMN note TEXT", None)]
#[case::with_a_column_that_holds_a_value("ALTER TABLE telemetry_batch ADD COLUMN note TEXT; UPDATE telemetry_batch SET note = 'kept'", Some("note"))]
#[tokio::test]
async fn a_file_of_another_schema_is_read_whole_or_names_the_column_it_cannot_place(#[case] change: &'static str, #[case] refused: Option<&str>) -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    let (path, later) = (folder.path().join("history.sqlite"), NOW + 2 * AGE);
    store.apply_retention([(Signal::Logs, Retention { age: Duration::from_secs(AGE), .. })], at(0)).await?;
    let thrown = |second, text| LogRecord { attributes: attributes(&[("exception.type", "Declined")]), trace_id: vec![7; 16], ..line(second, text) };
    store.record(&logs(&[], vec![thrown(NOW, "forgotten")]), at(NOW), None, &[]).await?;
    store.record(&logs(&[], vec![thrown(later, "written"), line(later, "beside it")]), at(later), None, &RECEIVERS).await?;
    let known = async |opened: &TelemetryStore| {
        let (trace, contains) = (Some(Uuid::from_bytes([7; 16])), Some("written".to_owned()));
        let batches = Query::from(BatchFilter { trace, contains: contains.clone(), ..BatchFilter::default() });
        let errors = Query::from(ErrorFilter { trace, contains, ..ErrorFilter::default() });
        let named = opened.read(&batches, at(later)).await?.records.iter().map(|held| texts(&held.batch)).collect::<Vec<_>>();
        let groups = opened.read(&errors, at(later)).await?.records.into_iter().map(|group| (group.exception.kind, group.first, group.last)).collect::<Vec<_>>();
        Ok::<_, Failure>((stored(opened).await?, named, groups))
    };
    let whole = known(&store).await?;
    assert_eq!((&whole.1, &whole.2), (&vec![texts(&logs(&[], vec![line(later, "written")]))], &vec![(Some("Declined".to_owned()), at(NOW), at(later))]));

    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
    sqlx::raw_sql("CREATE INDEX own ON telemetry_batch (signal, last)").execute(&mut file).await?;
    sqlx::raw_sql(change).execute(&mut file).await?;
    let read = known(&TelemetryStore::new(&path)).await.map_err(|failure| failure.to_string());
    match refused {
        None => assert_eq!(read, Ok(whole)),
        Some(column) => core::assert_matches!(read, Err(failure) if failure.contains(column) && failure.contains("history.sqlite")),
    }
    let left =
        sqlx::query_as::<_, (i64, i64, i64)>("SELECT (SELECT count(*) FROM telemetry_batch), (SELECT count(*) FROM telemetry_delivery), (SELECT count(*) FROM sqlite_schema WHERE name = 'own')");
    assert_eq!(left.fetch_one(&mut file).await?, (1, RECEIVERS.len().try_into()?, 1), "rows and objects of others stay");
    Ok(())
}

// --- [VACUUM]

#[tokio::test]
async fn the_database_reclaims_pages_after_expiration() -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    store.apply_retention([(Signal::Logs, Retention { age: Duration::from_secs(AGE), .. })], at(0)).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("history.sqlite"))).await?;
    let mut pages = async || sqlx::query_scalar::<_, u32>("PRAGMA page_count").fetch_one(&mut file).await;
    let empty = pages().await?;
    for index in 0..64_u128 {
        let noise = (0..64).map(|entry| line(NOW, &Uuid::from_u128(((index << 64) | entry).wrapping_mul(0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C835)).to_string())).collect();
        store.record(&logs(&[], noise), at(NOW), None, &[]).await?;
    }
    let full = pages().await?;
    store.expire(at(NOW + 2 * AGE)).await?;
    let left = pages().await?;
    assert!(full > 2 * empty && left < empty + full / 10, "{left} of {full} pages are left, and {empty} hold nothing");
    Ok(())
}
