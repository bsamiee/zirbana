# zirbana-jobs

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

## Queues and workers

- `NewJob` holds the payload with an optional deduplication key, delay and headers. Keys are free again once their job ends
- `NewJob::new` adds the current OpenTelemetry context as `traceparent`, and the handler's span continues that trace
- `WorkerConfig` sets lease, poll interval, handler timeout, retry policy, version and schedule
- `Worker::run` calls one handler per slot, renews leases, retries with backoff and drains at shutdown
- `Worker::poll` and `Worker::complete` give a caller the slots directly, one poll at a time
- Failed jobs are kept as dead letters with their cause. `replay` keeps the job's identity and recorded steps
- `Cron` takes a time zone and a daylight saving rule. Workers sharing a queue send each due time once
- `WorkerConfig::missed` sends the newest time no worker ran for, all of them or none

## Workflows

- `Delivery::step` records a result once. Later attempts read it back
- `Delivery::sleep` and `Delivery::wait` suspend the job and release the slot. Return from the handler when they report a suspended job
- `idempotency_key` names an outside effect the same way on every attempt
- `route_to_version` hands running workflows to a worker version

## Streams

- `MemoryStream` and `Postgres::stream` give each consumer group its own position and every record of a stream
- Workers opening one group share its records. Records with one key are handled in order, others side by side
- A failing record holds back its key alone, until it succeeds or becomes a dead letter
- `seek` moves a group with no record in hand

## PostgreSQL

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
- `StreamStorage` sets entries per partition, 200,000 unless stated, and the bytes a stream keeps. Retention drops whole partitions
- `definition` and `Privileges` give the same objects and grants as data for a tool that compares and applies schemas
- Every operation of `Schema` takes a pool, a connection or your open transaction
- `with_notifications` listens on a direct connection. Sends wake the workers of their queue
- Listening workers sleep until the next job is due. Transaction pooling uses polling
- `Delivery::step_in_transaction` and `Delivery::complete_in_transaction` commit database writes together with the recorded result
- `JobsError::CommitUnknown` reports a lost commit reply. Look the job up before repeating an effect
- `OutboxRelay` wakes on each send, carries jobs and signals to queues of other databases and appends stream records
- Messages arrive once after a lost reply, and `conflicts` lists messages with a receipt that disagrees

| SQLSTATE | `ErrorCode`        | Raised when                                             |
| :------- | :----------------- | :------------------------------------------------------ |
| `JB001`  | `LeaseExpired`     | A delivery or consumer group no longer holds its lease  |
| `JB002`  | `UnknownQueue`     | The database has no queue or stream with this name      |
| `JB003`  | `InvalidArgument`  | A delay or signal does not fit the queue                |
| `JB004`  | `NonDeterministic` | A run differs from its recorded steps                   |
| `JB005`  | `WrongQueueKind`   | The queue is stored elsewhere, or is of the other kind  |

## Features

| Feature      | Adds                                                               |
| :----------- | :----------------------------------------------------------------- |
| `postgres`   | Durable store, transactions, relay and retention                   |
| `bindings`   | Options and JSON Schema of the worker protocol for other languages |
| `time-zones` | Bundled time zone database                                         |
