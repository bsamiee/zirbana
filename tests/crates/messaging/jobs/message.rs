use core::cell::RefCell;
use core::{assert_matches, error::Error, future::pending, num::NonZero, time::Duration};

use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use tokio::time::sleep;
use zirbana_jobs::{Cron, DeadLetterCause, JobsError, MemoryQueue, MessageSchema, MessageSchemaError, Mismatch, NewJob, Outcome, PositiveDuration, WorkerConfig};

use crate::{ONE_SLOT, decode, worker_config};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Deserialize)]
struct Table<'text> {
    name: &'text str,
    schema: Value,
    #[serde(borrow)]
    admitted: Vec<&'text RawValue>,
    refused: Vec<Refused<'text>>,
}

#[derive(Deserialize)]
struct Refused<'text> {
    #[serde(borrow)]
    payload: &'text RawValue,
    path: &'text str,
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_worker_refuses_the_payloads_that_every_sender_refuses_at_the_same_path() -> Result<(), Box<dyn Error>> {
    let tables = decode::<Vec<Table<'_>>>(include_str!("../../../sdks/messages.json"))?;
    let found = tables.iter().map(|Table { name, schema, admitted, refused }| {
        let schema = MessageSchema::try_from(schema.clone())?;
        let path = |payload: &RawValue| schema.check(payload).err().map(|mismatch| mismatch.path);
        Ok::<_, MessageSchemaError>((*name, admitted.iter().map(|payload| path(payload)).collect::<Vec<_>>(), refused.iter().map(|refused| path(refused.payload)).collect::<Vec<_>>()))
    });
    let expected = tables.iter().map(|Table { name, admitted, refused, .. }| (*name, vec![None; admitted.len()], refused.iter().map(|refused| Some(refused.path.to_owned())).collect::<Vec<_>>()));
    assert_eq!(found.collect::<Result<Vec<_>, _>>()?, expected.collect::<Vec<_>>());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_payload_outside_the_schema_never_reaches_a_handler_and_ends_as_invalid() -> Result<(), Box<dyn Error>> {
    let (queue, handled) = (MemoryQueue::new(PositiveDuration::week()), RefCell::new(Vec::new()));
    let schema = MessageSchema::try_from(json!({ "type": "object", "properties": { "order": { "type": "integer" } }, "required": ["order"] }))?;
    let [text, number] = [queue.send(NewJob::new(&json!({ "order": "4242" }))?), queue.send(NewJob::new(&json!({ "order": 7 }))?)];
    let exhausted = async {
        while queue.dead_letters(NonZero::<u16>::MAX.into()).is_empty() {
            sleep(Duration::from_millis(1)).await;
        }
    };
    let worker = queue.worker(WorkerConfig { message: Some(schema), ..worker_config() });
    let run = worker.run(ONE_SLOT, exhausted, async |delivery| {
        handled.borrow_mut().push(delivery.envelope().lease.id);
        Outcome::Completed
    });
    run.await?;
    let letters = queue.dead_letters(NonZero::<u16>::MAX.into());
    assert!(letters.iter().filter_map(|letter| letter.failure.as_deref()).all(|reason| !reason.contains("4242")), "the refused value is in a reason of {letters:?}");
    let place = |reason: &str| reason.split_once(": ").map(|(place, _)| place.to_owned());
    let found = letters.iter().map(|letter| (letter.id, letter.attempt, letter.cause, letter.failure.as_deref().and_then(place))).collect::<Vec<_>>();
    assert_eq!((handled.into_inner(), found), (vec![number], vec![(text, worker_config().retry.attempts.get(), DeadLetterCause::Invalid, Some("payload/order".to_owned()))]));
    Ok(())
}

#[tokio::test]
async fn a_worker_starts_no_schedule_whose_time_its_schema_refuses() -> Result<(), Box<dyn Error>> {
    let (cron, schema) = ("0 3 * * *".parse::<Cron>()?, MessageSchema::try_from(json!({ "type": "integer" }))?);
    let worker = MemoryQueue::new(PositiveDuration::week()).worker(WorkerConfig { message: Some(schema), schedules: vec![cron.clone().into()], ..worker_config() });
    let refused = worker.run(ONE_SLOT, pending(), async |_| Outcome::Completed).await;
    assert_matches!(refused, Err(JobsError::RefusedSchedule { schedule, source: Mismatch { path, .. } }) if schedule.cron == cron && path.is_empty());
    Ok(())
}
