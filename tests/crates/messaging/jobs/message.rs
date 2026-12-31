use core::cell::RefCell;
use core::{assert_matches, error::Error, future::pending, num::NonZero};

use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use zirbana_jobs::{Cron, DeadLetterCause, JobStatus, JobsError, MemoryQueue, MessageSchema, Mismatch, NewJob, Outcome, PositiveDuration, WorkerConfig};

use crate::{ONE_SLOT, decode, settle, worker_config};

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
    for Table { name, schema, admitted, refused } in decode::<Vec<Table<'_>>>(include_str!("../../../sdks/messages.json"))? {
        let schema = MessageSchema::try_from(schema)?;
        let path = |payload: &RawValue| schema.check(payload).err().map(|mismatch| mismatch.path);
        assert_eq!(admitted.iter().filter_map(|payload| path(payload)).collect::<Vec<_>>(), Vec::<String>::new(), "admitted {name}");
        let expected = refused.iter().map(|refused| Some(refused.path.to_owned())).collect::<Vec<_>>();
        assert_eq!(refused.iter().map(|refused| path(refused.payload)).collect::<Vec<_>>(), expected, "refused {name}");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_payload_outside_the_schema_never_reaches_a_handler_and_ends_as_invalid() -> Result<(), Box<dyn Error>> {
    let (queue, handled) = (MemoryQueue::new(PositiveDuration::week()), RefCell::new(Vec::new()));
    let schema = MessageSchema::try_from(json!({ "type": "object", "properties": { "order": { "type": "integer" } }, "required": ["order"] }))?;
    let [text, number] = [queue.send(NewJob::new(&json!({ "order": "4242" }))?), queue.send(NewJob::new(&json!({ "order": 7 }))?)];
    let config = WorkerConfig { message: Some(schema), ..worker_config() };
    let attempts = NonZero::<u64>::from(config.retry.attempts).get();
    settle(queue.worker(config), attempts + 1, async |delivery| handled.borrow_mut().push(delivery.envelope().lease.id)).await?;
    assert_eq!(handled.into_inner(), [number]);
    let is_named = |reason: &str| reason.starts_with("payload/order: ") && !reason.contains("4242");
    assert_matches!(queue.status(text), Some(JobStatus::Failed { cause: DeadLetterCause::Invalid, failure: Some(reason), .. }) if is_named(&reason), "the place, without the refused value");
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
