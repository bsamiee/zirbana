# [JOBS_AND_STREAMS]

Queues, durable workflows, schedules, retained streams and device brokers. Each delivery can repeat, and handlers use the job's identity to make external effects once.

## [01]-[REQUEST]

```ts
const orders = queue('orders', { retention: '14d', perGroup: { running: 2, rate: { count: 10, per: '1s' } } });
const clicks = stream({ retention: '7d' });

const web = app('web', node('./apps/web'), { resources: { db, orders, clicks } });
const fulfillment = app('fulfillment', node('./apps/fulfillment'), {
    resources: { db: stock, orders: receive(orders) },
    processes: { worker: { command: ['node', 'worker.ts'], replicas: { min: 1, max: 20, queue: orders } } },
});
```

Apps send with SQL inside their own transaction, from any language and with no library:

```sql
begin;
insert into purchase (id, total) values ($1, $2);
select jobs.send('orders', $3, group_key => $4, unique_key => $1::text, priority => 1, delay => '10 minutes');
commit;
```

Worker libraries receive:

```ts
import { worker } from '@zirbana/worker';
import { resources } from './resources.ts';

await worker(resources.orders, async (job, context) => {
    const charge = await context.step('charge', () => pay(job.payload, { idempotencyKey: context.key('charge') }));
    await context.sleep('1d');
    const answer = await context.signal('delivered', { timeout: '14d' });
    await context.start(resources.receipts, { charge, answer });
}, { concurrency: 8, timeout: '5m', retry: { attempts: 5, initial: '1s', cap: '5m', jitter: true } }).run();
```

- Unnamed queues are private to their app. Named ones have one app that states `receive`, and any number of senders
- Jobs sit in the receiving app's database, `receive(orders, { database: stock })` choosing among more than one
- Receiving apps without a database get one for the queue
- `unique_key` merges a send into the waiting job holding it. `group_key` names whose work it is, for limits and turns

## [02]-[QUEUES]

| [INDEX] | [VALUE]                 | [LARGEST_MESSAGE]              | [LONGEST_LEASE] | [LONGEST_DELAY] | [LONGEST_RETENTION] |
| :-----: | :---------------------- | :----------------------------- | :-------------- | :-------------- | :------------------ |
|  [01]   | App's database, default | 1 GB, a PostgreSQL field       | Renewed         | None            | `retention`         |
|  [02]   | `aws.sqs()`             | 1 MiB                          | 12 hours        | 15 minutes      | 14 days             |
|  [03]   | `google.pubSub()`       | 10 MB                          | 10 minutes      | Relay holds it  | 31 days             |
|  [04]   | `azure.serviceBus()`    | 256 KB, 100 MB on Premium      | 5 minutes       | Scheduled send  | Message TTL         |
|  [05]   | `cloudflare.queues()`   | 128 KB                         | 12 hours        | 24 hours        | 14 days             |
|  [06]   | `selfHosted.nats()`     | `max_payload`, 1 MB by default | `ack_wait`      | Relay holds it  | `max_age`           |

- `jobs.send` checks a supplier's message limit inside the sender's transaction and refuses before commit
- Brokers cannot join a database transaction. Sends commit to the app's outbox and the relay forwards them
- Delays past a supplier's limit wait in the outbox, and leases shorter than a handler are renewed
- Steps, sleeps, signals and results stay in the receiving app's database on every supplier

### [02.1]-[DELIVERY]

1. Lease takes visible jobs by priority, then one from each group in turn, with `FOR UPDATE SKIP LOCKED`
2. Leases last 30 seconds, renewed at half, and each has a token that every later call must present
3. Success, retry or failure is written with one outcome per job: applied, busy or lease lost
4. Retries wait `initial`, doubled to `cap`. Work past `attempts` becomes a dead letter for the queue's retention
5. Shutdown stops leasing, renews running jobs through 8 seconds of grace, cancels the rest and releases their leases

`step` with a transaction stores its result and the app's writes in one commit. Replays return stored results in order, and a changed step name ends the run as diverged. Sleeps and signals release the worker and use no attempt. Runs stay on the worker version that started them, and a release keeps that version alive until its runs end or `patched` guards the change.

### [02.2]-[RELAY]

Outbox relays carry sends between databases and to brokers:
- Destinations keep a receipt per job identity, and a second copy with equal content is acknowledged without effect
- Equal identities with different content are held back with an alert
- Receipts last until the source reports them past its own recovery window
- Relays run in the machine agent beside the source, or in the controller where every database is hosted
- `LISTEN` on a direct connection wakes workers and relays, and an idle worker sleeps until its next job is due. Pooled connections poll each second
- Relays listen on their destinations too, and a queue defined after its messages receives them at once

## [03]-[SCHEDULES]

| [INDEX] | [FORM]                                                  | [RUNS]                                                 |
| :-----: | :------------------------------------------------------ | :----------------------------------------------------- |
|  [01]   | `tasks: { report: { command, schedule: '0 6 * * *' } }` | Container of the app, started by the controller        |
|  [02]   | `schedule('0 6 * * *', { queue: orders, zone, dst })`   | Job sent by any worker replica, once for each due time |

Expressions have five fields, in UTC unless `zone` names an IANA zone. `dst` is `single-value`, `no-wildcard` or `all`. Missed times run once for the newest, and `missed: 'all'` or `'skip'` changes it.

## [04]-[STREAMS]

| [INDEX] | [VALUE]                                                | [ORDER]           | [LONGEST_RETENTION]    | [LARGEST_RECORD]      |
| :-----: | :----------------------------------------------------- | :---------------- | :--------------------- | :-------------------- |
|  [01]   | `selfHosted.postgres()`, default                       | Per key           | `retention`, `size`    | 1 GB                  |
|  [02]   | `selfHosted.nats()`                                    | Per subject       | `max_age`, `max_bytes` | `max_payload`         |
|  [03]   | `selfHosted.kafka()`, `aws.msk()`, `confluent.kafka()` | Per partition     | `retention.ms`         | `message.max.bytes`   |
|  [04]   | `aws.kinesis()`                                        | Per partition key | 365 days               | 10 MiB                |
|  [05]   | `azure.eventHubs()`                                    | Per partition key | 7 days, 90 on Premium  | 1 MB, 20 MB dedicated |

- Sends use `jobs.append` in the app's transaction, and one writer assigns positions
- Consumer groups are `<app>/<worker>`, and each record a group takes is a leased job
- Records with equal keys run one at a time in order, others spread over replicas
- New groups start at the oldest record unless `from` is `'end'` or a position
- Failing records hold their key back through `attempts`, then become dead letters, and the key continues
- PostgreSQL keeps `partition` records in each range partition, 200,000 unless stated
- `DETACH PARTITION CONCURRENTLY` drops partitions past `retention`, or the oldest past `size`, which has no limit unless stated
- Unread records in a dropped partition are counted for each group and raise an alert
- PostgreSQL streams take the write rate of one primary, and plans suggest NATS or Kafka from measured rate

## [05]-[DEVICE_BROKERS]

`mqtt({ topics: { telemetry: 'fleet/+/telemetry' } })` gives an app topic rights and a stream fed by a shared subscription:

| [INDEX] | [VALUE]                  | [DEVICE_LOGIN]          | [LIMIT]                  |
| :-----: | :----------------------- | :---------------------- | :----------------------- |
|  [01]   | `selfHosted.mosquitto()` | Client certificate      | One server               |
|  [02]   | `selfHosted.rmqtt()`     | Client certificate      | Cluster                  |
|  [03]   | `aws.iotCore()`          | Registered certificate  | 128 KB payload, no QoS 2 |
|  [04]   | `azure.eventGrid()`      | Certificate or CA       | 1 MB message, no QoS 2   |
|  [05]   | `hivemq.cloud()`         | Certificate or password | By plan                  |

Certificate common names are the client IDs, and each device publishes and reads only topics holding its own. Listeners take TLS on 8883 through a TCP route that passes the handshake to the broker.

## [06]-[OPERATIONS]

| [INDEX] | [EVENT]                  | [ENGINE]                                                                                     |
| :-----: | :----------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | Create                   | `jobs` schema in each sending and receiving database, roles, broker queue with its policy    |
|  [02]   | Changed limits           | Rows updated in place, read by the next lease                                                |
|  [03]   | New receiver or supplier | Pauses leases, moves jobs, receipts, steps and delays, switches relays, resumes              |
|  [04]   | Restored database        | Sources send again what the restored side lost, and receipts drop the rest                   |
|  [05]   | Removed queue            | Refuses new sends, drains, and keeps dead letters for `retention`                            |
|  [06]   | `zirbana run`            | Pause a queue or group, cancel, replay dead letters, restart a run from a step, seek a group |
