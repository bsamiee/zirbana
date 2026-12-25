# [JOBS]

`zirbana-jobs` keeps queues, durable workflows, schedules and streams in tables of your PostgreSQL 19 database. Jobs commit in one transaction with your own rows, and workers inside your program run them.

```toml
[dependencies]
sqlx = { version = "0.9", features = ["postgres", "runtime-tokio"] }
zirbana-jobs = { version = "0.0.0", features = ["postgres"] }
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

| [INDEX] | [EFFECT]                     | [CALL]                              | [ON_A_REPEAT]                            |
| :-----: | :--------------------------- | :---------------------------------- | :--------------------------------------- |
|  [01]   | Rows in the queue's database | `Delivery::complete_in_transaction` | None, rows and completion commit as one  |
|  [02]   | Rows, with more steps after  | `Delivery::step_in_transaction`     | Recorded result is read back             |
|  [03]   | Job for another queue        | `Schema::send` inside 01 or 02      | Sent once                                |
|  [04]   | Call to a service            | `Delivery::idempotency_key`         | Service gets the same key                |
|  [05]   | Call with a result to keep   | `Delivery::step` with this key      | Read back, or called again if unrecorded |

After a lost reply to a commit in 01 or 02, the delivery asks the database what it stored. `JobsError::CommitUnknown` is left for a database that refuses to answer.

- Handlers return an `Outcome`, or a `Result<(), E>` with an error that asks for a retry. Panics are retried
- Handlers are dropped when their attempt times out or loses its job. Those that await `Delivery::cancelled` get `grace_period` to finish
- Handlers of one `run` share its task. Use `spawn_blocking` for long computation, and `tokio::join!` for workers of other queues

`MemoryQueue` runs the same handlers in a test without a database, except those that join a transaction.

### [01.1]-[SENDING]

`Schema::send` and `send_batch` take a pool, a connection or an open transaction. After a lost reply to your commit, pass the returned ID to `Schema::status`. `None` means that the job was not stored.

While a job with the key of `NewJob::with_key` waits or runs, a send returns its ID and adds nothing. Streams refuse a delay.

Workers send the jobs of [schedules](../../../docs/design/jobs-and-streams.md#06-schedules) in `WorkerConfig::schedules`. State a `Schedule` with a `Cron`, parsed from text such as `0 4 * * * [Europe/Vienna]`.

### [01.2]-[RUNNING_AND_STOPPING]

`Worker::run` goes on while its database is unreachable or restarts. It returns errors that would come again, such as an unknown queue or a refused login.

- When `stop` resolves, handlers have `grace_period` to finish. Jobs that did not finish are then free for another worker
- `JobsError::IncompleteShutdown` lists jobs with an outcome the database did not confirm. They can run again
- Stop workers before you close their pool, which ends them with an error

Each `Postgres` opens up to 4 connections beside your pool. Transactions of handlers use the pool, so give it one connection for each slot. Workers ask for jobs every second (`poll_interval`). `with_notifications` wakes them through one more connection, which must not pass a transaction pooler.

With many workers on a queue of short jobs, an outcome often finds the row of its job locked. A search for due jobs also locks rows that another worker leased after the search began, until its statement ends milliseconds later. Workers send the outcome again after 5 ms and double that wait up to `poll_interval`.

## [02]-[WORKFLOWS]

After each retry, sleep and wait, the handler starts from its first line and reads recorded results back. `Schema::signal` answers a wait.

```rust
use std::io;

use uuid::Uuid;
use zirbana_jobs::{Delivery, Outcome, PositiveDuration, SignalResult};

async fn charge_order(delivery: &Delivery<'_>, charge: impl AsyncFn(Uuid) -> io::Result<String>) -> Outcome {
    let key = delivery.idempotency_key("charge");
    let receipt = match delivery.step("charge", async || charge(key).await).await {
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

- `None` from `wait` and `false` from `sleep` mean that the job is suspended. Return any outcome, as the worker ignores it
- When a step fails, return a retry. Later calls of `step`, `sleep` and `wait` in that attempt fail with `UnfinishedStep`, and completion retries the job

Steps can run side by side through `tokio::join!`, and one step can call another inside its effect. Records are found by name, so you can insert and reorder steps while jobs are open.

- Steps of one name are counted in the order of their calls. Call them in the same order in each attempt, as a loop over stored items does
- Give an inner step a name of its own. Its call is skipped once the outer step is recorded, and a later step of that name would read its result
- Sleeps and waits begin once the steps called before them are recorded. Inside an effect they fail with `PauseInStep`

Before you rename or remove a step, or reorder steps of one name, let started jobs finish with the old code. A job that completes without reading a record becomes a dead letter with the cause `Diverged`. Records of inner steps are left out of this check, as a recorded outer step does not call them again.

For such [changes](../../../docs/design/jobs-and-streams.md#05-workflows), state a new `WorkerConfig::version` and keep a worker of the old one until its runs ended. New jobs go to the newest version present, and started runs stay with theirs while a worker of it is present. One `lease` after the last one stopped, they go to the newest version present. This query counts what each version has left:

```sql
SELECT run_version, count(*) FROM jobs.job WHERE queue = 'receipts' AND finished_at IS NULL GROUP BY run_version;
```

## [03]-[STREAMS]

Queues defined with `StreamStorage` are streams. `Postgres::stream` opens a worker for a consumer group, and its `from` position counts when the group is new. `StreamStorage::max_bytes` deletes full partitions before their `retention` ends. Groups read one partition beyond their oldest unfinished record, and then stop for every key until it ends. Groups that lag behind [lose records](../../../docs/design/jobs-and-streams.md#07-streams) without an error, and `Schema::statistics` counts them in `dropped`.

## [04]-[POSTGRESQL]

`Schema::install` creates the schema `jobs`, or one named by `Schema::new`, and returns an error if it is from another release. Run `Schema::reconcile` as its owner then, before you start new workers. Jobs that run at that moment can repeat. `reconcile` refuses objects it did not create, and changes that would replace a table or column.

- `Schema::define` creates a queue, or changes its retention and senders. It refuses another kind or database while the queue holds records
- `Schema::retire` refuses new sends while workers finish the rest. `define` opens the queue again
- Before you remove workers, a relay or the schema, ask `queues` what is left

Logins of workers and relays need `Schema::WORKER`. Logins that only send need `Schema::PRODUCER` and a place in `senders` of the queue. `grant_schema` in [`zirbana-postgres`](../../databases/postgres/README.md) grants both.

### [04.1]-[OPERATOR]

Call these on `Schema`, or run the SQL with a login of a worker. Run `conflicts`, `resolve_conflict` and `forget_destination` in the sending database, the others in the one that stores the queue.

| [INDEX] | [RUST]                          | [SQL]                                  | [EFFECT]                                        |
| :-----: | :------------------------------ | :------------------------------------- | :---------------------------------------------- |
|  [01]   | `statistics`                    | `jobs.statistics()`                    | Counts jobs, lag, losses and outbox messages    |
|  [02]   | `status`, `dead_letters`        | `jobs.status(queue, id)`, …            | Shows state, cause and last error               |
|  [03]   | `pause`                         | `jobs.pause(queue, false)`             | Stops or resumes leases, running jobs finish    |
|  [04]   | `cancel`                        | `jobs.cancel(queue, id)`               | Ends an unfinished job                          |
|  [05]   | `replay`                        | `jobs.replay(id)`                      | Gives a dead letter all its attempts again      |
|  [06]   | `discard_dead`                  | `jobs.discard_dead(queue, id)`         | Deletes a dead letter early                     |
|  [07]   | `route_to_version`              | `jobs.route_to_version(queue, 'v1')`   | Assigns all started runs to a version           |
|  [08]   | `seek`                          | `jobs.move_group(stream, group, 1200)` | Moves a group to a position                     |
|  [09]   | `delete_group`                  | `jobs.move_group(stream, group, NULL)` | Deletes a group and its dead letters            |
|  [10]   | `conflicts`, `resolve_conflict` | `jobs.resolve_conflict(queue, id, …)`  | Lists, sends again or discards refused messages |
|  [11]   | `forget_destination`            | `jobs.forget_destination(queue)`       | Lets `define` replace a lost destination        |

- `seek` deletes waiting records of its group, and dead letters from the target on. Records read again start without their earlier steps
- `seek` and `delete_group` answer `Busy` while a worker holds a record. Pause the stream, wait for its handlers and repeat the call

Relays set a message aside when its destination refuses it, or received its ID with other content. The ones behind it go on, and it stays until `resolve_conflict` sends it again (`'requeue'`) or drops it (`'discard'`). [Messages set aside](../../../docs/design/jobs-and-streams.md#021-messages_set_aside) shows how to find them.

Delivered messages stay in the outbox for the `retention` of their queue in the destination, and their receipts there as long. A database restored from an archive within that time neither loses nor repeats a relayed message.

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

`close` returns the failures that were left, by database. Relays read their routes from the queues of their source and need one login for each database that may receive. `with_destination` takes the `database` that `QueueLocation::Remote` names, or its `app` when it names none. When `define` changes the destination of a queue, a running relay follows.

Each login needs a direct connection. Relays can stop at any time, as a receipt in the destination prevents a second job when a message is sent again.

- Without a login, or a queue in the receiving database, messages wait in the outbox and `RunningRelay::failures` names them
- `RunningRelay::failures` holds the current failure of each database. After a refused login, waits grow to an hour, and a new relay retries at once
- Relays of one source work one at a time, and another takes over within a second after the first one ended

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

TypeScript, Python and C# have [SDKs](../../../docs/design/jobs-and-streams.md#09-languages). Any other language sends through SQL, with key, delay and headers as optional arguments:

```sql
SELECT jobs.send('receipts', '{"order":"A-1"}', 'A-1', '10 minutes', '{"tenant":"north"}');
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
|  [10]   | `{"failed":{"delivery":…,"request":1,"reason":…}}`                        | Client | States that the call threw, or its effect           |
|  [11]   | `"shutdown"`                                                              | Client | Takes no new jobs and starts the grace period       |
|  [12]   | `"shutdown"`                                                              | Worker | Ends the exchange                                   |

`protocol` is a fingerprint of these messages. Print `bindings::protocol()` when you build the client, and store the value in it. Clients with another value are refused before the worker connects.

- `url` is a direct connection. State a transaction pooler as `pool_url` beside it
- For a stream, add `"group":{"name":…,"from":"start"}` to `source`. `from` is also `"end"` or `{"at":1200}`
- Find the handler of a line by `delivery`. Lines for an ended delivery are ignored
- `outcome` is `"completed"`, `{"retry":{"delay":"10m","reason":…}}` or `{"failed":{"reason":…}}`. Delay and reasons are optional
- `recorded` without `result` lets a step run its effect. Send the result as line 06, and wait for the answer
- `request` is a number you choose for each step, sleep and wait of a delivery. `recorded` and `refused` repeat it, and lines 05 and 06 of a step share it
- Send lines 05 and 07 when the handler makes the call, as steps of one name are counted in that order. The worker holds back a call that has to wait for others
- Inside the effect of a step, add `"within":1` with the `request` of that step to lines 05 to 07
- Throw the reason of `refused` where the handler made the call. After a failed step the worker refuses the later calls beside it, the result of the step around it and the completion
- Send line 10 for every call that throws, also for a refused one. Reasons are optional
- `cancel` states `timeout`, `shutdown`, `lost`, or `suspended` after a `sleep` or `wait`. End the handler, and send no `complete` after `suspended`
- Send `complete` once all calls of the handler have ended
- State `"kind":"sleep","name":"sleep"` for a sleep, and the signal as `name` of a wait. A `delay` that is over passes a sleep and ends a wait
- `result` is `true` after `sleep`, and `{"signal":…}` or `"timeout"` after `wait`
- After `timeout`, `complete` still counts within the grace period. Answer `lost` too, which frees the slot. `shutdown` needs no answer
- Unreadable lines make their job a dead letter. If they name no delivery, they end the worker
- Closing the input or output counts each open delivery as a failed attempt. Send line 11 first, and close after line 12

## [06]-[FEATURES]

Build the crate with a nightly toolchain. Without features it has `MemoryQueue` and its worker.

- `postgres`: durable queues, transactions, streams and relays
- `bindings`: `postgres` and the worker protocol
- `resources`: `Sender`, `Receiver` and `Subscriber` for [`zirbana-resources`](../../definition/resources/README.md)
- `time-zones`: time zone database inside the program, for an image without one
