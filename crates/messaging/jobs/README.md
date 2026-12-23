# [JOBS]

Queues, durable workflows, schedules and streams for a Rust service. Jobs commit with the application's own PostgreSQL rows, and a memory store runs the same handlers in a test or a single process.

```rust
use std::num::NonZeroU16;

use zirbana_jobs::{JobsError, MemoryQueue, NewJob, Outcome, PositiveDuration, Shutdown, WorkerConfig};

async fn send_receipts(shutdown: impl Future<Output = ()>) -> Result<(), JobsError> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let _id = queue.send(NewJob::new(&42_u32)?.with_key("receipt-42".to_owned()));
    let worker = queue.worker(WorkerConfig::default());
    let result = worker
        .run::<u32>(NonZeroU16::MIN, Shutdown::default(), shutdown, async |delivery| match &delivery.envelope().payload {
            Ok(order) => {
                println!("receipt for order {order}");
                Outcome::Completed
            }
            Err(_) => Outcome::Failed,
        })
        .await;
    match result {
        Err(error) if error.is_transient() => Ok(()),
        other => other,
    }
}
```

## [01]-[QUEUES_AND_WORKERS]

- `NewJob` holds the payload with an optional deduplication key, delay and headers. Keys are free again once their job ends
- `NewJob::new` adds the current OpenTelemetry context as `traceparent`, and the handler's span continues that trace
- `WorkerConfig` sets lease, poll interval, handler timeout, retry policy, version and schedule
- `Worker::run` renews leases, retries with backoff and releases jobs interrupted by shutdown with their attempts intact
- `Worker::poll` and `Worker::complete` give a caller the slots directly, one poll at a time
- Failed jobs are kept as dead letters with their cause. `replay` keeps the job's identity and recorded steps
- `Cron` takes a time zone and a daylight saving rule. Workers sharing a queue send each due time once
- `WorkerConfig::missed` sends the newest time no worker ran for, all of them or none

## [02]-[WORKFLOWS]

- `Delivery::step` records a result once. Later attempts read it back
- `Delivery::sleep` and `Delivery::wait` suspend the job and release the slot. Return from the handler when they report a suspended job
- `idempotency_key` names an outside effect the same way on every attempt
- `route_to_version` hands running workflows to a worker version

## [03]-[STREAMS]

- `MemoryStream` and `Postgres::stream` give each consumer group its own position and every record of a stream
- Workers opening one group share its records. Records with one key are handled in order, others side by side
- Failing records hold back their key alone, until they succeed or become dead letters
- `seek` moves a group with no record in hand, including to a position future appends have yet to reach
- `delete_group` removes a group with its waiting records and dead letters

## [04]-[POSTGRESQL]

Enable `postgres`, for PostgreSQL 19.

```rust
use sqlx::PgPool;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, Schema};
use zirbana_jobs::{JobsError, NewJob, PositiveDuration};

async fn place_order(pool: &PgPool) -> Result<String, JobsError> {
    let schema = Schema::default();
    schema.install(&mut *pool.acquire().await?).await?;
    let location = QueueLocation::Local { retention: PositiveDuration::week(), senders: Vec::new() };
    schema.define(pool, &QueueDefinition { name: "receipts".to_owned(), stream: None, location }).await?;

    let mut transaction = pool.begin().await?;
    let id = schema.send(&mut *transaction, "receipts", &NewJob::new(&42_u32)?).await?;
    transaction.commit().await?;
    Ok(id)
}
```

- `Schema` names the database schema, `jobs` unless `Schema::new` says otherwise. `install` creates it in a database without one
- `Schema::retire` stops new jobs and stream writes while queued work drains. `define` reopens the name
- Change a queue's kind or destination after stored work, retained messages and consumer groups are cleared
- `StreamStorage` sets entries per partition, 200,000 unless stated, and a byte limit that removes full partitions
- `definition` and `Privileges` give the same objects and grants as data for a tool that compares and applies schemas
- Operations on an installed schema take a pool, a connection or an open transaction
- `with_notifications` listens on a direct connection. Sends wake the workers of their queue
- Listening workers sleep until the next job is due. Transaction pooling uses polling
- `Delivery::step_in_transaction` joins the caller's transaction and rolls back a failing step to its savepoint
- `Delivery::complete_in_transaction` commits database writes and job completion together
- `JobsError::CommitUnknown` reports a lost commit reply. Look the job up before repeating an effect
- `OutboxRelay` wakes on each send, transfers jobs and signals across databases and appends stream records
- `Schema::relay_work` identifies local work, receiving queues and destinations with retained messages or receipts to remove
- Each source has its own receipt position for restoring lost messages. `conflicts` lists repeated messages with changed content

| [INDEX] | [SQLSTATE] | `ErrorCode`        | [RAISED_WHEN]                                        |
| :-----: | :--------- | :----------------- | :--------------------------------------------------- |
|  [01]   | `JB001`    | `LeaseExpired`     | Delivery or consumer group no longer holds its lease |
|  [02]   | `JB002`    | `UnknownQueue`     | Database has no queue or stream with this name       |
|  [03]   | `JB003`    | `InvalidArgument`  | Delay or signal does not fit the queue               |
|  [04]   | `JB004`    | `NonDeterministic` | Run differs from its recorded steps                  |
|  [05]   | `JB005`    | `WrongQueueKind`   | Queue kind or location conflicts                     |
|  [06]   | `JB006`    | `QueueRetired`     | Queue or stream stopped accepting jobs or records    |

## [05]-[FEATURES]

| [INDEX] | [FEATURE]    | [ADDS]                                                             |
| :-----: | :----------- | :----------------------------------------------------------------- |
|  [01]   | `postgres`   | Durable store, transactions, relay and retention                   |
|  [02]   | `bindings`   | Options and JSON Schema of the worker protocol for other languages |
|  [03]   | `time-zones` | Bundled time zone database                                         |
