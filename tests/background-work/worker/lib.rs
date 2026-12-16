use core::time::Duration;
use core::{assert_matches, future};
use std::collections::BTreeMap;
use std::io;

use serde::Deserialize;
use serde_path_to_error::Track;
use tokio::time::Instant;
use tokio::time::error::Elapsed;
use zirbana_worker::{Answer, Code, Complete, Envelope, MemoryQueue, Opened, Outcome, Poll, Reply, Send, Waited, Worker, WorkerError};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Store {
    fn send(&self, send: Send) -> impl Future<Output = Result<String, WorkerError>> + core::marker::Send;

    fn dead(&self) -> impl Future<Output = Result<Vec<Envelope>, WorkerError>> + core::marker::Send;
}

pub trait Opening {
    type Store: Store;

    const QUEUE: &str;

    fn opened(&self, fields: &str) -> impl Future<Output = Result<(Worker, Self::Store), Failed>> + core::marker::Send;
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const ONE: Poll = Poll { slots: 1 };

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Memory;

impl Store for MemoryQueue {
    async fn send(&self, send: Send) -> Result<String, WorkerError> { Self::send(self, send).await }

    async fn dead(&self) -> Result<Vec<Envelope>, WorkerError> { Self::dead(self).await }
}

impl Opening for Memory {
    type Store = MemoryQueue;

    const QUEUE: &str = "memory";

    fn opened(&self, fields: &str) -> impl Future<Output = Result<(Worker, MemoryQueue), Failed>> { future::ready(memory(fields)) }
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Failed {
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Encoded(#[from] serde_json::Error),
    #[error(transparent)]
    Worker(#[from] WorkerError),
    #[error("setup: the opening opened a store other than the one it names")]
    WrongStore,
    #[error("setup: no answer within its bound")]
    Unanswered(#[from] Elapsed),
    #[error("setup: no Tokio runtime to run on")]
    Runtime(#[from] io::Error),
    #[error("setup: the poll answered {answer:?} where it awaited work")]
    Unworked { answer: Answer },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn decoded<'text, T>(text: &'text str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'text> {
    let (mut json, mut track) = (serde_json::Deserializer::from_str(text), Track::new());
    let read = T::deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track)).and_then(|value| json.end().map(|()| value));
    read.map_err(|source| serde_path_to_error::Error::new(track.path(), source))
}

pub fn memory(fields: &str) -> Result<(Worker, MemoryQueue), Failed> {
    match Worker::open(decoded(&format!(r#"{{"source":{{"queue":{{"store":"memory"}}}}{fields}}}"#))?)? {
        Opened::Memory(worker, queue) => Ok((worker, queue)),
        Opened::Postgres(_) => Err(Failed::WrongStore),
    }
}

pub async fn work(worker: &Worker) -> Result<Envelope, Failed> {
    match worker.poll(ONE).await? {
        Answer::Work(envelope) => Ok(envelope),
        answer @ (Answer::Cancel(_) | Answer::Shutdown) => Err(Failed::Unworked { answer }),
    }
}

pub async fn completed(worker: &Worker, envelope: &Envelope, outcome: Outcome) -> Result<(), WorkerError> {
    worker.complete(Complete { id: envelope.lease.id.clone(), delivery: envelope.lease.delivery.clone(), outcome }).await
}

pub async fn called(worker: &Worker, envelope: &Envelope, call: &str) -> Result<Reply, Failed> {
    let (id, delivery) = (&envelope.lease.id, &envelope.lease.delivery);
    let text = call.replace("<id>", id).replace("<delivery>", delivery);
    Ok(worker.call(decoded(&text)?).await?)
}

fn kept(envelopes: Vec<Envelope>) -> Vec<(String, u32, BTreeMap<String, String>)> {
    envelopes.into_iter().map(|envelope| (envelope.lease.id, envelope.lease.attempt.get(), envelope.headers)).collect()
}

fn recorded(reply: &Reply) -> Result<Option<String>, serde_path_to_error::Error<serde_json::Error>> {
    match reply {
        Reply::Step { result: Some(result) } | Reply::Wait(Some(Waited::Event(result))) => decoded::<serde_json::Value>(result.get()).map(|value| Some(value.to_string())),
        Reply::Step { result: None } | Reply::Sleep(_) | Reply::Wait(Some(Waited::Timeout) | None) | Reply::Emit(_) | Reply::Key(_) => Ok(None),
    }
}

// --- [CASES]

pub async fn ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent(store: &impl Opening) -> Result<(), Failed> {
    let (worker, queue) = store.opened("").await?;
    let late = queue.send(decoded(r#"{"payload":{"n":0},"delay":"2s"}"#)?).await?;
    let send = async |count| Ok::<_, Failed>(queue.send(decoded(&format!(r#"{{"payload":{{"n":{count}}}}}"#))?).await?);
    let expected = [send(1).await?, send(2).await?, send(3).await?, late];
    let next = async || work(&worker).await.map(|envelope| envelope.lease.id);
    let handed = [next().await?, next().await?, next().await?, next().await?];
    assert_eq!(handed, expected, "three sends with no delay in their order, then the one delayed 2 s");
    Ok(())
}

pub async fn keyed_send_joins_the_work_its_key_holds_until_that_work_ends(store: &impl Opening, outcome: Outcome) -> Result<(), Failed> {
    let (worker, queue) = store.opened("").await?;
    let first = queue.send(decoded(r#"{"payload":{"n":1},"key":"<key>"}"#)?).await?;
    let held = work(&worker).await?;
    let joined = queue.send(decoded(r#"{"payload":{"n":2},"key":"<key>"}"#)?).await?;
    completed(&worker, &held, outcome).await?;
    let fresh = queue.send(decoded(r#"{"payload":{"n":3},"key":"<key>"}"#)?).await?;
    assert_eq!((joined == first, fresh == first), (true, false), "a send of its key while its work runs, then one after it ended by {outcome:?}");
    assert_eq!(work(&worker).await?.lease.id, fresh, "the read after the work ended by {outcome:?}");
    Ok(())
}

pub async fn completion_naming_a_delivery_no_lease_holds_is_refused_and_changes_nothing(store: &impl Opening) -> Result<(), Failed> {
    let (worker, queue) = store.opened("").await?;
    queue.send(decoded(r#"{"payload":{}}"#)?).await?;
    let held = work(&worker).await?;
    let stranger = Complete { id: held.lease.id.clone(), delivery: "01a2127a-0000-7000-8000-000000000000".to_owned(), outcome: Outcome::Failed };
    let misnamed = Complete { id: "01a2127a-0000-7000-8000-000000000001".to_owned(), delivery: held.lease.delivery.clone(), outcome: Outcome::Failed };
    let refused = (worker.complete(stranger).await.map_err(|failure| failure.code()), worker.complete(misnamed).await.map_err(|failure| failure.code()));
    completed(&worker, &held, Outcome::Completed).await?;
    let lapsed = Err(Some(Code::Lapsed));
    assert_eq!((refused, kept(queue.dead().await?)), ((lapsed, lapsed), Vec::new()), "a completion of another delivery, one of another job under its delivery, then its holder's");
    Ok(())
}

pub async fn retry_reads_the_work_again_and_its_last_attempt_kills_it_with_cause_attempts(store: &impl Opening) -> Result<(), Failed> {
    let (worker, queue) = store.opened(r#","retry":{"attempts":2}"#).await?;
    let id = queue.send(decoded(r#"{"payload":{"n":1},"headers":{"tenant":"<tenant>"}}"#)?).await?;
    let first = work(&worker).await?;
    completed(&worker, &first, Outcome::Retry { delay: None }).await?;
    let second = work(&worker).await?;
    completed(&worker, &second, Outcome::Retry { delay: None }).await?;
    let headers = BTreeMap::from([("dead".to_owned(), "attempts".to_owned()), ("tenant".to_owned(), "<tenant>".to_owned())]);
    assert_eq!((first.lease.attempt.get(), second.lease.attempt.get()), (1, 2), "setup: the retry's second read");
    assert_eq!(kept(queue.dead().await?), [(id, 2, headers)], "dead at its last attempt, its cause beside the headers it was sent with");
    Ok(())
}

pub async fn step_returns_its_first_result_to_its_replay_and_a_step_renamed_on_replay_diverges(store: &impl Opening) -> Result<(), Failed> {
    const STEP: &str = r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"charge","result":{"id":"<charge>"}}}"#;
    let (worker, queue) = store.opened("").await?;
    queue.send(decoded(r#"{"payload":{}}"#)?).await?;
    let first = work(&worker).await?;
    let unrecorded = called(&worker, &first, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"charge"}}"#).await?;
    assert_matches!(unrecorded, Reply::Step { result: None }, "a step's first call, with no result yet recorded");
    let charged = called(&worker, &first, &STEP.replace("<charge>", "ch_1")).await?;
    let slept = called(&worker, &first, r#"{"sleep":{"id":"<id>","delivery":"<delivery>","duration":"1s"}}"#).await?;
    let replay = work(&worker).await?;
    let replayed = called(&worker, &replay, &STEP.replace("<charge>", "ch_2")).await?;
    let renamed = called(&worker, &replay, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"refund"}}"#).await.map(drop);
    let attempts = (first.lease.attempt.get(), replay.lease.attempt.get());
    assert_eq!((recorded(&charged)?, recorded(&replayed)?), (Some(r#"{"id":"ch_1"}"#.to_owned()), Some(r#"{"id":"ch_1"}"#.to_owned())), "a step's first result, kept for its replay");
    assert_matches!((slept, attempts), (Reply::Sleep(false), (1, 1)), "a sleep that has not passed suspends the run and gives its attempt back");
    assert_matches!(&renamed, Err(Failed::Worker(failure)) if failure.code() == Some(Code::Diverged), "a replay meeting `refund` where its run recorded `sleep`");
    Ok(())
}

pub async fn step_recorded_as_null_answers_null_to_its_replay(store: &impl Opening) -> Result<(), Failed> {
    let (worker, queue) = store.opened("").await?;
    queue.send(decoded(r#"{"payload":{}}"#)?).await?;
    let first = work(&worker).await?;
    called(&worker, &first, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"notify","result":null}}"#).await?;
    completed(&worker, &first, Outcome::Retry { delay: None }).await?;
    let replay = work(&worker).await?;
    let replayed = called(&worker, &replay, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"notify"}}"#).await?;
    assert_matches!(replayed, Reply::Step { result: Some(result) } if result.get() == "null", "a step whose first call recorded `null`, looked up on its replay");
    Ok(())
}

pub async fn wait_suspends_its_run_until_an_emission_of_its_name_wakes_it_with_the_event<O>(store: &O) -> Result<(), Failed>
where O: Opening {
    const WAIT: &str = r#"{"wait":{"id":"<id>","delivery":"<delivery>","name":"approved:1","timeout":"1h"}}"#;
    let (worker, queue) = store.opened("").await?;
    queue.send(decoded(r#"{"payload":{}}"#)?).await?;
    let first = work(&worker).await?;
    let suspended = called(&worker, &first, WAIT).await?;
    let emission = format!(r#"{{"emit":{{"queue":"{}","name":"approved:1","payload":{{"by":"ana"}}}}}}"#, O::QUEUE);
    let replaying = async {
        let replay = work(&worker).await;
        (replay, Instant::now())
    };
    let emitting = async {
        tokio::task::yield_now().await;
        let woken = worker.call(decoded(&emission)?).await?;
        Ok::<_, Failed>((woken, Instant::now()))
    };
    let ((replay, replayed_at), emitted) = tokio::join!(replaying, emitting);
    let ((woken, emitted_at), replay) = (emitted?, replay?);
    let waited = called(&worker, &replay, WAIT).await?;
    assert_matches!((suspended, woken), (Reply::Wait(None), Reply::Emit(1)), "a wait with no event suspends, and the emission wakes its one run");
    let waking = replayed_at.duration_since(emitted_at);
    assert_eq!(
        (recorded(&waited)?, waking < Duration::from_mins(1)),
        (Some(r#"{"by":"ana"}"#.to_owned()), true),
        "the poll open across the emission takes the run it woke, long before its one-hour deadline"
    );
    Ok(())
}

pub async fn shutdown_answers_once_each_call_of_its_handlers_has_answered<O>(store: &O) -> Result<(), Failed>
where O: Opening {
    let (worker, _queue) = store.opened("").await?;
    let emission = format!(r#"{{"emit":{{"queue":"{}","name":"approved:1","payload":{{}}}}}}"#, O::QUEUE);
    let woken = worker.call(decoded(&emission)?).await?;
    worker.shutdown(decoded(r#"{"grace":"5s"}"#)?);
    let ended = tokio::time::timeout(Duration::from_hours(1), worker.poll(Poll { slots: 0 })).await??;
    assert_matches!((woken, ended), (Reply::Emit(0), Answer::Shutdown), "an emission waking no run, then a shutdown with no work held");
    Ok(())
}
