use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;

use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};
use serde_json::value::{RawValue, to_raw_value};
use tokio::time::timeout;
use zirbana_jobs::dead_letters::{DeadLetterCause, Replay};
use zirbana_jobs::{
    Attempts, CancellationReason, Completion, Cron, ErrorCode, HandlerRequest, HandlerResponse, JobsError, Lease, MissedTimes, NewJob, Operation, OperationKind, Outcome, Poll, PositiveDuration,
    RetryPolicy, Shutdown, SignalResult, Worker, WorkerConfig, WorkerEvent,
};

use crate::{Failed, ONE, Store, answer, completed, decoded, work};

macro_rules! cases {
    ($($variant:ident, $name:literal, $run:ident $(, $argument:expr)*;)*) => {
        #[derive(Debug, Clone, Copy)]
        pub enum Case {
            $($variant,)*
        }

        impl Case {
            pub const ALL: &[Self] = &[$(Self::$variant,)*];

            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            pub async fn run(self, store: &impl Store) -> Result<(), Failed> {
                match self {
                    $(Self::$variant => $run(store $(, $argument)*).await,)*
                }
            }
        }
    };
}

cases! {
    Visibility, "visibility", visibility;
    CompletedKey, "completed-key", keyed, Outcome::Completed, None;
    FailedKey, "failed-key", keyed, Outcome::Failed, Some(DeadLetterCause::Failed);
    CompletionFence, "completion-fence", completion_fence;
    RetryBudget, "retry-budget", retry_budget;
    JournalDivergence, "journal-divergence", journal_divergence;
    NullJournal, "null-journal", null_journal;
    WaitEvent, "wait-event", wait_event;
    GracefulShutdown, "graceful-shutdown", graceful_shutdown;
    DeadLetterReplay, "dead-letter-replay", dead_letter_replay;
    MissedAll, "missed-all", missed_times, MissedTimes::All, &[2, 1];
    MissedNewest, "missed-newest", missed_times, MissedTimes::Newest, &[1];
    MissedSkip, "missed-skip", missed_times, MissedTimes::Skip, &[];
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DELIVERY]

async fn visibility(store: &impl Store) -> Result<(), Failed> {
    let delay = const { PositiveDuration::new(Duration::from_secs(2)).unwrap() };
    let delayed = store.send(NewJob::new(&"delayed")?.with_delay(delay)).await?;
    let first = store.send(NewJob::new(&"first")?).await?;
    let second = store.send(NewJob::new(&"second")?).await?;
    let worker = store.worker(WorkerConfig::default());
    let read = async || {
        let delivery = work(&worker).await?;
        completed(&worker, &delivery, Outcome::Completed).await?;
        Ok::<_, Failed>((delivery.lease.id.clone(), delivery.decode::<String>()?))
    };
    assert_eq!(
        [read().await?, read().await?, read().await?],
        [(first, "first".to_owned()), (second, "second".to_owned()), (delayed, "delayed".to_owned())],
        "ready work precedes an earlier delayed send and preserves submission order",
    );
    Ok(())
}

async fn keyed(store: &impl Store, outcome: Outcome, cause: Option<DeadLetterCause>) -> Result<(), Failed> {
    let worker = store.worker(WorkerConfig::default());
    let send = async |key: &str, payload: &str| Ok::<_, Failed>(store.send(NewJob::new(&payload)?.with_key(key.to_owned())).await?);
    let initial = send("invoice", "original").await?;
    let postponed = const { PositiveDuration::new(Duration::from_secs(5)).unwrap() };
    let pending = store.send(NewJob::new(&"pending duplicate")?.with_key("invoice".to_owned()).with_delay(postponed)).await?;
    let sibling = send("different", "other invoice").await?;
    let held = work(&worker).await?;
    let running = send("invoice", "running duplicate").await?;
    assert_eq!(
        (&pending, &held.lease.id, &running, held.decode::<&str>()?),
        (&initial, &initial, &initial, "original"),
        "duplicates preserve the first payload and cannot postpone already ready work",
    );
    completed(&worker, &held, outcome).await?;

    let fresh = send("invoice", "new").await?;
    let other = work(&worker).await?;
    let replacement = work(&worker).await?;
    assert_ne!(fresh, initial, "terminal settlement frees the key");
    assert_eq!(
        (&other.lease.id, other.decode::<&str>()?, &replacement.lease.id, replacement.decode::<&str>()?),
        (&sibling, "other invoice", &fresh, "new"),
        "a different key stays independent while the released key holds a new payload",
    );
    completed(&worker, &other, Outcome::Completed).await?;
    completed(&worker, &replacement, Outcome::Completed).await?;
    let dead = store.dead_letters(NonZero::<u16>::MAX).await?;
    assert_eq!(
        dead.iter().map(|letter| (&letter.id, letter.cause)).collect::<Vec<_>>(),
        cause.map(|cause| (&initial, cause)).into_iter().collect::<Vec<_>>(),
        "only a failed settlement leaves a dead letter",
    );
    Ok(())
}

async fn completion_fence(store: &impl Store) -> Result<(), Failed> {
    let worker = store.worker(WorkerConfig::default());
    let first = store.send(NewJob::new(&"first")?).await?;
    let second = store.send(NewJob::new(&"second")?).await?;
    let one = work(&worker).await?;
    let two = work(&worker).await?;
    assert_eq!((&one.lease.id, &two.lease.id), (&first, &second), "the two deliveries hold distinct jobs");
    assert_matches!(
        worker.complete(Completion { id: first.clone(), delivery: two.lease.delivery.clone(), outcome: Outcome::Failed }).await,
        Err(JobsError::LeaseLost { id, delivery }) if id == first && delivery == two.lease.delivery,
        "one job cannot be completed with another job's delivery",
    );
    completed(&worker, &one, Outcome::Completed).await?;
    assert_matches!(
        completed(&worker, &one, Outcome::Failed).await,
        Err(JobsError::LeaseLost { id, delivery }) if id == first && delivery == one.lease.delivery,
        "a completed delivery cannot settle twice",
    );
    completed(&worker, &two, Outcome::Completed).await?;
    assert_matches!(store.dead_letters(NonZero::<u16>::MIN).await?.as_slice(), [], "both jobs completed successfully");
    Ok(())
}

async fn retry_budget(store: &impl Store) -> Result<(), Failed> {
    let worker = store.worker(WorkerConfig { retry: RetryPolicy { attempts: const { Attempts::new(2).unwrap() }, ..RetryPolicy::default() }, ..WorkerConfig::default() });
    let id = store.send(NewJob::new(&73)?.with_header("tenant".to_owned(), "media".to_owned()).with_header("dead".to_owned(), "supplied".to_owned())).await?;
    let retry = Outcome::Retry { delay: None };
    let first = work(&worker).await?;
    completed(&worker, &first, retry).await?;
    let second = work(&worker).await?;
    assert_eq!((&first.lease.id, first.lease.attempt.get(), &second.lease.id, second.lease.attempt.get()), (&id, 1, &id, 2), "retry takes the second attempt of the same job");
    assert_ne!(first.lease.delivery, second.lease.delivery, "each attempt gets a fresh delivery");
    assert_matches!(
        completed(&worker, &first, Outcome::Completed).await,
        Err(JobsError::LeaseLost { id: rejected, delivery }) if rejected == id && delivery == first.lease.delivery,
        "a former attempt cannot complete a retried job",
    );
    completed(&worker, &second, retry).await?;

    let letters = store.dead_letters(NonZero::<u16>::MAX).await?;
    assert_matches!(
        letters.as_slice(),
        [letter] if letter.id == id && letter.attempt.get() == 2 && letter.cause == DeadLetterCause::Attempts
            && letter.enqueued == first.enqueued && letter.finished >= letter.enqueued && letter.stream.is_none(),
        "the exhausted job is the only dead letter, with its original enqueue time and queue origin",
    );
    let contents = letters
        .iter()
        .map(|letter| Ok((letter.decode::<u32>()?, letter.headers.get("tenant").map(String::as_str), letter.headers.get("dead").map(String::as_str))))
        .collect::<Result<Vec<_>, serde_path_to_error::Error<serde_json::Error>>>()?;
    assert_eq!(contents, [(73, Some("media"), Some("supplied"))], "dead-letter cause does not replace a user header");
    Ok(())
}

// --- [WORKFLOWS]

async fn step(worker: &Worker, lease: &Lease, name: &str, result: Option<Box<RawValue>>) -> Result<Option<Box<RawValue>>, Failed> {
    match worker.handle(HandlerRequest::Step { id: lease.id.clone(), delivery: lease.delivery.clone(), name: name.to_owned(), result }).await? {
        HandlerResponse::Step { result } => Ok(result),
        other @ (HandlerResponse::Sleep(_) | HandlerResponse::Wait(_) | HandlerResponse::Signal(_) | HandlerResponse::Key(_)) => Err(Failed::UnexpectedReply(Box::new(other))),
    }
}

async fn journal_divergence(store: &impl Store) -> Result<(), Failed> {
    let worker = store.worker(WorkerConfig::default());
    let id = store.send(NewJob::new(&73)?).await?;
    let first = work(&worker).await?;
    assert_matches!(step(&worker, &first.lease, "charge", None).await?, None, "an unread step has no result");
    let initial_result = step(&worker, &first.lease, "charge", Some(to_raw_value(&"ch_1")?)).await?;
    step(&worker, &first.lease, "archive", Some(to_raw_value(&"archive-73")?)).await?;
    let duration = const { PositiveDuration::new(Duration::from_secs(1)).unwrap() };
    assert_matches!(worker.handle(HandlerRequest::Sleep { id: id.clone(), delivery: first.lease.delivery.clone(), duration }).await?, HandlerResponse::Sleep(false), "sleep suspends the attempt",);

    let replay = work(&worker).await?;
    let replayed = step(&worker, &replay.lease, "charge", Some(to_raw_value(&"ch_2")?)).await?;
    let value = |raw: &RawValue| decoded::<String>(raw.get());
    assert_eq!(
        (initial_result.as_deref().map(value).transpose()?, replayed.as_deref().map(value).transpose()?),
        (Some("ch_1".to_owned()), Some("ch_1".to_owned())),
        "the first committed result survives a competing replay result",
    );
    assert_eq!((&replay.lease.id, replay.lease.attempt.get()), (&id, 1), "sleep resumes the same attempt");
    assert_ne!(first.lease.delivery, replay.lease.delivery, "suspension releases the original delivery");
    let refusal = step(&worker, &replay.lease, "refund", None).await;
    let archive = Operation { kind: OperationKind::Step, name: "archive".to_owned() };
    let refund = Operation { kind: OperationKind::Step, name: "refund".to_owned() };
    match refusal {
        Err(Failed::Worker(JobsError::NonDeterministic { id: refused, recorded, met })) => {
            assert_eq!((refused.as_str(), recorded, met), (id.as_str(), archive, refund), "the diagnostic includes each step and the matching job");
        }
        other => assert_matches!(other, Err(Failed::Worker(error)) if error.code() == Some(ErrorCode::NonDeterministic), "a renamed step refuses with the journal divergence code"),
    }
    assert_matches!(
        answer(&worker, Poll { slots: 0 }, "cancel a divergent delivery").await?,
        WorkerEvent::Cancel(cancel) if cancel.lease == replay.lease && cancel.reason == CancellationReason::Lost,
        "divergence cancels the current delivery",
    );
    let next = store.send(NewJob::new(&74)?).await?;
    let continued = work(&worker).await?;
    assert_eq!((&continued.lease.id, continued.decode::<u32>()?), (&next, 74), "later work can still complete");
    completed(&worker, &continued, Outcome::Completed).await?;
    assert_matches!(
        store.dead_letters(NonZero::<u16>::MAX).await?.as_slice(),
        [letter] if letter.id == id && letter.cause == DeadLetterCause::Diverged,
        "only the divergent job is dead",
    );
    Ok(())
}

async fn null_journal(store: &impl Store) -> Result<(), Failed> {
    let worker = store.worker(WorkerConfig::default());
    let id = store.send(NewJob::new(&73)?).await?;
    let first = work(&worker).await?;
    let saved = step(&worker, &first.lease, "notify", Some(to_raw_value(&())?)).await?;
    completed(&worker, &first, Outcome::Retry { delay: None }).await?;
    let replay = work(&worker).await?;
    let read = step(&worker, &replay.lease, "notify", None).await?;
    assert_eq!((saved.as_deref().map(RawValue::get), read.as_deref().map(RawValue::get)), (Some("null"), Some("null")), "a recorded JSON null is present on replay");
    assert_eq!((&replay.lease.id, replay.lease.attempt.get()), (&id, 2), "an explicit retry spends an attempt");
    completed(&worker, &replay, Outcome::Completed).await?;
    assert_matches!(store.dead_letters(NonZero::<u16>::MIN).await?.as_slice(), [], "replaying null fully consumes the journal");
    Ok(())
}

async fn wait_event(store: &impl Store) -> Result<(), Failed> {
    let worker = store.worker(WorkerConfig::default());
    let id = store.send(NewJob::new(&73)?).await?;
    let first = work(&worker).await?;
    let wait = |lease: &Lease| HandlerRequest::Wait {
        id: lease.id.clone(),
        delivery: lease.delivery.clone(),
        name: "approved:73".to_owned(),
        timeout: const { PositiveDuration::new(Duration::from_hours(1)).unwrap() },
    };
    assert_matches!(worker.handle(wait(&first.lease)).await?, HandlerResponse::Wait(None), "a missing event suspends the job");
    assert_matches!(
        completed(&worker, &first, Outcome::Failed).await,
        Err(JobsError::LeaseLost { id: rejected, delivery }) if rejected == id && delivery == first.lease.delivery,
        "the suspended delivery no longer owns the job",
    );
    assert_eq!(
        (store.signal("approved:74", &to_raw_value(&"other")?).await?, store.signal("approved:73", &to_raw_value(&"ana")?).await?, store.signal("approved:73", &to_raw_value(&"ben")?).await?,),
        (0, 1, 0),
        "only the first matching event wakes the delivery",
    );
    let replay = work(&worker).await?;
    let observed = worker.handle(wait(&replay.lease)).await?;
    assert_matches!(observed, HandlerResponse::Wait(Some(SignalResult::Signal(payload))) if payload.get() == r#""ana""#, "the matching result belongs to the first author");
    assert_eq!((&replay.lease.id, replay.lease.attempt.get()), (&id, 1), "the original attempt resumed");
    completed(&worker, &replay, Outcome::Completed).await?;
    Ok(())
}

// --- [RECOVERY]

async fn graceful_shutdown(store: &impl Store) -> Result<(), Failed> {
    let worker = store.worker(WorkerConfig::default());
    let active_id = store.send(NewJob::new(&73)?).await?;
    let active = work(&worker).await?;
    let queued = store.send(NewJob::new(&74)?).await?;
    worker.shutdown(Shutdown::default());
    let saved = step(&worker, &active.lease, "finished", Some(to_raw_value(&73)?)).await?;
    assert_eq!((&active.lease.id, saved.as_deref().map(RawValue::get)), (&active_id, Some("73")), "an active delivery records its result during grace");
    completed(&worker, &active, Outcome::Completed).await?;
    assert_matches!(
        (answer(&worker, ONE, "finish shutdown").await?, answer(&worker, ONE, "poll a stopped worker").await?),
        (WorkerEvent::Shutdown, WorkerEvent::Shutdown),
        "stopping ends current and subsequent polls",
    );
    let replacement = store.worker(WorkerConfig::default());
    let remaining = work(&replacement).await?;
    assert_eq!((remaining.lease.id.as_str(), remaining.lease.attempt.get(), remaining.decode::<u32>()?), (queued.as_str(), 1, 74), "another worker can take the waiting job on its first attempt");
    completed(&replacement, &remaining, Outcome::Completed).await?;
    Ok(())
}

async fn dead_letter_replay(store: &impl Store) -> Result<(), Failed> {
    let worker = store.worker(WorkerConfig { retry: RetryPolicy { attempts: const { Attempts::new(1).unwrap() }, ..RetryPolicy::default() }, ..WorkerConfig::default() });
    let key = "invoice:73";
    let id = store.send(NewJob::new(&"invoice 73")?.with_key(key.to_owned()).with_header("tenant".to_owned(), "media".to_owned())).await?;
    let first = work(&worker).await?;
    let saved = step(&worker, &first.lease, "reserve", Some(to_raw_value(&"R3")?)).await?;
    assert_eq!(saved.as_deref().map(RawValue::get), Some(r#""R3""#), "reserve records its original result");
    completed(&worker, &first, Outcome::Retry { delay: None }).await?;

    let other = store.send(NewJob::new(&"other invoice")?).await?;
    let other_delivery = work(&worker).await?;
    assert_eq!(other_delivery.lease.id, other, "an independent job can fail later");
    completed(&worker, &other_delivery, Outcome::Failed).await?;
    let successor = store.send(NewJob::new(&"invoice 73 revised")?.with_key(key.to_owned())).await?;
    assert_eq!(store.replay(&id).await?, Replay::KeyInUse, "an active replacement owns the invoice key");
    assert_matches!(
        store.dead_letters(NonZero::<u16>::MIN).await?.as_slice(),
        [letter] if letter.id == id && letter.cause == DeadLetterCause::Attempts,
        "the oldest dead letter remains available after a refused replay, even with the smallest limit",
    );
    let current = work(&worker).await?;
    assert_eq!((&current.lease.id, current.decode::<&str>()?), (&successor, "invoice 73 revised"), "the refused replay preserves the active replacement");
    completed(&worker, &current, Outcome::Completed).await?;

    assert_eq!(store.replay(&id).await?, Replay::Queued, "after the replacement finishes, replay claims the key");
    assert_eq!(store.replay(&id).await?, Replay::Unavailable, "the replayed job is already queued");
    let restored = work(&worker).await?;
    assert_eq!(
        (&restored.lease.id, restored.lease.attempt.get(), restored.enqueued, restored.decode::<&str>()?, restored.headers.get("tenant").map(String::as_str)),
        (&id, 1, first.enqueued, "invoice 73", Some("media")),
        "replay preserves the original job and starts a fresh attempt budget",
    );
    assert_ne!(restored.lease.delivery, first.lease.delivery, "the failed delivery is no longer usable");
    let replayed = step(&worker, &restored.lease, "reserve", None).await?;
    assert_eq!(replayed.as_deref().map(RawValue::get), Some(r#""R3""#), "replay preserves the committed step");
    completed(&worker, &restored, Outcome::Completed).await?;
    assert_matches!(
        store.dead_letters(NonZero::<u16>::MAX).await?.as_slice(),
        [letter] if letter.id == other && letter.cause == DeadLetterCause::Failed,
        "replaying one dead letter leaves independent failures intact",
    );
    Ok(())
}

// --- [SCHEDULING]

async fn missed_times(store: &impl Store, missed: MissedTimes, sent: &[i64]) -> Result<(), Failed> {
    let hour = 60 * 60;
    let now = Timestamp::constant(Timestamp::now().as_second().div_euclid(hour) * hour, 0);
    let ago = |hours: i64| now - SignedDuration::from_hours(hours);
    let schedule = |hours: &[i64]| {
        let hours = hours.iter().map(|&hours| Offset::UTC.to_datetime(ago(hours)).hour().to_string()).collect::<Vec<_>>();
        format!("0 {} * * *", hours.join(",")).parse::<Cron>()
    };
    let former = store.worker(WorkerConfig { schedule: Some(schedule(&[3])?), ..WorkerConfig::default() });
    let first = work(&former).await?;
    assert_eq!(first.decode::<Timestamp>()?, ago(3), "opening a schedule sends its newest time");
    completed(&former, &first, Outcome::Completed).await?;
    former.close(Shutdown::default()).await?;

    let worker = store.worker(WorkerConfig { schedule: Some(schedule(&[2, 1])?), missed, ..WorkerConfig::default() });
    let mut times = Vec::new();
    while let Ok(event) = timeout(Duration::from_secs(1), worker.poll(ONE)).await {
        let WorkerEvent::Work(due) = event? else { break };
        times.push(due.decode::<Timestamp>()?);
        completed(&worker, &due, Outcome::Completed).await?;
    }
    assert_eq!(times, sent.iter().map(|&hours| ago(hours)).collect::<Vec<_>>(), "{missed:?} sends the times past the last one sent");
    Ok(())
}
