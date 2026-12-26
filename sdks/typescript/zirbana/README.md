# [ZIRBANA]

`zirbana` lets a team declare its backend in TypeScript: the apps, the PostgreSQL databases, caches, buckets and queues they need, and the Linux machines that run them. `zirbana up` starts that definition on a laptop, and `zirbana apply` deploys it over SSH. Apps also use this package to send and handle jobs, and tests to get a real PostgreSQL database.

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

Database clients can read `DATABASE_URL` from the environment. TypeScript gets the resource keys and fields from the app. Write `connectionField('db', 'poolUrl', { app: shop })` in a container or daemon that uses the shop's login.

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

It answers `shop_db`. To [deploy](https://github.com/bsamiee/zirbana/blob/main/README.md#04-deploy), run `zirbana plan production` to see what changes, then `zirbana apply production`.

Databases start empty under a new name, unless you state the old one in [`aliases`](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#021-aliases). Your computer records what is deployed in `~/.zirbana`, and no other computer can continue without that record. Name a [store](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#05-stores) in `state` before a second person deploys.

Apps need `zirbana` among their own dependencies only to send or handle jobs. [Shape](https://github.com/bsamiee/zirbana/blob/main/docs/SHAPE.md) explains the whole definition and lists [choices](https://github.com/bsamiee/zirbana/blob/main/docs/SHAPE.md#02-unsupported_choices) that no deployment carries out.

## [02]-[JOBS]

Pass the open transaction to `send`. Its rows and the job commit together, or neither does.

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

State the JSON Schema of the messages as `message` of the queue or stream in the definition. `send` then accepts that type alone, and `job.payload` has it. The types check your code, not the jobs a queue already holds. Without a schema, both are any JSON value.

`work` runs a handler for each job of a queue the app receives. Here `deliver` is a function of the app.

```ts
import { work } from 'zirbana/jobs';
import { deliver } from './mail.ts';
import { getReceipts } from './zirbana/resources.ts';

await work(getReceipts(), async (job, signal) => {
    await deliver(job.payload, { idempotencyKey: job.id, signal });
}, { slots: 10, timeout: '2m' });
```

Jobs run at least once, and attempts of one job can overlap. For a single delivery, pass `job.id` to a supplier that deduplicates requests for the full retry period.

- Throw to repeat a job after a wait, and return `{ failed: { reason } }` to give up
- After 5 failed attempts, which can take only 15 seconds, a job is a dead letter. Set `retry` to survive longer outages
- Dead letters stay until an operator releases them or monitoring releases them after alert delivery
- Released letters expire after the queue's `retention` from failure, seven days by default. Unresolved effects keep the letter from expiring
- Use the queue, `--job` and `--finished` from `queue dead` to replay, release or discard a failure
- `queue replay` resets attempts and keeps the job ID and steps. Cancellation or another job's reservation of the key blocks replay
- Resolve pending effects with the supplier before `queue discard` deletes their keys and receipts
- Seeking a stream back replaces delivery history and can repeat effects
- State a `timeout`. Without one, a handler that hangs keeps its job and slot forever
- When you catch the error of a failed `job.step`, return `failed` or `retry`, as the attempt can no longer complete
- Pass `signal` on. Handlers that ignore it run on beside the next attempt
- After SIGTERM, handlers have 8 seconds to finish, or the time in `grace`. Jobs that did not finish run again
- `work` rejects when its database refuses it or its engine ends. Let the process exit, and its container starts again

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
- Calls of each name count within their enclosing step. Replaying a recorded parent skips its children
- Unfinished parents must read their recorded children again before finishing
- `sleep` and `wait` suspend the job once the steps before them are recorded. Inside an effect they are refused
- When a step fails, the ones beside it are still recorded. Later calls of `step`, `sleep` and `wait` in that attempt fail too

`stepInTransaction` records a result with the app's writes. Make `completeInTransaction` the last operation to commit final writes with job completion. Both require the database that holds the job. Here Shop declares a private queue beside its orders table.

```ts
import { postgres, queue } from 'zirbana';

const resources = {
    db: postgres(),
    receipts: queue({ message: { type: 'object', properties: { order: { type: 'string' } }, required: ['order'] } }),
};
```

In the worker, pass a function that opens a top-level transaction, commits on success and rolls back on error. With Postgres.js, use the pool's `sql.begin`. Use the supplied transaction for every write and let the SDK finish it.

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

`stepExternal` reserves a key for this occurrence of the step under its parent before calling `chargeOrder`. Pass that key to the supplier. After an interruption, `findCharge` receives the same key and any saved receipt. It must also work when the worker lost the reply before saving a receipt.

- You can call `stepExternal` inside `step` or `stepInTransaction`. Rolling back the database transaction leaves the supplier request in place
- Successful lookups skip dispatch. Supplier callbacks cannot run nested steps, sleeps or waits
- Return `{ result, receipt }` for an applied charge. The receipt is optional
- Return `{ unknown: true, receipt }` to retry lookup with any saved receipt. `EffectUnknownError` reports the key and receipt
- Return `'absent'` only when lookup confirms no request exists and repeating the request is safe
- Timeouts and expired supplier records leave the outcome unknown
- New jobs get new effect keys. Keep one charge per order in application data if resubmissions can outlive the queue key
- After a lost commit reply, the SDK reads back the step or completion
- Let the worker retry after `CommitUnknownError`, which identifies the job and delivery if the lookup fails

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

`Engine.invoke` takes typed operation arguments and returns a result or a failure with any partial result. Project commands search upward from `directory` for the nearest definition. This example starts a deployment and follows its run.

```ts
import { Engine } from 'zirbana/engine';

const engine = new Engine({ directory: '/srv/studio' });
const started = await engine.invoke('apply', { environment: 'production', detach: true });
if (started.status === 'failed') console.error(started.failure);
else if (started.result.kind === 'receipt') {
    const run = started.result.value;
    console.log(run);
    const followed = await engine.invoke('run follow', run, { onProgress: console.log });
    console.log(followed.status === 'completed' ? followed.result.status : followed.failure);
}
```

- Import operation input, result and progress types from `zirbana/operations`
- Read `failure.diagnostics` for messages and source positions
- `failure.run` identifies an accepted run. Use `run resume` if the worker failed to start
- For `exec`, `connect` and `logs`, inspect `result.exitCode`, `result.signal` and `result.interruption` even on a completed call
- Keep `environment` and `id` for `run follow`, `run resume` and `run cancel`
- Aborting a follow stops the call and leaves the worker running. Use `run cancel` to request a stop
- Read `result.status.state` in a completed follow. When it is `'failed'`, read `result.status.failure.partial`
- `onProgress` receives changes in order. To follow again, pass the last processed `runEvent` sequence as `after`
- Integers outside the `number` safe range use `bigint`
- While `up` follows local edits, a `session` event carries the current processes and ports in `event.value`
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

Images hold neither the linked package nor the engine on your `PATH`. Run a worker on your computer instead, with `zirbana exec app:mail -- node work.ts`.
