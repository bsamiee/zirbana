# [JOBS]

Queues, durable workflows, schedules and streams for a Rust service. Jobs commit with the application's own PostgreSQL rows.

```rust
use std::num::NonZeroU16;

use sqlx::PgPool;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, Schema};
use zirbana_jobs::{JobsError, NewJob, Outcome, PositiveDuration, Postgres, WorkerConfig};

async fn send_receipts(pool: PgPool, shutdown: impl Future<Output = ()>) -> Result<(), JobsError> {
    let schema = Schema::default();
    schema.install(&mut *pool.acquire().await?).await?;
    let location = QueueLocation::Local { retention: PositiveDuration::week(), stream: None };
    schema.define(&pool, &QueueDefinition { name: "receipts".to_owned(), senders: Vec::new(), location }).await?;

    let mut transaction = pool.begin().await?;
    sqlx::query("INSERT INTO orders (id) VALUES (42)").execute(&mut *transaction).await?;
    schema.send(&mut *transaction, "receipts", &NewJob::new(&42_i32)?).await?;
    transaction.commit().await?;

    let worker = Postgres::new(pool, schema).queue("receipts".to_owned(), WorkerConfig::default());
    worker
        .run(NonZeroU16::MIN, shutdown, async |delivery| -> Outcome {
            let order = match delivery.envelope().decode::<i32>() {
                Ok(order) => order,
                Err(error) => return Outcome::Failed { reason: Some(error.to_string()) },
            };
            let printed = delivery.complete_in_transaction(async |connection| {
                sqlx::query("UPDATE orders SET receipt_sent = true WHERE id = $1").bind(order).execute(connection).await.map(drop)
            });
            printed.await.into()
        })
        .await
}
```

Jobs run at least once. Write each handler so that it can run again for the same job, because an attempt can take effect and end before that is recorded.

- Causes are a retry, a timeout, a worker or machine that dies, an outage in which another worker took the job, and a restored database
- Upgrading the schema repeats the jobs that workers of the former version are running, once for each of their slots at most
- `complete_in_transaction` and `step_in_transaction` commit your rows in the same database with the record, so those are written once
- Recorded steps are read back on a later attempt. Steps that ended before their result was recorded run again
- `idempotency_key` gives an outside service the same key on every attempt
- Handlers that run again also send their messages again, each with an ID of its own

Enable `postgres`, for PostgreSQL 19. A worker renews its leases, appends streams, removes finished work past its retention and stops when its pool closes. The program runs nothing else.

## [01]-[QUEUES_AND_WORKERS]

- `NewJob` holds the payload with an optional deduplication key, delay and headers
- Sends whose key a waiting or running job holds add nothing and return that job's ID. The key is free again once the job ends
- `NewJob::new` adds the current OpenTelemetry context as `traceparent`, and the handler's span continues that trace
- `WorkerConfig` sets lease, poll interval, handler timeout, retry policy, version, schedules and the grace period of a shutdown
- `Worker::run` renews leases, retries with backoff and releases interrupted jobs during shutdown. A handler that panics is retried
- Handlers answer an `Outcome` or a `Result<(), E>`, whose error asks for a retry. `RetryPolicy` never waits longer than its `cap`
- `Outcome::Retry` can state its own delay, zero included
- Its future stays on the task that polls it. Join workers of different queues with `tokio::join!`
- Leases whose reply was lost are asked for again by name, so no attempt is spent on a job that no handler saw
- Workers ride out a lost connection, a restart or a restore of their database, and end with an error the database will keep giving
- `IncompleteShutdown` reports settlements the database did not confirm before the deadline
- `Worker::poll` and `Worker::complete` give a caller the slots directly, one poll at a time
- Failed jobs are kept as dead letters with their cause and the reason of the last attempt. `replay` keeps the job's identity and recorded steps
- Dropping a `Worker` gives back the jobs it holds. `close` also waits until the store has confirmed it
- `Cron` takes a time zone and a daylight saving rule. Its text reads back as the same schedule, for example `0 4 * * * [Europe/Vienna] all`

Workers take any number of schedules for their queue, one of them unnamed. Each has its own cursor. Changing an expression under the same name keeps its cursor. Replicas with the same schedule name enqueue each due time once and must agree on names, expressions and missed-time policies. `missed` sends the newest time no worker ran for, all of them or none. Due times follow the clock of the database. Each job carries its due timestamp, and the name of its schedule in the header `schedule`.

```rust
use zirbana_jobs::{Cron, MissedTimes, Schedule, WorkerConfig};

let cron = "0 4 * * *".parse::<Cron>()?;
let schedule = Schedule { name: "inventory".to_owned(), missed: MissedTimes::All, ..cron.into() };
let config = WorkerConfig { schedules: vec![schedule], ..WorkerConfig::default() };
```

`MemoryQueue` runs the same handlers in a test or a single process, with retries, schedules, steps and signals. Its jobs end with the process.

### [01.1]-[TRANSACTIONS]

- `Delivery::complete_in_transaction` runs its effect in a transaction and commits job completion with it
- `Delivery::step_in_transaction` commits a step's result with its effect. Later attempts read the result back
- Handler transactions can outlast the lease. The worker renews over connections of its own and lifts the session's idle transaction limit
- PostgreSQL ends the transaction of a machine that disappears within 30 seconds, and its job goes to another worker
- Handler transactions use the pool passed to `Postgres::new`. Give it a connection for each slot that opens one
- `Schema::complete` completes a lease in a transaction the caller opened. The delivery stays with its worker while that transaction is open
- After a lost commit reply, the delivery asks the database what was stored. `JobsError::CommitUnknown` remains when that fails too
- `Postgres::CONNECTIONS` counts the connections one `Postgres` opens for sending and leasing. A listener adds one

### [01.2]-[DECLARED_QUEUES]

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

- `Delivery::step` records a result once. Later attempts read it back. Return a retry when its effect fails
- `JobsError::UnfinishedStep` refuses a run that goes past a step which did not finish. Completing such a job retries it and names the step
- `Delivery::sleep` and `Delivery::wait` suspend the job and release the slot. Return from the handler when they report a suspended job
- Sleeping for zero passes at once
- `Schema::signal` resumes the jobs waiting for a name and keeps the signal for a later wait. The first signal of a name stands
- Signals outlive the queue's retention while an earlier job is unfinished. A wait stays suspended while its signal's transaction is open
- `idempotency_key` names an outside effect the same way on every attempt
- Runs stay with the `version` that recorded their first step while a worker of it is present, then go to the newest one present
- `route_to_version` hands running workflows to a worker version
- Runs that meet another step than they recorded, or complete with recorded steps unread, end as `Diverged`
- Deploy changed steps under a new version

## [03]-[STREAMS]

- `Postgres::stream` gives each consumer group its own position and every record of a stream
- Workers opening one group share its records. Records with one key are handled in order, others side by side
- Failing records hold back their key alone, until they succeed or become dead letters
- `seek` moves a group, including to a position future appends have yet to reach
- It answers `Busy` while a worker holds one of the group's records, and `Absent` when there is no such group
- Records that a group reads again after `seek` start without their earlier steps
- `delete_group` removes a group with its waiting records and dead letters, and answers like `seek`
- `StreamStorage` sets entries per partition, 200,000 unless stated, and a byte limit that removes full partitions

## [04]-[POSTGRESQL]

- `Schema` defaults to `jobs`. Use `Schema::new` for another name and the owner's connection to install it
- `install` creates an absent schema, accepts a matching installation and reports drift without applying repairs
- `reconcile` updates owned objects and reports `Created`, `Unchanged` or `Repaired`. A matching name alone cannot establish ownership
- `Schema::retire` stops new sends at that database. The relay can still deliver a send already committed at its source. `define` reopens the name
- Retire and drain before changing a queue's purpose. Reopening for the same purpose preserves cursors. Changing it resets them
- `definition`, `Schema::WORKER` and `Schema::PRODUCER` give the same objects and grants as data for a tool that applies schemas
- Operations on an installed schema take a pool, a connection or an open transaction
- `with_notifications` listens on a direct connection and sleeps until the next job is due. Transaction pooling polls
- `Schema::maintain` runs one pass of retention and stream upkeep and returns the wait before the next. Workers and relays call it
- `Schema::relay_work` identifies local work, receiving queues and destinations with retained messages or receipts to remove
- `Schema::has_worker_work` reports waiting jobs, replayable dead letters and retained stream data that workers can still process

| [INDEX] | [SQLSTATE] | `ErrorCode`        | [RAISED_WHEN]                                        |
| :-----: | :--------- | :----------------- | :--------------------------------------------------- |
|  [01]   | `JB001`    | `LeaseExpired`     | Delivery or consumer group no longer holds its lease |
|  [02]   | `JB002`    | `UnknownQueue`     | Database has no queue or stream with this name       |
|  [03]   | `JB003`    | `InvalidArgument`  | Delay or signal does not fit the queue               |
|  [04]   | `JB004`    | `NonDeterministic` | Run differs from its recorded steps                  |
|  [05]   | `JB005`    | `WrongQueueKind`   | Queue kind or location conflicts                     |
|  [06]   | `JB006`    | `QueueRetired`     | Queue or stream stopped accepting jobs or records    |

### [04.1]-[RELAYS]

Define a queue as `QueueLocation::Remote` to send to a queue in another database. Sends commit to an outbox, and `OutboxRelay` delivers them.

```rust
use sqlx::postgres::PgConnectOptions;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::postgres::{OutboxRelay, RelayGroup};

async fn relay(shop: PgConnectOptions, mail: PgConnectOptions, shutdown: impl Future<Output = ()>) -> Result<(), JobsError> {
    let receipts = OutboxRelay::new(shop, Schema::default()).with_destination(mail, Schema::default(), ["receipts"])?;
    let mut relays = RelayGroup::default();
    relays.start("shop", receipts).await;
    shutdown.await;
    for ((source, database), failure) in relays.close().await {
        tracing::warn!(source, database, %failure, "Relay stopped while its database was unavailable");
    }
    Ok(())
}
```

- Give a relay direct connections. It listens and holds a lock for the length of its session
- `RelayGroup::start` adds a source or replaces its relay while the others keep delivering. `stop` ends one
- Relays retry with backoff, up to 30 seconds apart after a lost connection and up to an hour apart after a refusal such as a rejected login
- `RelayGroup::failures` holds the current failure of each source and database, and drops it on recovery
- Second relays of one source wait on their connection and take over when the first one ends
- Each source has its own receipt position for restoring lost messages
- `conflicts` lists the messages a relay set aside, and those behind them go on. They repeat an ID with changed content, or were refused
- Refused messages carry the words of their destination in `refusal`
- `forget_destination` drops the receipts of a queue whose destination no longer exists. `define` then takes a new one

## [05]-[OTHER_LANGUAGES]

`bindings::serve` runs a worker for handlers in another process. It exchanges one JSON value per line over an input and an output, and hands over up to `slots` deliveries at once.

```rust
use zirbana_jobs::bindings::{ServeError, serve};

async fn work(stopped: impl Future<Output = ()>) -> Result<(), ServeError> { serve(tokio::io::stdin(), tokio::io::stdout(), stopped).await }
```

| [INDEX] | [LINE]                                                               | [FROM] | [EFFECT]                                                |
| :-----: | :------------------------------------------------------------------- | :----- | :------------------------------------------------------ |
|  [01]   | `{"protocol":…,"source":{"url":…,"name":…},"slots":8,"worker":{…}}`  | Client | Opens the worker with `WorkerConfig` under `worker`     |
|  [02]   | `{"work":{"id":…,"delivery":…,"attempt":…,"headers":…,"payload":…}}` | Worker | Starts a handler                                        |
|  [03]   | `{"cancel":{"id":…,"delivery":…,"attempt":…,"reason":"timeout"}}`    | Worker | Cancels that handler, for `timeout`, `shutdown`, `lost` |
|  [04]   | `{"complete":{"id":…,"delivery":…,"outcome":"completed"}}`           | Client | Settles the delivery, cancelled ones included           |
|  [05]   | `{"step":{"delivery":…,"name":…}}`                                   | Client | Asks for the recorded result of a step                  |
|  [06]   | `{"step":{"delivery":…,"name":…,"result":…}}`                        | Client | Records one. `null` is a result                         |
|  [07]   | `{"sleep":{"delivery":…,"duration":"PT1H"}}`                         | Client | Suspends the job, unless the time is over or zero       |
|  [08]   | `{"wait":{"delivery":…,"name":…,"timeout":"PT1H"}}`                  | Client | Waits for a signal                                      |
|  [09]   | `{"recorded":{"delivery":…,"result":…}}`                             | Worker | Answers lines 05 to 08                                  |
|  [10]   | `{"refused":{"delivery":…,"code":"non-deterministic"}}`              | Worker | Ends the handler, with a code of the table in 04        |
|  [11]   | `"shutdown"`                                                         | Client | Stops leasing and starts the grace period               |
|  [12]   | `"shutdown"`                                                         | Worker | Ends the exchange                                       |

- `protocol` is the fingerprint of all these lines. `bindings::protocol` returns it, and `cargo xtask generate` writes it into each SDK
- Clients with another fingerprint are refused before the worker connects. The reason names both and the path of the engine
- Match every line to a handler by `delivery`. Lines of different deliveries mix in any order. A line for a delivery that has ended is ignored
- Send as `outcome` `"completed"`, `{"retry":{"delay":…,"reason":…}}` or `{"failed":{"reason":…}}`. Dead letters keep the reason
- `recorded` without `result` lets a step run its effect
- After `sleep` or `wait` it means the job is suspended. End the handler and send no `complete`
- `result` is `true` after a sleep, and `{"signal":…}` or `"timeout"` after a wait
- `slots` is 1 unless stated. A `group` with a `name` and a `from` position under `source` reads a stream
- Answer a cancelled delivery too. Its slot is taken until then, for the length of the grace period
- Closing the input or the output counts each open delivery as a failed attempt
- Unreadable lines that name a delivery are refused with `invalid-argument`. The job fails for good, with the decode error as reason
- Unreadable lines that name none end the exchange with the error
- `WorkerOptions`, `Request` and `Response` derive the JSON Schema of each line

## [06]-[FEATURES]

| [INDEX] | [FEATURE]    | [ADDS]                                                    |
| :-----: | :----------- | :-------------------------------------------------------- |
|  [01]   | `postgres`   | Durable store, transactions, streams, relay and retention |
|  [02]   | `bindings`   | Worker protocol for other languages and its JSON Schema   |
|  [03]   | `resources`  | Declared queues and streams as typed senders and workers  |
|  [04]   | `time-zones` | Bundled time zone database                                |

Use the nightly toolchain in `rust-toolchain.toml`.
