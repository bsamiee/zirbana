# [ZIRBANA]

`zirbana` lets teams declare apps, PostgreSQL databases, caches, buckets, queues and Linux machines in TypeScript. Apps use the SDK to send and handle jobs. Tests lease the real services of an app, or the app itself.

`zirbana up` runs apps and their dependencies locally. `zirbana apply` keeps local services, containers and daemons running after the command ends. `zirbana apply production` deploys the example backend over SSH.

For a definition alone, run the [standalone command](https://github.com/bsamiee/zirbana/blob/main/README.md#01-start). To import the SDK in an app, copy the npm packages from the same bundle into the app's repository.

```sh
mkdir -p vendor/zirbana
cp "$bundle"/npm/*.tgz vendor/zirbana/
npm install --save-optional ./vendor/zirbana/zirbana-cli-*.tgz
npm install "./vendor/zirbana/zirbana-$version.tgz"
```

- Node 26 or later, on Linux (x64, arm64) or a Mac with Apple silicon
- Docker on your computer. [Without one](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#06-docker), Zirbana installs it
- TypeScript 7.1 or later in apps with a `tsconfig.json` or `jsconfig.json`
- `@types/node` to compile code that handles jobs, uses fixtures or runs commands

Keep the tarballs with the lockfile. Each installation picks the engine for its platform, so a Mac and a Linux image can use the same dependencies. To develop the SDK itself, [link it from a checkout](#051-checkout).

## [01]-[DECLARE]

Write `backend.ts` in the folder of your project. Its default export is the backend, here with one app and its database.

```ts
import { app, backend, environment, machine, node, postgres, ssh } from 'zirbana';

const db = postgres();
const shop = app('shop', node('./shop'), {
    resources: { db },
    env: { DATABASE_URL: db.poolUrl },
    processes: { web: { entry: ['node', 'server.ts'], port: 8080 } },
});

export default backend('studio', shop, environment('production', machine('web', ssh('203.0.113.7'))));
```

Database clients can read `DATABASE_URL` from the environment. Builders return handles, and a handle has a member for each [value](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#041-program_values) its object supplies, such as `db.host` or `shop.processes.web.url`. Give the handle to other builders where they take the object itself.

- Join values with a template literal under `join`, as in `` join`${db.host}:${db.port}` ``
- Give a setting a handle with `setting('Guestbook')` to use its value elsewhere
- When more than one app holds a handle, select it from one of them outside these apps, as in `shop.resource(db).poolUrl` or `shop.setting(title)`
- Read a secret with `secret('STRIPE_KEY')`. In the settings of an app, `secret()` reads the entry named after the app and the key
- TypeScript knows which values are private, and refuses text for a secret setting in `override`

`zirbana up` writes `zirbana/resources.ts` into the app, and so does `zirbana generate`. `shop/server.ts` reads its connection from this file:

```ts
import { createServer } from 'node:http';
import postgres from 'postgres';
import { getDb } from './zirbana/resources.ts';

const sql = postgres(getDb().poolUrl);

createServer((_request, response) => {
    void sql`SELECT current_database() AS name`.then(([row]) => response.end(row?.name));
}).listen(Number(process.env.PORT), '0.0.0.0');
```

`shop` is a Node package with `postgres` installed and a lockfile. If a `package.json` states a `type`, it has to be `module`. Start everything:

```sh
zirbana up
```

It prints the URL of each app in this checkout, as in `app:shop/process:web ready at http://web.shop.studio-1ea034288973.localhost:21877`. Open it in a browser or with `curl`, and it answers `shop_db`. To [deploy](https://github.com/bsamiee/zirbana/blob/main/README.md#04-deploy), replace `203.0.113.7` with your Linux host and set `ZIRBANA_MACHINE_WEB_KEY` to the SSH private key. Run `zirbana plan production` to preview changes. `zirbana apply production` plans again and deploys.

Databases start empty under a new name unless you state the old one in [`aliases`](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#021-aliases). By default, deployment records stay in `~/.zirbana/store` on this computer. To share an existing deployment, finish [`zirbana state move`](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#047-teammate_needs_access) before changing `state`. An empty store can cause duplicate orders for managed machines.

Database readers work without `zirbana`. Install it in the app for jobs, fixtures, engine calls or a library that takes connections. Once the app has it under `dependencies`, its readers return the types of `zirbana/connections`, so the library imports `RelationalDatabase` or `Sender` from there and needs no other package. [Shape](https://github.com/bsamiee/zirbana/blob/main/docs/SHAPE.md) explains the whole definition and lists [unsupported choices](https://github.com/bsamiee/zirbana/blob/main/docs/SHAPE.md#02-unsupported_choices).

### [01.1]-[READS_AFTER_WRITES]

Databases with a standby answer reads at `readUrl`, and a standby can be behind. Take the position after a commit and hand it to the visitor. Reads with that position wait until a standby has it, or go to the writer.

```ts
import postgres, { type Sql } from 'postgres';
import { currentPosition, readAfter } from 'zirbana/replication';
import { getDb } from './zirbana/resources.ts';

const clients = new Map<string, Sql>();
const connect = (url: string) => clients.getOrInsertComputed(url, (address) => postgres(address));

export const placeOrder = async (id: string) => {
    const sql = connect(getDb().poolUrl);
    await sql`INSERT INTO orders (id) VALUES (${id})`;
    return currentPosition(sql, getDb());
};

export const listOrders = (position: string | undefined) =>
    readAfter((url) => connect(url).begin, getDb(), position, { timeout: 500 }, (transaction) => transaction`SELECT id FROM orders`);
```

- Positions are text for a cookie, a header or the payload of a job. For a database without a standby the text is empty and no server is asked
- Take the position after the commit. A client that is still in a transaction is refused
- Pass `undefined` for a visitor who wrote nothing. A standby then answers without a wait
- After `timeout` milliseconds, or when the standby cannot be reached, the read runs on the writer
- Reads run in one `REPEATABLE READ READ ONLY` transaction, so a write in them fails on either server
- Errors of the read itself reach the caller, and the read is not repeated

### [01.2]-[CALLED_PROCESSES]

State with `api` what a process answers, here as OpenAPI. Apps that have the process among their `resources` call it through typed operations.

```ts
import { app, backend, node, openapi } from 'zirbana';

const api = app('api', node('./api'), {
    processes: { web: { entry: ['node', 'server.ts'], port: 8080, api: openapi('./openapi.json') } },
});
const shop = app('shop', node('./shop'), { resources: { orders: api } });

export default backend('studio', api, shop);
```

`zirbana generate` writes `shop/zirbana/clients/orders.ts`, with the types of the description. When the description changes, the compiler names each place in the app that relied on the former one.

```ts
import type { CallOptions } from 'zirbana/connections';
import { isOrdersFailure, ordersClient } from './zirbana/clients/orders.ts';

const orders = ordersClient();

export const cancel = async (id: string, options: CallOptions): Promise<string> => {
    try {
        await orders.cancelOrder({ id }, options);
        return 'Cancelled';
    } catch (error) {
        if (isOrdersFailure(error) && error.operation === 'cancelOrder' && error.status === 409) return error.body.title;
        throw error;
    }
};

export const follow = async (signal: AbortSignal): Promise<void> => {
    for await (const change of orders.watchOrders({ signal })) {
        if (change.event === 'changed') console.log(change.data.state);
    }
};
```

- `isOrdersFailure` recognizes the failures that the description states
- `isFailure` of `./zirbana/clients.ts` recognizes every answer that is no result, with its `status`, `headers` and `body`
- `CallOptions`, `Answer`, `Failure`, `ServerSentEvent`, `UnrecognizedEvent` and `StatusCode` come from `zirbana/connections`
- Libraries can take these types as parameters
- In a test, pass the process that the test leased, as in `ordersClient(lease)`
- For `api: grpc('./proto')`, the app gets a [Connect](https://connectrpc.com/docs/node/using-clients) client per service, such as `stockClient()`

[TypeScript clients](https://github.com/bsamiee/zirbana/blob/main/crates/definition/configuration/README.md#074-typescript_clients) list what an operation takes and returns.

## [02]-[JOBS]

In `backend.ts`, use this `resources` object in the shop's `app` call to add a private queue.

```ts
import { postgres, queue } from 'zirbana';

const resources = {
    db: postgres({ structure: './sql' }),
    receipts: queue({ message: { type: 'object', properties: { order: { type: 'string' } }, required: ['order'] } }),
};
```

Declare the table in `shop/sql/orders.sql`. Run `zirbana up` to install the schema and queue locally and generate the readers.

```sql
CREATE TABLE public.orders (id text PRIMARY KEY, reserved boolean, receipt text);
```

Pass the open transaction to `send`. The order and the local job or outbox entry commit together. If the commit reply is lost, look up the order before repeating the transaction.

```ts
import postgres from 'postgres';
import { send } from 'zirbana/jobs';
import { getDb, getReceipts } from './zirbana/resources.ts';

const sql = postgres(getDb().poolUrl);

export const placeOrder = (id: string) => sql.begin(async transaction => {
    await transaction`INSERT INTO orders (id) VALUES (${id})`;
    return send(transaction, getReceipts(), { order: id }, { delay: '5m', key: id, keyRetention: '1d' });
});
```

`send` returns the ID of the job. It takes the transaction of Postgres.js or PGlite, or the `pg` client that ran `BEGIN`, also when Drizzle uses it. Other clients fit with a `query` function that returns `rows`. If you pass a pool, the job stays when your transaction rolls back.

`deadline: '2h'` limits a job from its send, over all attempts, delays and pauses. Past it the job is a dead letter with the cause `expired`. `job.deadline` tells the handler the time, and `signal.reason` is `'expired'` when it passes during an attempt.

Queues reserve `key` while a job is unfinished. Set `keyRetention` to preserve the reservation after success, failure or cancellation, even past payload expiry. Duplicate sends return the original job ID in the receiving database. Forwarded sends return the outbox ID before the receiver checks for duplicates. Streams use keys for ordering and reject `keyRetention`.

Set `message` on a queue or stream to a JSON Schema that defines the payload type for `send` and `job.payload`. A payload that the schema refuses throws a `TypeError` with its path and the broken rule in `send`, before PostgreSQL sees it. So does one that nests deeper than 127 levels. Integers beyond 2^53 are compared as `number` there, and exactly by the worker. One that was stored under another schema fails before your handler runs and is retried. Without a schema both accept any JSON value.

`work` runs a handler for each job of a queue the app receives. Here `deliver` is a function of the app.

```ts
import { work } from 'zirbana/jobs';
import { deliver } from './mail.ts';
import { getReceipts } from './zirbana/resources.ts';

await work(getReceipts(), async (job, signal) => {
    await deliver(job.payload, { idempotencyKey: job.id, signal });
}, { slots: 10, timeout: '2m' });
```

Jobs run at least once, and attempts of one job can overlap. Pass `job.id` to a supplier that deduplicates requests for the full retry period.

- Throw to repeat a job after a wait, and return `{ failed: { reason } }` to give up
- After 5 failed attempts, which can take only 15 seconds, a job is a dead letter. Set `retry` to survive longer outages
- When you catch the error of a failed `job.step`, return `failed` or `retry`, as the attempt can no longer complete
- Set `timeout` to limit each attempt. Pass the handler's `AbortSignal` to each operation that supports cancellation
- What a handler records and returns within `gracePeriod` after its timeout or its deadline still counts
- `slots` counts handlers. Requests that one handler makes at once share its slot, so limit them yourself
- `job.enqueued` is the time the job arrived, also on a later attempt. Compare it with an age limit to skip stale jobs
- Seeking a stream back replaces delivery history and can repeat effects

### [02.1]-[SHUTDOWN]

On the first SIGTERM or SIGINT, the SDK drains workers that use its signal listeners and removes those listeners. To control one worker yourself, pass `{ signal: controller.signal }` to `work` or `subscribe` and call `controller.abort()` to drain it.

Draining stops new leases and gives active handlers `gracePeriod` to finish (eight seconds by default). The drain itself aborts their signal only after that. For a longer wait use [`sleep` or `wait`](#022-workflows), which suspend the job and let the worker go. The engine can release a delivery and signal cancellation while the handler still runs. Both worker calls wait for active handlers to return. A handler that ignores cancellation can delay shutdown indefinitely and overlap a retry. If the engine ends by itself, the call rejects after cleanup with an `EngineError` from `zirbana/engine`, whose `status` says [what helps](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#03-results), such as 75 for another try.

### [02.2]-[WORKFLOWS]

Record work as steps. Ordinary steps can run side by side and call other steps. A handler that sleeps or waits is an `async function*` and passes the pause to its worker with `yield*`. Here `quote`, `label` and `mail` belong to the app.

```ts
await work(getReceipts(), async function* (job) {
    const [price, printed] = await Promise.all([
        job.step('quote', () => quote(job.payload)),
        job.step('label', () => label(job.payload)),
    ]);
    const approval = yield* job.wait(`approved ${job.payload.order}`, { timeout: '2d' });
    if (approval === 'timeout') return { failed: { reason: 'Nobody approved the order' } };
    yield* job.sleep('1h');
    await job.step('mail', () => mail(price, printed, job.idempotencyKey('mail')));
});
```

`job.idempotencyKey(name)` gives the same key anywhere in this job, including inside nested steps and across retries. Give each distinct request a distinct name.

- Retries restart the handler and read recorded results. Ordinary steps can repeat if the worker dies before recording them
- Calls of the same kind and name count within their enclosing step. Replaying a recorded parent skips its children
- Name steps in parallel branches for their item, such as `save ${line.id}`. The order of equal names there can differ on a retry
- Unfinished parents must read their recorded children again before finishing
- Handlers that branch on the time or another reading can take another branch on a retry. Record the reading in a step
- When a step fails, completed steps stay recorded and the attempt blocks later steps, sleeps and waits
- Steps give back what JSON made of a result, and their type says so: text for a `Date`, `null` for nothing, and no entries of a `Map`

`sleep` and `wait` suspend the job once the steps before them are recorded. The handler ends at the `yield*` and frees its slot. `finally` and `using` release what it holds, `catch` does not run, and nothing behind the pause does. When the time has passed or the signal has arrived, the handler runs again from its start and passes the pause.

- `await` for a pause does not compile, nor does `yield*` in the effect of a step, which is a plain function
- Pauses without `yield*` fail the attempt at the next call of `job` or at its end, with an error that names `yield*`
- Steps can run on beside a pause. They are recorded first, and a failure of one reaches the handler at the `yield*` alone
- Move part of a handler into an `async function*` of its own and call it with `yield*`

`stepInTransaction` records a result with the app's writes. Make `completeInTransaction` the last operation to commit final writes with job completion. Both require the database that holds the job.

Pass a factory that opens a top-level transaction, awaits the callback once and commits on success or rolls back on error. Use the supplied transaction for every write. Let the worker retry the job if the transaction fails. Factories that call the callback again are refused, as a rollback cannot undo a request that reached a supplier.

```ts
import postgres from 'postgres';
import { work } from 'zirbana/jobs';
import { chargeOrder, findCharge } from './payments.ts';
import { getDb, getReceipts } from './zirbana/resources.ts';

await using sql = postgres(getDb().poolUrl);
await work(getReceipts(), async (job, signal) => {
    await job.stepInTransaction('reserve', sql.begin, async (transaction) => {
        await transaction`UPDATE orders SET reserved = true WHERE id = ${job.payload.order}`.signal(signal);
    });
    const payment = await job.stepExternal(
        'charge',
        (key, receipt) => findCharge(key, receipt, signal),
        (key) => chargeOrder(job.payload, key, signal),
    );
    await job.completeInTransaction(sql.begin, async (transaction) => {
        await transaction`UPDATE orders SET receipt = ${payment.id} WHERE id = ${job.payload.order}`.signal(signal);
    });
});
```

After a lost commit reply, the SDK reads back the recorded step or completion. If recovery fails, keep `job` and `delivery` from `CommitUnknownError` and let the worker retry.

### [02.3]-[SUPPLIER_REQUESTS]

`stepExternal` reserves a key for this occurrence of the step under its parent before calling `chargeOrder`. Pass that key to the supplier. After an interruption, `findCharge` receives the same key and any saved receipt. It must also work when the worker lost the reply before saving a receipt.

- You can call `stepExternal` inside `step` or `stepInTransaction`. Rolling back the database transaction leaves the supplier request in place
- When lookup finds the charge, the worker skips dispatch. Supplier callbacks cannot run nested steps, sleeps or waits
- Return `{ result, receipt }` for an applied charge. The receipt is optional
- Return `{ unknown: true, receipt }` for an uncertain outcome. Omitting the receipt preserves the previous one
- Only lookup can return `'absent'`, when the supplier confirms that repeating the request is safe
- Timeouts and expired supplier records leave the outcome unknown
- During a drain, the worker can record a lookup result but cannot dispatch a new supplier request through `stepExternal`
- Keep `key` and `receipt` from `EffectUnknownError`. The worker can lose its lease before saving the latest receipt or result
- Attempts that time out during a request fail with this error too, so a dead letter shows the key
- New jobs get new effect keys. Keep one charge per order in application data if resubmissions can outlive the queue key

[Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) explains queues, workflows, schedules and streams. Read it before you change the [steps](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#05-workflows) of a handler, as open jobs can fail.

### [02.4]-[STREAMS]

Streams keep their records for any number of consumer groups. Import `stream` in `backend.ts` and add one to `resources`:

```ts
    events: stream({ message: { type: 'object', properties: { order: { type: 'string' }, state: { type: 'string' } }, required: ['order', 'state'] } }),
```

Publish with `send(transaction, getEvents(), { order: id, state: 'paid' }, { key: id })`, in the transaction of the order. `subscribe` runs a handler for each record, here in a process that keeps a search index up to date with `indexOrder` of the app:

```ts
import { subscribe } from 'zirbana/jobs';
import { indexOrder } from './search.ts';
import { getEvents } from './zirbana/resources.ts';

await subscribe(getEvents(), 'search', async (record, signal) => {
    await indexOrder(record.payload, { version: record.position, signal });
}, { slots: 10 });
```

- Workers that subscribe under one name share the records, and each name gets all of them
- New names begin at the oldest record, or where `from: 'end'` or a position says. Known ones go on where they stopped
- Records are handled as jobs are, with the options of `work`, retries, steps and dead letters. `record.position` is the place in the stream
- Records with one `key` are handled in their order, one at a time. A dead letter lets the next one pass
- Groups that fall behind for longer than the stream keeps its records miss some. `zirbana queue status` counts them

### [02.5]-[LIVE_STREAMS]

`records` reads a stream live, without a consumer group, for a server that pushes to browsers. Every reader gets all records. It takes a client on the stream's `url`, which all requests share.

```ts
import { once } from 'node:events';
import { createServer } from 'node:http';
import postgres from 'postgres';
import { records, type StreamItem } from 'zirbana/jobs';
import { getEvents } from './zirbana/resources.ts';

const stopping = new AbortController();
await using session = postgres(getEvents().url);

const format = (item: StreamItem): string => {
    switch (item.kind) {
        case 'record': return `id: ${item.cursor}\ndata: ${JSON.stringify(item.payload)}\n\n`;
        case 'gap': return `id: ${item.cursor}\nevent: gap\ndata: ${item.lost}\n\n`;
        case 'keepalive': return `id: ${item.cursor}\n\n`;
    }
};

await using server = createServer(async (request, response) => {
    const items = records(session, getEvents(), { after: request.headers['last-event-id']?.toString(), signal: stopping.signal });
    response.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store', connection: 'close' });
    response.on('close', () => { void items.return(); });
    try {
        for await (const item of items) response.write(format(item));
    } catch (error) {
        console.error(error);
    }
    response.end();
});

server.listen(Number(process.env.PORT), '0.0.0.0');
await once(process, 'SIGTERM');
stopping.abort();
```

Every item has the `cursor` to go on from. Browsers send the last one as `Last-Event-ID` when they reconnect, to whichever copy or release answers.

At its end the program closes the server, which waits for open responses, and then the session. `signal` ends the readers for that, at once and without an error. Without it, each release waits until Docker kills the program. With `connection: 'close'` the connection ends with its response, which Node otherwise keeps open for the next request.

- `record` is a record as its sender stored it. Workers check the schema again, this reader does not
- `gap` says that records expired before the client read them. Let the client load its state anew
- `lost` of a gap counts these records, and is `null` when the stream was made again or its database restored in place
- `keepalive` comes after 15 seconds without another item. Set the milliseconds with the option `keepalive`
- Writing at a `keepalive` finds a dead connection, and keeps proxies from closing a quiet one
- New clients get a `keepalive` at once when nothing waits for them, and with it a cursor

Clients without a cursor begin at the end of the stream unless `from` states `'start'` or a position. To show a state and follow it, take `await streamCursor(session, getEvents())` before you read the state, and hand both to the browser. A client in a transaction is refused there, as every reader of the stream would wait for its end. When the session or a query fails, the loop throws the error of the driver. The response ends, and the browser comes back with its cursor.

`records` works with Postgres.js, which repairs a lost session by itself, and with a connected `Client` of `pg`. After a lost session a `Client` is over, so connect another for the next reader. Readers of one client share a session and the query for each new record.

## [03]-[TEST]

`fixture` leases the services of an app for one scope. Each lease has data and logins of its own, which go when the scope ends. This test sends a job in the transaction of its order:

```ts
import assert from 'node:assert/strict';
import { test } from 'node:test';
import postgres from 'postgres';
import { send } from 'zirbana/jobs';
import { fixture } from 'zirbana/testing';
import { fixtures } from './zirbana/resources.ts';

await test('stores an order with the job for its receipt', async ({ signal }) => {
    await using shop = await fixture({ db: fixtures.db, receipts: fixtures.receipts }, { signal });
    await using sql = postgres(shop.db.poolUrl);
    await sql.begin(async (transaction) => {
        await transaction`INSERT INTO orders (id) VALUES ('a')`;
        await send(transaction, shop.receipts, { order: 'a' });
    });
    assert.deepEqual([...await sql`SELECT id FROM orders`], [{ id: 'a' }]);
});
```

| [INDEX] | [SOURCE]                      | [FIXTURE]                                                        |
| :-----: | :---------------------------- | :--------------------------------------------------------------- |
|  [01]   | `fixtures.db`                 | Connection as the app reads it, with the app's tables            |
|  [02]   | Record of resources           | Record with a connection for each                                |
|  [03]   | `fixtures.app.resources`      | Everything the app uses                                          |
|  [04]   | `fixtures.app`                | App that runs, with `resources` and the addresses in `processes` |
|  [05]   | `postgres(…)`, `bucket(…)`, … | Connection to what a builder describes, for tests of a library   |

Tests run at once, in one process, in worker threads and in many processes. They share servers and see their own data alone. Pass the `signal` of a test, as its timeout then ends the wait too. Open clients after the fixture, so they close before their services go.

On a new computer, the first fixture starts Docker and downloads the images of its servers. Give it minutes, where Vitest allows 5 seconds.

With Vitest 4.1 or later, make it a fixture of the runner. Its tests then take `shop` with its types:

```ts
import { test as base } from 'vitest';
import { fixture } from 'zirbana/testing';
import { fixtures } from './zirbana/resources.ts';

export const test = base.extend('shop', async ({ signal }, { onCleanup }) => {
    const shop = await fixture({ db: fixtures.db, receipts: fixtures.receipts }, { signal });
    onCleanup(() => shop[Symbol.asyncDispose]());
    return shop;
});
```

`variables` returns the environment variables that the app reads those resources from, for code that calls `getDb()` itself or for a program you start:

```ts
import { fixture, variables } from 'zirbana/testing';

await using shop = await fixture(fixtures.app.resources);
Object.assign(process.env, variables(shop));
```

`process.env` holds one fixture at a time. `getDb(variables(shop))` reads the same values without it, so tests of one process can each have their own.

Servers of your own can go away and come back. `stop`, `crash` and `start` keep their address, logins and data. Processes of an app always have these operations.

```ts
await using db = await fixture(fixtures.db, { instance: 'own' });
await db.crash();
await db.start();
```

- `FixtureError` names what the engine refused. `data` has the path of an invalid field, or the `class` of a failure, such as `retry`
- `EngineError` from `zirbana/engine` says that the engine of the fixture ended, and what it leased goes back
- Tests that start outside the project pass `{ engine: new Engine({ directory: '/srv/studio' }) }`
- `new Engine({ environment: { STRIPE_KEY: 'sk_test' } })` sets a variable for a leased app, which otherwise has those your test has when it begins
- [Development](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#05-fixtures) states what fixtures contain and cannot test

## [04]-[COMMANDS]

`Engine.invoke` infers the input and result from the operation name. To pass a request between functions, use `Invocation` from `zirbana/engine` and call `engine.invoke(...request)`. Import report types from `zirbana/operations`. Types of words in a report, such as `Severity`, also admit other text, as an engine newer than the SDK can send it. Project commands search upward from `directory` for the nearest definition. To use a [compiled definition](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#011-compiled_definitions) in its place, pass `{ definition }` with the result of `config`.

### [04.1]-[RUNS]

Start a deployment and follow its receipt. If the follow reply is lost, this example reconnects once to the same run.

```ts
import { Engine, EngineError } from 'zirbana/engine';
import type { RunFollowInput } from 'zirbana/operations';

const engine = new Engine({ directory: '/srv/studio' });
const follow = (input: RunFollowInput) => engine.invoke('run-follow', input, { onProgress: console.log });
const started = await engine.invoke('apply', { environment: 'production', submission: 'detach' }, { onProgress: console.log });
if (started.status === 'failed') console.error(started.failure);
else if (started.result.kind === 'receipt') {
    const followed = await follow(started.result.value).catch((error: unknown) => {
        if (error instanceof EngineError && error.follow) return follow(error.follow);
        throw error;
    });
    console.log(followed.status === 'completed' ? followed.result.status : followed.failure);
}
```

- Read `failure.diagnostics` for messages and source positions and `failure.partial` for any partial result
- When `failure.next` is set, `engine.invoke(failure.next)` makes the call it suggests, in the same project
- Keep `id` and `environment` from the receipt or `failure.run` together. Omitting `environment` selects `local`
- Aborting a follow leaves the worker running. Use `run-cancel` to request a stop
- If the worker failed to start, review the environment's release history before retrying with `run-resume`

`run-cancel` and `run-resume` return the observed status. Use `run-follow` to wait for the outcome. A completed call can report a failed deployment.

- Stop polling when `result.status.state` is `'succeeded'`, `'failed'` or `'cancelled'`, even if `result.end` is `null`
- For a failed run, read `result.status.failure.partial`

`result.events` has every event after `after`. Zero in `end` means the run had no events. If `end` is `null`, save the last processed sequence and follow again once the event history is readable.

Return a promise from `onProgress` for asynchronous work. The SDK awaits each callback before advancing `after` to the `runEvent` sequence. Save that sequence with `id` and `environment` when processing the event. Keep large sequences as `bigint`.

Events the SDK does not know arrive as the engine sent them. If an event is unreadable, later ones still arrive, and `EngineError.follow` stays before it. The SDK still returns a complete final reply, even if an abort raced with it. Without a readable reply, an aborted call rejects with the signal's reason. If a callback throws, the call rejects with that error. Reconnect from the position you saved.

When `run-follow`, `run-cancel` or `run-resume` loses its reply, `EngineError.follow` keeps the original position or the last processed one. Pass it to `run-follow`. On `apply`, `onProgress` lets the SDK capture the run ID and environment from a `run` event. If the receipt is lost, use `EngineError.follow` when available. Resubmitting can start another run.

### [04.2]-[DEAD_LETTERS]

For the shop's private queue, call `await engine.invoke('queue-dead', { address: 'app:shop/queue:receipts', environment: 'production' })`. For a named queue, use `queue:receipts`. Set `key` to an order ID to find its failures.

Each entry in `result.databases` pairs a `database` with its `result`, a record from the address of each letter to the letter. Read its `cause` and any `failure`. To read the next page, set `after` to the last address.

Pass the same address, environment and database to `queue-replay`, `queue-release` or `queue-discard`. Set `letter` to the address. Another failure of the same job has an address of its own.

Read the replay outcome in the database entry's `result`. A `queued` job starts over with its ID and recorded steps intact. A key reserved by another job gives `key_in_use`. A cancelled job, an expired letter or one that was replayed already gives `unavailable`.

[Release](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#04-retries_and_dead_letters) permits expiry after retention once no effect remains pending. Discard deletes the steps and receipts. Reconcile each `pending_effects` entry by key and any receipt before discarding the letter.

### [04.3]-[PROCESSES]

- For `exec`, `connect` and `logs`, inspect `result.exitCode`, `result.signal` and `result.interruption` even on a completed call
- While `up` follows local edits, a `current` event reports each process with its ports in `event.current`
- `up` and `telemetry-serve` go on until `signal` or `timeout` ends them, so take addresses from `onProgress`
- `settled` events say that all processes run from your latest edit, or failed on it
- `run` returns the exit status and text of a [command](https://github.com/bsamiee/zirbana/blob/main/cli/README.md)
- `start` returns the child process with pipes by default. Pass `{ stdio: 'inherit' }` to share the terminal

## [05]-[ENGINE]

Commands, workers and fixtures run in the engine, a native program. npm installs it as an optional dependency, so do not omit those. `executable` of an `Engine` names another one.

See [definition versions](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md) for SDK releases the engine reads. Keep packages that handle jobs on the worker protocol of their engine.

### [05.1]-[CHECKOUT]

[Build the engine](https://github.com/bsamiee/zirbana/blob/main/README.md#03-run) in the checkout, put it on `PATH` and link the package.

```sh
export PATH="/path/to/zirbana/target/debug:$PATH"
pnpm add 'zirbana@link:/path/to/zirbana/sdks/typescript/zirbana'
```

Images hold neither the linked package nor the engine on your `PATH`. To run a handler in `shop/worker.ts` on your computer, use `zirbana exec app:shop -- node worker.ts`.
