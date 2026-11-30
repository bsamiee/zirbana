use core::assert_matches;
use core::time::Duration;
use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use tokio::time::Instant;
use zirbana_worker::{Answer, Code, Complete, Envelope, Outcome, Poll, Reply, Send, Waited, Worker, WorkerError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Store {
    async fn send(&self, send: Send) -> Result<String, WorkerError>;

    async fn dead(&self) -> Result<Vec<Envelope>, WorkerError>;
}

pub(crate) trait Opening {
    type Store: Store;

    const QUEUE: &str;

    async fn opened(&self, fields: &str) -> Result<(Worker, Self::Store), Failed>;
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const ONE: Poll = Poll { slots: 1 };

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum Failed {
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Encoded(#[from] serde_json::Error),
    #[error(transparent)]
    Worker(#[from] WorkerError),
    #[error("setup: {reason}")]
    Setup { reason: &'static str },
    #[error("setup: the poll answered {answer:?} where it awaited work")]
    Unworked { answer: Answer },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn message<T>(text: &str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: DeserializeOwned {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}

pub(crate) async fn work(worker: &Worker) -> Result<Envelope, Failed> {
    match worker.poll(ONE).await? {
        Answer::Work(envelope) => Ok(envelope),
        answer @ (Answer::Cancel(_) | Answer::Shutdown) => Err(Failed::Unworked { answer }),
    }
}

pub(crate) async fn completed(worker: &Worker, envelope: &Envelope, outcome: Outcome) -> Result<(), WorkerError> {
    worker.complete(Complete { id: envelope.lease.id.clone(), delivery: envelope.lease.delivery.clone(), outcome }).await
}

pub(crate) async fn called(worker: &Worker, envelope: &Envelope, call: &str) -> Result<Reply, Failed> {
    let (id, delivery) = (&envelope.lease.id, &envelope.lease.delivery);
    let text = call.replace("<id>", id).replace("<delivery>", delivery);
    Ok(worker.call(message(&text)?).await?)
}

fn kept(envelopes: Vec<Envelope>) -> Vec<(String, u32, BTreeMap<String, String>)> {
    envelopes.into_iter().map(|envelope| (envelope.lease.id, envelope.lease.attempt.get(), envelope.headers)).collect()
}

fn recorded(reply: &Reply) -> Option<String> {
    match reply {
        Reply::Step(Some(result)) | Reply::Wait(Some(Waited::Event(result))) => message::<serde_json::Value>(result.get()).ok().map(|value| value.to_string()),
        Reply::Step(None) | Reply::Sleep(_) | Reply::Wait(Some(Waited::Timeout) | None) | Reply::Emit(_) | Reply::Key(_) => None,
    }
}

// --- [CASES]

pub(crate) async fn ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent(store: &impl Opening) -> Result<(), Failed> {
    let (worker, queue) = store.opened("").await?;
    let late = queue.send(message(r#"{"payload":{"n":0},"delay":"2s"}"#)?).await?;
    let mut sent = Vec::new();
    for count in 1..=3 {
        sent.push(queue.send(message(&format!(r#"{{"payload":{{"n":{count}}}}}"#))?).await?);
    }
    sent.push(late);
    let mut handed = Vec::new();
    for _ in 0..4 {
        handed.push(work(&worker).await?.lease.id);
    }
    assert_eq!(handed, sent, "three sends with no delay in their order, then the one delayed 2 s");
    Ok(())
}

pub(crate) async fn keyed_send_joins_the_work_its_key_holds_until_that_work_ends(store: &impl Opening, outcome: Outcome) -> Result<(), Failed> {
    let (worker, queue) = store.opened("").await?;
    let first = queue.send(message(r#"{"payload":{"n":1},"key":"<key>"}"#)?).await?;
    let held = work(&worker).await?;
    let joined = queue.send(message(r#"{"payload":{"n":2},"key":"<key>"}"#)?).await?;
    completed(&worker, &held, outcome).await?;
    let fresh = queue.send(message(r#"{"payload":{"n":3},"key":"<key>"}"#)?).await?;
    assert_eq!((joined == first, fresh == first), (true, false), "a send of its key while its work runs, then one after it ended by {outcome:?}");
    assert_eq!(work(&worker).await?.lease.id, fresh, "the read after the work ended by {outcome:?}");
    Ok(())
}

pub(crate) async fn completion_naming_a_delivery_no_lease_holds_is_refused_and_changes_nothing(store: &impl Opening) -> Result<(), Failed> {
    let (worker, queue) = store.opened("").await?;
    queue.send(message(r#"{"payload":{}}"#)?).await?;
    let held = work(&worker).await?;
    let stranger = Complete { id: held.lease.id.clone(), delivery: "01a2127a-0000-7000-8000-000000000000".to_owned(), outcome: Outcome::Failed };
    let refused = worker.complete(stranger).await.map_err(|failure| failure.code());
    completed(&worker, &held, Outcome::Completed).await?;
    assert_eq!((refused, kept(queue.dead().await?)), (Err(Some(Code::Lapsed)), Vec::new()), "a completion of another delivery, then its holder's");
    Ok(())
}

pub(crate) async fn retry_reads_the_work_again_and_its_last_attempt_kills_it_with_cause_attempts(store: &impl Opening) -> Result<(), Failed> {
    let (worker, queue) = store.opened(r#","retry":{"attempts":2}"#).await?;
    let id = queue.send(message(r#"{"payload":{"n":1},"headers":{"tenant":"<tenant>"}}"#)?).await?;
    let first = work(&worker).await?;
    completed(&worker, &first, Outcome::Retry { delay: None }).await?;
    let second = work(&worker).await?;
    completed(&worker, &second, Outcome::Retry { delay: None }).await?;
    let headers = BTreeMap::from([("dead".to_owned(), "attempts".to_owned()), ("tenant".to_owned(), "<tenant>".to_owned())]);
    assert_eq!((first.lease.attempt.get(), second.lease.attempt.get()), (1, 2), "setup: the retry's second read");
    assert_eq!(kept(queue.dead().await?), [(id, 2, headers)], "dead at its last attempt, its cause beside the headers it was sent with");
    Ok(())
}

pub(crate) async fn step_returns_its_first_result_to_its_replay_and_a_step_renamed_on_replay_diverges(store: &impl Opening) -> Result<(), Failed> {
    const STEP: &str = r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"charge","result":{"id":"<charge>"}}}"#;
    let (worker, queue) = store.opened("").await?;
    queue.send(message(r#"{"payload":{}}"#)?).await?;
    let first = work(&worker).await?;
    let unrecorded = called(&worker, &first, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"charge"}}"#).await?;
    assert_matches!(unrecorded, Reply::Step(None), "a step's first call, with no result yet recorded");
    let charged = called(&worker, &first, &STEP.replace("<charge>", "ch_1")).await?;
    let slept = called(&worker, &first, r#"{"sleep":{"id":"<id>","delivery":"<delivery>","duration":"1s"}}"#).await?;
    let replay = work(&worker).await?;
    let replayed = called(&worker, &replay, &STEP.replace("<charge>", "ch_2")).await?;
    let renamed = called(&worker, &replay, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"refund"}}"#).await.map(|reply| recorded(&reply));
    let attempts = (first.lease.attempt.get(), replay.lease.attempt.get());
    assert_eq!((recorded(&charged), recorded(&replayed)), (Some(r#"{"id":"ch_1"}"#.to_owned()), Some(r#"{"id":"ch_1"}"#.to_owned())), "a step's first result, kept for its replay");
    assert_matches!((slept, attempts), (Reply::Sleep(false), (1, 1)), "a sleep that has not passed suspends the run and gives its attempt back");
    assert_matches!(&renamed, Err(Failed::Worker(failure)) if failure.code() == Some(Code::Diverged), "a replay meeting `refund` where its run recorded `sleep`");
    Ok(())
}

pub(crate) async fn wait_suspends_its_run_until_an_emission_of_its_name_wakes_it_with_the_event<O>(store: &O) -> Result<(), Failed>
where O: Opening {
    const WAIT: &str = r#"{"wait":{"id":"<id>","delivery":"<delivery>","name":"approved:1","timeout":"1h"}}"#;
    let (worker, queue) = store.opened("").await?;
    queue.send(message(r#"{"payload":{}}"#)?).await?;
    let first = work(&worker).await?;
    let suspended = called(&worker, &first, WAIT).await?;
    let emission = format!(r#"{{"emit":{{"queue":"{}","name":"approved:1","payload":{{"by":"ana"}}}}}}"#, O::QUEUE);
    let woken = worker.call(message(&emission)?).await?;
    let start = Instant::now();
    let replay = work(&worker).await?;
    let waking = start.elapsed();
    let waited = called(&worker, &replay, WAIT).await?;
    assert_matches!((suspended, woken), (Reply::Wait(None), Reply::Emit(1)), "a wait with no event suspends, and the emission wakes its one run");
    assert_eq!((recorded(&waited), waking < Duration::from_mins(1)), (Some(r#"{"by":"ana"}"#.to_owned()), true), "the run the emission woke, long before its one-hour deadline, answers the event");
    Ok(())
}
