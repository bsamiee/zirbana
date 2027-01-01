use core::cell::RefCell;
use core::{assert_matches, error::Error, future::pending, num::NonZero, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use sqlx::postgres::PgPoolOptions;
use zirbana_jobs::resources::Sender;
use zirbana_jobs::{Cron, DeadLetterCause, JobStatus, JobsError, MemoryQueue, MessageSchema, Mismatch, NewJob, Outcome, PositiveDuration, WorkerConfig};
use zirbana_resources::{Channel, Message, QueueSender, Resource};

use crate::{ONE_SLOT, decode, settle, worker_config};

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Receipt {
    total: f64,
}

impl Message for Receipt {
    const SCHEMA: &'static str = r#"{ "type": "object", "properties": { "total": { "type": "number" } }, "required": ["total"] }"#;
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

#[tokio::test]
async fn a_channel_refuses_what_a_type_lets_through_before_its_database_is_asked() -> Result<(), Box<dyn Error>> {
    const RECEIPTS: Resource<Channel<QueueSender, Receipt>> = Resource::new("shop", "ZIRBANA_RECEIPTS");
    let receipts = RECEIPTS.read_from(|name| Some(if name.ends_with("_TLS") { "false" } else { "receipts" }))?;
    let unreachable = PgPoolOptions::new().acquire_timeout(Duration::from_millis(100)).connect_lazy("postgres://127.0.0.1:1/shop")?;
    let refused = receipts.send(&unreachable, &NewJob::new(&Receipt { total: f64::NAN })?).await;
    assert_matches!(refused, Err(JobsError::Mismatch(Mismatch { path, .. })) if path == "/total", "`serde_json` writes a number that is none as `null`");
    let asked = receipts.send(&unreachable, &NewJob::new(&Receipt { total: 0.5 })?).await;
    assert_matches!(asked, Err(JobsError::Store { .. }));
    Ok(())
}
