# [JOBS_AND_STREAMS]

Queues assign jobs to workers. Streams retain records for independent groups of readers. Both use PostgreSQL 19 and accept sends in an app transaction.

## [01]-[DECLARATION]

Shop sends a receipt job for each order. Mail receives it in a worker process.

```ts
import { app, backend, node, postgres, queue, receive } from 'zirbana';

const receipts = queue('receipts', { retention: '30d' });
const shop = app('shop', node('./shop'), { resources: { db: postgres({ structure: './sql' }), receipts } });
const mail = app('mail', node('./mail'), {
    resources: { receipts: receive(receipts) },
    processes: { work: { entry: ['node', 'work.ts'], keep: { stop: { within: '45s' } } } },
});
export default backend('orders', shop, mail);
```

- Named queues have one receiving app and any number of senders. With `queue()` one app does both
- Jobs live in the receiver's PostgreSQL database. A receiver without one gets a database for its queue
- Apps with more than one PostgreSQL request select one for each send or receive, as in `receive(receipts, { database: 'db' })`
- Senders without a database get a [producer login](postgresql.md#01-database_and_connections) on the receiver's database to send and signal
- `message` declares a shared JSON Schema for generated readers. `send` and workers [check each payload](#031-payloads) against it. SQL accepts any JSON

## [02]-[SENDING]

Pass an open transaction to `send`. App rows commit with either a local job or a message in the sender's outbox. After a lost commit reply, look up the order before repeating that transaction.

```ts
import postgres from 'postgres';
import { send } from 'zirbana/jobs';
import { getDb, getReceipts } from './zirbana/resources.ts';

const sql = postgres(getDb().poolUrl);
const submit = (id: string) => sql.begin(async transaction => {
    await transaction`INSERT INTO orders (id) VALUES (${id})`;
    return send(transaction, getReceipts(), { order: id }, { key: id, keyRetention: '1d' });
});
```

Queues accept one unfinished job per `key`. Here `keyRetention` reserves that key for another day after completion, failure or cancellation. Longer reservations can outlive job history. A direct duplicate returns the original ID and leaves earlier content unchanged. A forwarded send returns an outbox ID before the receiver decides about duplicates. Use `delay` to defer delivery and `headers` for text alongside the payload.

For separate databases, deployment places both on one machine. Its `outbox-relay` forwards committed messages, counting time in transit toward any delay. Local `up` runs the relay for its session. After local `apply`, messages wait for `up`.

### [02.1]-[MESSAGES_SET_ASIDE]

Destination outages delay messages to the affected destination while others continue. Connection retries back off up to 30 seconds for temporary failures and an hour for persistent refusals. After fixing a login, use `zirbana daemon restart daemon:outbox-relay production` to retry immediately.

Relays set aside a message when the receiver refuses it, remembers different content for its ID or already pruned its receipt position. Later messages can pass it. Read the original payload and any refusal at the sender.

```sh
zirbana queue conflicts queue:receipts production
zirbana queue resolve queue:receipts production --message "$MESSAGE" --resolution requeue
```

`conflicts` returns up to 100 messages per sending database unless you set `--limit`. A cursor requires one sender. If more than one matches, select a sender with `--instance` and `--database`. Continue with `--after TIME/UUID` using that sender's last RFC 3339 `conflicted_at` and `id`.

Select that same sender for `resolve`. Before choosing `requeue`, find out whether the receiver already acted on the message. A new ID and position can repeat an earlier effect. Use `discard` after replacing an invalid message from the app. Both return `false` once that ID leaves the conflict list.

## [03]-[HANDLING]

`work` runs a handler for each delivery. Returning normally completes the job. Here `deliverReceipt` belongs to Mail.

```ts
import { work } from 'zirbana/jobs';
import { getReceipts } from './zirbana/resources.ts';

await work(getReceipts(), async (job, signal) => {
    await deliverReceipt(job.payload, { idempotencyKey: job.id, signal });
}, { slots: 10, timeout: '2m', retry: { attempts: 20 } });
```

Delivery is at least once. Attempts can overlap after a lost lease or ignored cancellation. Only the current delivery token can settle a job. A supplier can finish an earlier request after cancellation. Use a stable key the supplier honors throughout retries and replay.

Commit app writes and any new sends with a [step or completion](#05-workflows) in the receiving database. For writes elsewhere, store a unique job ID with those writes so a retry can find them.

- Each worker runs up to `slots` handlers, one by default. Parallel slots, replicas or retries can change completion order
- Workers renew leases, 30 seconds by default. Set `timeout` per attempt or a hung handler can keep its lease and slot indefinitely
- Timeout signals cancellation. The worker accepts an outcome during `grace` (eight seconds by default), then retries an unfinished attempt
- Database outages can delay completion or renewal. After lease expiry another worker can take over, counting a new attempt
- Draining stops new leases and schedules. A timeout during the drain cannot extend its deadline
- SDK handlers get no notice of a drain. They have `grace` to finish, and the drain cancels them only after it
- For a longer wait use `sleep` or `wait`, which suspend the job and let the draining worker go

On SIGTERM let the worker drain. After `grace`, a confirmed release restores the attempt. An attempt that timed out by the drain deadline counts toward the retry limit even when the drain cuts its grace short. Allow another lease for settlement in [`keep.stop.within`](processes.md#03-handover). Default worker settings can need 38 seconds. The worker reports any deliveries still awaiting confirmation. They can run again.

### [03.1]-[PAYLOADS]

SDKs check a payload against the declared `message` in `send`, as it is written to JSON. One that does not match throws with its path and reason, such as `payload/lines/0: expected integer, found string`, and PostgreSQL never sees it.

Workers check again before a handler sees the payload, as messages wait across deployments and SQL accepts any JSON. One that does not match counts as a failed attempt and is retried, as a newer worker may already know it. Reason and logs name the path and the broken rule and leave out the value. After the last attempt it becomes a dead letter with the cause `invalid`.

Senders and receivers deploy at different times. Declare a new field as optional first and require it once every sender writes it. Messages sent before that fail on the new worker. Correct the declaration, deploy the receiver and replay them. Schedules send their due time as text, so workers with `schedules` refuse to start when `message` allows no text.

## [04]-[RETRIES_AND_DEAD_LETTERS]

Throwing an error retries the job. Workers allow five attempts by default with waits of 1, 2, 4 and 8 seconds. Backoff doubles from `retry.initial` to `retry.cap` (five minutes). Set `retry.jitter` to spread retries, return `{ retry: { delay: '10m' } }` to choose a delay or `{ failed: { reason } }` to stop.

```sh
zirbana queue status queue:receipts production
zirbana queue dead queue:receipts production --key A-1
zirbana queue replay queue:receipts production --job "$JOB" --finished "$FINISHED"
```

Use `queue:receipts` for a named queue, `app:shop/queue:receipts` for a private one. Omit the environment for local use. `status` and `conflicts` can return results for some databases and failures for others. For a single database, use `--instance` and `--database` together. A change needs one destination.

- `status` shows ready, delayed, leased, suspended and dead jobs, outbox counts and the work and time left on draining workers
- `status --job UUID` reads one job in the receiving database. A missing row can mean its history expired
- `pause` stops new leases. Sends, schedules and running handlers continue. Use `pause --resume` to restart delivery
- `cancel --job UUID` ends an unfinished job. It cannot stop an outstanding supplier request

Exhausted attempts (`attempts`), permanent failure (`failed`), incompatible workflow history (`diverged`) and payloads that never matched the declared schema (`invalid`) produce dead letters. Each retains payload, headers, attempt count, any failure reason and any stream group and position.

Filter `dead` by `--key`, `--group` or `--cause`. Set `--limit` to change the page size from 100. Continue with `--after TIME/UUID` from the last row's RFC 3339 finish time and ID.

When present, `pending_effects` lists [external steps](#05-workflows) without a recorded result. Each has a step `name`, its own `key`, a `parent` for nested steps and any saved `receipt`. A supplier can finish a request before the worker saves a receipt. Replay a failed job with the same steps to look up those calls.

Cancelling a job with a pending effect leaves a dead letter under `dead --cause cancelled` with any previous failure reason. Its status remains `cancelled`. Release keeps the evidence and replay returns `unavailable`. Look up each request with its supplier by step key and any receipt. Reconcile the outcome before discarding that evidence or issuing a replacement.

From one row, pass `id` as `--job` and the full `finished` timestamp as `--finished`. A replayed job can fail again with the same ID and a new finish time. Actions for its earlier failure leave that later one alone.

- `release --job UUID --finished TIME` permits expiry after retention when no external step remains pending
- `replay --job UUID --finished TIME` resets attempts and keeps the job ID, recorded results and pending steps
- `discard --job UUID --finished TIME` deletes the dead letter and its steps, including evidence of unresolved requests

[Monitoring](observability.md#043-continuous_evaluation) can release a dead letter after one receiver accepts its firing alert. Replay returns `queued` on success, `key_in_use` for another job's reservation and `unavailable` for a missing or expired failure. Discard leaves supplier actions and the enqueue key's own expiry in place.

## [05]-[WORKFLOWS]

Handlers start from the beginning after retry, sleep or wait. Recorded operations return their results. Other code can run again. Choose how a step commits before calling a supplier or writing app rows.

```ts
await work(getReceipts(), async job => {
    const charge = await job.stepExternal('charge', findCharge, key => chargeOrder(job.payload, key));
    const approval = await job.wait(`approved ${charge.id}`, { timeout: '2d' });
    if (approval === 'timeout') return { failed: { reason: 'Nobody approved the charge' } };
    await job.sleep('1h');
    await job.step('mail', () => mailReceipt(charge, job.idempotencyKey('mail')));
});
```

- `step` saves a JSON result after the effect. An interruption before recording repeats the effect
- `idempotencyKey` derives a key from job ID and name alone
- `stepExternal` records a pending step with its own occurrence key before dispatch. On retry, `findCharge(key, receipt)` looks up earlier charges
- `stepInTransaction` commits app writes with a step result in the receiving database. Use `completeInTransaction` for writes that end the job

Return `{ result, receipt }` for a confirmed charge or `{ unknown: true, receipt }` while uncertain. Both receipts are optional. An unknown outcome saves any supplied receipt and fails the step. An interrupted dispatch can leave only the key. Return `'absent'` from lookup only when the supplier confirms another dispatch is safe.

You can call `stepExternal` inside `step` or `stepInTransaction`. Rolling back a transaction cannot undo a supplier request. Neither lookup nor dispatch can start another step. A successful lookup can skip dispatch entirely, so put any follow-up work in the parent.

During a drain, `stepExternal` can record a result but skips new dispatches. A request already sent can still succeed after cancellation. Use a supplier that can find a charge by key or suppress a repeated call. A new job for the same order gets a new step key. To cover resubmissions, record one charge per order in app data and reconcile with the supplier before issuing another.

Step identity includes job, parent step, operation kind, name and occurrence among siblings of that kind and name. Independent steps can run concurrently. Reading a recorded parent skips its children.

Each worker waits for the SDK to decode each recorded result, including a replayed result or one read after a transaction commits. A failed read, effect, write or decode leaves that operation unfinished for the attempt. Catching the error cannot make the worker accept a new sibling, record the parent's result, suspend or complete successfully. Siblings already running can still finish. Return expected failures as values.

Call `sleep` and `wait` outside steps. Both wait for earlier steps to finish, then suspend without using an attempt or holding a slot. The first `signal(transaction, queue, name, payload)` for a name can answer more than one wait, whether those waits start before or after the signal. Use a distinct name per order. A forwarded signal returns zero and must arrive before the deadline. Streams refuse signals.

### [05.1]-[CHANGING_WORKERS]

Keep call order stable for repeated names. A new step cannot take the name of an unread pending effect from an earlier attempt. Renaming a step can run a new effect before completion discovers unread records. Completing with unread top-level records produces `diverged`. Restore code that reads the old records before replay.

Set `version` on every worker during a rollout. Workers prefer the newest live version for new work, ordered by each version's first lease request. An older worker that pauses and returns keeps its place. After a rollback the older version takes new work once the newer one is gone. Recording an operation binds the run to its worker version while that version remains present. Keep older workers for unfinished runs, including suspended jobs. After their last lease expires another version can take over.

`queue version` reserves the next lease of each started, unfinished job for a compatible worker version. Current leases and recorded results stay intact. If that version has no worker, jobs wait. For streams, include `--group` with its full name from `status`.

```sh
zirbana queue version queue:receipts production --worker-version v2
zirbana queue version app:shop/stream:events production --group shop/thumbnails --worker-version v2
```

## [06]-[SCHEDULES]

Use `schedules: [{ name: 'digest', cron: '0 4 * * * [Europe/Vienna]' }]` in `work` options. For a scheduled process without a queue, see [processes](processes.md#041-scheduled_and_requested_runs).

Workers enqueue scheduled jobs using database time. Replicas sharing a queue and schedule name advance one cursor and must agree on its expression. Changing the expression keeps that cursor. Renaming starts a new one. Allow a UTC timestamp string in the payload type. Named schedules also set a `schedule` header. Concurrent workers can start a job before the previous occurrence ends.

- `missed: 'newest'` sends only the latest missed occurrence and is the default
- `'all'` sends each occurrence since the last recorded one. A new name starts at its latest past occurrence
- `'skip'` skips occurrences through worker startup. Stopping workers leaves already queued jobs in place

After [`fork`](../../crates/messaging/jobs/README.md#042-copies) a copied database sends no scheduled jobs, so a nightly charge runs in the original alone. `run_schedules` turns them on in the copy, from their next time.

Five cron fields use UTC unless a zone follows. A fixed hour and minute run once at a repeated time and at the first valid time after a gap. Lists, ranges, steps and wildcards in either field skip gaps and run on both passes. Append `no-wildcard` after the zone to treat lists and ranges as fixed, or `all` to treat every time as fixed.

## [07]-[STREAMS]

Declare `events: stream({ retention: '30d' })` in Shop's `resources`. Only Shop publishes and reads these records. They live in a separate database. Shop publishes through its sole PostgreSQL request, `db`. If more than one request exists, select `database` for transactional publishing. Without a selected database, send directly to the stream store.

```ts
await send(transaction, getEvents(), { order: id, state: 'paid' }, { key: id });

await subscribe(getEvents(), 'thumbnails', async (record, signal) => {
    await render(record.payload, signal);
}, { from: 'end' });
```

Each group shares deliveries among its workers with the same retry, step and dead-letter rules as queues. A new group reads from the oldest retained position by default. Use `from` to choose `'start'`, `'end'` or a position. An existing group continues at its saved position.

Stream storage orders each append batch by send time and ID. Concurrent transactions can commit in a different order. Serialize business updates before publishing when that order matters. Stream keys order deliveries within a group. They allow duplicates. Streams take neither `delay` nor `keyRetention`.

Unfinished records block later records of the same key. A dead letter lets them pass, so replay can run an earlier effect after a later one. Records of one key never run at once, so a replayed one waits for the one that runs. At `entriesPerPartition` positions beyond its oldest unfinished delivery, a group stalls for every key. The default is 200,000.

### [07.1]-[READERS_BEHIND]

`zirbana queue status app:shop/stream:events production` reports lag, next position, oldest unfinished delivery, blockage and dropped records. A group counts expired positions as it skips them. Gaps count toward the limit from the oldest unfinished delivery, so a group can stall before it reaches the next retained record. Handlers receive positions without a separate gap event. Keep records long enough for outages and catch-up. Expiry continues even while a group is blocked.

Pause the stream and let handlers finish before moving one group. Copy its full name from `status`. SDKs prefix group names with the app.

```sh
zirbana queue seek app:shop/stream:events production --group shop/thumbnails --position start
```

Seek accepts `start`, `end` or a position. It deletes all unfinished deliveries of that group and replaces history from that position onward, including steps and released dead letters. Seeking forward can skip work. Seeking back can repeat effects.

Moving the group returns `busy` while any delivery holds a lease or lock or awaits an external result. In the range being replaced, an unreleased dead letter or one with a pending effect returns `held_dead_letters`. [Resolve cancelled requests](#04-retries_and_dead_letters) with the supplier before discarding those dead letters. For failed jobs with pending calls, replay and resume delivery with `queue pause --resume`. Let compatible workers finish, then pause again before seeking.

## [08]-[RETENTION_AND_REMOVAL]

Workers clean up in batches. Queue and stream `retention` default to seven days.

| [INDEX] | [STORED]                   | [ELIGIBLE_FOR_REMOVAL]                                                |
| :-----: | :------------------------- | :-------------------------------------------------------------------- |
|  [01]   | Completed or cancelled job | With no pending effects, after `retention` or one minute for streams  |
|  [02]   | Dead letter and steps      | After `retention` from finish, once released with no pending effects  |
|  [03]   | Signal                     | After `retention` unless unfinished or failed jobs still need it      |
|  [04]   | Stream record, even unread | After `retention` from send or earlier in full partitions over `size` |
|  [05]   | Accepted outbox message    | After destination `retention` from acknowledgment                     |
|  [06]   | Receipt at receiver        | Once the sender reports pruning through that position                 |

Unfinished jobs persist. Signal cleanup extends retention when any unfinished or failed job on the queue arrived by the signal's expiry, even when that job never waited for the signal.

Stream cleanup trims expired records from the start of the open partition. It drops a full partition once every record expires or the partition and all newer ones together exceed `size`. Shortening `retention` or imposing a smaller stream `size` can delete stored data. Plans mark those changes `data: deleted`.

Pending outbox messages wait for delivery and [conflicts](#021-messages_set_aside) for resolution. Each acknowledgment keeps the destination's retention at acceptance. An open send transaction can delay pruning for its queue. Receipts suppress repeats with matching IDs and content. After pruning, a replay without a matching receipt at or below the reported position becomes a conflict.

Before cutover, [recovery](backup-and-movement.md#05-recovery) compares each proposed database with the serving one and each affected sender with its receiver. Beyond the positions already pruned, receipts need matching outbox positions and acknowledged sends need receipts. A missing position can block recovery even when the latest positions agree. Matching positions cannot establish that message contents, app rows or supplier effects agree. Restoring a sender can lose app rows while jobs survive elsewhere. Restoring a receiver can rerun jobs completed after capture.

Withdraw senders first. Keep receivers running until pending jobs finish. Retired queues refuse new sends and keep stored work. Declaring the same name resumes what remains. A retired schedule can advance without creating a job.

If an outbox still needs an undeclared destination, its server stays up for delivery. The next complete `apply` after delivery can stop it. Set-aside messages alone do not keep it running. Resolve conflicts before removing their destination.

Changing queue kind or destination can require emptying the old store. Drain jobs, resolve dead letters and wait for signals, key reservations and receipts to clear. For group deletion and a lost destination, see [Rust and SQL operations](../../crates/messaging/jobs/README.md#041-operator).

## [09]-[LANGUAGES]

Update worker SDKs with the engine that installs the `jobs` schema on `apply`. Running jobs can repeat during an upgrade.

[TypeScript](../../sdks/typescript/zirbana/README.md) takes a transaction factory. [Python](../../sdks/python/zirbana/README.md) and [C# workers](../../sdks/dotnet/Zirbana.Engine/README.md) open a transaction on the app's connection. [C# sending](../../sdks/dotnet/Zirbana/README.md) works without a worker. [Rust](../../crates/messaging/jobs/README.md) uses the worker pool. After a lost commit reply, these worker APIs read back the step result or completion. If that read also fails, treat the commit as unknown.

Other languages can call `jobs.send` and `jobs.signal` from a PostgreSQL transaction and handle deliveries over the [worker protocol](../../crates/messaging/jobs/README.md#05-other_languages).

## [10]-[NOT_BUILT]

- Cross-machine delivery needs reachable endpoints for recorded database identities
- Moves must preserve receipts, schedules, retries, workflow records and reader positions
- Version changes need counts of open runs by version so deployments can retain old handlers for suspended work
- Separate customer concurrency, rate and priority from worker slots so a single backlog cannot hide another customer's eligible jobs
- Preserve a job deadline across retries and worker changes to distinguish an expired wait from an attempt timeout
- Child workflows need an identity derived from parent job and step to recover an interrupted start and a policy for children when their parent ends
- Shared streams need producer and reader grants. Record lost ranges so readers can stop or rebuild after loss
- Table change streams need a consistent snapshot, a matching WAL position and durable downstream progress before acknowledging changes
- Broker delivery begins after an outbox commit
- Suppliers must state their limits on duplicate suppression, delay, replay and retained failure evidence
