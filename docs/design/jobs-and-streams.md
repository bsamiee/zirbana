# [JOBS_AND_STREAMS]

Queues assign jobs to workers. Streams retain records for independent groups of readers. Both use PostgreSQL 19 and accept sends in an app transaction.

## [01]-[DECLARATION]

Shop sends a receipt job for each order. Mail receives it in a worker process.

```ts
import { app, backend, node, postgres, queue, receive } from 'zirbana';

const receipts = queue('receipts', { keep: '30d' });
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
- `message` declares a shared JSON Schema for generated readers. `send` and workers [check each payload](#031-payloads) against it
- SQL accepts any JSON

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

`deadline` limits a job from its send, over all attempts, sleeps and waits. Past it the job ends as a dead letter with the cause `expired`, also in a paused queue. A replay starts the same length again.

For separate databases, the `outbox-relay` on the machine of the sending one forwards committed messages, counting time in transit toward any delay. The receiving database can stand on [another machine](#023-between_machines). Local `up` runs the relay for its session. After local `apply`, messages wait for `up`.

### [02.1]-[MESSAGES_SET_ASIDE]

Destination outages delay messages to the affected destination while others continue. After an outage of any length the relay reaches the destination within 30 seconds. Persistent refusals are repeated ever less often, at least each hour. After fixing a login, use `zirbana daemon restart daemon:outbox-relay production` to retry immediately.

Relays set aside a message when the receiver refuses it, remembers different content for its ID or already pruned its receipt position. Later messages can pass it. Read the original payload and any refusal at the sender.

```sh
zirbana queue conflicts queue:receipts production
zirbana queue resolve queue:receipts production --message "$MESSAGE" --resolution requeue
```

`conflicts` returns up to 100 messages per sending database unless you set `--limit`. A cursor requires one sender. If more than one matches, select a sender with `--database main/shop_db`. Continue with `--after` and the last `TIME/UUID` of that sender, under which the message was listed.

Select that same sender for `resolve`. Before choosing `requeue`, find out whether the receiver already acted on the message. A new ID and position can repeat an earlier effect. Use `discard` after replacing an invalid message from the app. Both return `false` once that ID leaves the conflict list.

### [02.2]-[IDENTITY_AND_RESTORES]

Every database has an identity, and each sender records that of its receiver at their first exchange. Promoted standbys keep it. Databases that were forked, created again or reached at a former address have another one, so they get no message, also in the middle of a session.

Queues that moved know their former homes. A sender that was away during the move is told the present home by the former one, and follows with its outbox. It also follows when its old name leads to the present home.

Senders keep acknowledged messages for as long as their receiver can be restored, and receipts for their own archives last by the same rule. After a restore of either side, relays send again what the receiver lost, judged by queue, and nothing it has a receipt for. Senders that lost their last commits, as after a failover, go on above the numbers their receiver has seen. Standbys accept nothing until they are promoted. The receiver still knows the numbers it accepted and the sender lost.

Transit counts toward delays and deadlines. Signals keep the time at which they were sent, so one sent before the deadline of a `wait` counts after an outage too.

For each destination one relay delivers at a time. When it loses its path there, a relay on another machine takes that destination over. The [comparison before a restore](../../crates/messaging/jobs/README.md#045-restores) lists what cannot be repaired.

### [02.3]-[BETWEEN_MACHINES]

Shop and Mail can stand on different machines, and declaring the queue is enough. The relay beside Shop's database signs in to the one of Mail over a [private path](networks.md#04-private_paths).

- Plans list the way of each `daemon:outbox-relay` to the servers it delivers to, and whether it is encrypted
- Plans refuse the queue where no network or mesh connects both machines, and name them
- Mail's firewall opens the port of its server for the machine of the relay alone
- `apply` dials the ways from that machine and takes the first that answers. An open one never stands in for an encrypted one
- Orders commit while the machines are apart, and wait in Shop's outbox
- `queue status` says for each outbox whether a relay delivers from it, and how long its oldest message waits
- Mail's machine has a relay of its own. It delivers nothing, and removes what the queues there have kept for their time
- `daemon status daemon:outbox-relay production` shows the relay on each machine
- [Rotations](security.md#041-rotation) of Mail's server give the new login to the relay beside Shop too

| [INDEX] | [CHANGE]                       | [RELAY_BESIDE_SHOP]                                                           |
| :-----: | :----------------------------- | :---------------------------------------------------------------------------- |
|  [01]   | Loss of Mail's machine         | Goes on trying while messages wait                                            |
|  [02]   | Restore on its replacement     | Stops for the exchange, then sends what the archive lacks to the new address  |
|  [03]   | Another address of the machine | Follows with the next `apply`, and the plan lists it                          |
|  [04]   | Loss of Shop's machine         | Comes back with Shop's database, whose outbox is as old as its archive        |
|  [05]   | Withdrawal of the queue        | Delivers what is left. The next `apply` after that removes its unit and files |

After a withdrawal, a missing way to the receiver holds nothing up. The plan names both databases, and the messages stay in the outbox.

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
- Timeouts signal cancellation. The worker accepts an outcome during `gracePeriod` (eight seconds by default), then retries an unfinished attempt
- Deadlines do the same, and end the job in place of a retry
- Last attempts of a job leave the cause `expired`, not `attempts`, when they end past the deadline by the clock of the database
- Database outages can delay completion or renewal. After lease expiry another worker can take over, counting a new attempt
- Draining stops new leases and schedules. A timeout during the drain cannot extend its deadline
- SDK handlers get no notice of a drain. They have `gracePeriod` to finish, and the drain cancels them only after it
- For a longer wait use `sleep` or `wait`, which suspend the job and let the draining worker go

On SIGTERM let the worker drain. After `gracePeriod`, a confirmed release restores the attempt. An attempt that timed out by the drain deadline counts toward the retry limit even when the drain cuts its grace period short. Allow another lease for settlement in [`keep.stop.within`](processes.md#03-handover). Default worker settings can need 38 seconds. The worker reports any deliveries still awaiting confirmation. They can run again.

### [03.1]-[PAYLOADS]

Declare `message` with the JSON Schema that your own tool writes: `schemars`, Pydantic, Zod or `JsonSchemaExporter` of .NET. Generated readers carry it unchanged, and each language gets [types](../../crates/definition/configuration/README.md#04-messages) from it.

SDKs check a payload against the declared `message` in `send`, as it is written to JSON. One that does not match throws with its path and the broken rule, such as `payload/lines/0: "sku" is a required property`, and PostgreSQL never sees it.

Senders and workers read the same document as JSON Schema Draft 2020-12, each through a maintained validator: `jsonschema` in Rust and for every worker, `jsonschema-rs` in Python, `Corvus.Text.Json` in .NET and `ata-validator` in TypeScript. They answer alike and word the reason in their own way. None of them loads a schema from elsewhere.

- `format` and `contentEncoding` annotate and refuse nothing. State `pattern` for text that has to have a form
- Keywords the draft lacks, such as `x-table` of your tool, stay in the schema and refuse nothing. A misspelled keyword does the same
- Integers of 64 bits are exact in workers, Python and .NET. JavaScript compares `number`, so its senders can pass one beyond 2^53 that workers refuse
- Workers compare larger integers and fractions as doubles, `multipleOf` by the decimal they print as, and take no number beyond a double's range
- Payloads can nest 127 levels deep. Workers and Rust handlers read no deeper JSON, so `send` refuses it in every language in place of a dead letter

Workers check again before a handler sees the payload, as messages wait across deployments and SQL accepts any JSON. One that does not match counts as a failed attempt and is retried, as a newer worker may already know it. Reason and logs name the path and the broken rule and leave out the value. After the last attempt it becomes a dead letter with the cause `invalid`.

Senders and receivers deploy at different times. Declare a new field as optional first and require it once every sender writes it. Messages sent before that fail on the new worker. Correct the declaration, deploy the receiver and replay them. Schedules send their due time as text, so workers with `schedules` refuse to start when `message` allows no text.

## [04]-[RETRIES_AND_DEAD_LETTERS]

Throwing an error retries the job. Workers allow five attempts by default with waits of 1, 2, 4 and 8 seconds. Backoff doubles from `retry.initial` to `retry.cap` (five minutes). Set `retry.jitter` to spread retries, return `{ retry: { delay: '10m' } }` to choose a delay or `{ failed: { reason } }` to stop.

```sh
zirbana queue status queue:receipts production
zirbana queue dead queue:receipts production --key A-1
zirbana queue replay queue:receipts production --letter "$LETTER"
```

Use `queue:receipts` for a named queue, `app:shop/queue:receipts` for a private one. Omit the environment for local use. `status` and `conflicts` can return results for some databases and failures for others. For a single database, use `--database main/shop_db`. A change needs one destination.

- `status` shows ready, delayed, leased, suspended and dead jobs, and each worker with its process, release and the work and time left while it drains
- `openWork` in it counts unfinished runs by worker version, with the processes and releases that can take them
- `outboxes` in it names each destination with waiting and conflicting messages, and whether a relay is connected for it
- Conflicts stay in it after their queue moved into the database of the sender
- `moving` in it shows an open move with both databases and its stage
- `job --job UUID` reads one job in the receiving database. A missing row can mean its history expired
- `pause` waits for leases under way, and none follows. Sends, schedules and running handlers continue. Use `pause --resume` to restart delivery
- `cancel --job UUID` ends an unfinished job. It cannot stop an outstanding supplier request

Exhausted attempts (`attempts`), permanent failure (`failed`), a deadline that passed (`expired`), incompatible workflow history (`diverged`) and payloads that never matched the declared schema (`invalid`) produce dead letters. Each retains payload, headers, the number of attempts that began, any failure reason and any stream group and position.

Filter `dead` by `--key`, `--group` or `--cause`. Each letter is listed under its `TIME/UUID`, the time it finished and the ID of its job. Set `--limit` to change the page size from 100, and continue with `--after` and the last one.

When present, `pending_effects` lists [external steps](#05-workflows) without a recorded result. Each has a step `name`, its own `key`, a `parent` for nested steps and any saved `receipt`. A supplier can finish a request before the worker saves a receipt. Replay a failed job with the same steps to look up those calls.

Cancelling a job with a pending effect leaves a dead letter under `dead --cause cancelled` with any previous failure reason. Its status remains `cancelled`. Release keeps the evidence and replay returns `unavailable`. Look up each request with its supplier by step key and any receipt. Reconcile the outcome before discarding that evidence or issuing a replacement.

Pass that `TIME/UUID` as `--letter`. A replayed job can fail again with the same ID at another time. Actions for its earlier failure leave that later one alone.

- `release` permits expiry after retention when no external step remains pending
- `replay` resets attempts and keeps the job ID, recorded results and pending steps
- `discard` deletes the dead letter and its steps, including evidence of unresolved requests

[Monitoring](observability.md#043-continuous_evaluation) can release a dead letter after one receiver accepts its firing alert. Replay returns `queued` on success, `key_in_use` for another job's reservation and `unavailable` for a missing or expired failure. Discard leaves supplier actions and the enqueue key's own expiry in place.

## [05]-[WORKFLOWS]

Handlers start from the beginning after retry, sleep or wait. Recorded operations return their results. Other code can run again. Choose how a step commits before calling a supplier or writing app rows.

```ts
await work(getReceipts(), async function* (job) {
    const charge = await job.stepExternal('charge', findCharge, key => chargeOrder(job.payload, key));
    const approval = yield* job.wait(`approved ${charge.id}`, { timeout: '2d' });
    if (approval === 'timeout') return { failed: { reason: 'Nobody approved the charge' } };
    yield* job.sleep('1h');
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

Step identity includes job, parent step, operation kind, name and occurrence among siblings of that kind and name. Independent steps can run concurrently. In Rust they run in branches that each count their own steps. SDKs count in the order of the calls. Reading a recorded parent skips its children.

Each worker waits for the SDK to decode each recorded result, including a replayed result or one read after a transaction commits. A failed read, effect, write or decode leaves that operation unfinished for the attempt. Catching the error cannot make the worker accept a new sibling, record the parent's result, suspend or complete successfully. Siblings already running can still finish. Return expected failures as values.

Call `sleep` and `wait` outside steps. A handler that pauses is an async generator in TypeScript and an async iterator in C#, so its worker ends it at the pause: `finally` runs, `catch` and the code behind do not. A step that fails beside the pause fails it, and reaches the handler there alone. Neither language can write a pause inside the effect of a step. Both wait for earlier steps to finish, then suspend without using an attempt or holding a slot. The first `signal(transaction, queue, name, payload)` for a name can answer more than one wait, whether those waits start before or after the signal. Use a distinct name per order. A forwarded signal returns zero and must arrive before the deadline. Streams refuse signals.

### [05.1]-[CHANGING_WORKERS]

Keep call order stable for repeated names. A new step cannot take the name of an unread pending effect from an earlier attempt. Renaming a step can run a new effect before completion discovers unread records. Completing with unread top-level records produces `diverged`. Restore code that reads the old records before replay.

Set `version` on every worker during a rollout. New jobs go to any worker, whatever its version. Recording an operation binds the run to the version of its worker. While a worker of that version lives, no other version takes the run. Keep older workers for unfinished runs, including suspended jobs. Once the last of them is gone and its lease over, any worker can take these runs.

Each worker states its version and its origin, the process and release it belongs to. A release marks the origins that leave. Their workers take only runs and jobs that no live worker that stays could take, and a copy that restarts keeps the mark. Open work is counted by version with the origins that can finish it, or the last one when none lives, so a suspended run names the release it needs even after its process was scaled to zero. See [the Rust operations](../../crates/messaging/jobs/README.md#022-changing_workers).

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

Declare `events: stream({ keep: '30d' })` in Shop's `resources`. Only Shop publishes and reads these records. They live in a separate database. Shop publishes through its sole PostgreSQL request, `db`. If more than one request exists, select `database` for transactional publishing. Without a selected database, send directly to the stream store.

`instance('stream', 'events', { serves: [shop] })` gives the streams of Shop a PostgreSQL server of their own. Its database stays where it is.

```ts
await send(transaction, getEvents(), { order: id, state: 'paid' }, { key: id });

await subscribe(getEvents(), 'thumbnails', async (record, signal) => {
    await render(record.payload, signal);
}, { from: 'end' });
```

Each group shares deliveries among its workers with the same retry, step and dead-letter rules as queues. A new group reads from the oldest retained position by default. Use `from` to choose `'start'`, `'end'` or a position. An existing group continues at its saved position.

Stream storage orders each append batch by send time and ID. Concurrent transactions can commit in a different order. Serialize business updates before publishing when that order matters. Stream keys order deliveries within a group. They allow duplicates. Streams take neither `delay`, `deadline` nor `keyRetention`.

Unfinished records block later records of the same key. A dead letter lets them pass, so replay can run an earlier effect after a later one. Records of one key never run at once, so a replayed one waits for the one that runs. At `entriesPerPartition` positions beyond its oldest unfinished delivery, a group stalls for every key. The default is 200,000.

### [07.1]-[READERS_BEHIND]

`zirbana queue status app:shop/stream:events production` reports lag, next position, oldest unfinished delivery, blockage and dropped records. A group counts expired positions as it skips them. Gaps count toward the limit from the oldest unfinished delivery, so a group can stall before it reaches the next retained record. Handlers receive positions without a separate gap event. Keep records long enough for outages and catch-up. Expiry continues even while a group is blocked.

Pause the stream and let handlers finish before moving one group. Copy its full name from `status`. SDKs prefix group names with the app.

```sh
zirbana queue seek app:shop/stream:events production --group shop/thumbnails --position start
```

Seek accepts `start`, `end` or a position. It deletes all unfinished deliveries of that group and replaces history from that position onward, including steps and released dead letters. Seeking forward can skip work. Seeking back can repeat effects.

Moving the group returns `busy` while any delivery holds a lease or lock or awaits an external result. In the range being replaced, an unreleased dead letter or one with a pending effect returns `held_dead_letters`. [Resolve cancelled requests](#04-retries_and_dead_letters) with the supplier before discarding those dead letters. For failed jobs with pending calls, replay and resume delivery with `queue pause --resume`. Let compatible workers finish, then pause again before seeking.

### [07.2]-[LIVE_READING]

Servers that push records to browsers read a stream without a group and without a lease. The cursor of a client is text for `Last-Event-ID` that nobody takes apart. It names the generation of the stream, a position and the record there. A stream that is made again or forked begins a new generation. A move and a restore in place keep it, but a restore can give positions to other records, and the record in the cursor shows that. Its client then goes on with the first record it has not seen.

One statement decides whether a cursor still reaches the next record, and reads the page. Records that expired unread come back as a gap with their number and the cursor to go on from. Readers follow the notifications that wake workers. One that meets an append still running waits for it, so no record is passed over in silence.

`records` of the SDKs gives each reader every record, with gaps and keepalives between them. Each item has a `cursor` for the client to come back with, to whichever copy or release answers.

- Gaps stand for records that are gone. They count them, unless the stream was made again, forked or restored in place
- Keepalives come after 15 seconds without another item unless the app states a time, and at once while there is no record yet
- Apps send something at a keepalive, as a dead connection shows only when a server writes to it

Without a cursor, reading begins at the end, the start or a position. `stream_cursor` takes one before a page reads its rows, so nothing between page and connection is lost. It has a transaction of its own, as storing what was sent holds up all other readers until the commit. Readers of a program listen over one session on `url` per stream, as a pooler in transaction mode passes no notification. A lost session ends them with the error of the driver.

Readers go on until the program ends them, and a server that waits for its open responses would wait for theirs. `records` therefore takes the stop of the program as workers do. The loop then ends without an error, the response closes, and the browser [comes back](processes.md#033-live_clients) to a copy that serves.

## [08]-[RETENTION_AND_REMOVAL]

Workers clean up in batches. `keep` of a queue or stream defaults to seven days.

| [INDEX] | [STORED]                   | [ELIGIBLE_FOR_REMOVAL]                                          |
| :-----: | :------------------------- | :-------------------------------------------------------------- |
|  [01]   | Completed or cancelled job | With no pending effects, after `keep` or one minute for streams |
|  [02]   | Dead letter and steps      | After `keep` from finish, once released with no pending effects |
|  [03]   | Signal                     | After `keep` unless unfinished or failed jobs still need it     |
|  [04]   | Stream record, even unread | After `keep` from send, or earlier as the oldest beyond `size`  |
|  [05]   | Accepted outbox message    | After destination `keep`, and once neither side can lose it     |
|  [06]   | Receipt at receiver        | Once the sender reports pruning through that position           |

Unfinished jobs persist. Signal cleanup extends retention when any unfinished or failed job on the queue arrived by the signal's expiry, even when that job never waited for the signal.

Stream records expire from the oldest on, in batches, beside readers, senders and an open dump. Beyond `size`, which counts payloads and headers, the oldest go early. The newest record always stays. New records use the space again after a vacuum, and [maintenance](postgresql.md#051-maintenance) gives the rest back to the disk. Shortening `keep` or imposing a smaller stream `size` can delete stored data. Plans mark those changes `data: deleted`.

Pending outbox messages wait for delivery and [conflicts](#021-messages_set_aside) for resolution. Raising the retention of a queue also keeps messages acknowledged before. An open send transaction can delay pruning for its queue. Receipts suppress repeats with matching IDs and content. After pruning, a replay without a matching receipt at or below the reported position becomes a conflict.

Before cutover, [recovery](backup-and-movement.md#05-recovery) compares each affected sender with its receiver and each queue with its present home. It refuses an archive when a sender deleted messages the archive lacks, when the archive would repeat messages whose receipts are gone, or when it would bring back a queue that moved. It also refuses one from before a queue came home from another database, which took jobs of its own meanwhile. Matching positions cannot establish that app rows or supplier effects agree. Restoring a sender can lose app rows while jobs survive elsewhere. Restoring a receiver can rerun jobs completed after capture.

Withdraw senders first. Keep receivers running until pending jobs finish. Retired queues refuse new sends and keep stored work. Declaring the same name resumes what remains. A retired schedule can advance without creating a job.

If an outbox still needs an undeclared destination, its server stays up for delivery. The next complete `apply` after delivery can stop it. Set-aside messages alone do not keep it running. Resolve conflicts before removing their destination.

When a database is gone for good, `zirbana queue forget queue:receipts production` gives it up. Senders keep what still waits for it and send it to the present home with the next `apply`. An open move whose other database is gone ends at the one that is left. If the server of the lost database is still recorded and does not answer, name that database with `--database`. One that answers is never given up.

Changing the kind of a queue, or its database without a move, can require emptying the old store. Senders that never met their receiver change it freely, with what waits. Drain jobs, resolve dead letters and wait for signals, key reservations and receipts to clear. For group deletion and a lost destination, see [Rust and SQL operations](../../crates/messaging/jobs/README.md#041-operator).

### [08.1]-[MOVES]

Queues and streams move between databases with everything they hold: unfinished jobs with attempts and delays, workflow steps, keys, schedules, signals, receipts, records and positions of consumer groups. Nothing that was accepted before runs again.

| [INDEX] | [STAGE]  | [SOURCE]                              | [TARGET]                          |
| :-----: | :------- | :------------------------------------ | :-------------------------------- |
|  [01]   | Reserved | Serves workers and senders            | Reserved for this source          |
|  [02]   | Closing  | Finishes running handlers             | Reserved                          |
|  [03]   | Frozen   | Keeps contents, holds new sends back  | Reserved                          |
|  [04]   | Copied   | Frozen                                | Accepts messages, gives no leases |
|  [05]   | Released | Sends to the target, contents deleted | Accepts messages, gives no leases |
|  [06]   | Open     | Sends to the target                   | Workers lease, `paused` as before |

Both databases together say where a move is, so any process can finish an interrupted one, and concurrent processes meet on the same reservation. Before the target opens, each sender within reach turns to it with its outbox, and what waited there arrives before the first lease. Senders out of reach follow by their relays, as after any other outage. No move begins while a database does not answer that could store the queue.

- Closing queues give no new lease and accept messages. Running handlers settle as usual
- Moves wait for these handlers up to a time you give, then tell whose leases are left
- Relays of the senders keep running and take turns with the move
- Expired leases end with the freeze, so a late worker settles nothing
- Before the contents arrive, giving up returns the queue with all that waited. Afterwards the move can only be finished
- Delays and deadlines run on by the clock of the target
- Shorter retention at the target can delete history. A review before the move counts it, with live leases and obstacles
- Contents leave the source once the standbys of the target have them, and the copy begins once those of the source have the freeze
- So a failover of either side finds a move that can go on. A former home that comes back frozen gives up its copy
- After the release only the target has the contents
- When one of both databases is lost for good, the other one ends the move alone
- Homes keep receipts of what they sent themselves, as of any other sender, so an archive from before the move repeats nothing

`apply` moves a queue or stream when its definition names another receiver, database or server. A stream, and a queue with a database of its own, goes to the same database on the new server. Before you confirm, the plan shows both databases, what the queue holds, what a shorter `keep` or smaller `size` deletes and the handlers it waits for. It refuses a move with an obstacle and says how to clear it.

- Senders go on. What they send while the queue closes arrives at its new home before the first job there runs
- `apply` waits for running handlers and names them, then releases the receiving apps with the new connection
- Interrupted moves go on with the next `apply`, also when a server did not answer
- Moves that fail for another reason are taken back, and the queue works on at its former home until the next `apply` begins them anew
- Once the contents arrived, a move is no longer taken back. The next `apply` finishes it
- When the definition changes during a move, `apply` takes the open one back or finishes it, then moves the queue to its declared home
- Withdrawing a queue during its move ends that move too
- Servers that left the definition run until their queues are at the new home and their outbox is empty
- `queue status` shows an open move with both databases and its stage. Other commands find the queue where it is
- Databases a stream leaves at its former server go with the next complete `apply` that finds nothing in them. Tables of an app keep them

[`Move`](../../crates/messaging/jobs/README.md#044-moves) does this between any databases with the job schema.

### [08.2]-[STREAM_STORAGE]

All streams of a database share one table. Until 31 December 2026, each had partitions of 200,000 records that left with a `DROP TABLE`. Both layouts then took the same loads in turns on PostgreSQL 19 with 8 GiB of memory:

| [INDEX] | [LOAD]                                       | [MEASURE]                      | [ONE_TABLE]      | [PARTITIONS]     |
| :-----: | :------------------------------------------- | :----------------------------- | :--------------- | :--------------- |
|  [01]   | 20,000 records a second, 20 million kept     | CPU per million records        | 94 s             | 96 s             |
|  [02]   | Same                                         | WAL per million records        | 2.0 GB           | 1.3 GB           |
|  [03]   | Same                                         | Largest size                   | 9.9 GB           | 8.1 GB           |
|  [04]   | 20,000 records a second, kept for one minute | WAL per million records        | 1.7 GB           | 1.3 GB           |
|  [05]   | Same                                         | Largest size                   | 1.2 GB           | 0.6 GB           |
|  [06]   | Same                                         | Slowest append in 200 seconds  | 0.5 s            | 0.3 s            |
|  [07]   | 100,000 records a second offered             | Stored per second in each turn | 41,000 to 53,000 | 37,000 to 50,000 |

One table stays, as rate and CPU are the same and its costs have another remedy:
- Deletes take 54 bytes of WAL per record and the index 28. The rest is full pages, which PostgreSQL writes at the first change after a checkpoint
- Servers of the engine compress these pages with `zstd`. In a trial, that took one table from 2,401 to 1,505 bytes per record
- Dead records wait for autovacuum, which starts at one fifth of the table. They were 10% of 20 million records on average and 20% at most
- After a shorter `keep`, `REPACK` cut 10.5 GB to 0.6 GB in 32 seconds. Beside 20,000 records a second, sends waited up to 20 seconds for its WAL

Partitions would take 122 more lines and these rules:
- Appends create tables, so they run with the rights of the schema's owner
- Partitions leave through a session of the owner, outside a transaction. Workers without these rights leave them to a relay
- Plans can be older than a partition whose rows they see. Each read has to look for the partition first
- Streams return to a former home once the owner has removed their former partitions there

Earlier comparisons contradicted each other, and the layout changed with each of them on the same day. Their sessions had planned beside an empty buffer, so a flood read every waiting record until the next autovacuum, in both layouts. Compare CPU and WAL per record beside the rate, in sessions that planned before the flood began.

## [09]-[LANGUAGES]

Update worker SDKs with the engine that installs the `jobs` schema on `apply`. Running jobs can repeat during an upgrade.

[TypeScript](../../sdks/typescript/zirbana/README.md) takes a transaction factory. [Python](../../sdks/python/zirbana/README.md) and [C# workers](../../sdks/dotnet/Zirbana.Engine/README.md) open a transaction on the app's connection. [C# sending](../../sdks/dotnet/Zirbana/README.md) works without a worker. [Rust](../../crates/messaging/jobs/README.md) uses the worker pool. After a lost commit reply, these worker APIs read back the step result or completion. If that read also fails, treat the commit as unknown.

Other languages can call `jobs.send` and `jobs.signal` from a PostgreSQL transaction and handle deliveries over the [worker protocol](../../crates/messaging/jobs/README.md#05-other_languages).

## [10]-[NOT_BUILT]

- Once an app in a cluster alone withdraws a queue, nothing relays what its [hosted database](postgresql.md#063-queues_and_streams) still owes
- Messages of such a queue stay in the outbox of the app and go on once the queue is declared again
- Rotations leave the login of a relay at a supplier as it is, and no record says which machines relay for a hosted server
- Rotations change the login of a relay together with the administrator of a server the engine runs
- Separate customer concurrency, rate and priority from worker slots so a single backlog cannot hide another customer's eligible jobs
- Child workflows need an identity derived from parent job and step to recover an interrupted start and a policy for children when their parent ends
- Shared streams need producer and reader grants
- Table change streams need a consistent snapshot, a matching WAL position and durable downstream progress before acknowledging changes
- Broker delivery begins after an outbox commit
- Suppliers must state their limits on duplicate suppression, delay, replay and retained failure evidence
