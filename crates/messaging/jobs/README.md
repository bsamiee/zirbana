# [JOBS]

`zirbana-jobs` keeps queues, durable workflows, schedules and streams in tables of your PostgreSQL 19 database. Jobs commit in one transaction with your own rows, and workers inside your program run them.

```toml
[dependencies]
sqlx = { version = "0.9", features = ["postgres", "runtime-tokio"] }
zirbana-jobs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["postgres"] }
```

This function installs the tables, sends a job together with an order and handles it. The database has a table `orders` with the columns `id` and `receipt_sent`.

```rust
use std::num::NonZeroU16;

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
        .run(NonZeroU16::MIN, shutdown, async |delivery| -> Outcome {
            let order = match delivery.envelope().decode::<i32>() {
                Ok(order) => order,
                Err(error) => return Outcome::Failed { reason: Some(error.to_string()) },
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

After a lost commit reply in 01 or 02, the worker looks up the commit. `JobsError::CommitUnknown` means the database could no longer confirm the outcome. Call `complete_in_transaction` after the last step. Each delivery permits one completion request. If the transaction fails and the handler returns success, the worker requests a retry. Incompatible history produces `Diverged`.

- Handlers return an `Outcome`, or a `Result<(), E>` with an error that asks for a retry. Panics are retried
- Await `Delivery::cancelled` to get up to `grace_period` for cleanup after timeout or lease loss. Other handlers can be dropped immediately
- Handlers of one `run` share its task. Use `spawn_blocking` for long computation, and `tokio::join!` for workers of other queues

`MemoryQueue` runs the same handlers in a test without a database, except those that join a transaction. Use `queue.pause(true)` to stop new leases, `queue.pause(false)` to resume, `queue.status(id)` to read a job and `queue.cancel(id)` to end it.

Use the same `DeadLetterFilter` as PostgreSQL to find an order by key. Pass `letter.id` and `letter.finished` from `queue.dead_letters(filter)` to `queue.replay`, `queue.discard_dead` or `queue.release_dead`. Both stores use the [same retention rules](#041-operator).

### [01.1]-[SENDING]

`Schema::send` and `send_batch` take a pool, a connection or an open transaction. A local queue returns the job ID. A forwarded send returns the outbox ID before the receiver checks the key. The receiver can keep an earlier job with another ID. After a lost commit reply, look up the app row that committed with the send. A missing job in `Schema::status` can also mean its history expired.

While a job with the key of `NewJob::with_key` waits or runs, a local send returns its ID and adds nothing. `with_key_retention` extends the claim from completion, failure or cancellation, even after the job record expires. Streams use keys for ordering and refuse delay and key retention.

Workers send the jobs of [schedules](../../../docs/design/jobs-and-streams.md#06-schedules) in `WorkerConfig::schedules`. State a `Schedule` with a `Cron`, parsed from text such as `0 4 * * * [Europe/Vienna]`.

### [01.2]-[RUNNING_AND_STOPPING]

`Worker::run` goes on while its database is unreachable or restarts. It returns errors that would come again, such as an unknown queue or a refused login.

- Keep `worker.draining()` before calling `run` to follow shutdown on either store
- Its watch receiver shows handler and settlement IDs, pending lease requests, cancellation notices and both deadlines
- Use `worker.id()` to find the worker in PostgreSQL statistics
- When `stop` resolves, the worker stops taking jobs and `Delivery::cancelled` returns `Shutdown`. Running handlers get `grace_period` to finish
- Timeouts cannot extend draining. They count toward the retry limit even when shutdown cuts the grace period short
- Workers allow one more lease to record outcomes and release unfinished jobs. A confirmed release restores the attempt
- `JobsError::IncompleteShutdown` lists unsettled leases and the delivery IDs of claims the store never confirmed. Those jobs can run again
- Stop workers before you close their pool, which ends them with an error

When driving a worker with `poll(slots)`, pass the number of free handler slots. Zero still receives cancellations, errors and shutdown. Cancelling a pending poll leaves unread deliveries available for the next poll. The attempt timeout starts when the worker hands out the delivery. Call `shutdown` to start draining and keep polling until `WorkerEvent::Shutdown` or a terminal error. Calling `close` gives back unfinished deliveries and waits for the driver to stop.

Each `Postgres` opens up to 4 connections beside your pool. Transactions of handlers use the pool, so give it one connection for each slot. Workers ask for jobs every second (`poll_interval`). `with_notifications` wakes them through one more connection, which must not pass a transaction pooler.

When a row is busy, workers retry the update after 5 ms and double the wait up to the smaller of `poll_interval` and a quarter of the lease.

## [02]-[WORKFLOWS]

After each retry, sleep and wait, the handler starts from its first line and reads recorded results back. `Schema::signal` answers a wait.

```rust
use std::io;

use uuid::Uuid;
use zirbana_jobs::{Delivery, EffectOutcome, Outcome, PositiveDuration, SignalResult};

async fn charge_order(
    delivery: &Delivery<'_>,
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

External steps can run inside other steps. Their lookup and dispatch callbacks cannot start workflow steps. An earlier effect can still succeed after cancellation. The worker skips dispatch when lookup finds the result or when it observes cancellation or shutdown before dispatch.

- `None` from `wait` and `false` from `sleep` mean that the job is suspended. Return any outcome, as the worker ignores it
- Dropping an active step or failing to decode its recorded result leaves it unfinished for the attempt, even when the transaction committed
- Failed reads and writes leave the step unfinished. Return a retry so the next attempt can read any durable result
- New siblings and the parent result fail with `UnfinishedStep`. A request to complete successfully retries the job

When polling directly, `Worker::step` takes an explicit occurrence number and returns raw JSON. The worker considers the step finished on receipt of a recorded value. Handle any later decoding error yourself. With `Delivery::step`, the worker waits for successful deserialization.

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
- `dead_letter_events` pages through retained failures without payloads. Pass the last event to continue
- Use `id` and `finished` from the event to replay, release or discard it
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

### [04.2]-[RELAYS]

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

### [04.3]-[ERRORS]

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

To handle jobs, start this program as a child process and exchange one JSON value per line with it. It needs the feature `bindings` and works on the schema `jobs`.

```rust
use std::future::pending;

use zirbana_jobs::bindings::{ServeError, serve};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), ServeError> {
    serve(tokio::io::stdin(), tokio::io::stdout(), pending()).await
}
```

| [INDEX] | [LINE]                                                                    | [FROM] | [EFFECT]                                            |
| :-----: | :------------------------------------------------------------------------ | :----- | :-------------------------------------------------- |
|  [01]   | `{"protocol":…,"source":{"url":…,"name":…},"slots":8,"worker":{…}}`       | Client | Opens the worker with `WorkerConfig` under `worker` |
|  [02]   | `{"work":{"id":…,"delivery":…,"attempt":…,"headers":…,"payload":…}}`      | Worker | Starts a handler                                    |
|  [03]   | `{"cancel":{"id":…,"delivery":…,"attempt":…,"reason":"timeout"}}`         | Worker | Cancels that handler                                |
|  [04]   | `{"complete":{"id":…,"delivery":…,"outcome":"completed"}}`                | Client | Ends the delivery                                   |
|  [05]   | `{"ask":{"delivery":…,"request":1,"operation":{"kind":"step","name":…}}}` | Client | Asks for the recorded result of a step              |
|  [06]   | `{"ask":{"delivery":…,"request":1,"operation":{…},"result":…}}`           | Client | Records the result of that step. `null` is one      |
|  [07]   | `{"ask":{"delivery":…,"request":2,"operation":{…},"delay":"PT1H"}}`       | Client | Suspends the job, for the kinds `sleep` and `wait`  |
|  [08]   | `{"recorded":{"delivery":…,"request":1,"result":…}}`                      | Worker | Answers lines 05 to 07                              |
|  [09]   | `{"refused":{"delivery":…,"request":1,"reason":…}}`                       | Worker | Refuses that call                                   |
|  [10]   | `{"failed":{"delivery":…,"request":1,"reason":…}}`                        | Client | Reports a failed call, effect or decode             |
|  [11]   | `"shutdown"`                                                              | Client | Takes no new jobs and starts the grace period       |
|  [12]   | `"shutdown"`                                                              | Worker | Ends the exchange                                   |
|  [13]   | `{"check":{"delivery":…, "request":2,"within":1}}`                        | Client | Asks whether steps can let a transaction finish     |
|  [14]   | `{"completed":{"delivery":…, "request":3}}`                               | Client | Looks up a delivery's committed completion          |
|  [15]   | `{"decoded":{"delivery":…,"request":1}}`                                  | Client | Confirms decoding the final result of an `ask`      |

`protocol` is a fingerprint of these messages. Print `bindings::protocol()` when you build the client, and store the value in it. Clients with another value are refused before the worker connects.

For every `ask` that returns a final `recorded.result`, decode the result and send `Request::Decoded { delivery, request }` once before returning the value to the handler. This includes JSON `null`, replayed results, resumed sleeps and waits, and the result read back after a step transaction. An open step, a receipt alone, suspension, refusal, `check` and `completed` need no `decoded`.

If the call, effect or decode fails on an active delivery, send `failed` for the original `ask` before raising the error. Use the same `delivery` and `request` for either notification. Neither gets a reply. The worker remembers a storage failure even before the client reports it. A failed operation blocks new siblings, its parent's result, suspension and successful completion for that attempt. Other steps already running can still finish.

- `url` is a direct connection. State a transaction pooler as `pool_url` beside it
- For a stream, add `"group":{"name":…,"from":"start"}` to `source`. `from` is also `"end"` or `{"at":1200}`
- Find the handler by `delivery`. The worker ignores ended deliveries and `complete` messages whose job ID differs
- `outcome` is `"completed"`, `{"retry":{"delay":"10m"}}`, `{"failed":{"reason":…}}` or `"diverged"`. Delay and reasons are optional
- `recorded` with `step` and without `result` opens the effect. Send the result as line 06 and wait for the answer
- Set `external` to `true` on every ask for an external step. Its open answer has `effect` with `key`, `unknown` and optional `receipt`
- External step requests can have a parent but no children
- When `unknown` is true, look up the result by `key` and any `receipt`. A reply that confirms absence allows dispatch with the same key
- Supply any supplier `receipt` with the result, or as a separate ask when the outcome stays unknown
- Run `jobs.open_operation(id, delivery)` at the start of a transaction that joins a step or completion
- For a step transaction, send `check` with the step request as `within` before `jobs.finish_step(id, delivery, step, result)`
- Before opening a transaction for final writes, send `check` without `within`
- After the app's final writes, call `jobs.complete(id, delivery)` and roll back if it returns `false`
- Report `"diverged"` when either SQL operation returns `JB004`
- `check` answers with `recorded` and no result. After step commit, repeat the opening ask to read the durable result
- `completed` answers with `recorded.result` as a Boolean. `true` confirms the delivery's completion. Missing jobs leave commits unknown
- After a final `check`, report `"completed"` to free the worker slot once the commit is confirmed. Retry failed or uncertain commits
- Choose a fresh `request` number per operation in a delivery. Reuse it for follow-up asks. Give `check` and `completed` separate numbers
- Send lines 05 and 07 when the handler calls them. The worker counts same-name steps in that order and holds calls waiting on others
- Inside the effect of a step, repeat its `request` as `within` on every child ask, including result, receipt and commit lookups
- Throw the reason of `refused` where the handler made the call
- `cancel` states `timeout`, `shutdown`, `lost`, or `suspended` after a `sleep` or `wait`. End the handler, and send no `complete` after `suspended`
- Send `complete` once all calls of the handler have ended
- State `"kind":"sleep","name":"sleep"` for a sleep, and the signal as `name` of a wait. A `delay` that is over passes a sleep and ends a wait
- `result` is `true` after `sleep`, and `{"signal":…}` or `"timeout"` after `wait`
- After `timeout`, `complete` still counts within the grace period. Answer `lost` too, which frees the slot. `shutdown` needs no answer
- Unreadable lines make their job a dead letter. If they name no delivery, they end the worker
- Closing the input or output counts each open delivery as a failed attempt. Send line 11 first, and close after line 12

## [06]-[FEATURES]

Build the crate with a nightly toolchain. The default `runtime` feature includes `MemoryQueue` and its worker. Disable default features to use calendars and durations alone.

- `postgres`: durable queues, transactions, streams and relays
- `bindings`: `postgres` and the worker protocol
- `resources`: `Sender`, `Receiver` and `Subscriber` for [`zirbana-resources`](../../definition/resources/README.md)
- `schema` supplies JSON Schema for schedules, durations and the enabled job and operator responses
- `time-zones`: time zone database inside the program, for an image without one
