use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::routing::post;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{select, subsequence};
use proptest::{option, property_test};
use sqlx::{AssertSqlSafe, Connection};
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use uuid::Uuid;
use zirbana_faults::{abandoned, ran};
use zirbana_telemetry::export::Destination;
use zirbana_telemetry::storage::Query;
use zirbana_telemetry::{Batch, OtlpExporter, Protocol, Signal, TelemetryStore};

use crate::fixtures::{Failure, at, attributes, history, line, logs, served};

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
    vec(prop_oneof![4 => record, 2 => select(vec![1, AGE / 2, AGE, AGE + 1]).prop_map(Step::Wait), 1 => select(RECEIVERS.to_vec()).prop_map(Step::Deliver)], 1..16)
}

fn expire(held: &mut Vec<Held>, named: &BTreeMap<&str, u64>, now: u64) {
    held.retain(|batch| batch.received + AGE >= now || batch.owed.keys().any(|receiver| named.get(receiver).is_some_and(|at| at + AGE >= now)));
}

#[property_test]
fn a_batch_is_stored_once_and_kept_while_it_is_young_or_owed(#[strategy = steps()] steps: Vec<Step>) {
    ran(async {
        let arrived = Arc::<Mutex<Vec<Batch>>>::default();
        let answer = async |State(taken): State<Arc<Mutex<Vec<Batch>>>>, body: Bytes| {
            Batch::decode(Signal::Logs, Protocol::HttpProtobuf, &body).map(|batch| taken.lock().unwrap_or_else(PoisonError::into_inner).push(batch)).map_err(|failure| failure.to_string())
        };
        let (endpoint, _serving) = served(Router::new().route("/v1/logs", post(answer)).with_state(Arc::clone(&arrived))).await?;
        let exporter = OtlpExporter::new(&Destination { endpoint: endpoint.parse()?, protocol: None }.into(), [])?;
        let (_folder, store) = history()?;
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
                    let sent = arrived.lock().unwrap_or_else(PoisonError::into_inner).drain(..).map(|batch| texts(&batch)).collect::<Vec<_>>();
                    assert_eq!((export.accepted, sent), (owed.len() as u64, owed), "{receiver} is sent what it is owed, oldest first");
                }
            }
            assert_eq!(stored(&store).await?, held.iter().map(|batch| texts(&note(batch.text))).collect::<Vec<_>>(), "after {step:?}");
        }
        Ok(())
    })?;
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_batch_whose_writer_stops_at_any_point_is_whole_or_absent_and_stored_once() -> Result<(), Failure> {
    for polls in 0.. {
        let (folder, writer) = history()?;
        let batch = note("written");
        let is_done = abandoned(polls, writer.record(&batch, at(NOW), Some(Uuid::nil()), &RECEIVERS)).await.is_some();
        let next = TelemetryStore::new(&folder.path().join("history.sqlite"));
        assert!([&[][..], &[texts(&batch)]].contains(&stored(&next).await?.as_slice()), "half a batch after {polls} polls");
        next.record(&batch, at(NOW), Some(Uuid::nil()), &RECEIVERS).await?;
        assert_eq!(stored(&next).await?, [texts(&batch)], "repeated after {polls} polls");
        if is_done {
            assert!(polls > 3, "the write was never stopped");
            break;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_file_of_another_schema_is_read_whole_or_names_the_column_it_lacks() -> Result<(), Failure> {
    let (folder, store) = history()?;
    let path = folder.path().join("history.sqlite");
    assert_eq!(stored(&store).await?, Vec::<Vec<String>>::new());
    assert!(!fs_err::exists(&path)?, "reading a history that is absent creates none");
    store.retain(Signal::Logs, Duration::from_secs(AGE), at(0)).await?;
    let (thrown, later) = (attributes(&[("exception.type", "Declined")]), NOW + 2 * AGE);
    store.record(&logs(&[], vec![LogRecord { attributes: thrown.clone(), ..line(NOW, "forgotten") }]), at(NOW), None, &[]).await?;
    store.record(&logs(&[], vec![LogRecord { attributes: thrown, ..line(later, "written") }, line(later, "beside it")]), at(later), None, &RECEIVERS).await?;
    let known = async |opened: &TelemetryStore| {
        let query = Query { since: Some(at(0)), ..Query::default() };
        let named = opened.batches(&Query { contains: Some("written".to_owned()), ..query.clone() }, at(later)).await?.records.len();
        let groups = opened.errors(&query, at(later)).await?.records.into_iter().map(|group| (group.exception.kind, group.first, group.last)).collect::<Vec<_>>();
        Ok::<_, Failure>((stored(opened).await?, named, groups))
    };
    let whole = known(&store).await?;
    assert_eq!((whole.1, &whole.2), (1, &vec![(Some("Declined".to_owned()), at(NOW), at(later))]));

    let options = SqliteConnectOptions::new().filename(&path).foreign_keys(false).pragma("legacy_alter_table", "ON");
    let mut file = SqliteConnection::connect_with(&options).await?;
    sqlx::raw_sql("PRAGMA wal_checkpoint(TRUNCATE)").execute(&mut file).await?;
    let evidence = ["delivery", "retention", "telemetry_batch", "telemetry_destination", "telemetry_exception"];
    let objects = sqlx::query_as::<_, (String, String)>(
        "SELECT type, name FROM sqlite_schema WHERE sql IS NOT NULL AND name <> 'sqlite_sequence' AND name NOT IN (SELECT name FROM pragma_table_list WHERE type = 'shadow')",
    );
    let dropped = objects.fetch_all(&mut file).await?.into_iter().filter(|(_, name)| !evidence.contains(&&**name)).map(|(kind, name)| (format!("DROP {kind} {name}"), None));
    let columns = sqlx::query_as::<_, (String, String, bool, String)>(
        "SELECT held.name, lacking.name, lacking.\"notnull\" AND lacking.dflt_value IS NULL, group_concat(kept.name)
         FROM pragma_table_list AS held JOIN pragma_table_xinfo(held.name) AS lacking JOIN pragma_table_xinfo(held.name) AS kept ON kept.name <> lacking.name
         WHERE held.type = 'table' AND held.name NOT LIKE 'sqlite_%' AND lacking.hidden = 0 AND kept.hidden = 0 GROUP BY held.name, lacking.name",
    );
    let lacking = columns.fetch_all(&mut file).await?.into_iter().map(|(table, column, is_required, kept)| {
        let sql = format!("CREATE TABLE earlier AS SELECT {kept} FROM {table}; DROP TABLE {table}; ALTER TABLE earlier RENAME TO {table}");
        (sql, (is_required && evidence.contains(&&*table)).then(|| format!("{table}.{column}")))
    });
    let changes = dropped.chain(lacking).collect::<Vec<_>>();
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
async fn an_index_cut_while_it_is_built_again_is_whole_with_the_next_reader() -> Result<(), Failure> {
    let (folder, store) = history()?;
    let path = folder.path().join("history.sqlite");
    let texts = ["first", "second", "third"];
    for text in texts {
        store.record(&note(text), at(NOW), None, &[]).await?;
    }
    let whole = stored(&store).await?;
    for polls in (0..).step_by(3) {
        let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
        sqlx::raw_sql("DROP TABLE telemetry_record").execute(&mut file).await?;
        file.close().await?;
        let cut = TelemetryStore::new(&path);
        let is_done = abandoned(polls, stored(&cut)).await.is_some();
        let next = TelemetryStore::new(&path);
        assert_eq!(stored(&next).await?, whole, "after {polls} polls");
        let found = next.batches(&Query { contains: Some("second".to_owned()), since: Some(at(0)), ..Query::default() }, at(NOW)).await?;
        assert_eq!(found.records.len(), 1, "words are found after {polls} polls");
        if is_done {
            break;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_recurring_exception_keeps_its_first_occurrence_and_the_file_shrinks_with_the_rest() -> Result<(), Failure> {
    let (folder, store) = history()?;
    let thrown = |second: u64| logs(&[], vec![LogRecord { attributes: attributes(&[("exception.type", "Declined")]), ..line(second, "declined") }]);
    store.retain(Signal::Logs, Duration::from_secs(AGE), at(0)).await?;
    store.record(&thrown(NOW), at(NOW), None, &[]).await?;
    for index in 0..64_u64 {
        let noise = (0..64_u64).map(|entry| line(NOW, &format!("{index}.{entry} {}", Uuid::new_v4()))).collect();
        store.record(&logs(&[], noise), at(NOW), None, &[]).await?;
    }
    let size = || Ok::<_, std::io::Error>(fs_err::metadata(folder.path().join("history.sqlite"))?.len());
    let checkpoint = async || -> Result<u64, Failure> {
        let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("history.sqlite"))).await?;
        sqlx::raw_sql("PRAGMA wal_checkpoint(TRUNCATE)").execute(&mut file).await?;
        Ok(size()?)
    };
    let full = checkpoint().await?;
    let later = NOW + 2 * AGE;
    store.record(&thrown(later), at(later), None, &[]).await?;
    let groups = store.errors(&Query { since: Some(at(later - 1)), ..Query::default() }, at(later)).await?.records;
    assert_eq!(groups.iter().map(|group| (group.first, group.last)).collect::<Vec<_>>(), [(at(NOW), at(later))]);
    assert_eq!(stored(&store).await?.len(), 1, "the latest occurrence alone is left");
    let left = checkpoint().await?;
    assert!(left < full / 2, "{left} of {full} bytes are left");
    Ok(())
}
