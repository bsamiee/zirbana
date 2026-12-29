# [ZIRBANA]

`zirbana` lets teams declare apps, PostgreSQL databases, caches, buckets, queues and Linux machines in TypeScript. Apps use the SDK to send and handle jobs. Tests can lease a PostgreSQL database.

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
import { app, backend, connectionField, environment, machine, node, postgres, ssh } from 'zirbana';

const shop = app('shop', node('./shop'), {
    resources: { db: postgres() },
    env: { DATABASE_URL: connectionField('db', 'poolUrl') },
    processes: { web: { entry: ['node', 'server.ts'], port: 8080 } },
});

export default backend('studio', shop, environment('production', machine('web', ssh({ host: '203.0.113.7' }))));
```

Database clients can read `DATABASE_URL` from the environment. In a container or daemon, select the supplying app with `connectionField('db', 'poolUrl', { app: shop })`.

TypeScript infers the keys and fields of [program values](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#041-program_values) from the declaration. For a union of keys or resources, every possible choice must expose the selected field. For example, `join([connectionField('service', 'host'), ':', connectionField('service', 'port')])` works for either PostgreSQL or a cache. Narrow the resource to PostgreSQL before selecting `poolUrl`. When the source can be static files, only public connection fields are available.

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

`shop` is a Node package with `postgres` installed and a lockfile. If a `package.json` states a `type`, it has to be `module`. Start everything, and ask the app from a second terminal:

```sh
zirbana up
curl http://127.0.0.1:8080/
```

It answers `shop_db`. To [deploy](https://github.com/bsamiee/zirbana/blob/main/README.md#04-deploy), replace `203.0.113.7` with your Linux host and set `ZIRBANA_MACHINE_WEB_KEY` to the SSH private key. Run `zirbana plan production` to preview changes. `zirbana apply production` plans again and deploys.

Databases start empty under a new name unless you state the old one in [`aliases`](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#021-aliases). By default, deployment records stay in `~/.zirbana/store` on this computer. To share an existing deployment, finish [`zirbana state move`](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#047-teammate_needs_access) before changing `state`. An empty store can cause duplicate orders for managed machines.

Ordinary database readers work without `zirbana`. Install it in the app for jobs, fixtures or engine calls. [Shape](https://github.com/bsamiee/zirbana/blob/main/docs/SHAPE.md) explains the whole definition and lists [unsupported choices](https://github.com/bsamiee/zirbana/blob/main/docs/SHAPE.md#02-unsupported_choices).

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

`send` takes the transaction of Postgres.js or PGlite, or the `pg` client that ran `BEGIN`, also when Drizzle uses it. Other clients fit with a `query` function that returns `rows`. If you pass a pool, the job stays when your transaction rolls back.

Queues reserve `key` while a job is unfinished. Set `keyRetention` to preserve the reservation after success, failure or cancellation, even past payload expiry. Duplicate sends return the original job ID in the receiving database. Forwarded sends return the outbox ID before the receiver checks for duplicates. Streams use keys for ordering and reject `keyRetention`.

Set `message` on a queue or stream to a JSON Schema that defines the payload type for `send` and `job.payload`. Without a schema both accept any JSON value. Previously stored messages can differ from the current schema.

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
- Seeking a stream back replaces delivery history and can repeat effects

### [02.1]-[SHUTDOWN]

On the first SIGTERM or SIGINT, the SDK drains workers that use its signal listeners and removes those listeners. To control one worker yourself, pass `{ signal: controller.signal }` to `work` or `subscribe` and call `controller.abort()` to drain it.

Draining stops new leases and gives active handlers `grace` to finish (eight seconds by default). The engine can release a delivery and signal cancellation while the handler still runs. Both worker calls wait for active handlers to return. A handler that ignores cancellation can delay shutdown indefinitely and overlap a retry. An unexpected engine exit rejects the call after cleanup.

### [02.2]-[WORKFLOWS]

Record work as steps. Ordinary steps can run side by side and call other steps. Here `quote`, `label` and `mail` belong to the app.

```ts
await work(getReceipts(), async (job) => {
    const [price, printed] = await Promise.all([
        job.step('quote', () => quote(job.payload)),
        job.step('label', () => label(job.payload)),
    ]);
    await job.sleep('1h');
    await job.step('mail', () => mail(price, printed, job.idempotencyKey('mail')));
});
```

`job.idempotencyKey(name)` gives the same key anywhere in this job, including inside nested steps and across retries. Give each distinct request a distinct name.

- Retries restart the handler and read recorded results. Ordinary steps can repeat if the worker dies before recording them
- Calls of the same kind and name count within their enclosing step. Replaying a recorded parent skips its children
- Unfinished parents must read their recorded children again before finishing
- `sleep` and `wait` suspend the job once the steps before them are recorded. Inside an effect they are refused
- When a step fails, completed steps stay recorded and the attempt blocks later steps, sleeps and waits

`stepInTransaction` records a result with the app's writes. Make `completeInTransaction` the last operation to commit final writes with job completion. Both require the database that holds the job.

Pass a factory that opens a top-level transaction, awaits the callback once and commits on success or rolls back on error. Use the supplied transaction for every write. Let the worker retry the job if the transaction fails.

```ts
import postgres from 'postgres';
import { work } from 'zirbana/jobs';
import { chargeOrder, findCharge } from './payments.ts';
import { getDb, getReceipts } from './zirbana/resources.ts';

await using sql = postgres(getDb().poolUrl);
await work(getReceipts(), async (job, signal) => {
    await job.stepInTransaction('reserve', sql.begin, async (transaction: postgres.TransactionSql) => {
        await transaction`UPDATE orders SET reserved = true WHERE id = ${job.payload.order}`.signal(signal);
    });
    const payment = await job.stepExternal(
        'charge',
        (key, receipt) => findCharge(key, receipt, signal),
        (key) => chargeOrder(job.payload, key, signal),
    );
    await job.completeInTransaction(sql.begin, async (transaction: postgres.TransactionSql) => {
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
- New jobs get new effect keys. Keep one charge per order in application data if resubmissions can outlive the queue key

[Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) explains queues, workflows, schedules and streams. Read it before you change the [steps](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#05-workflows) of a handler, as open jobs can fail.

## [03]-[TEST]

`fixture` creates a PostgreSQL database for one scope and deletes it at the end of the scope.

```ts
import assert from 'node:assert/strict';
import { test } from 'node:test';
import client from 'postgres';
import { postgres } from 'zirbana';
import { fixture } from 'zirbana/testing';

await test('finds a similar word', async () => {
    await using db = await fixture(postgres({ extensions: ['pg_trgm'] }));
    await using sql = client(db.poolUrl);
    const [row] = await sql`SELECT similarity('guest', 'guests') > 0.5 AS found`;
    assert.equal(row?.found, true);
});
```

For the tables, extensions and settings of an app, pass `fixtures.db` from its `zirbana/resources.ts` in place of `postgres(...)`. [Development](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#05-fixtures) lists what a fixture contains and what it cannot test.

- Fixtures hold no rows and no queue. Test jobs and other services under `zirbana exec app:shop -- <command>`
- `{ instance: 'own' }` starts a server for one fixture, to count connections or change logins
- Tests that start outside the project pass `{ engine: new Engine({ directory: '/srv/studio' }) }`

## [04]-[COMMANDS]

`Engine.invoke` infers the input and result from the operation name. To pass a request between functions, use `Invocation` from `zirbana/engine` and call `engine.invoke(...request)`. Import report types from `zirbana/operations`. Project commands search upward from `directory` for the nearest definition.

### [04.1]-[RUNS]

Start a deployment and follow its receipt. If the follow reply is lost, this example reconnects once to the same run.

```ts
import { Engine, OperationError } from 'zirbana/engine';
import type { RunFollowInput } from 'zirbana/operations';

const engine = new Engine({ directory: '/srv/studio' });
const follow = (input: RunFollowInput) => engine.invoke('run follow', input, { onProgress: console.log });
const started = await engine.invoke('apply', { environment: 'production', detach: true }, { onProgress: console.log });
if (started.status === 'failed') console.error(started.failure);
else if (started.result.kind === 'receipt') {
    const followed = await follow(started.result.value).catch((error: unknown) => {
        if (error instanceof OperationError && error.follow) return follow(error.follow);
        throw error;
    });
    console.log(followed.status === 'completed' ? followed.result.status : followed.failure);
}
```

- Read `failure.diagnostics` for messages and source positions and `failure.partial` for any partial result
- Keep `id` and `environment` from the receipt or `failure.run` together. Omitting `environment` selects `local`
- Aborting a follow leaves the worker running. Use `run cancel` to request a stop
- If the worker failed to start, review the environment's release history before retrying with `run resume`

`run cancel` and `run resume` return the observed status. Use `run follow` to wait for the outcome. A completed call can report a failed deployment.

- Stop polling when `result.status.state` is `'succeeded'`, `'failed'` or `'cancelled'`, even if `result.end` is `null`
- For a failed run, read `result.status.failure.partial`

To read the remaining events of a finished run, pass `cursor` as `after` while `end !== null && cursor < end`. Zero in `end` means the run had no events. If `end` is `null`, save the last processed sequence and follow again once the event history is readable.

Live progress can extend beyond the report page. Return a promise from `onProgress` for asynchronous work. The SDK awaits each callback before advancing `after` to the `runEvent` sequence. Save that sequence with `id` and `environment` when processing the event. Keep large sequences as `bigint`.

Gaps in the run sequence or malformed progress stop further callbacks. The SDK still returns a complete final reply, even if an abort raced with it. Without a readable reply, an aborted call rejects with the signal's reason. If a callback throws, the call rejects with that error. Reconnect from the position you saved.

When `run follow`, `run cancel` or `run resume` loses its reply, `OperationError.follow` keeps the original position or the last processed one. Pass it to `run follow`. On `apply`, `onProgress` lets the SDK capture the run ID and environment from a `run` event. If the receipt is lost, use `OperationError.follow` when available. Resubmitting can start another run.

### [04.2]-[DEAD_LETTERS]

For the shop's private queue, call `await engine.invoke('queue dead', { address: 'app:shop/queue:receipts', environment: 'production' })`. For a named queue, use `queue:receipts`. Set `key` to an order ID to find its failures.

Each entry in `result.databases` pairs a `database` with its `result` list. Read the letter's `cause` and any `failure`. To read the next page, set `after` to the last letter's `finished` and `id` separated by `/`.

Pass the same address, environment and database to `queue replay`, `queue release` or `queue discard`. Set `job: letter.id` and `finished: letter.finished`. Keep the exact timestamp string. Converting to `Date` can lose precision. Another failure of the same job has a different finish time.

Read the replay outcome in the database entry's `result`. A `queued` job starts over with its ID and recorded steps intact. A key reserved by another job gives `key_in_use`. A cancelled job, expired letter or mismatched timestamp gives `unavailable`.

[Release](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#04-retries_and_dead_letters) permits expiry after retention once no effect remains pending. Discard deletes the steps and receipts. Reconcile each `pending_effects` entry by key and any receipt before discarding the letter.

### [04.3]-[PROCESSES]

- For `exec`, `connect` and `logs`, inspect `result.exitCode`, `result.signal` and `result.interruption` even on a completed call
- While `up` follows local edits, a `session` event reports the current processes and ports in `event.value`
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
