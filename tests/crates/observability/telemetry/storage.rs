use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::routing::post;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{select, subsequence};
use proptest::{option, property_test};
use sqlx::{AssertSqlSafe, Connection};
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use uuid::Uuid;
use zirbana_faults::wire::served;
use zirbana_faults::{abandoned, ran};
use zirbana_telemetry::export::Destination;
use zirbana_telemetry::storage::Query;
use zirbana_telemetry::{Batch, OtlpExporter, Protocol, Signal, TelemetryStore};

use crate::fixtures::{Failure, at, attributes, emptied, history, line, logs};

// --- [FIXTURES] ------------------------------------------------------------------------

const AGE: u64 = 60;
const NOW: u64 = 1_000;
const RECEIVERS: [&str; 2] = ["collector", "archive"];

fn note(text: &str) -> Batch { logs(&[], vec![line(NOW, text), line(NOW, "beside it")]) }

fn texts(batch: &Batch) -> Vec<String> { batch.log_records().filter_map(|(_, record)| record.body.as_ref()).map(|body| format!("{body:?}")).collect() }

async fn stored(store: &TelemetryStore) -> Result<Vec<Vec<String>>, Failure> {
    let query = Query { since: Some(at(0)), until: Some(at(10 * NOW)), limit: core::num::NonZero::new(1_000), ..Query::default() };
    Ok(store.batches(&query, at(10 * NOW)).await?.records.iter().rev().map(|held| texts(&held.batch)).collect())
}

// --- [MODEL] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Step {
    Record { identity: Option<u128>, text: &'static str, receivers: Vec<&'static str> },
    Wait(u64),
    Deliver(&'static str),
}

#[derive(Debug)]
struct Held {
    identity: Option<u128>,
    text: &'static str,
    received: u64,
    asked: BTreeSet<&'static str>,
    owed: BTreeMap<&'static str, usize>,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let record = (option::of(0..2_u128), select(vec!["first", "second"]), subsequence(RECEIVERS.to_vec(), 0..=2)).prop_map(|(identity, text, receivers)| Step::Record { identity, text, receivers });
    vec(prop_oneof![4 => record, 2 => select(vec![1, AGE / 2, AGE, AGE + 1]).prop_map(Step::Wait), 1 => select(RECEIVERS.to_vec()).prop_map(Step::Deliver)], 1..12)
}

fn expire(held: &mut Vec<Held>, named: &BTreeMap<&str, u64>, now: u64) {
    held.retain(|batch| batch.received + AGE >= now || batch.owed.keys().any(|receiver| named.get(receiver).is_some_and(|at| at + AGE >= now)));
}

#[property_test]
fn a_batch_is_stored_once_and_kept_while_it_is_young_or_owed(#[strategy = steps()] steps: Vec<Step>) {
    ran(async {
        let arrived = Arc::<Mutex<Vec<Batch>>>::default();
        let answer = async |State(taken): State<Arc<Mutex<Vec<Batch>>>>, body: Bytes| {
            Batch::decode(Signal::Logs, Protocol::HttpProtobuf, &body).map(|batch| taken.lock().push(batch)).map_err(|failure| failure.to_string())
        };
        let (endpoint, _serving) = served(Router::new().route("/v1/logs", post(answer)).with_state(Arc::clone(&arrived))).await?;
        let exporter = OtlpExporter::new(&Destination { endpoint: endpoint.parse()?, protocol: None }.into(), [])?;
        let store = emptied().await?;
        store.retain(Signal::Logs, Duration::from_secs(AGE), at(0)).await?;
        let (mut now, mut held, mut named) = (NOW, Vec::<Held>::new(), BTreeMap::new());
        for (turn, step) in steps.iter().enumerate() {
            match step {
                Step::Wait(seconds) => {
                    now += seconds;
                    store.expire(at(now)).await?;
                    expire(&mut held, &named, now);
                }
                Step::Record { identity, text, receivers } => {
                    let sequence = store.record(&note(text), at(now), identity.map(Uuid::from_u128), receivers).await?;
                    named.extend(receivers.iter().map(|receiver| (*receiver, now)));
                    let repeated = held.iter_mut().find(|batch| identity.is_some() && (batch.identity, batch.text) == (*identity, *text));
                    assert_eq!(sequence.is_none(), repeated.is_some(), "{step:?}");
                    if let Some(batch) = repeated {
                        batch.owed.extend(receivers.iter().filter(|receiver| !batch.asked.contains(*receiver)).map(|receiver| (*receiver, turn)));
                        batch.asked.extend(receivers);
                        batch.received = now;
                    } else {
                        held.retain(|batch| identity.is_none() || batch.identity != *identity);
                        let (asked, owed) = (receivers.iter().copied().collect(), receivers.iter().map(|receiver| (*receiver, turn)).collect());
                        held.push(Held { identity: *identity, text, received: now, asked, owed });
                    }
                    expire(&mut held, &named, now);
                }
                Step::Deliver(receiver) => {
                    let export = store.deliver(&exporter, receiver).await?;
                    let owed = held.iter_mut().filter_map(|batch| Some((batch.owed.remove(receiver)?, texts(&note(batch.text))))).collect::<BTreeMap<_, _>>().into_values().collect::<Vec<_>>();
                    let sent = arrived.lock().drain(..).map(|batch| texts(&batch)).collect::<Vec<_>>();
                    assert_eq!((export.accepted, sent), (owed.len() as u64, owed), "{receiver} is sent what it is owed, oldest first");
                }
            }
            assert_eq!(stored(&store).await?, held.iter().map(|batch| texts(&note(batch.text))).collect::<Vec<_>>(), "after {step:?}");
        }
        Ok(())
    })?;
}

// --- [FILES] ---------------------------------------------------------------------------

#[tokio::test]
async fn work_that_stops_at_any_await_leaves_each_batch_whole_or_absent() -> Result<(), Failure> {
    let ((folder, store), batch) = (history()?, note("written"));
    for text in ["first", "second", "third"] {
        store.record(&note(text), at(NOW), None, &[]).await?;
    }
    let whole = [stored(&store).await?, vec![texts(&batch)]].concat();
    let mut kept = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("history.sqlite"))).await?;
    sqlx::raw_sql("PRAGMA wal_checkpoint(TRUNCATE)").execute(&mut kept).await?;
    let mut stops = pin!(
        stream::iter(0..)
            .map(async |polls| -> Result<bool, Failure> {
                let (copied, next) = history()?;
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
    let (folder, store) = history()?;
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
        WITH evidence (name) AS (VALUES ('delivery'), ('retention'), ('telemetry_batch'), ('telemetry_destination'), ('telemetry_exception'))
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
                let left = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM delivery").fetch_one(&mut held).await?;
                assert_eq!(left, 2, "a refused file keeps its rows");
            }
        }
        held.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn searches_beyond_the_connections_of_a_reader_each_get_their_answer() -> Result<(), Failure> {
    let (_folder, store) = history()?;
    store.record(&note("written"), at(NOW), None, &[]).await?;
    let query = Query { contains: Some("written".to_owned()), ..Query::default() };
    for page in join_all(core::iter::repeat_with(|| store.batches(&query, at(NOW))).take(32)).await {
        assert_eq!(page?.records.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn a_file_shrinks_with_what_it_forgets() -> Result<(), Failure> {
    let (folder, store) = history()?;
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
