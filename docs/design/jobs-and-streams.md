# [JOBS_AND_STREAMS]

Queues hand each job to one worker. Streams keep their records and give every record to each reader. Both are tables in PostgreSQL, and an app sends to them inside its own transaction. Outside a Zirbana project, a Rust program can use the same store through the [jobs library](../../crates/messaging/jobs/README.md).

## [01]-[DECLARATION]

In this backend the shop records orders and sends a job for each receipt. Its mail app handles those jobs in a process of its own.

```ts
import { app, backend, node, postgres, queue, receive } from 'zirbana';

const receipts = queue('receipts', { retention: '30d' });
const shop = app('shop', node('./shop'), { resources: { db: postgres({ structure: './sql' }), receipts } });
const mail = app('mail', node('./mail'), {
    resources: { receipts: receive(receipts) },
    processes: { work: { entry: ['node', 'work.ts'] } },
});
export default backend('orders', shop, mail);
```

- Named queues have one receiving app and any number of sending apps. Replicas of the receiving process share the jobs
- `queue()` without a name belongs to its app, which sends and receives
- Jobs are stored in the receiving app's PostgreSQL database. An app without one gets a database for the queue
- Apps with more than one PostgreSQL database state which, as in `receive(receipts, { database: 'db' })`

Shop and mail have separate databases, and no transaction covers both. Sends therefore commit to an outbox in the shop's database, and a relay delivers them. Named environments run this relay on the machine as the daemon `outbox-relay`, and `zirbana up` runs it for the session. After a local `zirbana apply`, messages wait in the outbox until the next `up`. Both databases must be on one machine, or the deployment is refused. [Managed PostgreSQL](../SHAPE.md) takes no queues or streams.

Sending apps without a PostgreSQL database need no relay. Their `getReceipts()` connects to the database of the queue, with a login that can send and signal but not read.

## [02]-[SENDING]

Pass the open transaction to `send`. When it commits, the order and its job exist together. When it rolls back, neither does. If the connection is lost during the commit, look for the row before you repeat the transaction. When it is there, the job is too.

```ts
import postgres from 'postgres';
import { send } from 'zirbana/jobs';
import { getDb, getReceipts } from './zirbana/resources.ts';

const sql = postgres(getDb().poolUrl);
const submit = (id: string) => sql.begin(async transaction => {
    await transaction`INSERT INTO orders (id) VALUES (${id})`;
    return send(transaction, getReceipts(), { order: id }, { key: id });
});
```

`key` suppresses duplicates only while a job with that key waits or runs. Once it ended, the same key adds a new job. `send` returns the job's ID, which stays the same in the receiving database unless `key` met a duplicate there.

If the receiving database is down, messages wait in the outbox without a limit, and those for other databases continue. A single message that its queue refuses is set aside with the reason, and the ones behind it go on. After a lost connection the relay retries at least every 30 seconds. After a refusal, such as a rejected login, its waits grow to an hour, so restart it once you fixed the cause.

```sh
zirbana daemon restart daemon:outbox-relay production
```

## [03]-[HANDLING]

`work` runs the handler for each job, and a handler that returns completes its job. Here `deliverReceipt` is a function of the app.

```ts
import { work } from 'zirbana/jobs';
import { getReceipts } from './zirbana/resources.ts';

await work(getReceipts(), async (job, signal) => {
    await deliverReceipt(job.payload, { idempotencyKey: job.id, signal });
}, { slots: 10, timeout: '2m', retry: { attempts: 20 } });
```

Jobs run at least once. A worker can die after the mail left and before the database recorded it, and then the job runs again. No setting prevents this, so write each handler to stand a repeat:
- For an outside service, pass `job.id` as its idempotency key. Every attempt and every replay has the same ID
- For your own rows, insert `job.id` into a unique column in the same transaction. A repeat then finds it there
- In Rust, `complete_in_transaction` commits rows and completion together when the app's database holds the queue
- For more than one effect, record each as a [step](#05-workflows)
- Jobs that the handler sends are sent again, each with a new ID. Give them a `key`, or let their receiver look for the repeat

Workers hold a job by a lease of 30 seconds and renew it as long as the handler runs.

| [INDEX] | [EVENT]                      | [RESULT]                                              | [ATTEMPT]   |
| :-----: | :--------------------------- | :---------------------------------------------------- | :---------- |
|  [01]   | Handler throws               | Job runs again after a wait                           | Counted     |
|  [02]   | `timeout` passes             | Signal aborts, job runs again after a wait            | Counted     |
|  [03]   | App process dies             | Job runs again after a wait                           | Counted     |
|  [04]   | Container or machine dies    | Another worker takes the job within 30 seconds        | Counted     |
|  [05]   | Database is unreachable      | Handler continues, result is recorded once it is back | Continues   |
|  [06]   | Another worker took the job  | Signal aborts, result of this attempt is discarded    | Counted     |
|  [07]   | `grace` ends during shutdown | Signal aborts, job is free for another worker at once | Not counted |

Attempts of one job can overlap. When a worker loses its database for longer than the lease, another worker that reaches it takes the job, while the first handler still runs. Handlers that ignore their signal also run on beside the next attempt.

State a `timeout`, as there is none by default. Without it, a handler that hangs keeps its job and slot forever, because the worker goes on renewing the lease.

SIGTERM lets the worker finish what it runs and take nothing new. Handlers have 8 seconds for this, which `grace` changes. Docker kills the process after [`keep.stop.within`](processes.md), 10 seconds by default, so raise both together. `work` rejects when its database refuses it or its engine ends. Let the process exit, and it starts again.

## [04]-[RETRIES_AND_DEAD_LETTERS]

Jobs get 5 attempts, with waits of 1, 2, 4 and 8 seconds between them. A supplier that is down for 15 seconds uses them all. Set `attempts` for the outage you want to survive. Waits double up to 5 minutes, so 20 attempts last about an hour. Handlers can also return `{ retry: { delay: '10m' } }`, which counts as an attempt, or `{ failed: { reason } }`, which ends the job.

After its last attempt a job becomes a dead letter, also when each attempt killed its worker. Dead letters stay for the queue's `retention` and are then deleted. No command lists them, so read them in the queue's database, where `connect` opens `psql` with the app's login.

```sh
zirbana connect app:mail/queue:receipts production
```

```sql
SELECT id, attempt, outcome, failure, finished_at, message FROM jobs.job
WHERE queue = 'receipts' AND outcome >= 'failed' ORDER BY finished_at;

SELECT jobs.replay('019b4f0e-7a51-7c3e-9d55-1f0a4c1e2b77');
```

`outcome` is `failed` when the handler ended the job, `attempts` when they ran out and `diverged` after a [changed workflow](#05-workflows). `failure` holds the last reported error. `jobs.replay` gives the job all its attempts again and keeps its ID and recorded steps. It returns `key_in_use` when a newer job has the same key. `jobs.cancel('receipts', '<id>')` ends an unfinished job, and a running handler gets its signal within 15 seconds.

Jobs start in the order they are due, but slots, replicas and retries let a later one overtake. Where order matters, use a [stream](#07-streams) with a key.

## [05]-[WORKFLOWS]

Handlers can record their progress and wait for days without holding a slot.

```ts
await work(getReceipts(), async job => {
    const charge = await job.step('charge', () => chargeOrder(job.payload, `${job.id}/charge`));
    const approval = await job.wait(`approved ${charge.id}`, { timeout: '2d' });
    if (approval === 'timeout') return { failed: { reason: 'Nobody approved the charge' } };
    await job.sleep('1h');
    await job.step('mail', () => mailReceipt(charge, `${job.id}/mail`));
});
```

After each retry, sleep and wait, the handler starts again from its first line. Recorded steps return their result without running, and code outside steps runs again. If an attempt ends between an effect and its record, the step repeats the effect, so give the supplier a key here too. Sleeps and waits use up no attempt.

`signal(transaction, getReceipts(), 'approved ch_1', payload)` answers a wait when its transaction commits, before or after the job arrives there. The first signal of a name stands until it expires, so put an ID in each name.

Deployments with other steps meet jobs that started with the old ones. Workers compare each step, sleep and wait with the record by position, kind and name. A job that meets another operation, or completes before it read all of them, becomes a dead letter without a retry.

- Code inside steps can change, and so can everything after the last recorded operation of the open jobs
- Before you rename, remove, insert or reorder steps, give `work` a new `version`. Keep a worker of the old version running until its jobs ended
- After an accident, deploy the former order and replay the dead letters. They continue after their recorded steps

New jobs go to the newest `version` that has a worker, and a started job stays with its own. An old worker therefore runs empty beside the new one. About 30 seconds after the last old worker stopped, the newest version takes its jobs and compares their steps.

In a rolling release, the first replica of a new version takes all new jobs until the others follow.

## [06]-[SCHEDULES]

State schedules in the options of `work`, such as `schedules: [{ name: 'digest', cron: '0 4 * * * [Europe/Vienna]' }]`. Workers send these jobs, so nothing is sent while none runs. Give all replicas the same schedules, and each time is sent once. The payload is the due time in UTC, and the header `schedule` holds the name.

- `missed` states what to send for times without a worker: `newest` by default, `all` or `skip`
- New names start with their newest past time. A schedule for 04:00 deployed at noon sends a job at once, except with `skip`
- Renaming starts a new schedule. Changing the expression under the same name continues it
- Schedules do not wait for the previous job. With more than one slot or replica, both can run at once
- Expressions without a zone are in UTC. A single daily time runs once on days when clocks change
- Lists, ranges and steps of hours or minutes skip a missing hour and run twice in a repeated one

## [07]-[STREAMS]

Declare `events: stream({ retention: '30d' })` in the shop's `resources`. Only that app can send to the stream and read it. Records have a database of their own, and the shop sends through the outbox of `db`. With more than one PostgreSQL database, state `database`.

```ts
await send(transaction, getEvents(), { order: id, state: 'paid' }, { key: id });

await subscribe(getEvents(), 'thumbnails', async (record, signal) => {
    await render(record.payload, signal);
}, { from: 'end' });
```

Each name has its own position and reads every record, and workers of one name share them. New names begin with the oldest record unless `from` states otherwise. Repeats, retries, steps and dead letters work as in a queue.

- Records with one `key` are handled one after another, all others side by side
- Failing records hold back their key until they succeed or become a dead letter. Then the next record of that key runs
- Records get their position after the commit. One that commits late is placed behind the others, so no reader misses it
- Transactions open at the same time can swap their order. Lock the row that `key` stands for before you send

Slow readers can lose records. `retention` counts from the send, whether a record was read or not, and `size` can delete the oldest ones earlier. The reader then continues with the oldest record left, and its handler sees a gap in `record.position` but no error. State a longer `retention` than the longest outage of a reader. `zirbana connect app:shop/stream:events production` opens the database that counts lost records.

```sql
SELECT name, position, dropped_records FROM jobs.consumer_group WHERE stream = 'shop_events';
```

Streams and unnamed queues are stored under the app and key, here `shop_events`.

## [08]-[RETENTION_AND_REMOVAL]

| [INDEX] | [STORED]              | [KEPT]                                                                     |
| :-----: | :-------------------- | :------------------------------------------------------------------------- |
|  [01]   | Unfinished job        | Until it ends                                                              |
|  [02]   | Ended job, payload    | `retention` of the queue from its end, 7 days by default                   |
|  [03]   | Dead letter           | `retention` of the queue from its end                                      |
|  [04]   | Signal                | `retention` of the queue, longer while an older job or dead letter is kept |
|  [05]   | Stream record         | `retention` of the stream from its send, 7 days by default, or `size`      |
|  [06]   | Message in the outbox | Until delivered, and 1 day after                                           |

Restoring one database takes it back in time alone, and the other keeps what came later:
- Receiving database: jobs that ended after the backup run again. The relay sends again what it delivered within the last day
- Jobs delivered earlier than that and missing in the backup are lost, so back this database up more than once a day
- Sending database: its latest orders are gone and their jobs still run. Write handlers that can meet a missing order

Queues that leave the definition refuse new sends, and their jobs stay in the database. Remove the sending side first, and the receiving side once the queue is empty. Declaring the same name again continues with what is left.

Queues change their database only when they are empty. If you change the receiving app or its `database` earlier, `apply` refuses with `PostgreSQL work cannot move while messages, receipts or progress remain`. Remove the queue and wait until its jobs ended, its dead letters and signals expired and a day passed since the last delivery. Then declare it in its new place.

`apply` updates the `jobs` schema to the release of the engine that runs it, and jobs that run at that moment can repeat. Workers use the engine of the SDK in their image, so update both together.

## [09]-[LANGUAGES]

| [INDEX] | [OPERATION]                     | [RUST]                    | [TYPESCRIPT]    | [PYTHON]          | [CSHARP]    |
| :-----: | :------------------------------ | :------------------------ | :-------------- | :---------------- | :---------- |
|  [01]   | Send to a queue or stream       | `Sender::send`            | `send`          | `send`            | `SendAsync` |
|  [02]   | Handle jobs                     | `Receiver::worker`        | `work`          | `work`            | `WorkAsync` |
|  [03]   | Choose retry or dead letter     | `Outcome`                 | Returned object | `Retry`, `Failed` | `Outcome`   |
|  [04]   | Limit an attempt                | `WorkerConfig::timeout`   | `timeout`       | `handler_timeout` | `Timeout`   |
|  [05]   | Step, sleep and wait            | `Delivery::step`          | `job.step`      | `job.step`        | None        |
|  [06]   | Signal a waiting job            | `Schema::signal`          | `signal`        | `signal`          | None        |
|  [07]   | Send on a schedule              | `WorkerConfig::schedules` | `schedules`     | `schedules`       | None        |
|  [08]   | Read a stream                   | `Subscriber::subscribe`   | `subscribe`     | `subscribe`       | None        |
|  [09]   | Commit rows with the completion | `complete_in_transaction` | None            | None              | None        |
|  [10]   | Pause, inspect, replay and seek | `Schema`                  | None            | None              | None        |

Each package describes its calls: [Rust](../../crates/messaging/jobs/README.md), [TypeScript](../../sdks/typescript/zirbana/README.md), [Python](../../sdks/python/zirbana/README.md), and for C# [sending](../../sdks/dotnet/Zirbana/README.md) and [handling](../../sdks/dotnet/Zirbana.Engine/README.md). Where a call is missing, any PostgreSQL client can run `SELECT jobs.send('receipts', '{"order":"A-1"}')` or `SELECT jobs.signal('receipts', 'approved ch_1', 'true')`. Handlers in other languages use the [worker protocol](../../crates/messaging/jobs/README.md#05-other_languages).

## [10]-[NOT_BUILT]

- Queues at another supplier (SQS, NATS): `send` keeps writing to the outbox, as no broker joins the app's transaction
- Brokers confirm that they hold a message. The worker records the completion of its job, which no broker can know
- Delays longer than a broker allows wait in the outbox. Receipts in the receiving database catch duplicates after its window
- Streams at another supplier keep the order of each key across replicas, and a retry holds back that key alone
- Device messages count as accepted once the app's stream holds them. MQTT acknowledgement covers the broker alone
- Devices get topic rights from the identity they proved, so none can publish as another
- Moving a queue with its jobs takes outbox, receipts, delays, steps, dead letters and positions along. Without receipts, jobs repeat
- Child workflows take their ID from the parent's job and step, so a repeated parent finds the child it started
- Incoming webhooks are verified over the bytes as received and stored before the reply, by account, mode and event ID
- Outgoing webhooks keep one event ID over all attempts, and each attempt signs its own time, so receivers can drop repeats and old requests
- Usage for billing is counted in rows of the company's database and sent from there. Suppliers forget duplicates, and a late repeat bills twice
