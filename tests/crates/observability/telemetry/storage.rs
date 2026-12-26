use core::{num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, sync::nonpoison::Mutex};

use axum::{Router, body::Bytes, extract::State, routing::post};
use futures::{StreamExt, TryStreamExt, future::join_all, stream};
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use proptest::collection::vec;
use proptest::sample::{select, subsequence};
use proptest::{option, prop_oneof, property_test, strategy::Strategy};
use sqlx::{AssertSqlSafe, Connection};
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use uuid::Uuid;
use zirbana_faults::{abandoned, ran, wire::served};
use zirbana_telemetry::{
    Batch, OtlpExporter, Protocol, Signal, TelemetryStore,
    export::Destination,
    storage::{Query, Retention, StoreError},
};

use crate::fixtures::{Failure, RECEIVERS, at, attributes, empty_store, line, logs, temporary_store};

// --- [FIXTURES] ------------------------------------------------------------------------

const AGE: u64 = 60;
const NOW: u64 = 1_000;

fn note(text: &str) -> Batch { logs(&[], vec![line(NOW, text), line(NOW, "beside it")]) }

fn texts(batch: &Batch) -> Vec<String> { batch.log_records().filter_map(|(_, record)| record.body.as_ref()).map(|body| format!("{body:?}")).collect() }

async fn stored(store: &TelemetryStore) -> Result<Vec<Vec<String>>, Failure> {
    let query = Query { since: Some(at(0)), until: Some(at(10 * NOW)), limit: NonZero::new(1_000), ..Query::default() };
    Ok(store.batches(&query, at(10 * NOW)).await?.records.iter().rev().map(|held| texts(&held.batch)).collect())
}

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

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let record = (option::of(0..2_u128), select(vec!["first", "second"]), subsequence(RECEIVERS.to_vec(), 0..=2)).prop_map(|(identity, text, receivers)| Step::Record { identity, text, receivers });
    let wait = select(vec![1, AGE / 2, AGE, AGE + 1]).prop_map(Step::Wait);
    let [deliver, abandon] = [Step::Deliver, Step::Abandon].map(|step| select(RECEIVERS.to_vec()).prop_map(step));
    vec(prop_oneof![4 => record, 2 => wait, 2 => deliver, 1 => abandon], 1..12)
}

fn expire(held: &mut Vec<BatchState>, now: u64) { held.retain(|batch| batch.received + AGE >= now); }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RETENTION]

#[tokio::test]
async fn journal_progress_and_export_debt_follow_the_retained_batches() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let batch = note("record");
    let write = async |position: &str, second| store.record_checkpoint(&batch, at(second), &["collector"], "journal", position).await;
    write("first", NOW).await?;
    let queue = async || store.exports(&Query::default(), at(NOW + 1)).await;
    let bytes = queue().await?.records.first().ok_or("missing initial export queue")?.bytes;
    let policy = |limit, backlog| [(Signal::Logs, Retention { age: Duration::from_secs(AGE), bytes: limit, backlog })];
    store.apply_retention(policy(None, NonZero::new(bytes)), at(NOW)).await?;
    write("second", NOW + 1).await?;
    write("second", NOW + 1).await?;
    let entries = queue().await?;
    let debt = entries.records.first().ok_or("missing retained export queue")?;
    assert_eq!((debt.bytes, debt.pending, debt.dropped, debt.oldest), (bytes, 1, 1, Some(at(NOW + 1))));
    assert_eq!(stored(&store).await?, [texts(&batch), texts(&batch)]);
    store.apply_retention(policy(NonZero::new(bytes - 1), None), at(NOW + 1)).await?;
    core::assert_matches!(write("third", NOW + 2).await, Err(StoreError::Oversized { .. }));
    assert_eq!(store.checkpoint("journal").await?.as_deref(), Some("second"));
    assert_eq!(queue().await?.records.first().ok_or("missing final export queue")?.dropped, 2);
    core::assert_matches!(stored(&store).await?.as_slice(), []);
    Ok(())
}

#[property_test]
fn a_batch_is_stored_once_and_expires_even_while_owed(#[strategy = steps()] steps: Vec<Step>) {
    ran(async {
        let arrived = Arc::<Mutex<Vec<Batch>>>::default();
        let answer = async |State(taken): State<Arc<Mutex<Vec<Batch>>>>, body: Bytes| {
            Batch::decode(Signal::Logs, Protocol::HttpProtobuf, &body).map(|batch| taken.lock().push(batch)).map_err(|failure| failure.to_string())
        };
        let (endpoint, _serving) = served(Router::new().route("/v1/logs", post(answer)).with_state(Arc::clone(&arrived))).await?;
        let exporter = OtlpExporter::new(&Destination { endpoint: endpoint.parse()?, protocol: None }.into(), [])?;
        let store = empty_store().await?;
        store.retain(Signal::Logs, Duration::from_secs(AGE), at(0)).await?;
        let (mut now, mut held) = (NOW, Vec::<BatchState>::new());
        for (turn, step) in steps.iter().enumerate() {
            match step {
                Step::Wait(seconds) => {
                    now += seconds;
                    store.expire(at(now)).await?;
                }
                Step::Record { identity, text, receivers } => {
                    let sequence = store.record(&note(text), at(now), identity.map(Uuid::from_u128), receivers).await?;
                    let repeated = held.iter_mut().find(|batch| identity.is_some() && (batch.identity, batch.text) == (*identity, *text));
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
                    held.iter_mut().for_each(|batch| _ = batch.owed.remove(receiver));
                }
            }
            expire(&mut held, now);
            assert_eq!(stored(&store).await?, held.iter().map(|batch| texts(&note(batch.text))).collect::<Vec<_>>(), "after {step:?}");
        }
        Ok(())
    })?;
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
                let is_written = abandoned(polls, TelemetryStore::new(&path).record(&batch, at(NOW), Some(Uuid::nil()), &RECEIVERS)).await.is_some();
                assert!([whole.get(..3), whole.get(..)].contains(&Some(&*stored(&next).await?)), "half a batch after {polls} polls");
                next.record(&batch, at(NOW), Some(Uuid::nil()), &RECEIVERS).await?;
                assert_eq!(stored(&next).await?, whole, "repeated after {polls} polls");

                let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
                sqlx::raw_sql("DROP TABLE telemetry_record").execute(&mut file).await?;
                file.close().await?;
                let is_indexed = abandoned(polls, stored(&TelemetryStore::new(&path))).await.is_some();
                assert_eq!(stored(&next).await?, whole, "written and indexed again after {polls} polls");
                let found = next.batches(&Query { contains: Some("second".to_owned()), since: Some(at(0)), ..Query::default() }, at(NOW)).await?;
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
async fn a_file_of_another_schema_is_read_whole_or_names_the_column_it_lacks() -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    let path = folder.path().join("history.sqlite");
    assert_eq!(stored(&store).await?, Vec::<Vec<String>>::new());
    assert!(!fs_err::exists(&path)?, "reading a history that is absent creates none");
    store.retain(Signal::Logs, Duration::from_secs(AGE), at(0)).await?;
    let later = NOW + 2 * AGE;
    let thrown = |second, text| LogRecord { attributes: attributes(&[("exception.type", "Declined")]), trace_id: vec![7; 16], ..line(second, text) };
    store.record(&logs(&[], vec![thrown(NOW, "forgotten")]), at(NOW), None, &[]).await?;
    store.record(&logs(&[], vec![thrown(later, "written"), line(later, "beside it")]), at(later), None, &RECEIVERS).await?;
    let known = async |opened: &TelemetryStore| {
        let query = Query { since: Some(at(0)), contains: Some("written".to_owned()), trace: Some("07".repeat(16)), ..Query::default() };
        let named = opened.batches(&query, at(later)).await?.records.iter().map(|held| texts(&held.batch)).collect::<Vec<_>>();
        let groups = opened.errors(&query, at(later)).await?.records.into_iter().map(|group| (group.exception.kind, group.first, group.last)).collect::<Vec<_>>();
        Ok::<_, Failure>((stored(opened).await?, named, groups))
    };
    let whole = known(&store).await?;
    let written = texts(&logs(&[], vec![line(later, "written")]));
    assert_eq!((&whole.1, &whole.2), (&vec![written], &vec![(Some("Declined".to_owned()), at(NOW), at(later))]));

    let options = SqliteConnectOptions::new().filename(&path).foreign_keys(false).pragma("legacy_alter_table", "ON");
    let mut file = SqliteConnection::connect_with(&options).await?;
    sqlx::raw_sql("PRAGMA wal_checkpoint(TRUNCATE)").execute(&mut file).await?;
    let changes = sqlx::query_as::<_, (String, Option<String>)>(
        "
        WITH evidence (name) AS (VALUES ('retention'), ('telemetry_batch'), ('telemetry_exception'), ('telemetry_limit'), ('telemetry_delivery'), ('telemetry_queue'))
        SELECT format('DROP %s %s', type, name), NULL FROM sqlite_schema
        WHERE sql IS NOT NULL AND name NOT IN (SELECT 'sqlite_sequence' UNION ALL SELECT name FROM evidence UNION ALL SELECT name FROM pragma_table_list WHERE type = 'shadow')
        UNION ALL
        SELECT format('CREATE TABLE earlier AS SELECT %s FROM %s; DROP TABLE %s; ALTER TABLE earlier RENAME TO %s', group_concat(kept.name), held.name, held.name, held.name),
               iif(lacking.\"notnull\" AND lacking.dflt_value IS NULL AND held.name IN evidence, held.name || '.' || lacking.name, NULL)
        FROM pragma_table_list AS held JOIN pragma_table_xinfo(held.name) AS lacking JOIN pragma_table_xinfo(held.name) AS kept ON kept.name <> lacking.name
        WHERE held.type = 'table' AND held.name NOT LIKE 'sqlite_%' AND lacking.hidden = 0 AND kept.hidden = 0 GROUP BY held.name, lacking.name
        ",
    );
    let changes = changes.fetch_all(&mut file).await?;
    file.close().await?;
    assert!(changes.len() > 40, "every object and column is drawn once");
    for (index, (change, refused)) in changes.into_iter().enumerate() {
        let earlier = folder.path().join(format!("{index}.sqlite"));
        fs_err::copy(&path, &earlier)?;
        let mut held = SqliteConnection::connect_with(&options.clone().filename(&earlier)).await?;
        sqlx::raw_sql(AssertSqlSafe(change.clone())).execute(&mut held).await?;
        let read = known(&TelemetryStore::new(&earlier)).await;
        match refused {
            None => assert_eq!(read.map_err(|failure| format!("{change}: {failure}"))?, whole, "{change}"),
            Some(column) => {
                let failure = read.err().map_or_default(|failure| failure.to_string());
                assert!(failure.contains(&column) && failure.contains(&format!("{index}.sqlite")), "{change}: {failure}");
                let left = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM telemetry_delivery").fetch_one(&mut held).await?;
                assert_eq!(left, 2, "a refused file keeps its rows");
            }
        }
        held.close().await?;
    }
    Ok(())
}

// --- [QUERIES]

#[tokio::test]
async fn concurrent_queries_complete_with_a_smaller_connection_pool() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    store.record(&note("written"), at(NOW), None, &[]).await?;
    let query = Query { contains: Some("written".to_owned()), ..Query::default() };
    for page in join_all(core::iter::repeat_with(|| store.batches(&query, at(NOW))).take(32)).await {
        assert_eq!(page?.records.len(), 1);
    }
    Ok(())
}

// --- [VACUUM]

#[tokio::test]
async fn the_database_reclaims_pages_after_expiration() -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    store.retain(Signal::Logs, Duration::from_secs(AGE), at(0)).await?;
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
