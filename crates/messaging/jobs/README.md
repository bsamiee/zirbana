# [JOBS]

`zirbana-jobs` keeps queues, durable workflows, schedules and streams in tables of your PostgreSQL 19 database. Jobs commit in one transaction with your own rows, and workers inside your program run them.

```toml
[dependencies]
sqlx = { version = "0.9", features = ["postgres", "runtime-tokio"] }
zirbana-jobs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["postgres"] }
```

This function installs the tables, sends a job together with an order and handles it. The database has a table `orders` with the columns `id` and `receipt_sent`.

```rust
use std::num::NonZero;

use sqlx::PgPool;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, Schema};
use zirbana_jobs::{JobsError, NewJob, Outcome, PositiveDuration, Postgres, WorkerConfig};

async fn send_receipts(pool: PgPool, shutdown: impl Future<Output = ()>) -> Result<(), JobsError> {
    let schema = Schema::default();
    schema.install(&mut *pool.acquire().await?).await?;
    let location = QueueLocation::Local { retention: PositiveDuration::week(), stream: None };
    schema.define(&pool, &QueueDefinition { name: "receipts".to_owned(), address: None, senders: Vec::new(), location }).await?;

    let mut transaction = pool.begin().await?;
    sqlx::query("INSERT INTO orders (id) VALUES (42)").execute(&mut *transaction).await?;
    schema.send(&mut *transaction, "receipts", &NewJob::new(&42_i32)?).await?;
    transaction.commit().await?;

    let worker = Postgres::new(pool, schema).queue("receipts".to_owned(), WorkerConfig::default());
    worker
        .run(NonZero::<u16>::MIN, shutdown, async |delivery| -> Outcome {
            let order = match delivery.envelope().decode::<i32>() {
                Ok(order) => order,
                Err(error) => return Outcome::Failed { reason: Some(format!("no order at `{}`", error.path())) },
            };
            let sent = delivery.complete_in_transaction(async |connection| {
                sqlx::query("UPDATE orders SET receipt_sent = true WHERE id = $1").bind(order).execute(connection).await.map(drop)
            });
            sent.await.into()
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
|  [02]   | Rows, with more steps after  | `Delivery::step_in_transaction`     | Recorded result is read back            |
|  [03]   | Job for another queue        | `Schema::send` inside 01 or 02      | Sent once                               |
|  [04]   | Call to a service            | `Delivery::idempotency_key`         | Service gets the same key               |
|  [05]   | Call with a receipt          | `Delivery::step_external`           | Reads result or looks up prior effect   |

After a lost commit reply in 01 or 02, the worker looks up the commit. `JobsError::CommitUnknown` means the database could no longer confirm the outcome. Call `complete_in_transaction` after the last step. Each delivery permits one completion request, and once it commits, the outcome the handler returns changes nothing. If the transaction fails and the handler returns success, the worker requests a retry. Incompatible history produces `Diverged`.

- Handlers return an `Outcome`, or a `Result<(), E>` with an error that asks for a retry. Panics are retried
- Await `Delivery::cancelled` to get up to `grace_period` for cleanup after timeout or lease loss. Other handlers can be dropped immediately
- Handlers of one `run` share its task. Use `spawn_blocking` for long computation, and `tokio::join!` for workers of other queues

`MemoryQueue` runs the same handlers in a test without a database, except those that join a transaction. Use `queue.pause(true)` to stop new leases, `queue.pause(false)` to resume, `queue.status(id)` to read a job and `queue.cancel(id)` to end it.

Use the same `DeadLetterFilter` as PostgreSQL to find an order by key. Pass `letter.id` and `letter.finished` from `queue.dead_letters(filter)` to `queue.replay`, `queue.discard_dead` or `queue.release_dead`. Both stores use the [same retention rules](#041-operator).

### [01.1]-[SENDING]

`Schema::send` and `send_batch` take a pool, a connection or an open transaction. A local queue returns the job ID. A forwarded send returns the outbox ID before the receiver checks the key. The receiver can keep an earlier job with another ID. After a lost commit reply, look up the app row that committed with the send. A missing job in `Schema::status` can also mean its history expired.

`send_batch` names a queue for each job and sends them all in one statement. Its jobs have one message type. For queues with different messages, drop the type of each job with `NewJob::untyped`.

While a job with the key of `NewJob::with_key` waits or runs, a local send returns its ID and adds nothing. `with_key_retention` extends the claim from completion, failure or cancellation, even after the job record expires. Streams use keys for ordering and refuse delay and key retention.

Workers send the jobs of [schedules](../../../docs/design/jobs-and-streams.md#06-schedules) in `WorkerConfig::schedules`. State a `Schedule` with a `Cron`, parsed from text such as `0 4 * * * [Europe/Vienna]`.

### [01.2]-[MESSAGE_SCHEMAS]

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

With the feature `resources`, a [`Channel`](../../definition/resources/README.md#02-messages) from the reader of an app brings the schema and the type of its messages along.

```toml
[dependencies]
serde = "1"
zirbana-jobs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["resources"] }
zirbana-resources = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

```rust
use core::num::NonZero;

use serde::{Serialize, de::DeserializeOwned};
use sqlx::PgPool;
use zirbana_jobs::resources::{Decoder, Receiver, Sender};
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
    worker.run(slots, shutdown, async |delivery| Ok::<_, JobsError>(print(queue.decode(delivery)?).await)).await
}
```

- `NewJob<M>` keeps the type it was made from, and a channel takes that of its messages alone. Queues without a declared message take any
- `send` returns `JobsError::Mismatch` with path and reason before the database sees a payload that the schema refuses
- `decode` reads the payload of a delivery as the message of the channel
- `worker` and `subscribe` set `WorkerConfig::message`

### [01.3]-[RUNNING_AND_STOPPING]

`Worker::run` goes on while its database is unreachable or restarts. It returns errors that would come again, such as an unknown queue or a refused login.

- Keep `worker.draining()` before calling `run` to follow shutdown on either store
- Its watch receiver shows handler and settlement IDs, pending lease requests and both deadlines
- Use `worker.id()` to find the worker in PostgreSQL statistics
- When `stop` resolves, the worker stops taking jobs and `Delivery::cancelled` returns `Shutdown`. Running handlers get `grace_period` to finish
- Timeouts cannot extend draining. They count toward the retry limit even when shutdown cuts the grace period short
- Workers allow one more lease to record outcomes and release unfinished jobs. A confirmed release restores the attempt
- `JobsError::IncompleteShutdown` lists unsettled leases and the delivery IDs of claims the store never confirmed. Those jobs can run again
- Stop workers before you close their pool, which ends them with an error

To drive a worker yourself, call `poll(slots)` with the number of free handler slots. It returns the next `Delivery`, which has every operation a handler has and can move into a task of its own. End it with `Delivery::complete`.

```rust
use zirbana_jobs::{JobsError, Outcome, Worker};

async fn drain(worker: &Worker) -> Result<(), JobsError> {
    while let Some(delivery) = worker.poll(1).await? {
        let printed = delivery.step("print", async || Ok::<_, JobsError>(println!("{}", delivery.envelope().payload))).await;
        delivery.complete(printed.map_err(JobsError::from).into()).await?;
    }
    Ok(())
}
```

- `poll` starts the attempt timeout when it returns a delivery. Cancelling a pending poll leaves unread deliveries for the next one
- Await `Delivery::cancelled` beside your work, as timeouts, shutdown and a lost lease arrive there
- Deliveries you drop without completing keep their lease until the worker stops. The completion counts from the call, also when you drop its future
- Call `shutdown` to start draining and poll until it returns `None`. Zero slots still receive errors and the end
- `close` gives back unfinished deliveries and waits for the driver to stop

`run` gives back its deliveries in the same way when their time is over.

Each `Postgres` opens up to 4 connections beside your pool. Transactions of handlers use the pool, so give it one connection for each slot. Workers ask for jobs every second (`poll_interval`). `with_notifications` wakes them through one more connection, which must not pass a transaction pooler. `Postgres::open(direct, pooled)` opens a pool of its own and does both.

When a row is busy, workers retry the update after 5 ms and double the wait up to the smaller of `poll_interval` and a quarter of the lease.

## [02]-[WORKFLOWS]

After each retry, sleep and wait, the handler starts from its first line and reads recorded results back. `Schema::signal` answers a wait.

```toml
[dependencies]
uuid = "1"
```

```rust
use std::io;

use uuid::Uuid;
use zirbana_jobs::{Delivery, EffectOutcome, Outcome, PositiveDuration, SignalResult};

async fn charge_order(
    delivery: &Delivery,
    lookup: impl for<'receipt> AsyncFnOnce(Uuid, Option<&'receipt str>) -> io::Result<EffectOutcome<String>>,
    charge: impl AsyncFnOnce(Uuid) -> io::Result<EffectOutcome<String>>,
) -> Outcome {
    let receipt = match delivery.step_external("charge", lookup, charge).await {
        Ok(receipt) => receipt,
        Err(error) => return Err::<(), _>(error).into(),
    };
    match delivery.wait(&format!("approved {receipt}"), PositiveDuration::week()).await {
        Ok(None | Some(SignalResult::Signal(_))) => Outcome::Completed,
        Ok(Some(SignalResult::Timeout)) => Outcome::Failed { reason: Some("Nobody approved the charge".to_owned()) },
        Err(error) => Err::<(), _>(error).into(),
    }
}
```

Pass the supplied key to the payment service. `step_external` reserves it before dispatch and calls `lookup` after an interrupted call. Return `Applied` with the result and receipt when the service confirms the charge. Return `Absent` only when the supplier confirms it can safely take another request with that key. `Unknown` records any available receipt and leaves the charge for a later lookup.

When a supplier callback fails, `StepError::Supplier` carries the key, the last receipt and the original error. `JobsError::ExternalUnknown` carries the same identifiers when the supplier cannot confirm the result or the worker cannot record it.

External steps can run inside other steps. Their lookup and dispatch callbacks cannot start workflow steps. An earlier effect can still succeed after cancellation. The worker skips dispatch when lookup finds the result. While it drains or after the attempt timed out, it returns `JobsError::Undispatched` in place of the dispatch, so the supplier never saw the request.

- `None` from `wait` and `false` from `sleep` mean that the job is suspended. Return any outcome, as the worker ignores it
- Dropping an active step or failing to decode its recorded result leaves it unfinished for the attempt, even when the transaction committed
- Failed reads and writes leave the step unfinished. Return a retry so the next attempt can read any durable result
- New siblings and the parent result fail with `UnfinishedStep`. A request to complete successfully retries the job

Steps can run side by side through `tokio::join!`, and one step can call another inside its effect. Each record belongs to one job, parent, operation kind, name and occurrence. Siblings with distinct names can change order.

- Calls of one name count in order within their enclosing step or at job level. Keep their order across attempts
- Inner steps can share names with other steps. Reading a recorded parent skips its effect and the steps inside it
- Sleeps and waits begin once the steps called before them are recorded. Inside an effect they fail with `PauseInStep`

Before you rename or remove a step, or reorder steps of one name, let started jobs finish with the old code. A job that completes with unread steps at job level becomes a dead letter with the cause `Diverged`. Finishing an unfinished parent requires reading its recorded children.

For such [changes](../../../docs/design/jobs-and-streams.md#05-workflows), set `WorkerConfig::version` on each worker. Each queue or stream group sends new work to its newest live version. Runs with recorded steps stay with their version until its last lease expires. An explicit `route_to_version` leaves current leases intact and reserves the next lease for the selected version. This query counts the unfinished runs for each version.

```sql
SELECT run_version, count(*) FROM jobs.job WHERE queue = 'receipts' AND finished_at IS NULL GROUP BY run_version;
```

## [03]-[STREAMS]

Queues defined with `StreamStorage` are streams. `Postgres::stream` opens a worker for a consumer group, and its `from` position counts when the group is new. `StreamStorage::max_bytes` can remove full partitions before their `retention` ends. The group can advance one partition's worth of positions from its oldest unfinished delivery. Gaps count toward this limit. Groups that lag behind [lose records](../../../docs/design/jobs-and-streams.md#07-streams) without an error, and `Schema::statistics` counts skipped positions in `dropped`.

## [04]-[POSTGRESQL]

`Schema::install` creates the schema `jobs`, or one named by `Schema::new`, and returns an error if it is from another release. Before starting new workers, call `schema.reconcile(connection, None)` as the schema owner or pass `Some(owner)` to switch roles for the transaction. Jobs running during the change can repeat. Reconciliation refuses foreign objects and changes that would replace a table or column.

- `Schema::declare` makes the queues you list the ones of a database, in the transaction you pass. It also installs or updates the schema
- Queues that left the list retire. `StoredQueue::is_drained` tells when nothing of one is left
- `StoredQueue::needs_worker` tells which queues need a login with `Schema::WORKER`
- `Schema::define` creates a queue, or changes its retention and senders. It refuses another kind or database while the queue holds records
- Set `QueueDefinition::address` to the operator's logical address. Standalone queues can omit it
- `lock_queue_at` resolves the address to the stored queue and holds its definition until the transaction ends
- `Schema::retire` refuses new sends while workers finish the rest. `define` opens the queue again
- Before you remove workers, a relay or the schema, ask `queues` what is left

Logins of workers and relays need `Schema::WORKER`. Logins that only send need `Schema::PRODUCER` and a place in `senders` of the queue. `grant_schema` in [`zirbana-postgres`](../../databases/postgres/README.md) grants both.

### [04.1]-[OPERATOR]

Call these on `Schema`, or run the SQL with a worker login. `conflicts`, `resolve_conflict` and `forget_destination` run in the sending database. The other calls run in the receiving database.

| [INDEX] | [RUST]                          | [SQL]                                            | [EFFECT]                                        |
| :-----: | :------------------------------ | :----------------------------------------------- | :---------------------------------------------- |
|  [01]   | `statistics`, `statistics_for`  | `jobs.statistics()`, `jobs.statistics(queue)`    | Shows counts, lag and draining workers          |
|  [02]   | `status`, `dead_letters`        | `jobs.status(queue, id)`, …                      | Shows state, cause and last error               |
|  [03]   | `pause`                         | `jobs.pause(queue, paused)`                      | Stops new leases on `true`, resumes on `false`  |
|  [04]   | `cancel`                        | `jobs.cancel(queue, id)`                         | Ends an unfinished job                          |
|  [05]   | `replay`                        | `jobs.replay(queue, id, finished_at)`            | Restarts a dead letter with its recorded steps  |
|  [06]   | `release_dead`                  | `jobs.release_dead(queue, id, finished_at)`      | Allows one occurrence to expire                 |
|  [07]   | `discard_dead`                  | `jobs.discard_dead(queue, id, finished_at)`      | Deletes a dead letter and its steps             |
|  [08]   | `route_to_version`              | `jobs.route_to_version(queue, 'v1', group_name)` | Assigns started runs in one group or queue      |
|  [09]   | `seek`                          | `jobs.move_group(stream, group, 1200)`           | Moves a group to a position                     |
|  [10]   | `delete_group`                  | `jobs.move_group(stream, group, NULL)`           | Deletes a group and its released dead letters   |
|  [11]   | `conflicts`, `resolve_conflict` | `jobs.resolve_conflict(queue, id, …)`            | Lists, sends again or discards refused messages |
|  [12]   | `forget_destination`            | `jobs.forget_destination(queue)`                 | Lets `define` replace a lost destination        |

- `DeadLetterFilter::key` finds dead letters by job key or stream ordering key. `after` takes the last entry's `finished` and `id`
- For `conflicts`, continue with the last message's `conflicted_at` and `id` from the same sending database
- For `route_to_version`, pass the group name for a stream or `None` for a queue. `MemoryQueue::route_to_version` takes the version alone
- Dead letters expire after the queue's retention from their original finish time, once released and all supplier outcomes are known
- `pending_effects` lists each unresolved step's name, key, parent and any receipt. Replay the same steps to look up those effects
- Unread pending effects block replacement by steps of the same name. Enqueue keys follow their own retention period
- Find cancelled jobs with unresolved calls using `DeadLetterCause::Cancelled`. Look up each key and receipt at the supplier
- Cancelled jobs cannot replay. Only explicit discard removes unresolved effect records, including for streams
- `release_dead_letters` hands your callback one page of retained failures at a time, without payloads, and then releases those whose IDs it returned
- Use `id` and `finished` from an event to replay or discard it
- `seek` removes every unfinished delivery in the group and all delivery history from the target onward. Reading again starts with no steps
- `seek` and `delete_group` answer `Busy` while an unfinished delivery is leased or locked. Pause the stream and let the handlers finish
- Moves that would delete an unreleased dead letter or one with a pending effect return `HeldDeadLetters`
- Unfinished deliveries with pending effects also block group moves with `Busy`

Relays set a message aside when its destination refuses it, or received its ID with other content. The ones behind it go on, and it stays until `resolve_conflict` sends it again (`'requeue'`) or drops it (`'discard'`). [Messages set aside](../../../docs/design/jobs-and-streams.md#021-messages_set_aside) shows how to find them.

After acknowledgment, the sender keeps each message for the destination's retention period at acceptance. Open sends can delay cleanup and the report of pruning to the receiver. The receiver drops receipts through the reported position. It refuses any replay at or below that position without a matching receipt. When the receiver's position goes backwards, the relay reopens retained acknowledgments beyond it. It cannot reconstruct pruned messages.

Pause writers and relays before comparing `Schema::relay_progress` across [restore candidates and their peers](../../../docs/design/backup-and-movement.md#05-recovery). Use the candidate for each restored database and the serving copy for each unchanged peer.

- `candidate.behind(&serving)` detects earlier receipt, acknowledgment or pruning progress and missing retained receipts
- `sender.crosses(queue, sent, receiver)` compares each outgoing route with the receiver, including gaps beyond pruning
- `sender.covers(origin, queue, destination, position)` checks whether the sender still identifies a route reaching the receiver's position

Positions alone cannot identify different content, recover app writes or undo supplier calls.

### [04.2]-[COPIES]

Copies of a database still hold the unfinished jobs, unsent messages and identity of their original. Call `Schema::fork` on one before anything else connects, in a transaction you open. Databases restored in place of their original need all of it, so never call it there.

| [INDEX] | [HISTORY]          | [LEAVES_OUT]                                                    | [STAYS]                                                       |
| :-----: | :----------------- | :-------------------------------------------------------------- | :------------------------------------------------------------ |
|  [01]   | `History::Keep`    | Unfinished jobs, dead letters, signals, outbox and its receipts | Definitions, stream records, completed and cancelled jobs     |
|  [02]   | `History::Discard` | What senders and handlers wrote, planner statistics included    | Definitions of queues, streams, consumer groups and schedules |

- `fork` returns per queue and stream how many jobs, dead letters, unaccepted messages and unread records it left out
- Cancelled jobs with a pending effect count as dead letters. Steps and keys go with their job
- Receivers tell the copy from the original, as it gets an identity of its own
- Where a copy replaces a receiver alone, its senders deliver what still waits and nothing the former receiver acknowledged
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
use zirbana_jobs::postgres::schema::Schema;

async fn relay(shop: PgConnectOptions, mail: PgConnectOptions, shutdown: impl Future<Output = ()>) -> BTreeMap<String, JobsError> {
    let relay = OutboxRelay::new(shop, Schema::default()).with_destination("mail".to_owned(), mail, Schema::default()).spawn();
    shutdown.await;
    relay.close().await
}
```

`RunningRelay::close` stops delivery, waits for the relay task and returns the remaining failures by database. Dropping the handle requests cancellation without waiting. Relays read routes from the sending database. Supply a login for each destination with `with_destination`. Use the `database` from `QueueLocation::Remote`, or its `app` when it names none.

After a route change, the relay skips queues whose destination or kind no longer matches and ignores replies for the former route. Changing the destination or kind resets pruning progress. Use `forget_destination` only for a lost destination. It discards acknowledged messages and keeps pending messages and conflicts for a replacement of the same kind. The former receiver may already have acted on a pending message.

Each login needs a direct connection. Relays can stop during delivery and retry the same message ID on restart.

- Without a login, or a queue in the receiving database, messages wait in the outbox and `RunningRelay::failures` names them
- `RunningRelay::failures` holds the current failure of each database. After a refused login, waits grow to an hour, and a new relay retries at once
- One relay at a time holds the source lock. Standbys retry the lock each second

### [04.4]-[ERRORS]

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

TypeScript, Python and C# have [SDKs](../../../docs/design/jobs-and-streams.md#09-languages). SQL sends accept key, delay, headers and key retention as optional arguments.

```sql
SELECT jobs.send('receipts', '{"order":"A-1"}', 'A-1', '10 minutes', '{"tenant":"north"}', '30 days');
SELECT jobs.signal('receipts', 'approved ch_1', 'true');
```

To handle jobs, start this program as a child process and exchange one JSON value per line with it. It works on the schema `jobs`.

```toml
[dependencies]
tokio = { version = "1", features = ["io-std", "macros", "rt"] }
zirbana-jobs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["bindings"] }
```

```rust
use std::future::pending;

use zirbana_jobs::bindings::{ServeError, serve};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), ServeError> {
    serve(tokio::io::stdin(), tokio::io::stdout(), pending()).await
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

`protocol` is a fingerprint of these messages. Print `bindings::protocol()` when you build the client, and store the value in it. Clients with another value are refused before the worker connects.

- `url` is a direct connection. State a transaction pooler as `pool_url` beside it
- For a stream, add `"group":{"name":…,"from":"start"}` to `source`. `from` is also `"end"` or `{"at":1200}`
- Put the JSON Schema of the messages under `message` of `worker`
- `outcome` is `"completed"`, `{"retry":{"delay":"10m"}}`, `{"failed":{"reason":…}}` or `"diverged"`. Delay and reasons are optional
- `cancel` comes when an attempt reaches its timeout. What the handler records and completes within the grace period still counts
- `revoke` takes the delivery back once, for `timeout` or `shutdown` after the grace period, `suspended` after a sleep or wait, else `lost`
- After `revoke`, end the handler and every call that waits for an answer, and send nothing more for this delivery
- Drains send no `cancel`, as running handlers have the grace period to finish
- Unreadable lines make their job a dead letter. If they name no delivery, they end the worker
- Closing the input or output counts each open delivery as a failed attempt. Send line 11 first, and close after line 12

### [05.1]-[OPERATIONS]

Every step, sleep, wait and completion of a handler is one operation with a `request` number of its own. Open it, act on it under that number and end it once.

| [INDEX] | [ACTION]                                                    | [VALUE_OF_THE_ANSWER]                                                   |
| :-----: | :---------------------------------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | `{"open":{"operation":{"step":{"name":…}}}}`                | `{"recorded":…}` with the result, or `{"opened":{…}}` to run the effect |
|  [02]   | `{"open":{"operation":{"effect":{"name":…}}}}`              | As above, for a call to a supplier                                      |
|  [03]   | `{"open":{"operation":{"sleep":{"duration":"PT1H"}}}}`      | `{"recorded":true}` once it is over. Until then the job is suspended    |
|  [04]   | `{"open":{"operation":{"wait":{"name":…,"timeout":"2d"}}}}` | `{"recorded":{"signal":…}}` or `{"recorded":"timeout"}`                 |
|  [05]   | `{"open":{"operation":"completion"}}`                       | `{"opened":{…}}`, after which your transaction can end the job          |
|  [06]   | `{"record":{"result":…,"receipt":…}}`                       | `{"recorded":…}`, or `{"opened":{…}}` for an effect without a result    |
|  [07]   | `"prepare"`                                                 | `{"opened":{…}}` once this step can commit or this effect be dispatched |
|  [08]   | `"read"`                                                    | `{"recorded":…}` for a committed transaction, else `{"opened":{…}}`     |

- `opened` has the `key` of the operation, `unknown` and any `receipt`. `unknown` is true when an earlier attempt opened it without a result
- For an effect that is `unknown`, look up the outcome by `key` and `receipt`. A reply that confirms absence allows dispatch with the same key
- Call `prepare` right before each dispatch. The worker refuses it while it drains and after the attempt timed out
- `record` what the supplier answered, also an uncertain reply without a receipt. Without a result, `opened` returns the latest receipt to report
- Number and open operations in the order the handler asks for them. The worker counts steps of one name in that order and holds calls that wait for others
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

Build the crate with a nightly toolchain. The default `runtime` feature includes `MemoryQueue` and its worker. Disable default features to use calendars and durations alone.

- `postgres`: durable queues, transactions, streams and relays
- `bindings`: `postgres` and the worker protocol
- `opentelemetry`: `postgres` and metrics from the statistics of a schema
- `resources`: `Sender`, `Receiver`, `Subscriber` and `Decoder` for [`zirbana-resources`](../../definition/resources/README.md)
- `schema` supplies JSON Schema for schedules, durations and the enabled job and operator responses
- `time-zones`: time zone database inside the program, for an image without one
