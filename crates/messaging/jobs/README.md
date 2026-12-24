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
- `Worker::run` renews leases, retries with backoff and releases interrupted jobs during shutdown
- `IncompleteShutdown` reports settlements the engine could not confirm before the deadline
- `Worker::poll` and `Worker::complete` give a caller the slots directly, one poll at a time
- Failed jobs are kept as dead letters with their cause. `replay` keeps the job's identity and recorded steps
- `Cron` takes a time zone and a daylight saving rule. Replicas with the same schedule name in a queue enqueue each due time once
- `WorkerConfig::missed` sends the newest time no worker ran for, all of them or none

Queues accept one unnamed schedule and any number of named schedules. Each has its own cursor. Changing an expression under the same name keeps its cursor. Replicas must agree on names, expressions and missed-time policies. Each job carries its due timestamp.

```rust
use zirbana_jobs::{Schedule, WorkerConfig};

let config = WorkerConfig {
    schedule: Some(Schedule::Named {
        name: "inventory".to_owned(),
        cron: "0 4 * * *".parse()?,
    }),
    ..WorkerConfig::default()
};
```

Pass `schedule: Some(cron.into())` for an unnamed `Cron`. Existing unnamed schedules retain their cursor. Deployments reconcile the schema and its application grants together.

### [01.1]-[DECLARED_QUEUES]

Add `zirbana-resources` to the app and enable `resources` in `zirbana-jobs`. Generated readers then return the shared connection types that implement `Sender`, `Receiver` or `Subscriber`.

```rust
use sqlx::PgPool;
use zirbana_jobs::resources::{Receiver, Sender};
use zirbana_jobs::{JobsError, NewJob, Worker, WorkerConfig};
use zirbana_resources::{QueueReceiver, QueueSender};

async fn place_order(pool: &PgPool, receipts: &QueueSender) -> Result<(), JobsError> {
    let mut transaction = pool.begin().await?;
    receipts.send(&mut *transaction, &NewJob::new(&42_u32)?).await?;
    transaction.commit().await?;
    Ok(())
}

async fn open(uploads: &QueueReceiver) -> Result<Worker, JobsError> { uploads.worker(WorkerConfig::default()).await }
```

- `Sender` serves `QueueSender`, an app's own `Queue` and `Stream`. Send in the transaction of the queue's publishing database
- `Receiver` serves `QueueReceiver` and an app's own `Queue`. Workers lease through the pool and wake through a direct connection
- `Subscriber` opens a worker over a `Stream` for one named consumer of the app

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

- `Schema` defaults to `jobs`. Use `Schema::new` for another name and the owner's connection to install it
- `install` creates an absent schema, accepts a matching installation and reports drift without applying repairs
- `reconcile` updates owned objects and reports `Created`, `Unchanged` or `Repaired`. A matching name alone cannot establish ownership
- `Schema::retire` stops new sends at that database. The relay can still deliver a send already committed at its source. `define` reopens the name
- Retire and drain before changing a queue's purpose. Reopening for the same purpose preserves cursors. Changing it resets them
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
- `Schema::has_worker_work` reports waiting jobs, replayable dead letters and retained stream data that workers can still process
- Each source has its own receipt position for restoring lost messages. `conflicts` lists repeated messages with changed content

| [INDEX] | [SQLSTATE] | `ErrorCode`        | [RAISED_WHEN]                                        |
| :-----: | :--------- | :----------------- | :--------------------------------------------------- |
|  [01]   | `JB001`    | `LeaseExpired`     | Delivery or consumer group no longer holds its lease |
|  [02]   | `JB002`    | `UnknownQueue`     | Database has no queue or stream with this name       |
|  [03]   | `JB003`    | `InvalidArgument`  | Delay or signal does not fit the queue               |
|  [04]   | `JB004`    | `NonDeterministic` | Run differs from its recorded steps                  |
|  [05]   | `JB005`    | `WrongQueueKind`   | Queue kind or location conflicts                     |
|  [06]   | `JB006`    | `QueueRetired`     | Queue or stream stopped accepting jobs or records    |

Older installations record a signature alone. Run `reconcile` with the exact declaration that created it to record the installed functions before upgrading. Missing evidence or an unknown function stops the upgrade.

## [05]-[FEATURES]

| [INDEX] | [FEATURE]    | [ADDS]                                                             |
| :-----: | :----------- | :----------------------------------------------------------------- |
|  [01]   | `postgres`   | Durable store, transactions, relay and retention                   |
|  [02]   | `bindings`   | Options and JSON Schema of the worker protocol for other languages |
|  [03]   | `resources`  | Declared queues and streams as typed senders and workers           |
|  [04]   | `time-zones` | Bundled time zone database                                         |

Use the nightly toolchain in `rust-toolchain.toml`.
