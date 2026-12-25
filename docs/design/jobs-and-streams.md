# [JOBS_AND_STREAMS]

Queues hand each job to one worker. Streams keep their records and give every record to each reader. Both are tables in PostgreSQL, and an app sends to them inside its own transaction.

## [01]-[DECLARATION]

Here the shop sends a job for the receipt of each order, and the mail app handles these jobs in a process of its own.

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

- Named queues have one receiving app and any number of sending apps
- `queue()` without a name belongs to its app, which sends and receives
- Jobs are stored in the receiving app's PostgreSQL database. An app without one gets a database for the queue
- Apps with more than one PostgreSQL database state which, as in `receive(receipts, { database: 'db' })`
- `message` states the type of the messages as a JSON Schema, on `queue()`, `receive()` and `stream()`. All apps of one named queue state the same

Shop and mail have separate databases, so sends commit to an outbox in the shop's database, and a relay delivers them. Named environments run this relay on the machine as the daemon `outbox-relay`, and `zirbana up` runs it for the session. After a local `zirbana apply`, messages wait in the outbox until the next `up`. Both databases must be on one machine, or the deployment is refused.

With `message`, the generated `zirbana/resources` of a TypeScript, Python or C# app types `send` and `job.payload`, so its type checker refuses a wrong message. The database checks none, and a sender in SQL or another language can send anything.

Sending apps without a PostgreSQL database need no relay. Their `getReceipts()` connects to the database of the queue, with a login that can send and signal but not read.

## [02]-[SENDING]

Pass the open transaction to `send`. The order and its job then commit together, or neither does. If the connection is lost during the commit, look for the row before you repeat the transaction. When it is there, the job is too.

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

If the receiving database is down, messages wait in the outbox without a limit, and those for other databases continue. After a lost connection the relay retries at least every 30 seconds. After a refusal, such as a rejected login, its waits grow to an hour, so restart it once you fixed the cause.

```sh
zirbana daemon restart daemon:outbox-relay production
```

### [02.1]-[MESSAGES_SET_ASIDE]

Relays set a message aside when the receiving database can never store it, and deliver those behind it. It stays in the outbox until you resolve it, and until then its queue cannot [change its database](#08-retention_and_removal). One example is a `key` too long for its index. No job was stored, and `refusal` holds the reason.

No command shows these messages. The relay writes `Outbox messages conflict with earlier receipts or were refused` once to the journal of its machine. Open the sending database as administrator, as the login of a sending app cannot read this table:

```sh
zirbana connect instance:main-app-shop-db production -- psql -U postgres -d shop_db
```

```sql
SELECT id, queue, key, signal, refusal, conflicted_at, message FROM jobs.outbox WHERE conflicted_at IS NOT NULL;
```

Send a corrected message from the app in place of the refused one, then discard the old one. If you removed the cause in the receiving database, send the message again instead. It gets a new ID, and the relay delivers it at once. Both calls return `false` for a message that is not set aside.

```sql
SELECT jobs.resolve_conflict('receipts', '019b4f0e-7a51-7c3e-9d55-1f0a4c1e2b77', 'discard');
SELECT jobs.resolve_conflict('receipts', '019b4f0e-7a51-7c3e-9d55-1f0a4c1e2b77', 'requeue');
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

Jobs run at least once. A worker can die after the mail left and before the database recorded it, and no setting prevents this. Write each handler to stand a repeat:
- For an outside service, pass `job.id` as its idempotency key. Every attempt and every replay has the same ID
- For your own rows, insert `job.id` into a unique column in the same transaction. A repeat then finds it there
- In Rust, `complete_in_transaction` commits rows, sends and completion together when the app's database holds the queue
- For more than one effect, record each as a [step](#05-workflows)
- Jobs that the handler sends in any other way are sent again, each with a new ID. Give them a `key`, or let their receiver look for the repeat

Workers hold a job by a lease of 30 seconds and renew it as long as the handler runs.

| [INDEX] | [EVENT]                             | [RESULT]                                              | [ATTEMPT]   |
| :-----: | :---------------------------------- | :---------------------------------------------------- | :---------- |
|  [01]   | Handler throws, or its process dies | Job runs again after a wait                           | Counted     |
|  [02]   | `timeout` passes                    | Signal aborts, job runs again after a wait            | Counted     |
|  [03]   | Container or machine dies           | Another worker takes the job within 30 seconds        | Counted     |
|  [04]   | Database is unreachable             | Handler continues, result is recorded once it is back | Continues   |
|  [05]   | Another worker took the job         | Signal aborts, result of this attempt is discarded    | Counted     |
|  [06]   | `grace` ends during shutdown        | Signal aborts, job is free for another worker at once | Not counted |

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

`outcome` is `failed` when the handler ended the job, `attempts` when they ran out and `diverged` after a [changed workflow](#05-workflows). `jobs.replay` gives the job all its attempts again and keeps its ID and recorded steps. It returns `key_in_use` when a newer job has the same key. `jobs.cancel('receipts', '<id>')` ends an unfinished job, and a running handler gets its signal within 15 seconds. `jobs.pause('receipts')` stops new leases while running handlers finish, and `jobs.pause('receipts', false)` resumes and wakes the workers.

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

Steps are recorded by name, and calls of one name by their order. So they run side by side, as in `await Promise.all([job.step('label', print), job.step('invoice', draw)])`, and inside the effect of another step, where the inner one needs a name that no other step of its job has. A sleep or wait begins once the steps called before it are recorded, and is refused inside an effect.

When a step fails, the ones beside it are still recorded, and later calls of `step`, `sleep` and `wait` in that attempt fail too. An outer step fails with its inner one. Handlers that catch the failure and complete are retried, and after the last attempt the dead letter names that step with its reason.

Deployments with other steps meet jobs that started with the old ones. Each step finds its record wherever it now stands. A job that completes while a record is left that its run never read becomes a dead letter without a retry.

- Code inside steps can change, and steps can be added or change their order
- Renamed steps run again. Before you rename or remove one, give `work` a new `version`, and keep a worker of the old one until its jobs ended
- Records of a step inside another are not counted, as a recorded outer step never runs its effect again. So a removed inner step goes unnoticed
- After an accident, deploy the former names and replay the dead letters. They continue after their recorded steps

New jobs go to the newest `version` that has a worker, so in a rolling release its first replica takes them all until the others follow. A started job stays with its own version. About 30 seconds after the last old worker stopped, the newest version takes its jobs and reads their steps.

## [06]-[SCHEDULES]

State schedules in the options of `work`, such as `schedules: [{ name: 'digest', cron: '0 4 * * * [Europe/Vienna]' }]`. Workers send these jobs, so nothing is sent while none runs. Give all replicas the same schedules, and each time is sent once. The payload is the due time in UTC, and the header `schedule` holds the name.

- `missed` states what to send for times without a worker: `newest` by default, `all` or `skip`
- New names start with their newest past time. A schedule for 04:00 deployed at noon sends a job at once, except with `skip`
- Renaming starts a new schedule
- With more than one slot or replica, a job can start while the previous one of its schedule still runs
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
- Failing records hold back their key until they succeed or become a dead letter, and at worst [the whole reader](#071-readers_behind)
- Transactions open at the same time can swap their order. Lock the row that `key` stands for before you send

### [07.1]-[READERS_BEHIND]

Slow readers can lose records. `retention` counts from the send, whether a record was read or not, and `size` can delete the oldest ones earlier. The reader then continues with the oldest record left, and its handler sees a gap in `record.position` but no error. State a longer `retention` than the longest outage of a reader.

One record can stop a reader. Each name reads at most 200,000 records beyond its oldest unfinished one. After that its workers get no new records of any key until the old one ends, while `retention` goes on deleting what they have not read. The old record can be one that retries, sleeps or waits for long, that hangs without a `timeout`, or a dead letter you replayed.

No command reports either case, and the workers log nothing. Open the stream with `zirbana connect app:shop/stream:events production`. Streams and unnamed queues are stored under the app and key, here `shop_events`.

```sql
SELECT DISTINCT ON (g.name) g.name, g.position, g.dropped_records, j.stream_position, j.id, j.attempt, j.failure
FROM jobs.consumer_group g LEFT JOIN jobs.job j ON j.queue = g.stream AND j.stream_group = g.name AND j.finished_at IS NULL
WHERE g.stream = 'shop_events' ORDER BY g.name, j.stream_position;
```

`dropped_records` counts what the reader lost. `position` is the next record it reads, and `stream_position` its oldest unfinished one. If they are 200,000 apart, the reader stands still until that record ends. To end it by hand:

```sql
SELECT jobs.cancel('shop_events', '019b4f0e-7a51-7c3e-9d55-1f0a4c1e2b77');
```

Its reader goes on at once. Cancelled records cannot be replayed, so read the `message` of that row in `jobs.job` first if you need it. When records have to wait this long, raise the limit with `entriesPerPartition` in `stream()`.

## [08]-[RETENTION_AND_REMOVAL]

| [INDEX] | [STORED]              | [KEPT]                                                                     |
| :-----: | :-------------------- | :------------------------------------------------------------------------- |
|  [01]   | Unfinished job        | Until it ends                                                              |
|  [02]   | Ended job, payload    | `retention` of the queue from its end, 7 days by default                   |
|  [03]   | Dead letter           | `retention` of the queue from its end                                      |
|  [04]   | Signal                | `retention` of the queue, longer while an older job or dead letter is kept |
|  [05]   | Stream record         | `retention` of the stream from its send, 7 days by default, or `size`      |
|  [06]   | Message in the outbox | Until delivered, and the `retention` of its queue after                    |
|  [07]   | Message set aside     | Until you [resolve it](#021-messages_set_aside)                            |

Shorter `retention`, and a `size` that is new or smaller, also delete what is stored already. The plan then says `data: deleted`.

Restoring one database takes it back in time alone, and the other keeps what came later:
- Receiving database: jobs that ended after the backup run again. The relay sends again what it delivered within the `retention` of each queue
- Jobs delivered earlier than that and missing in the backup are lost, so state a `retention` as long as you keep backups
- Sending database: messages delivered after the backup go out again, and their receipts prevent a second job for the same `retention`
- Sending database: its latest orders are gone and their jobs still run. Write handlers that can meet a missing order

Queues that leave the definition refuse new sends, and their jobs stay in the database. Remove the sending side first, and the receiving side once the queue is empty. Declaring the same name again continues with what is left.

When the receiving app leaves with its database while an outbox holds messages for it, that server keeps running until the relay has delivered them. The `plan` of a named environment lists it under `undeclared:`, and the next complete `apply` after the delivery stops it. On your computer, `zirbana up` delivers them. Set-aside messages do not hold it.

Queues change their database only when they are empty. If you change the receiving app or its `database` earlier, `apply` refuses. Remove the queue, resolve messages that were set aside, and wait until its jobs ended, its dead letters and signals expired and its `retention` passed since the last delivery. Then declare it in its new place.

`apply` updates the `jobs` schema to the release of the engine that runs it, and jobs that run at that moment can repeat. Workers use the engine of the SDK in their image, so update both together.

## [09]-[LANGUAGES]

TypeScript, Python and C# have the calls of this page. Rust alone commits rows together with the completion. [Operator calls](../../crates/messaging/jobs/README.md#041-operator) in Rust and SQL pause a queue and move the position of a reader.

Each package describes its calls: [Rust](../../crates/messaging/jobs/README.md), [TypeScript](../../sdks/typescript/zirbana/README.md), [Python](../../sdks/python/zirbana/README.md), and for C# [sending](../../sdks/dotnet/Zirbana/README.md) and [handling](../../sdks/dotnet/Zirbana.Engine/README.md). Where a call is missing, any PostgreSQL client can run `SELECT jobs.send('receipts', '{"order":"A-1"}')` or `SELECT jobs.signal('receipts', 'approved ch_1', 'true')`. Handlers in other languages use the [worker protocol](../../crates/messaging/jobs/README.md#05-other_languages).

## [10]-[NOT_BUILT]

- Queues at another supplier (SQS, NATS): `send` keeps writing to the outbox, as no broker joins the app's transaction
- Delays longer than a broker allows wait in the outbox. Receipts in the receiving database catch duplicates after its window
- Streams at another supplier keep the order of each key across replicas, and a retry holds back that key alone
- Child workflows take their ID from the parent's job and step, so a repeated parent finds the child it started
- Incoming webhooks are stored before the reply, by account, mode and event ID
- Each attempt of an outgoing webhook signs its own time, so receivers can drop old requests
- Usage for billing is counted in rows of the company's database and sent from there. Suppliers forget duplicates, and a late repeat bills twice
