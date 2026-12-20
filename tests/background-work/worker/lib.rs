use core::time::Duration;
use core::{assert_matches, future};
use std::io;

use serde::Deserialize;
use serde_path_to_error::Track;
use tokio::time::error::Elapsed;
use zirbana_worker::error::{Code, WorkerError};
use zirbana_worker::protocol::{Answer, Complete, Envelope, Outcome, Poll, Reason, Reply, Send, Stop, Waited};
use zirbana_worker::worker::{MemoryQueue, Opened, Worker};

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
    match tokio::time::timeout(Duration::from_mins(3), worker.poll(ONE)).await?? {
        Answer::Work(envelope) => Ok(envelope),
        answer @ (Answer::Cancel(_) | Answer::Shutdown) => Err(Failed::Unworked { answer }),
    }
}

pub async fn completed(worker: &Worker, envelope: &Envelope, outcome: Outcome) -> Result<(), WorkerError> { worker.complete(envelope.lease.completion(outcome)).await }

pub async fn called(worker: &Worker, envelope: &Envelope, call: &str) -> Result<Reply, Failed> {
    let (id, delivery) = (&envelope.lease.id, &envelope.lease.delivery);
    let text = call.replace("<id>", id).replace("<delivery>", delivery);
    Ok(worker.call(decoded(&text)?).await?)
}

// --- [SHARED CASES] --------------------------------------------------------------------

pub async fn ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent(store: &impl Opening) -> Result<(), Failed> {
    let (worker, queue) = store.opened("").await?;
    let delayed = queue.send(decoded(r#"{"payload":"delayed","delay":"2s"}"#)?).await?;
    let first = queue.send(Send::new(&"first")?).await?;
    let second = queue.send(Send::new(&"second")?).await?;
    let next = async || {
        let envelope = work(&worker).await?;
        let payload = envelope.decode::<String>()?;
        completed(&worker, &envelope, Outcome::Completed).await?;
        Ok::<_, Failed>((envelope.lease.id, payload))
    };
    assert_eq!(
        [next().await?, next().await?, next().await?],
        [(first, "first".to_owned()), (second, "second".to_owned()), (delayed, "delayed".to_owned())],
        "visibility orders work ahead of an earlier delayed send, then preserves send order for ready work",
    );
    Ok(())
}

pub async fn keyed_send_joins_the_work_its_key_holds_until_that_work_ends(store: &impl Opening, outcome: Outcome) -> Result<(), Failed> {
    let (worker, queue) = store.opened("").await?;
    let initial = queue.send(decoded(r#"{"payload":"original","key":"invoice"}"#)?).await?;
    let pending_duplicate = queue.send(decoded(r#"{"payload":"pending duplicate","key":"invoice"}"#)?).await?;
    let held = work(&worker).await?;
    let running_duplicate = queue.send(decoded(r#"{"payload":"running duplicate","key":"invoice"}"#)?).await?;
    let sibling = queue.send(decoded(r#"{"payload":"other invoice","key":"different"}"#)?).await?;
    assert_eq!(
        (pending_duplicate.as_str(), held.lease.id.as_str(), running_duplicate.as_str(), held.decode::<&str>()?),
        (initial.as_str(), initial.as_str(), initial.as_str(), "original"),
        "coalescing before and during delivery preserves the original job and payload",
    );
    completed(&worker, &held, outcome).await?;

    let fresh = queue.send(decoded(r#"{"payload":"new","key":"invoice"}"#)?).await?;
    let other = work(&worker).await?;
    let replacement = work(&worker).await?;
    assert_ne!(fresh, initial, "terminal settlement releases the invoice key");
    assert_eq!(
        (other.lease.id.as_str(), replacement.lease.id.as_str(), replacement.decode::<&str>()?),
        (sibling.as_str(), fresh.as_str(), "new"),
        "a distinct key remains independent and the released key admits a new payload",
    );
    completed(&worker, &other, Outcome::Completed).await?;
    completed(&worker, &replacement, Outcome::Completed).await?;
    let dead = queue.dead().await?.into_iter().map(|job| job.lease.id).collect::<Vec<_>>();
    assert_eq!(dead, (outcome == Outcome::Failed).then_some(initial).into_iter().collect::<Vec<_>>(), "only a failed settlement leaves a dead letter");
    Ok(())
}

pub async fn completion_naming_a_delivery_no_lease_holds_is_refused_and_changes_nothing(store: &impl Opening) -> Result<(), Failed> {
    let (worker, queue) = store.opened("").await?;
    let first = queue.send(Send::new(&"first")?).await?;
    let second = queue.send(Send::new(&"second")?).await?;
    let one = work(&worker).await?;
    let two = work(&worker).await?;
    assert_eq!((&one.lease.id, &two.lease.id), (&first, &second));

    let crossed = Complete { id: first.clone(), delivery: two.lease.delivery.clone(), outcome: Outcome::Failed };
    assert_matches!(
        worker.complete(crossed).await,
        Err(WorkerError::Unheld { id, delivery }) if id == first && delivery == two.lease.delivery
    );
    completed(&worker, &one, Outcome::Completed).await?;
    assert_matches!(
        completed(&worker, &one, Outcome::Failed).await,
        Err(WorkerError::Unheld { id, delivery }) if id == first && delivery == one.lease.delivery
    );
    completed(&worker, &two, Outcome::Completed).await?;
    assert_eq!(queue.dead().await?.len(), 0, "crossed and stale settlements preserve both owners' results");
    Ok(())
}

pub async fn retry_reads_the_work_again_and_its_last_attempt_kills_it_with_cause_attempts(store: &impl Opening) -> Result<(), Failed> {
    let (worker, queue) = store.opened(r#","retry":{"attempts":2}"#).await?;
    let id = queue.send(decoded(r#"{"payload":{"invoice":73},"headers":{"tenant":"media","dead":"supplied"}}"#)?).await?;
    let first = work(&worker).await?;
    completed(&worker, &first, Outcome::Retry { delay: None }).await?;
    let second = work(&worker).await?;
    assert_eq!((&first.lease.id, first.lease.attempt.get(), &second.lease.id, second.lease.attempt.get()), (&id, 1, &id, 2));
    assert_ne!(first.lease.delivery, second.lease.delivery, "retry issues a fresh delivery under the same job");
    assert_matches!(
        completed(&worker, &first, Outcome::Completed).await,
        Err(WorkerError::Unheld { id: rejected, delivery }) if rejected == id && delivery == first.lease.delivery
    );
    completed(&worker, &second, Outcome::Retry { delay: None }).await?;

    let dead = queue.dead().await?;
    assert_matches!(&dead[..], [job] if job.lease.id == id && job.lease.attempt.get() == 2 && job.enqueued == first.enqueued);
    let payloads = dead.iter().map(Envelope::decode::<serde_json::Value>).collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(payloads, [serde_json::json!({"invoice":73})]);
    let headers = dead.iter().flat_map(|job| &job.headers).map(|(name, value)| (name.as_str(), value.as_str())).collect::<Vec<_>>();
    assert_eq!(headers, [("dead", "attempts"), ("tenant", "media")]);
    Ok(())
}

pub async fn step_returns_its_first_result_to_its_replay_and_a_step_renamed_on_replay_diverges(store: &impl Opening) -> Result<(), Failed> {
    const CHARGE: &str = r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"charge","result":{"id":"ch_1"}}}"#;
    const SLEEP: &str = r#"{"sleep":{"id":"<id>","delivery":"<delivery>","duration":"1s"}}"#;
    let (worker, queue) = store.opened("").await?;
    let id = queue.send(Send::new(&73)?).await?;
    let first = work(&worker).await?;
    let unrecorded = called(&worker, &first, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"charge"}}"#).await?;
    let charged = called(&worker, &first, CHARGE).await?;
    assert_matches!(unrecorded, Reply::Step { result: None });
    assert_matches!(&charged, Reply::Step { result: Some(_) });
    assert_matches!(called(&worker, &first, SLEEP).await?, Reply::Sleep(false));

    let replay = work(&worker).await?;
    let replayed = called(&worker, &replay, &CHARGE.replace("ch_1", "ch_2")).await?;
    let result = |reply| match reply {
        Reply::Step { result: Some(raw) } => serde_json::from_str::<serde_json::Value>(raw.get()).map(Some),
        _ => Ok(None),
    };
    let original = serde_json::json!({"id":"ch_1"});
    assert_eq!((result(charged)?, result(replayed)?), (Some(original.clone()), Some(original)));
    assert_eq!((&first.lease.id, &replay.lease.id, replay.lease.attempt.get()), (&id, &id, 1));
    assert_ne!(first.lease.delivery, replay.lease.delivery);
    let renamed = called(&worker, &replay, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"refund"}}"#).await;
    assert_matches!(renamed, Err(Failed::Worker(failure)) if failure.code() == Some(Code::Diverged));
    assert_matches!(
        tokio::time::timeout(Duration::from_secs(5), worker.poll(Poll { slots: 0 })).await??,
        Answer::Cancel(cancel) if cancel.lease == replay.lease && cancel.reason == Reason::Lost
    );
    let next = queue.send(Send::new(&74)?).await?;
    let continued = work(&worker).await?;
    assert_eq!(continued.lease.id, next, "a divergent journal does not block subsequent work");
    completed(&worker, &continued, Outcome::Completed).await?;
    let dead = queue.dead().await?;
    assert_matches!(
        dead.as_slice(),
        [job] if job.lease.id == id && job.headers.get("dead").map(String::as_str) == Some("diverged")
    );
    worker.shutdown(Stop::default());
    assert_matches!(tokio::time::timeout(Duration::from_secs(10), worker.poll(ONE)).await??, Answer::Shutdown);
    Ok(())
}

pub async fn step_recorded_as_null_answers_null_to_its_replay(store: &impl Opening) -> Result<(), Failed> {
    let (worker, queue) = store.opened("").await?;
    let id = queue.send(Send::new(&73)?).await?;
    let first = work(&worker).await?;
    let saved = called(&worker, &first, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"notify","result":null}}"#).await?;
    completed(&worker, &first, Outcome::Retry { delay: None }).await?;
    let replay = work(&worker).await?;
    let read = called(&worker, &replay, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"notify"}}"#).await?;
    assert_matches!(
        (saved, read),
        (Reply::Step { result: Some(saved) }, Reply::Step { result: Some(read) }) if (saved.get(), read.get()) == ("null", "null")
    );
    assert_eq!((&replay.lease.id, replay.lease.attempt.get()), (&id, 2));
    completed(&worker, &replay, Outcome::Completed).await?;
    Ok(())
}

pub async fn wait_suspends_its_run_until_an_emission_of_its_name_wakes_it_with_the_event<O>(store: &O) -> Result<(), Failed>
where O: Opening {
    const WAIT: &str = r#"{"wait":{"id":"<id>","delivery":"<delivery>","name":"approved:1","timeout":"1h"}}"#;
    let (worker, queue) = store.opened("").await?;
    let id = queue.send(Send::new(&73)?).await?;
    let first = work(&worker).await?;
    assert_matches!(called(&worker, &first, WAIT).await?, Reply::Wait(None));
    assert_matches!(
        completed(&worker, &first, Outcome::Failed).await,
        Err(WorkerError::Unheld { id: rejected, delivery }) if rejected == id && delivery == first.lease.delivery
    );

    let emit = async |name: &str, author: &str| {
        worker
            .call(zirbana_worker::protocol::Call::Emit { queue: O::QUEUE.to_owned(), name: name.to_owned(), payload: serde_json::value::to_raw_value(&serde_json::json!({"by":author}))? })
            .await
            .map_err(Failed::from)
    };
    assert_matches!(emit("approved:2", "other invoice").await?, Reply::Emit(0));
    assert_matches!(emit("approved:1", "ana").await?, Reply::Emit(1));
    assert_matches!(emit("approved:1", "ben").await?, Reply::Emit(0));
    let replay = tokio::time::timeout(Duration::from_secs(10), work(&worker)).await??;
    let reply = called(&worker, &replay, WAIT).await?;
    assert_matches!(&reply, Reply::Wait(Some(Waited::Event(_))));
    let event = match reply {
        Reply::Wait(Some(Waited::Event(payload))) => serde_json::from_str::<serde_json::Value>(payload.get()).map(Some)?,
        _ => None,
    };
    assert_eq!((&replay.lease.id, replay.lease.attempt.get(), event), (&id, 1, Some(serde_json::json!({"by":"ana"}))));
    completed(&worker, &replay, Outcome::Completed).await?;
    Ok(())
}

pub async fn shutdown_answers_once_each_call_of_its_handlers_has_answered<O>(store: &O) -> Result<(), Failed>
where O: Opening {
    let (worker, queue) = store.opened("").await?;
    let id = queue.send(Send::new(&73)?).await?;
    let active = work(&worker).await?;
    queue.send(Send::new(&74)?).await?;
    worker.shutdown(decoded(r#"{"grace":"5s"}"#)?);
    let reply = called(&worker, &active, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"finished","result":73}}"#).await?;
    assert_matches!(reply, Reply::Step { result: Some(result) } if result.get() == "73");
    assert_eq!(active.lease.id, id);
    completed(&worker, &active, Outcome::Completed).await?;
    assert_matches!(tokio::time::timeout(Duration::from_secs(10), worker.poll(ONE)).await??, Answer::Shutdown);
    assert_matches!(tokio::time::timeout(Duration::from_secs(2), worker.poll(ONE)).await??, Answer::Shutdown);
    Ok(())
}
