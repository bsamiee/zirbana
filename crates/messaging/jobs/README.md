# [JOBS]

`zirbana-jobs` keeps queues, durable workflows, schedules and streams in tables of your PostgreSQL 19 database. Jobs commit in one transaction with your own rows, and workers inside your program run them.

```toml
[dependencies]
sqlx = { version = "0.9", features = ["postgres", "runtime-tokio"] }
zirbana-jobs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

This function installs the tables, sends a job together with an order and handles it. The database has a table `orders` with the columns `id` and `receipt_sent`.

```rust
#![feature(default_field_values)]

use std::num::NonZero;

use sqlx::PgPool;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueStorage, Schema};
use zirbana_jobs::{JobsError, NewJob, Outcome, Postgres, WorkerConfig};

async fn send_receipts(pool: PgPool, shutdown: impl Future<Output = ()>) -> Result<(), JobsError> {
    let schema = Schema::default();
    schema.install(&mut *pool.acquire().await?).await?;
    schema.define(&pool, &QueueDefinition { name: "receipts".to_owned(), location: QueueStorage::default(), .. }).await?;

    let mut transaction = pool.begin().await?;
    sqlx::query("INSERT INTO orders (id) VALUES (42)").execute(&mut *transaction).await?;
    schema.queue("receipts").typed().send(&mut *transaction, &NewJob::new(&42_i32)?).await?;
    transaction.commit().await?;

    let worker = Postgres::new(pool, schema).queue("receipts".to_owned(), WorkerConfig::default());
    worker
        .run(NonZero::<u16>::MIN, shutdown, async |delivery| -> Result<(), Outcome> {
            let order = delivery.envelope().decode::<i32>().map_err(|error| Outcome::Failed { reason: Some(format!("no order at `{}`", error.path())) })?;
            let sent = delivery.complete_in_transaction(async |connection| {
                sqlx::query("UPDATE orders SET receipt_sent = true WHERE id = $1").bind(order).execute(connection).await?;
                Ok(())
            });
            sent.await
        })
        .await
}
```

Workers renew leases and delete expired work, so your program starts nothing else. [Jobs and streams](../../../docs/design/jobs-and-streams.md) explains retries, dead letters, schedules and retention.

## [01]-[HANDLERS]

Jobs run at least once, as an attempt can take effect and end before that is recorded. Protect each effect against a repeat:

| [INDEX] | [EFFECT]                     | [CALL]                              | [ON_A_REPEAT]                           |
| :-----: | :--------------------------- | :---------------------------------- | :-------------------------------------- |
|  [01]   | Rows in the queue's database | `Delivery::complete_in_transaction` | None, rows and completion commit as one |
|  [02]   | Rows, with more steps after  | `Steps::step_in_transaction`        | Recorded result is read back            |
|  [03]   | Job for another queue        | `Queue::send` inside 01 or 02       | Sent once                               |
|  [04]   | Call to a service            | `Steps::idempotency_key`            | Service gets the same key               |
|  [05]   | Call with a receipt          | `Steps::step_external`              | Reads result or looks up prior effect   |

Handlers take their `Delivery` by value. It derefs to `Steps`, which has the envelope of the job and starts its [steps](#02-workflows). `complete_in_transaction`, `sleep` and `wait` consume the delivery, so nothing can run after them by mistake. Nor can a delivery leave its handler: moved into `tokio::spawn`, it does not compile, as the job would end while the task goes on.

After a lost commit reply in 01 or 02, the worker looks up the commit. `JobsError::CommitUnknown` means the database could no longer confirm the outcome, and its `kind` is `ConnectionAborted`. Once the completion commits, the outcome the handler returns changes nothing. If the transaction fails and the handler returns success, the worker requests a retry. Incompatible history produces `Diverged`.

- Handlers return `()`, an `Outcome` or a `Result` with one of them
- Any error becomes a retry with its text as the reason. `?` turns it into an `Outcome`
- Effects of a step or transaction fail with an error of your choice, and the step returns it. `JobsError` has to convert into that type
- `JobsError`, `Outcome` and `Box<dyn Error>` are such types. An enum of your own needs a case for `JobsError`
- Return `Outcome::Failed` from an effect for a refused card, and from the handler with `?`. It ends the job
- Panics are retried. So is a delivery that is dropped without an outcome, except during a drain, which restores its attempt
- Handlers of one `run` share its task. Use `spawn_blocking` for long computation, and `tokio::join!` for workers of other queues

### [01.1]-[TIME_LIMITS]

`WorkerConfig::timeout` limits one attempt. `NewJob::with_deadline` limits the job from its send, over all attempts, sleeps and waits.

- Past its deadline a job ends as a dead letter with the cause `Expired`, also when its queue is paused or no worker of its version lives
- `Expired` comes before `Attempts` when the last attempt ends past the deadline. The clock of the store decides
- Retries, sleeps and waits wake at the deadline at the latest
- `DeadLetter::attempt` counts the attempts that began. It is zero for a job that expired before its first
- `Envelope::deadline` is the instant by the clock of the store. A replay starts the same length again

`delivery.cancellation()` returns a handle that you can clone and move into a task. Its `cancelled` resolves with the reason: `Timeout`, `Expired`, `Shutdown`, `Lost` or `Suspended`. Tasks that outlive the delivery get `Lost`.

- Handlers that took this handle get up to `grace_period` for cleanup after a timeout, a deadline or a lost lease. All others are dropped at once
- What they complete in that time still counts, unless the lease is lost
- Every handler has the grace period to finish when the worker stops

### [01.2]-[TESTS]

`MemoryQueue` runs the same handlers in a test without a database, except those that join a transaction. Use `queue.pause(true)` to stop new leases, `queue.pause(false)` to resume, `queue.status(id)` to read a job and `queue.cancel(id)` to end it.

Find an order by its key with the `DeadLetterFilter` that PostgreSQL takes. Pass `letter.occurrence()` to `queue.replay`, `queue.discard_dead` or `queue.release_dead`. Both stores use the same rules for [retention](#041-operator), deadlines and [versions](#022-changing_workers).

Under `#[tokio::test(start_paused = true)]` the queue follows the clock of the test, so a day of backoff takes no time.

### [01.3]-[SENDING]

`Schema::queue` and `Schema::stream` name a queue or stream, and its operations stand on that value. `typed` states what it holds, so a binding of the type `Queue<'_, Order>` takes jobs of orders alone.

`Queue::send` and `Schema::send_batch` take a pool, a connection or an open transaction. A local queue returns the job ID. A forwarded send returns the outbox ID before the receiver checks the key. The receiver can keep an earlier job with another ID. After a lost commit reply, look up the app row that committed with the send. A missing job in `Queue::status` can also mean its history expired.

`send_batch` names a queue for each job and sends them all in one statement. Its jobs have one message type. For queues with different messages, drop the type of each job with `NewJob::untyped`.

While a job with the key of `NewJob::with_key` waits or runs, a local send returns its ID and adds nothing. `with_retained_key` extends the claim from completion, failure or cancellation, even after the job record expires. It takes its duration as `with_delay` and `with_deadline` do, as a value or an option. Streams take a `NewRecord`, whose key orders it. It has no delay, deadline or key retention.

Workers send the jobs of [schedules](../../../docs/design/jobs-and-streams.md#06-schedules) in `WorkerConfig::schedules`. State a `Schedule` with a `Cron`, parsed from text such as `0 4 * * * [Europe/Vienna]`.

### [01.4]-[MESSAGE_SCHEMAS]

Set `WorkerConfig::message` to the JSON Schema of the queue's messages. The worker checks each payload before a handler sees it.

```toml
[dependencies]
serde_json = "1"
```

```rust
use serde_json::json;
use zirbana_jobs::{MessageSchema, MessageSchemaError, WorkerConfig};

fn receipts() -> Result<WorkerConfig, MessageSchemaError> {
    let order = json!({ "type": "object", "properties": { "order": { "type": "string" } }, "required": ["order"] });
    Ok(WorkerConfig { message: Some(MessageSchema::try_from(order)?), ..WorkerConfig::default() })
}
```

- Payloads that do not match count as a failed attempt. Its reason names the path and the broken rule and leaves out the value
- `WorkerConfig::retry` applies to them, as a newer worker may know the message
- After the last attempt they become dead letters with the cause `Invalid`. Replay them once a worker with a matching schema runs
- Schedules send their due time as text. `run` and `poll` return `JobsError::RefusedSchedule` at once if the schema refuses text
- `MessageSchema::check` tests a payload before you send it
- Schemas are read as Draft 2020-12, and a `$ref` out of the document is refused with `MessageSchemaError`

Each [`Channel`](../../definition/resources/README.md#02-messages) from the reader of an app brings the schema and the type of its messages along.

```toml
[dependencies]
serde = "1"
zirbana-jobs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-resources = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

```rust
use core::num::NonZero;

use serde::{Serialize, de::DeserializeOwned};
use sqlx::PgPool;
use zirbana_jobs::resources::{Receiver, Sender};
use zirbana_jobs::{JobsError, NewJob, WorkerConfig};
use zirbana_resources::{Channel, Message, Queue};

async fn submit<M: Message + Serialize>(pool: &PgPool, queue: &Channel<Queue, M>, message: &M) -> Result<(), JobsError> {
    let mut transaction = pool.begin().await?;
    queue.send(&mut *transaction, &NewJob::new(message)?.with_key("A-1".to_owned())).await?;
    Ok(transaction.commit().await?)
}

async fn handle<M: Message + DeserializeOwned>(queue: &Channel<Queue, M>, print: impl AsyncFn(M), shutdown: impl Future<Output = ()>) -> Result<(), JobsError> {
    let worker = queue.worker(WorkerConfig::default()).await?;
    let slots = const { NonZero::new(4).unwrap() };
    worker.run(slots, shutdown, async |delivery| Ok::<_, JobsError>(print(delivery.message(queue)?).await)).await
}
```

- `NewJob<M>` keeps the type it was made from, and a channel takes that of its messages alone. Queues without a declared message take any
- `send` returns `JobsError::Mismatch` with path and reason before the database sees a payload that the schema refuses
- `message` reads the payload of a delivery as the message of the channel it came through
- `worker` and `subscribe` set `WorkerConfig::message`, and `origin` and `replica` from the environment that a process of Zirbana gets

### [01.5]-[RUNNING_AND_STOPPING]

`Worker::run` goes on while its database is unreachable or restarts. It returns errors that would come again, such as an unknown queue or a refused login.

- When `stop` resolves, the worker stops taking jobs and `Cancellation::cancelled` returns `Shutdown`. Running handlers get `grace_period` to finish
- Timeouts cannot extend draining. They count toward the retry limit even when shutdown cuts the grace period short
- Workers allow one more lease to record outcomes and release unfinished jobs. A confirmed release restores the attempt
- `JobsError::IncompleteShutdown` lists unsettled leases and the delivery IDs of claims the store never confirmed. Those jobs can run again
- Stop workers before you close their pool, which ends them with an error

Take `worker.activity()` before `run` to follow what a worker does, on either store. This watch receiver holds the slots, the attempts settled, the time spent in handlers, the jobs in hand and both deadlines of a drain. Set `WorkerConfig::origin` to the process and release a worker belongs to, and `replica` to the copy it runs in. The statistics of PostgreSQL show them with the jobs in hand, so an idle copy can leave first. `worker.id()` finds a worker there.

To drive a worker yourself, call `poll(slots)` with the number of free handler slots. It returns the next `Delivery`, which can move into a task of its own. `Delivery::handle` runs a handler under its lease, as `run` does.

```rust
use zirbana_jobs::{JobsError, Worker};

async fn drain(worker: &Worker) -> Result<(), JobsError> {
    while let Some(delivery) = worker.poll(1).await? {
        let id = delivery.envelope().lease.id;
        let handled = delivery.handle(async |mut delivery| {
            let payload = delivery.envelope().payload.to_string();
            delivery.step("print", async |_| Ok::<_, JobsError>(println!("{payload}"))).await
        });
        match handled.await {
            Err(JobsError::Revoked { reason, .. }) => println!("{id} left its handler: {reason}"),
            settled => settled?,
        }
    }
    Ok(())
}
```

- `poll` starts the attempt timeout when it returns a delivery. Cancelling a pending poll leaves unread deliveries for the next one
- Without `handle`, end a delivery with `complete` and await its `cancellation()` beside your work
- Completions count from the call, also when you drop their future
- `handle` and every call of a delivery answer `JobsError::Revoked` once the worker took the job back, with the `reason` that `cancellation()` tells
- Handlers can complete their delivery early and go on, for a cleanup
- What a handler returns after an early completion changes nothing, and `handle` answers as that completion did
- Until such a handler returns it keeps its slot, and the limit of the attempt or the end of a drain still stops it
- Call `shutdown` to start draining and poll until it returns `None`. Zero slots still receive errors and the end
- `close` gives back unfinished deliveries and waits for the driver to stop

`run` gives back its deliveries in the same way when their time is over.

Each `Postgres` opens up to 4 connections beside your pool. Transactions of handlers use the pool, so give it one connection for each slot. Workers ask for jobs every second (`poll_interval`). `with_notifications` wakes them through one more connection, which must not pass a transaction pooler. Lost or refused, it is tried again at least every 30 seconds. `Postgres::open(direct, pooled)` opens a pool of its own and does both.

When a row is busy, workers retry the update after 5 ms and double the wait up to the smaller of `poll_interval` and a quarter of the lease.

## [02]-[WORKFLOWS]

After each retry, sleep and wait, the handler starts from its first line and reads recorded results back. `Queue::signal` answers a wait.

```toml
[dependencies]
uuid = "1"
```

```rust
use std::io;

use uuid::Uuid;
use zirbana_jobs::{Delivery, EffectOutcome, Outcome, PositiveDuration, SignalResult};

async fn charge_order(
    mut delivery: Delivery<'_>,
    lookup: impl for<'receipt> AsyncFnOnce(Uuid, Option<&'receipt str>) -> Result<Option<EffectOutcome<String>>, Outcome>,
    charge: impl AsyncFnOnce(Uuid) -> Result<EffectOutcome<String>, Outcome>,
    mail: impl AsyncFnOnce(Uuid) -> io::Result<()>,
) -> Result<(), Outcome> {
    let receipt = delivery.step_external("charge", lookup, charge).await?;
    let (mut delivery, approval) = delivery.wait(&format!("approved {receipt}"), PositiveDuration::week()).await?;
    match approval {
        SignalResult::Signal(_) => {
            let key = delivery.idempotency_key("mail");
            delivery.step("mail", async |_| Ok(mail(key).await?)).await
        }
        SignalResult::Timeout => Err(Outcome::Failed { reason: Some("Nobody approved the charge".to_owned()) }),
    }
}
```

`sleep` and `wait` give the delivery back once the time is over or the signal is there. Until then they answer `JobsError::Revoked` with the reason `Suspended`. `?` carries it out of the handler, also through an error type of your own: the job is stored as suspended by then, so whatever the handler returns no longer counts, and neither does the attempt. Any other error is a real failure.

Pass the supplied key to the payment service. `step_external` reserves it before dispatch and calls `lookup` after an interrupted call. Return `Applied` with the result and receipt when the service confirms the charge. `Unknown` records any available receipt and leaves the charge for a later lookup. Let `lookup` return `None` only when the supplier confirms it can safely take another request with that key.

Callbacks that fail give their own error back, as in any other step. They got the key and the last receipt as arguments. `JobsError::ExternalUnknown` carries both when the supplier cannot confirm the result or the worker cannot record it. After either, the next attempt asks `lookup`.

External steps can run inside other steps. Their lookup and dispatch callbacks cannot start workflow steps. An earlier effect can still succeed after cancellation. The worker skips dispatch when lookup finds the result. While it drains or after the attempt timed out, it returns `JobsError::Undispatched` in place of the dispatch, so the supplier never saw the request.

- Handlers that go on after that are dropped, after their grace period if they took a `cancellation()`
- When `sleep` or `wait` loses in a `select!`, the delivery goes with it. The store still decides whether the job sleeps
- If the time was over by then, or the signal there, the attempt failed and is retried
- Results on their way to the store when their handler ends are stored before the attempt settles, so the retry reads them
- Dropping an active step or failing to decode its recorded result leaves it unfinished for the attempt, even when the transaction committed
- Failed reads and writes leave the step unfinished. Return a retry so the next attempt can read any durable result
- New siblings and the parent result fail with `UnfinishedStep`. A request to complete successfully retries the job

### [02.1]-[STEPS]

Each effect gets `Steps` of its own, on which it starts inner steps. To run steps side by side, `join` a pair of branches or `join_all` a list. Every branch has its own `Steps`.

```rust
use zirbana_jobs::{JobsError, Steps};

async fn pack(steps: &mut Steps, lines: Vec<u32>) -> Result<(String, Vec<u32>), JobsError> {
    let label = async |steps: &mut Steps| steps.step("label", async |_| Ok::<_, JobsError>("A-1".to_owned())).await;
    let ship = |line: u32| async move |steps: &mut Steps| steps.step("ship", async |_| Ok::<_, JobsError>(line)).await;
    let ship_all = async |steps: &mut Steps| steps.join_all(lines.into_iter().map(ship)).await.into_iter().collect::<Result<Vec<_>, _>>();
    let (label, shipped) = steps.join(label, ship_all).await;
    Ok((label?, shipped?))
}
```

Each record belongs to one job, parent, operation kind, name and occurrence.

- Calls of one name count in order within their enclosing step, their branch or at job level. Keep their order across attempts
- Branches count in the order you pass them, and each counts its own steps. Which one opens a step first makes no difference
- Siblings with distinct names can change order
- Inner steps can share names with other steps. Reading a recorded parent skips its effect and the steps inside it
- Sleeps and waits need the whole delivery, so they cannot start inside a step or beside one

### [02.2]-[CHANGING_WORKERS]

Before you rename or remove a step, or reorder steps of one name, let started jobs finish with the old code. A job that completes with unread steps at job level becomes a dead letter with the cause `Diverged`. Finishing an unfinished parent requires reading its recorded children.

For such [changes](../../../docs/design/jobs-and-streams.md#05-workflows), set `WorkerConfig::version` on each worker. New jobs and runs without a version go to any worker. Recording a step binds a run to the version of its worker. It stays with that version while a worker of it lives and goes to any other after that. `route_to_version` leaves current leases intact and reserves the next lease of each started run for the version you name, also when no worker has it.

Before a release takes its workers away, ask which runs still need them:

```rust
use sqlx::PgPool;
use zirbana_jobs::postgres::{OpenWork, schema::Schema};
use zirbana_jobs::{JobsError, WorkerOrigin};

async fn runs_left_to(pool: &PgPool, leaving: &[WorkerOrigin]) -> Result<Vec<OpenWork>, JobsError> { Schema::default().drain(pool, leaving, &[]).await }
```

- `open_work` counts started runs by queue, group and version, as leased, suspended and waiting, with the time until the next one is due
- `origins` names the live origins that can take these runs. When none lives, it names the last one, also after its process was scaled to zero
- `drain` marks origins that leave and answers which started runs only they can take. Their workers take only what no live worker that stays could
- Copies that restart keep the mark. Name origins that come back as `returning` to take it off

## [03]-[STREAMS]

Queues defined with `StreamStorage` are streams. `Postgres::stream` opens a worker for a consumer group, and its `from` position counts when the group is new. `StreamStorage::max_bytes` can remove records before their `retention` ends, the oldest first. The group can advance `partition_size` positions from its oldest unfinished delivery. Gaps count toward this limit. Groups that lag behind [lose records](../../../docs/design/jobs-and-streams.md#07-streams) without an error, and `Schema::statistics` counts skipped positions in `dropped`.

### [03.1]-[LIVE_READING]

Servers that push records to browsers read a stream without a group and without a lease. A `Cursor` says what a client has seen, as text that fits the header `Last-Event-ID`.

```toml
[dependencies]
futures = "0.3"
```

```rust
use core::num::NonZero;

use futures::{Stream, StreamExt, stream};
use zirbana_jobs::postgres::{Cursor, StreamPage};
use zirbana_jobs::{InitialPosition, JobsError, Postgres};

async fn events<Shutdown: Future<Output = ()>>(
    postgres: &Postgres,
    last_event_id: Option<Cursor>,
    shutdown: Shutdown,
) -> Result<impl Stream<Item = Result<String, JobsError>> + use<Shutdown>, JobsError> {
    let start = match last_event_id {
        Some(cursor) => cursor,
        None => postgres.schema().stream("events").cursor(postgres.pool(), InitialPosition::End).await?,
    };
    let first = stream::iter([Ok(format!("id: {start}\n\n"))]);
    let pages = postgres.follow("events".to_owned(), start, const { NonZero::new(100).unwrap() });
    let pages = pages.map(|page| {
        page.map(|page| match page {
            StreamPage::Records(records) => records.iter().map(|record| format!("id: {}\ndata: {}\n\n", record.cursor, record.payload)).collect(),
            StreamPage::Gap { resume, .. } => format!("id: {resume}\nevent: reset\ndata:\n\n"),
        })
    });
    Ok(first.chain(pages).take_until(shutdown))
}
```

- Send the first cursor at once, as above. A client that leaves before the first record then still comes back to where it began
- `follow` never ends by itself. End it at the stop of the program, as `take_until` does, or a server that waits for open responses hangs
- `StreamPage::Gap` tells that records the client has not seen are gone
- `lost` counts them, and is `None` when the stream was made again, forked or restored in place
- Clients that reconnect send their last cursor to whichever copy of the server answers. It stays valid through a move
- Cursors name the record they stand on. After a restore gave its position to another one, `resume` is the first record the client has not seen
- `follow` waits for the notifications that wake workers, and reads each second without them. After an error, call it again with the last cursor
- `Stream::cursor` and `Stream::records` read one page at a time
- Call both outside a transaction, also for a page that shows rows first. They store what was sent, which holds up all readers until you commit
- `Postgres::changes` waits for a notification of any queue

## [04]-[POSTGRESQL]

`Schema::install` creates the schema `jobs`, or one named by `Schema::new`, and returns an error if it is from another release. Before starting new workers, call `schema.reconcile(connection, None)` as the schema owner or pass `Some(owner)` to switch roles for the transaction. Jobs running during the change can repeat. Reconciliation refuses foreign objects and changes that would replace a table or column.

- `Schema::declare` makes the queues you list the ones of a database, in the transaction you pass. It also installs or updates the schema
- Queues that left the list retire. `StoredQueue::is_drained` tells when nothing of one is left
- `StoredQueue::needs_worker` tells which queues need a login with `Schema::WORKER`
- `Schema::define` creates a queue, or changes its senders and retention, a week by default
- While a queue holds records, `define` refuses another kind or database for it
- Senders that never met a receiver turn anywhere with what waits, also to a queue stored in their own database
- Senders whose queue moved turn to its present home when `receiver` names it as `Installation::receiver` returns it
- Set `QueueDefinition::address` to the operator's logical address. Standalone queues can omit it
- `lock_queue_at` resolves the address to the stored queue and holds its definition until the transaction ends
- `Queue::retire` refuses new sends while workers finish the rest. `define` opens the queue again
- `Queue::find` reads one queue as it is stored, and `Schema::installed` all of them. Ask before you remove workers, a relay or the schema
- Workers and relays delete expired records of a stream from the oldest on, beside its readers and an open dump
- After a vacuum, new records use the space of deleted ones. [Maintenance](../../databases/postgres/README.md#08-maintenance) gives the rest back
- `StreamStorage::max_bytes` counts payloads and headers. Each record takes more than that on the disk

Logins of workers and relays need `Schema::WORKER`. Logins that only send need `Schema::PRODUCER` and a place in `senders` of the queue. `Server::grant_schema` of [`zirbana-postgres`](../../databases/postgres/README.md#012-reserved_schemas) grants both and closes the schema to everybody else.

### [04.1]-[OPERATOR]

Call these on `schema.queue(name)` or `schema.stream(name)`, or run the SQL with a worker login. Reports over all queues stand on `Schema`. `conflicts` and `resolve_conflict` run in the sending database, `forget` at either end. The other calls run in the receiving database.

| [INDEX] | [RUST]                          | [SQL]                                            | [EFFECT]                                        |
| :-----: | :------------------------------ | :----------------------------------------------- | :---------------------------------------------- |
|  [01]   | `statistics`                    | `jobs.statistics()`, `jobs.statistics(queue)`    | Shows counts, lag and the workers present       |
|  [02]   | `status`, `dead_letters`        | `jobs.status(queue, id)`, …                      | Shows state, cause and last error               |
|  [03]   | `pause`                         | `jobs.pause(queue, paused)`                      | Stops new leases on `true`, resumes on `false`  |
|  [04]   | `cancel`                        | `jobs.cancel(queue, id)`                         | Ends an unfinished job                          |
|  [05]   | `replay`                        | `jobs.replay(queue, id, finished_at)`            | Restarts a dead letter with its recorded steps  |
|  [06]   | `release_dead`                  | `jobs.release_dead(queue, id, finished_at)`      | Allows one occurrence to expire                 |
|  [07]   | `discard_dead`                  | `jobs.discard_dead(queue, id, finished_at)`      | Deletes a dead letter and its steps             |
|  [08]   | `route_to_version`              | `jobs.route_to_version(queue, 'v1', group_name)` | Assigns started runs in one group or queue      |
|  [09]   | `seek_group`                    | `jobs.move_group(stream, group, '1200')`         | Moves a group to `start`, `end` or a position   |
|  [10]   | `delete_group`                  | `jobs.move_group(stream, group, NULL)`           | Deletes a group and its released dead letters   |
|  [11]   | `conflicts`, `resolve_conflict` | `jobs.resolve_conflict(queue, id, …)`            | Lists, sends again or discards refused messages |
|  [12]   | `forget`                        | `jobs.forget(queue, route)`                      | Gives up the other database once it is lost     |
|  [13]   | `Schema::backlog`               | `jobs.backlog(100)`                              | Counts what waits, up to a limit, for scaling   |
|  [14]   | `Schema::open_work`             | `jobs.open_work()`                               | Counts started runs by version                  |
|  [15]   | `Schema::drain`                 | `jobs.drain(leaving, returned)`                  | Marks origins that leave, unmarks who came back |

- `DeadLetterFilter::key` finds dead letters by job key or stream ordering key. `after` takes the `occurrence()` of the last entry
- For `conflicts`, continue with the `occurrence()` of the last message from the same sending database
- `route_to_version` takes the group of a stream, and none for a queue. `MemoryQueue::route_to_version` does the same
- `backlog` reads indexes alone, also over a million delayed jobs. It names each worker with slots, attempts settled and time in handlers
- `Backlog::since` compares a reading with an earlier one. It gives the arrivals per second and the time an attempt took since then
- `mean_attempt` in `backlog` is the time an attempt takes. It counts workers that ended within the retention of the queue, and newer versions more
- `origins` in `backlog` names who works a queue, or who did last while no worker runs
- `pause` returns once leases under way are done, and none follows it
- Paused queues have nothing ready in `backlog`, as no worker could take it
- While a queue moves to another database, operations that change it answer `Unavailable`. Its workers wait until it opens again or has left
- `forget` takes the `route` of the `StoredQueue` you decided by
- Once the queue has moved on or sends elsewhere, `forget` changes nothing and answers `false`
- Dead letters expire after the queue's retention from their original finish time, once released and all supplier outcomes are known
- `pending_effects` lists each unresolved step's name, key, parent and any receipt. Replay the same steps to look up those effects
- Unread pending effects block replacement by steps of the same name. Enqueue keys follow their own retention period
- Find cancelled jobs with unresolved calls using `DeadLetterCause::Cancelled`. Look up each key and receipt at the supplier
- Cancelled jobs cannot replay. Only explicit discard removes unresolved effect records, including for streams
- `release_dead_letters` hands your callback one page of retained failures at a time, without payloads, and then releases those whose IDs it returned
- Use the `occurrence()` of an event to replay or discard it
- `seek_group` removes every unfinished delivery in the group and all delivery history from the target onward. Reading again starts with no steps
- `seek_group` and `delete_group` answer `Busy` while an unfinished delivery is leased or locked. Pause the stream and let the handlers finish
- Moves that would delete an unreleased dead letter or one with a pending effect return `HeldDeadLetters`
- Unfinished deliveries with pending effects also block group moves with `Busy`

Relays set a message aside when its destination refuses it, or received its ID with other content. The ones behind it go on, and it stays until `resolve_conflict` sends it again (`'requeue'`) or drops it (`'discard'`). [Messages set aside](../../../docs/design/jobs-and-streams.md#021-messages_set_aside) shows how to find them.

### [04.2]-[COPIES]

Copies of a database still hold the unfinished jobs, unsent messages and identity of their original. Call `Schema::fork` on one before anything else connects, in a transaction you open. Databases restored in place of their original need all of it, so never call it there.

| [INDEX] | [HISTORY]          | [LEAVES_OUT]                                             | [STAYS]                                                |
| :-----: | :----------------- | :------------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | `History::Keep`    | Unfinished jobs, dead letters, signals, outbox, receipts | Definitions, stream records, completed, cancelled jobs |
|  [02]   | `History::Discard` | Writes of senders and handlers, planner statistics       | Definitions of queues, streams, groups, schedules      |

- `fork` returns per queue and stream how many jobs, dead letters, unaccepted messages and unread records it left out
- Cancelled jobs with a pending effect count as dead letters. Steps and keys go with their job
- Receivers tell the copy from the original, as it gets an identity of its own
- Copies send nothing to the destinations of their original. Messages wait until `define` names a destination again
- Where a copy replaces a receiver, its senders hold their messages back until you forget the former destination and define it again
- Copies made during a move hold the queue where its contents are
- Consumer groups continue at the end of their stream
- Schedules send nothing in a copy, also those that a worker adds later. `Schema::run_schedules` turns them on, from their next time
- `Statistics::runs_schedules` tells whether schedules run
- Stream deliveries get other job IDs than in the original, and with them other idempotency keys
- `fork_statement` returns the same work as SQL for `psql`. Run it as the administrator inside a transaction. Its last statement selects the counts
- In SQL alone, call `jobs.fork('keep')` or `jobs.fork('discard')`
- Schemas from a release that cannot fork itself are refused. Reconcile the copy first

To copy databases that send to each other, call `Schema::hold_deliveries` first, in a transaction on each of them. No relay delivers into them until that transaction or its connection ends, and messages wait in the outbox meanwhile. Reads go on, `pg_dump` included.

### [04.3]-[RELAYS]

To send to a queue in another database, define it as `QueueLocation::Remote` where you send and as `Local` where it is stored. Sends commit to an outbox, and `OutboxRelay` delivers them.

```rust
use std::collections::BTreeMap;

use sqlx::postgres::PgConnectOptions;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::OutboxRelay;

async fn relay(shop: PgConnectOptions, mail: PgConnectOptions, shutdown: impl Future<Output = ()>) -> BTreeMap<String, JobsError> {
    let relay = OutboxRelay::spawn(shop.into(), [("mail".to_owned(), mail.into())]);
    shutdown.await;
    relay.close().await
}
```

Relays read routes from the sending database. Supply a `Login` for each `destination` of `QueueLocation::Remote`, with the TLS mode and root certificate its server needs. Connection options become one for the schema `jobs`. Connect directly or through a pooler in session mode.

Every destination has its own connections, waits and failure. `OutboxRelay::connect` adds or replaces one, and `disconnect` removes one. The others go on. `close` stops delivery, waits for it to end and returns the remaining failures by destination. Dropping the handle requests cancellation without waiting.

- Without a login, or a queue in the receiving database, messages wait in the outbox and `OutboxRelay::failures` names them
- After an outage, the relay reaches a destination within 30 seconds. After a refused login, waits grow to an hour, and `connect` tries at once
- Receivers remember by sender and queue how far they accepted. After a failover or restore each queue gets again what it lost
- That includes a queue the receiver lacks at first, once you define it there again
- Standbys refuse messages as an outage does, until one is promoted
- Suspended machines try again within ten seconds of waking
- `postgres::Reconnection` keeps a connection of your own under these waits, with limits you choose
- Run a relay on each machine that can reach the databases. For each destination one of them delivers until its connection fails, then another
- Relays can stop during delivery and send the same message ID again. Receipts at the receiver suppress the repeat

Relays record the identity of the receiving database at their first exchange, unless `receiver` names it already. Databases that were forked or created again, or that answer at a former address, have another identity and get no message. The relay reports `JobsError::UnexpectedReceiver`. Promoted standbys keep the identity.

Queues that moved know their former homes. A former home tells a relay where the queue is now, and the relay turns the sender there with its outbox. Supply a login for the new name. Where the former home no longer answers, `define` the sender again with `Installation::receiver` of the present one.

Use `forget` at a sender only for a lost destination. It discards acknowledged messages and keeps pending messages and conflicts for a replacement of the same kind, which `define` then names. The former receiver may already have acted on a pending message.

Senders keep each acknowledged message for the retention of its queue at the receiver, and for as long as either database can be restored. State how far back that is with `Schema::record_recoverable_since` on each database that has archives. Senders then report which messages they deleted, and the receiver drops their receipts. A repeat below that position becomes a [conflict](../../../docs/design/jobs-and-streams.md#021-messages_set_aside).

### [04.4]-[MOVES]

`Move` takes a queue or stream to another database with everything it holds: jobs with their attempts, delays and deadlines, workflow steps, keys, signals, schedules, receipts, records and positions of consumer groups.

```rust
use core::time::Duration;

use sqlx::PgConnection;
use zirbana_jobs::postgres::moves::{End, Move, MoveError};
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueStorage, Schema};

async fn move_receipts(former: &mut PgConnection, next: &mut PgConnection, shop: &mut PgConnection, receipts: &QueueDefinition<QueueStorage>) -> Result<(), MoveError> {
    let schema = &Schema::default();
    let (source, target) = (End { name: "archive", connection: former, schema }, End { name: "mail", connection: next, schema });
    let mut moving = Move { source, target, definition: receipts };
    let mut arrival = moving.run(Duration::from_mins(5)).await?;
    arrival.redirect(schema, shop).await?;
    Ok(arrival.open().await?)
}
```

Both databases need the same version of the schema. `name` of an `End` is the destination under which relays of the senders reach it. `definition` applies at the target, with the retention, senders and stream storage you choose. Workers at the source can keep running. They get no new deliveries once the queue closes.

| [INDEX] | [STEP]          | [SOURCE_AFTERWARDS]                      | [TARGET_AFTERWARDS]                             |
| :-----: | :-------------- | :--------------------------------------- | :---------------------------------------------- |
|  [01]   | `Step::Reserve` | Works as before                          | Reserved for this source                        |
|  [02]   | `Step::Freeze`  | Closed until handlers ended, then frozen | Reserved                                        |
|  [03]   | `Step::Copy`    | Frozen                                   | Holds the contents and accepts messages         |
|  [04]   | `Step::Release` | Sends to the target, contents deleted    | Gives no leases yet                             |
|  [05]   | `Step::Open`    | Sends to the target                      | Workers lease, `paused` as it was at the source |

Reservations can outlive their source, when a failover brings one back that was given up. `run` ends it (`Step::Withdraw`) and answers `Obstacle::NotStored`. Read the databases again then.

Both databases say where a move is, so any process can call `run` again after an interruption. It returns `MoveError::Blocked` when its time is over and something still holds the move: leases of running handlers, or standbys that lack the last step. `StoredQueue::stage` says for one database how far it is. Contents leave the source only once the standbys of the target have them, and the copy begins once those of the source have the freeze. So a failover of either database finds a move that can go on.

`Arrival` has the queue at the target, closed for leases until you call `open`. Before that, `redirect` turns a sender and delivers what waits in its outbox, so a signal sent before a deadline still counts. Leave out senders you cannot reach. Their relays follow the queue once they are back. Programs that still send at the source need a relay from there to `destination`, as their messages now wait in its outbox.

`homes::Databases` says what each queue and database needs. Give it a `Reading` of each database with the contents of its `Installed`, or, for one that does not answer, the queues you know it stores. Then name the queues your programs use in each. This program has the databases `mail` and `shop`, and moves nothing yet:

```rust
#![feature(default_field_values)]

use sqlx::PgConnection;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::homes::{Databases, Reading, Transfer};
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, QueueStorage, Schema};

async fn define(shop: &mut PgConnection, mail: &mut PgConnection, receipts: QueueDefinition<QueueStorage>) -> Result<Vec<String>, JobsError> {
    let (schema, QueueDefinition { name, address, senders, location }) = (Schema::default(), receipts);
    let sender = QueueLocation::Remote { destination: None, receiver: None, is_stream: location.stream.is_some() };
    let declared = [
        ("mail", [QueueDefinition { name: name.clone(), address: address.clone(), senders, location: QueueLocation::Local(location) }]),
        ("shop", [QueueDefinition { name, address, senders: vec!["shop".to_owned()], location: sender }]),
    ];
    let installed = [("mail", schema.installed(&mut *mail).await?), ("shop", schema.installed(&mut *shop).await?)];
    let readings = installed.iter().map(|(database, installed)| (database, Reading { installed: Ok(installed.contents()), .. }));
    let databases = Databases::new(readings, declared.iter().map(|(database, queues)| (database, queues)));
    schema.declare(mail, None, &databases.definitions(&"mail")).await?;
    schema.declare(shop, None, &databases.definitions(&"shop")).await?;
    let elsewhere = databases.transfers().filter(|(.., transfer)| !matches!(transfer, Transfer::New | Transfer::Settled));
    Ok(elsewhere.map(|(queue, home, transfer)| format!("{} is not at {home} yet: {transfer:?}", queue.name)).collect())
}
```

Read and define again once `mail` has the schema, as `shop` then learns who receives its messages.

| [INDEX] | [QUESTION]     | [ANSWER]                                                                               |
| :-----: | :------------- | :------------------------------------------------------------------------------------- |
|  [01]   | `transfers`    | What each queue needs to be at its home, as in the table below                         |
|  [02]   | `definitions`  | Queues to `declare` in a database. One that has to move first stays as it is           |
|  [03]   | `receives`     | Whether programs of a database need `Schema::WORKER`, also while messages still arrive |
|  [04]   | `destinations` | Databases its relay delivers to, declared or left from before                          |
|  [05]   | `senders`      | Databases whose relays connect to it                                                   |
|  [06]   | `needs_relay`  | Whether it has anything to send, to repeat or to expire                                |
|  [07]   | `awaited`      | Databases that leave (`is_leaving`) and still have something others need               |
|  [08]   | `drained`      | Databases whose queues have all gone elsewhere, so that nothing is lost with them      |

| [INDEX] | [TRANSFER] | [MEANING]                                           | [NEXT]                                               |
| :-----: | :--------- | :-------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | `New`      | No database has it                                  | `define` it at its home                              |
|  [02]   | `Settled`  | It is at home                                       | `define` its senders with `Installation::receiver`   |
|  [03]   | `Move`     | It is elsewhere, or on its way to another database  | `Move` from `from` to `to`, `redirect` for `senders` |
|  [04]   | `Withheld` | Databases in `unread` could store it                | Ask again once they answer                           |
|  [05]   | `Divided`  | More than one database uses it                      | Handle or discard what one of them holds             |
|  [06]   | `Lost`     | `senders` have messages for a database nobody reads | Restore that database, or `forget` at each           |
|  [07]   | `Orphaned` | Open move lacks its other database                  | Restore that database, or `forget` at the one named  |

- `Schema::preview_move` returns holdings, live leases and what a shorter retention or smaller stream deletes. Ask the `holder` of a `Transfer::Move`
- `obstacle` says why a queue cannot move home. It is empty for an open move to another database, which has to end first
- `Step::Freeze` closes the queue first. Running handlers renew, settle and record steps
- `run` waits for them and for standbys as long as its argument allows. Call it again after `MoveError::Blocked`
- Logins need `pg_read_all_stats` to see how far a standby is. `run` takes that role itself with the admin option on it
- Without the role and the option, `run` fails when the server has a standby
- `Schema::follows_standbys` answers beforehand whether `run` can do that at a database
- Expired leases end with the freeze, and their workers can no longer settle a job
- `redirect` returns `WrongQueueKind` for a sender of another database and for one that never met its receiver. `define` turns the latter
- After `Step::Release` only the target has the contents
- Messages wait in their outbox when the queue leaves the target before `redirect` or `open` delivers them, and their relay follows it
- Close all connections you passed after you cancel `run`, `redirect` or `open`, as they can hold an open transaction or the turn at a destination
- `give_up` returns the queue to its source with everything that waited. Messages sent at the target meanwhile go to `former`
- Once the contents arrived, only `run` can finish the move
- `Queue::forget` ends a move whose other database is lost for good. Targets with the contents open, and sources go on as before
- `Obstacle::Rewound` names a source that a failover set back to before the copy, so that it works beside the database that took the queue over
- `forget` at the target opens that copy. Decide then which of both keeps the queue
- `Step::Release` deletes the contents at the source and holds the queue there meanwhile, longer for a stream with many records
- More than one process can drive a move. Each step acts only on the state its caller read, the source first, so a late one changes nothing
- Targets without schedules, as after `fork`, refuse a queue that has some

### [04.5]-[RESTORES]

Restored receivers get again what they lost, and restored senders repeat nothing their receivers have receipts for. Compare the databases before you put a restored one in service. Stop writers and relays, read `Schema::relay_progress` of each database, and pass all of them to `restoration::conflicts` with the present home of each queue. Use any key that names your databases.

```rust
use std::collections::BTreeMap;

use zirbana_jobs::postgres::restoration::{RelayProgress, Replacement, conflicts};

fn can_restore(shop: RelayProgress, archive: RelayProgress, mail: RelayProgress) -> bool {
    let restored = BTreeMap::from([("shop", Replacement { before: Some(shop), after: Some(archive) })]);
    conflicts(&restored, &BTreeMap::from([("mail", mail)]), &BTreeMap::from([("receipts", "mail")])).is_empty()
}
```

Leave `before` empty for a database that is lost. An archive that equals its database can still conflict with one that was read later and accepted more since.

`conflicts` goes by what senders and receivers remember of each other. It names nothing for a lost database whose archive is older than the arrival of a queue that nobody has sent to since, nor for a queue that came back from a home it had before the archive too. Restore a database from an archive that is younger than the last move of its queues.

| [INDEX] | [CONFLICT]                       | [MEANING]                                                              |
| :-----: | :------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `Elsewhere`                      | Archive holds a queue that moved to another database since             |
|  [02]   | `Missing`                        | Archive is older than the last arrival of a queue in this database     |
|  [03]   | `Lost`                           | Senders deleted messages that the archive lacks                        |
|  [04]   | `Unrecognized`                   | Archive would send messages again whose receipts are gone              |
|  [05]   | `Unsent`                         | Receivers accepted the listed numbers, and the archive never sent them |
|  [06]   | `UnreadReceiver`, `UnreadSender` | No progress was passed for a database that exchanged messages with it  |

`Unsent` tells that app rows are lost while their jobs exist at the receiver. Nothing repeats. To compare a new primary after a failover, pass the progress of the former one as `before` and that of the new one as `after`. Read the new one last, as it goes on sending. Then `Unsent` lists what the former primary sent and the new one does not know. Relays draw numbers above all a receiver has seen and renumber what was sent before that exchange, so no message takes the number of a lost one.

For the messages that never left the former primary, run `Schema::sent_since_statement` there with the transactions the new one lacks. Pass the IDs to `Schema::known_messages` of each database that serves. Those that nobody knows were never received, and their jobs do not run. `Schema::relay_progress_statement` gives the progress of a server that only `psql` reaches, and `null` for a database without the schema.

Positions cannot recover app writes or undo supplier calls.

### [04.6]-[ERRORS]

`JobsError::code` returns these codes, `Unavailable` when the same call can succeed later, or `Refused`.

| [INDEX] | [SQLSTATE] | [CODE]             | [CAUSE]                                                    |
| :-----: | :--------- | :----------------- | :--------------------------------------------------------- |
|  [01]   | `JB001`    | `LeaseExpired`     | Another worker has the job, or it ended                    |
|  [02]   | `JB002`    | `UnknownQueue`     | Database has no such queue or stream                       |
|  [03]   | `JB003`    | `InvalidArgument`  | Key, delay or signal does not fit, or a step is unfinished |
|  [04]   | `JB004`    | `NonDeterministic` | Run completed before it read all its records               |
|  [05]   | `JB005`    | `WrongQueueKind`   | Kind or location of the queue does not fit                 |
|  [06]   | `JB006`    | `QueueRetired`     | Queue takes no new jobs                                    |

## [05]-[OTHER_LANGUAGES]

TypeScript, Python and C# have [SDKs](../../../docs/design/jobs-and-streams.md#09-languages). SQL sends accept key, delay, headers, key retention and deadline as optional arguments.

```sql
SELECT jobs.send('receipts', '{"order":"A-1"}', 'A-1', '10 minutes', '{"tenant":"north"}', '30 days', deadline => '1 day');
SELECT jobs.signal('receipts', 'approved ch_1', 'true');
```

Read a stream live in SQL as `follow` does. Listen on its channel first, read until the list is empty, then wait for a notification.

```sql
SELECT jobs.channel('events');
SELECT jobs.stream_cursor('events', 'start');
SELECT jobs.records('events', $1, 100);
```

`stream_cursor` takes `start`, `end` or a position, and `end` unless stated. `records` takes the last cursor. It answers `{"records":[…]}`, whose entries each have a `cursor`, or `{"gap":{"lost":…,"resume":…}}`.

To handle jobs, start this program as a child process and exchange one JSON value per line with it. It works on the schema `jobs`.

```toml
[dependencies]
tokio = { version = "1", features = ["io-std", "macros", "rt"] }
zirbana-jobs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

```rust
use std::future::pending;

use zirbana_jobs::bindings::{ServeError, Source, serve};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), ServeError> {
    serve(tokio::io::stdin(), tokio::io::stdout(), pending(), Source::open).await
}
```

| [INDEX] | [LINE]                                                               | [FROM] | [EFFECT]                                            |
| :-----: | :------------------------------------------------------------------- | :----- | :-------------------------------------------------- |
|  [01]   | `{"protocol":…,"source":{"url":…,"name":…},"slots":8,"worker":{…}}`  | Client | Opens the worker with `WorkerConfig` under `worker` |
|  [02]   | `{"work":{"id":…,"delivery":…,"attempt":…,"headers":…,"payload":…}}` | Worker | Starts a handler                                    |
|  [03]   | `{"cancel":{"delivery":…,"reason":"timeout"}}`                       | Worker | Asks that handler to end                            |
|  [04]   | `{"revoke":{"delivery":…,"reason":"lost"}}`                          | Worker | Ends the delivery, as its lease is gone             |
|  [05]   | `{"complete":{"delivery":…,"outcome":"completed"}}`                  | Client | Ends the delivery                                   |
|  [06]   | `{"call":{"delivery":…,"request":1,"action":…}}`                     | Client | Asks for an action on an operation of the handler   |
|  [07]   | `{"answer":{"delivery":…,"request":1,"value":…}}`                    | Worker | Answers a call                                      |
|  [08]   | `{"refused":{"delivery":…,"request":1,"reason":…}}`                  | Worker | Refuses a call                                      |
|  [09]   | `{"end":{"delivery":…,"request":1}}`                                 | Client | Says that the operation returned to the handler     |
|  [10]   | `{"end":{"delivery":…,"request":1,"failure":{"reason":…}}}`          | Client | Says that the operation failed                      |
|  [11]   | `"shutdown"`                                                         | Client | Takes no new jobs and starts the grace period       |
|  [12]   | `"shutdown"`                                                         | Worker | Ends the exchange                                   |

Open the worker that `source` names in the last argument. Pass one of a `MemoryQueue` to try a client without a database.

`protocol` is a fingerprint of these messages. Print `bindings::protocol()` when you build the client, and store the value in it. Clients with another value are refused before the worker connects.

- `url` is a direct connection. State a transaction pooler as `pool_url` beside it
- For a stream, add `"group":{"name":…,"from":"start"}` to `source`. `from` is also `"end"` or a position as text, such as `"1200"`
- Put the JSON Schema of the messages under `message` of `worker`
- State the program under `"origin":{"process":…,"release":…}` of `worker` and its copy under `"replica"`, for the statistics
- Durations are whole microseconds, such as `"600000000us"`
- `work` also has the time of the send as `enqueued`, `deadline` for a job that has one and `position` for a record of a stream
- `outcome` is `"completed"`, `{"retry":{"delay":"600000000us"}}`, `{"failed":{"reason":…}}` or `"diverged"`. Delay and reasons are optional
- `cancel` comes when an attempt reaches its `timeout`, or its job the deadline, as `expired`
- What the handler records and completes in the grace period after `cancel` still counts
- `revoke` takes the delivery back once, for `timeout`, `expired` or `shutdown` after the grace period, `suspended` after a sleep or wait, else `lost`
- After `revoke`, end the handler and every call that waits for an answer, and send nothing more for this delivery
- Drains send no `cancel`, as running handlers have the grace period to finish
- Unreadable lines make their job a dead letter. If they name no delivery, they end the worker
- Closing the input or output counts each open delivery as a failed attempt. Send line 11 first, and close after line 12

### [05.1]-[OPERATIONS]

Every step, sleep, wait and completion of a handler is one operation with a `request` number of its own. Open it, act on it under that number and end it once.

| [INDEX] | [ACTION]                                                 | [VALUE_OF_THE_ANSWER]                                                   |
| :-----: | :------------------------------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | `{"open":{"operation":{"step":{"name":…}}}}`             | `{"recorded":…}` with the result, or `{"opened":{…}}` to run the effect |
|  [02]   | `{"open":{"operation":{"effect":{"name":…}}}}`           | As above, for a call to a supplier                                      |
|  [03]   | `{"open":{"operation":{"sleep":{"duration":…}}}}`        | `{"recorded":true}` once it is over. Until then the job is suspended    |
|  [04]   | `{"open":{"operation":{"wait":{"name":…,"timeout":…}}}}` | `{"recorded":{"signal":…}}` or `{"recorded":"timeout"}`                 |
|  [05]   | `{"open":{"operation":"completion"}}`                    | `{"opened":{…}}`, after which your transaction can end the job          |
|  [06]   | `{"record":{"result":…,"receipt":…}}`                    | `{"recorded":…}`, or `{"opened":{…}}` for an effect without a result    |
|  [07]   | `"prepare"`                                              | `{"opened":{…}}` once this step can commit or this effect be dispatched |
|  [08]   | `"read"`                                                 | `{"recorded":…}` for a committed transaction, else `{"opened":{…}}`     |

- `opened` has the `key` of the operation, `unknown` and any `receipt`. `unknown` is true when an earlier attempt opened it without a result
- For an effect that is `unknown`, look up the outcome by `key` and `receipt`. A reply that confirms absence allows dispatch with the same key
- Call `prepare` right before each dispatch. The worker refuses it while it drains and after the attempt timed out
- `record` what the supplier answered, also an uncertain reply without a receipt. Without a result, `opened` returns the latest receipt to report
- Number and open operations in the order the handler asks for them
- Workers count steps of one name in that order and hold calls that wait for others
- Inside the effect of a step, add its number as `within` to each `open`
- End an operation after you decoded its value, also a replayed one, or with the `failure` that stopped it. Lines 09 and 10 get no answer
- Add `code` with the SQLSTATE of a failed statement to `failure`. The worker tells a changed workflow by it and ends the attempt as `diverged`
- Failed operations block new siblings, their parent's result, suspension and success for the attempt. Siblings already running can finish
- Send `complete` with the outcome of the handler once all its operations have ended. The worker requests a retry when one of them failed

Transactions belong to your own connection to the queue's database.

1. Open the step or the completion. Begin the transaction and run `jobs.open_operation(id, delivery)`
2. Write the app's rows. For a step, call `prepare`, then `jobs.finish_step(id, delivery, key, result)`
3. For a completion, call `jobs.complete(id, delivery)` last and roll back if it returns `false`, as an earlier commit already ended the job
4. Commit. After a step, or a lost reply to the commit, call `read`. If that fails too, the commit is unknown

## [06]-[FEATURES]

Build the crate with a nightly toolchain. Without its default feature `postgres`, it has calendars and durations alone.

- `postgres`: durable queues, transactions, streams and relays, on top of `runtime`
- `postgres` also has the [worker protocol](#05-other_languages) and the traits for [`zirbana-resources`](../../definition/resources/README.md)
- `runtime`: `MemoryQueue`, its worker and its handlers, for a program without `sqlx`
- `opentelemetry`: `postgres` and metrics from the statistics of a schema
- `time-zones`: time zone database inside the program, for an image without one

Schedules, durations, jobs and the answers of operators implement `JsonSchema` of `schemars`.
