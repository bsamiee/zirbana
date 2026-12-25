use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::routing::post;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{select, subsequence};
use proptest::{option, property_test};
use sqlx::{AssertSqlSafe, Connection};
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use uuid::Uuid;
use zirbana_faults::abandoned;
use zirbana_telemetry::export::Destination;
use zirbana_telemetry::storage::Query;
use zirbana_telemetry::{Batch, OtlpExporter, Protocol, Signal, TelemetryStore};

use crate::fixtures::{Failure, RUNTIME, at, attributes, history, line, logs, served};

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
    named: BTreeSet<&'static str>,
    owed: BTreeMap<&'static str, usize>,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let record = (option::of(0..2_u128), select(vec!["first", "second"]), subsequence(RECEIVERS.to_vec(), 0..=2)).prop_map(|(identity, text, receivers)| Step::Record { identity, text, receivers });
    vec(prop_oneof![4 => record, 2 => select(vec![1, AGE / 2, AGE, AGE + 1]).prop_map(Step::Wait), 1 => select(RECEIVERS.to_vec()).prop_map(Step::Deliver)], 1..16)
}

fn expire(held: &mut Vec<Held>, now: u64) {
    let latest = |receiver: &str| held.iter().filter(|batch| batch.named.contains(receiver)).map(|batch| batch.received).max();
    let live = RECEIVERS.into_iter().filter(|receiver| latest(receiver).is_some_and(|received| received + AGE >= now)).collect::<BTreeSet<_>>();
    held.retain(|batch| batch.received + AGE >= now || batch.owed.keys().any(|receiver| live.contains(receiver)));
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_batch_is_stored_once_and_kept_while_it_is_young_or_owed(#[strategy = steps()] steps: Vec<Step>) {
    let followed = RUNTIME.block_on(async {
        let arrived = Arc::<Mutex<Vec<Batch>>>::default();
        let answer = async |State(arrived): State<Arc<Mutex<Vec<Batch>>>>, body: Bytes| {
            Batch::decode(Signal::Logs, Protocol::HttpProtobuf, &body).map(|batch| arrived.lock().unwrap_or_else(PoisonError::into_inner).push(batch)).map_err(|failure| failure.to_string())
        };
        let (endpoint, _serving) = served(Router::new().route("/v1/logs", post(answer)).with_state(Arc::clone(&arrived))).await?;
        let exporter = OtlpExporter::new(&Destination { endpoint: endpoint.parse()?, protocol: None }.into(), [])?;
        let (_folder, store) = history()?;
        store.retain(Signal::Logs, Duration::from_secs(AGE), at(0)).await?;
        let (mut now, mut held) = (NOW, Vec::<Held>::new());
        for (turn, step) in steps.iter().enumerate() {
            match step {
                Step::Wait(seconds) => {
                    now += seconds;
                    store.expire(at(now)).await?;
                    expire(&mut held, now);
                }
                Step::Record { identity, text, receivers } => {
                    let sequence = store.record(&note(text), at(now), identity.map(Uuid::from_u128), receivers).await?;
                    let repeated = held.iter_mut().find(|batch| identity.is_some() && (batch.identity, batch.text) == (*identity, *text));
                    assert_eq!(sequence.is_none(), repeated.is_some(), "{step:?}");
                    if let Some(batch) = repeated {
                        batch.owed.extend(receivers.iter().filter(|receiver| !batch.named.contains(*receiver)).map(|receiver| (*receiver, turn)));
                        batch.named.extend(receivers);
                    } else {
                        held.retain(|batch| identity.is_none() || batch.identity != *identity);
                        let (named, owed) = (receivers.iter().copied().collect(), receivers.iter().map(|receiver| (*receiver, turn)).collect());
                        held.push(Held { identity: *identity, text, received: now, named, owed });
                    }
                    expire(&mut held, now);
                }
                Step::Deliver(receiver) => {
                    let export = store.deliver(&exporter, receiver).await?;
                    let owed = held.iter_mut().filter_map(|batch| Some((batch.owed.remove(receiver)?, texts(&note(batch.text))))).collect::<BTreeMap<_, _>>().into_values().collect::<Vec<_>>();
                    let sent = arrived.lock().unwrap_or_else(PoisonError::into_inner).drain(..).map(|batch| texts(&batch)).collect::<Vec<_>>();
                    assert_eq!((export.accepted as usize, sent), (owed.len(), owed), "{receiver} is sent what it is owed, oldest first");
                }
            }
            assert_eq!(stored(&store).await?, held.iter().map(|batch| texts(&note(batch.text))).collect::<Vec<_>>(), "after {step:?}");
        }
        Ok::<_, Failure>(())
    });
    followed.map_err(|failure| TestCaseError::fail(failure.to_string()))?;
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
async fn a_history_an_earlier_release_wrote_is_read_whole() -> Result<(), Failure> {
    let (folder, store) = history()?;
    let path = folder.path().join("history.sqlite");
    assert_eq!(stored(&store).await?, Vec::<Vec<String>>::new());
    assert!(!path.exists(), "reading a history that is absent creates none");
    store.record(&note("written"), at(NOW), None, &[]).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
    let added = sqlx::query_as::<_, (String, String)>("SELECT type, name FROM sqlite_schema WHERE type IN ('index', 'view', 'trigger') AND sql IS NOT NULL").fetch_all(&mut file).await?;
    assert!(!added.is_empty(), "the schema holds an object a release can add");
    for (kind, name) in added {
        sqlx::raw_sql(AssertSqlSafe(format!("DROP {kind} {name}"))).execute(&mut file).await?;
        assert_eq!(stored(&TelemetryStore::new(&path)).await?, [texts(&note("written"))], "without the {kind} {name}");
    }
    Ok(())
}

#[tokio::test]
async fn a_recurring_exception_keeps_its_first_occurrence_and_the_file_shrinks_with_the_rest() -> Result<(), Failure> {
    let (folder, store) = history()?;
    let thrown = |second: u64| logs(&[], vec![opentelemetry_proto::tonic::logs::v1::LogRecord { attributes: attributes(&[("exception.type", "Declined")]), ..line(second, "declined") }]);
    store.retain(Signal::Logs, Duration::from_secs(AGE), at(0)).await?;
    store.record(&thrown(NOW), at(NOW), None, &[]).await?;
    for index in 0..64_u64 {
        let noise = (0..64_u64).map(|line| Uuid::new_v4().to_string() + &format!("{index}.{line}")).map(|text| line(NOW, &text)).collect();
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
    assert_eq!(stored(&store).await?.len(), 2, "the first occurrence and the latest are left");
    let left = checkpoint().await?;
    assert!(left < full / 2, "{left} of {full} bytes are left");
    Ok(())
}
