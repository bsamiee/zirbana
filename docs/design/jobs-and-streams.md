# [JOBS_AND_STREAMS]

Queues lease jobs to workers. Streams retain records for independent consumer groups. Schedules create identifiable occurrences. Workers and stores own work state independently of process supervisors.

[Jobs](../../crates/messaging/jobs/README.md) owns leasing, retries, schedules, streams and the outbox relay. A deployed relay reaches databases on one machine. The [roadmap](../ROADMAP.md) covers cross-machine delivery, additional brokers and workflow clients.

Declare a named queue once. Define `orders` with a text `id` in `shop/sql`. The shop publishes from its only database. The mail app receives jobs in a separate database.

```ts
import { app, backend, node, postgres, queue, receive } from 'zirbana';

const receipts = queue('receipts');
const shop = app('shop', node('./shop'), { resources: { db: postgres({ structure: './sql' }), receipts } });
const mail = app('mail', node('./mail'), { resources: { receipts: receive(receipts) } });
export default backend('orders', shop, mail);
```

Install `zirbana` in both Node apps, and a PostgreSQL client in the shop. Pass the shop transaction to `send`. It writes to that connection by queue name. The order and outbox entry commit together. The returned ID identifies acceptance in the shop. Delivery can assign another ID.

```ts
import postgres from 'postgres';
import { send } from 'zirbana/jobs';
import { getDb, getReceipts } from './zirbana/resources.ts';

const sql = postgres(getDb().poolUrl);
const receipts = getReceipts();
const submit = (id: string) => sql.begin(async transaction => {
    await transaction`INSERT INTO orders (id) VALUES (${id})`;
    return send(transaction, receipts, { order: id });
});
```

`send` takes a transaction of Postgres.js, node-postgres or PGlite as it is, and [other clients](../../sdks/typescript/zirbana/README.md#02-app_access) in one line. Its statement stays unnamed, so it works through a transaction pooler.

Give the mail process a receiver. Its handler finishes after the effect succeeds.

```ts
import { work } from 'zirbana/jobs';
import { getReceipts } from './zirbana/resources.ts';

await work(getReceipts(), async (job, signal) => {
    await deliverReceipt(job.payload, signal);
});
```

Here `deliverReceipt` is the app's delivery function. Use a business identifier such as the order ID to make an external effect safe to repeat after a lost reply. An exception requests a retry. If the engine cancels an attempt, stop the effect and release its resources before returning.

Handlers with more than one effect record each as a step, and can suspend between them. `signal` answers a wait from an app's transaction.

```ts
await work(getReceipts(), async job => {
    const charge = await job.step('charge', () => chargeOrder(job.payload));
    const approval = await job.wait(`approved ${charge.id}`, { timeout: '2d' });
    if (approval === 'timeout') return { failed: { reason: 'Nobody approved the charge' } };
    await job.sleep('1h');
    await job.step('mail', () => mailReceipt(charge));
});
```

For a Python shop, install the [Python SDK with the `postgres` extra](../../sdks/python/zirbana/README.md) and use Psycopg's default async cursor for `send`. For [named queries](postgresql.md) in that transaction, open `AsyncRawCursor(db)` on the same connection. An exception rolls back both writes.

```python
from psycopg import AsyncConnection
from shop.app_resources import get_db, get_receipts
from zirbana.jobs import send

async def submit(order_id: str):
    async with await AsyncConnection.connect(get_db().pool_url) as db:
        await db.execute("INSERT INTO orders (id) VALUES (%s)", (order_id,))
        return await send(db, get_receipts(), {"order": order_id})
```

In Python, import `work` from `zirbana.jobs` and pass an async handler to `await work(get_receipts(), handler)`. Set `handler_timeout` and delays with `timedelta`. The engine cancels the handler task on timeout or lease loss. In TypeScript the handler receives an `AbortSignal`. Send large integers as `bigint`. The sender rejects unsafe integral `number` values to prevent precision loss.

Pass `slots` to `work` to run that many handlers at once in Python or TypeScript. One delivery runs at a time unless stated. The packaged Rust engine leases through the pooled URL and listens through the direct URL. Request a drain with an `asyncio.Event` in Python or an `AbortSignal` in TypeScript. A drain stops new leases. Loss of the parent during delivery counts as a failed attempt. If the engine exits before confirming settlement, consult the queue before repeating external work.

In C#, `SendAsync` of [Zirbana](../../sdks/dotnet/Zirbana/README.md#02-jobs) writes to an open `DbConnection`, and `WorkAsync` of [Zirbana.Engine](../../sdks/dotnet/Zirbana.Engine/README.md#01-work) runs a handler until its token is cancelled and the drain ended. A handler can also return `Outcome.Retry(delay, reason)` or `Outcome.Failed(reason)`. Clients in other languages can speak the same [worker protocol](../../crates/messaging/jobs/README.md#05-other_languages).

Local `up` runs the relay for the session. Local `apply` alone leaves cross-database work in its outbox. Place both databases on one machine for a named deployment. The engine installs the relay there. Relays retry a failing database and keep delivering for the others.

## [01]-[OWNERSHIP]

Unnamed queues belong to one app. Named queues have one receiver and any number of senders. The receiver inherits the name and retention. With a choice of databases, pass a resource key or declaration as `database` to `queue`, `receive` or `stream`. A receiver without a database gets dedicated storage. A stream owns its history.

For a queue in the same database, PostgreSQL reuses the waiting job's ID for the same key. Across databases, the relay retries with the same source and delivery identity. The receiver retains receipts through the source's recovery window. A retry with different content requires reconciliation.

## [02]-[DELIVERY]

Jobs run at least once. A handler has to stand a repeat after a retry, a lost worker, an outage, a restore or an upgrade of the queue's schema. Rows that commit with the completion are written once, recorded steps are read back, and an idempotency key names an outside effect alike on every attempt.

Leases name job, attempt, token and a deadline measured by the lease owner. Workers lease against free slots, renew outstanding work and report settlement per delivery. Only the active token can settle an attempt. A lapsed token stays active until another worker leases the job, so work finished during an outage is kept. A lease whose reply was lost is asked for again by its token. Retry, failure and dead lettering retain cause, reason and identity for inspection or replay.

[Rust apps](../../crates/messaging/jobs/README.md#012-declared_queues) can import `Sender`, `Receiver` and `Subscriber` with the `resources` feature. `Delivery::complete_in_transaction` commits app writes and job completion together in PostgreSQL. Its transaction can outlast the lease, as the worker renews over connections of its own. Workers and relays remove finished work past its retention. Due times follow a clock in the database that never runs backwards, so setting the machine's clock back delays no job.

Future [delivery work](../ROADMAP.md) extends the PostgreSQL worker.

- Apply job priority and per-group concurrency and rate limits while keeping unrelated groups eligible
- Define each broker's acceptance and deduplication rules outside the app transaction
- Give external calls stable per-step idempotency keys and keep native receipts. Lost replies without a repeat guarantee remain unresolved
- Report outstanding leases, remaining grace time and unsettled deliveries to operators during shutdown
- Expose the next due time, missed notifications and polling lag for each PostgreSQL worker and relay

| [INDEX] | [QUEUE_SUPPLIER]  | [NATIVE_BOUNDARY]                                              |
| :-----: | :---------------- | :------------------------------------------------------------- |
|  [01]   | PostgreSQL        | Transaction at the home database                               |
|  [02]   | NATS JetStream    | Durable consumer, acknowledgement and redelivery               |
|  [03]   | Amazon SQS        | Visibility timeout and mode-specific ordering or deduplication |
|  [04]   | Google Pub/Sub    | Subscription, acknowledgement deadline and ordering choice     |
|  [05]   | Azure Service Bus | Queue or subscription locks, sessions and tier limits          |
|  [06]   | Cloudflare Queues | Queue, consumer and provider retry and delay limits            |

Drivers report effective payload, delay, retention, visibility, ordering and concurrency. Use the outbox for delays beyond broker support and a durable inbox for deduplication beyond the native window. Broker receipts record acceptance. Workers settle handler completion separately. [Amazon SQS outage recovery](https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/designing-for-outage-recovery-scenarios.html)

## [03]-[WORKFLOWS_AND_SCHEDULES]

Rust and TypeScript workflows record steps, results and signals. Replay returns completed results and reports divergent steps. Transactional steps commit app writes with results. Signals sent before a wait stay available to it. Sleep or signal waits record how to resume and release the worker slot. Planned child workflows take stable identities from the parent call. A run stays with the worker version that recorded its first step while a worker of that version is present, then goes to the newest version present. Retain compatible workers for unfinished runs or explicitly move them to a version compatible with recorded steps.

Queue workers enqueue jobs by schedule and due time, on the clock of the database. In TypeScript, `work` takes `schedules: [{ name: 'digest', cron: '0 4 * * * [Europe/Vienna]' }]`. Replicas share a cursor by queue and schedule name. Scheduled app tasks remain planned. Five-field cron expressions use UTC unless they name an IANA time zone. State daylight-saving, overlap and missed-run policy. Missed jobs default to the newest occurrence, with options to skip or send every missed occurrence.

## [04]-[STREAMS]

PostgreSQL streams retain records for independent consumer groups. Workers append sent records in commit order as they read. The Rust jobs library provides delivery, durable positions and seeking. In TypeScript, `subscribe(getEvents(), 'thumbnails', handler, { from: 'end' })` reads a stream under a name of the app, from its start unless stated. The Python `work` function currently consumes queues. Extending it to stream subscriptions requires lossless positions, a stable group identity and an explicit starting position.

Planned broker clients cover NATS JetStream, Kafka, Kinesis and Event Hubs. Keep the native cursor, source generation and partition. Preserve same-key order across replicas and hold back the affected ordering scope through retries.

PostgreSQL partitions can age or size out as units. Durable consumer positions, dead letters and source retention are independent. If retention outruns a consumer, report the missing span. Resume at an explicitly chosen available position or rebuild from an authoritative source. Database change streams require the snapshot, commit and replication-slot semantics in [PostgreSQL](postgresql.md).

## [05]-[DEVICE_BROKERS]

Device subscriptions need topic patterns, permissions and durable delivery to the consuming app. Mosquitto, AWS IoT Core, Azure Event Grid and HiveMQ Cloud expose different limits for QoS, sessions, retained messages, TLS identity and topic filters. Bind each device's topic rights to its authenticated identity. Confirm the application's durable stream append separately from the [MQTT delivery acknowledgement](https://docs.aws.amazon.com/iot/latest/developerguide/mqtt.html).

## [06]-[MOVEMENT_AND_RETIREMENT]

Retiring a PostgreSQL queue stops new sends. Workers can drain committed jobs, including those still in the sender's outbox. Retained jobs, receipts or active schedule cursors can prevent a change of destination. The Rust library can pause leasing, inspect or cancel jobs, replay dead letters and seek eligible stream groups.

Planned transfers pause leasing, settle or record held attempts, fence writers and carry outbox entries, receipts, delays, workflow steps, dead letters and stream positions to the target. Resume when the target accounts for the final position. Keep source generations through their recovery windows. Reconcile both sides' receipts before dispatch after a restore.
