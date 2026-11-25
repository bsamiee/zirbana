# [WORK_MODEL]

Design of background work as one form for a company built from nothing, third round: where a queue, a stream, a schedule, and durable steps sit, what a consumer writes for each, and what the worker's PostgreSQL and Valkey stores hold. This round answers four second rounds by another runner (`behind/second-round-work-model.md` and `behind/second-round-queue-model.md`, each `overturn`; `behind/second-round-work-tools.md`, `fix`; `behind/second-round-shape-whole.md`, `overturn` on cross-database delivery) and faults F1 to F3 of `behind/second-round-s2-gaps.md`, each fault landed or refused in section 05.1. Specs and code were read at `BASE` `1dd4670`, and `HEAD` `86e34cf` changed no decision this file amends. Every file of `READS` was committed before this round began but `behind/second-round-shape-whole.md`, which sat uncommitted in the checkout and was read whole before the draft. Trials ran on 2026-11-25 on this Mac's Colima guest in containers named `zirbana-trial-design-work-2-*`, removed after, with no image pulled: `postgres:19` (19.0-2.pgdg13+1, arm64) with `dblink` standing in for the receiving core, `ghcr.io/valkey-io/valkey:9.2.0`, `nats:2.15.3-alpine` driven by `nats-py` 2.17.0, and a scratch crate on `async-nats` 0.53.0 checked by `cargo deny` 0.22.1 against this repository's bans; scripts and outputs sit under `<scratchpad>/agents/design-work-2/trials/`. A fresh reader's second round ran its own trials R1 to R5 under `<scratchpad>/agents/design-work-2-second/trials/`, and section 10 records what it changed. Drafted rows of section 06 use `[new-N]`, and this file decides nothing.

## [01]-[TOPIC]

Companies with no money run a first year on one machine: one PostgreSQL holding a database per app, a Valkey server per kept request, and apps that send work inside the transactions that cause it, to themselves and to each other, wait on events another app emits, publish events several apps read, and run schedules. Background work is where apps meet: a payment event starts a payout in another app, an upload app hands a file to a transcoder, a durable step waits for an approval a person records in a third app. The topic is where each piece of work sits so its send joins its sender's transaction and its completion joins its handler's, how it crosses from one database to another with no message lost and none accepted twice across a crash, a restore, or a move, and what keeps one request's load from failing another's, from one machine to a cluster and a hosted vendor with no app row moved. A restored home reruns the handlers its restore rolled back, as at-least-once delivery promises, and section 05.5 row [07] keeps their sends from arriving twice.

## [02]-[CONSUMER_WRITES]

### [02.1]-[NO_MONEY]

Two apps on one machine, in the form `SHAPE.md` section 03.3 gives:

```typescript
// apps/api/app.ts
import { app, bucket, cache, kv, node, postgres, queue, receive, stream } from 'zirbana';

export const uploads = queue('uploads');
export const transcoded = queue('transcoded');
export const activity = stream('activity');

export const api = app('api', node('./apps/api'), {
    needs: { db: postgres({ structure: './sql' }), files: bucket(), cache: cache(), sessions: kv(), uploads, transcoded: receive(transcoded), activity },
    processes: { web: { entry: 'dist/server.js', port: 3000 }, work: { entry: 'dist/work.js' } },
});

// apps/media/app.ts
import { app, bucket, postgres, python, queue, receive } from 'zirbana';
import { activity, transcoded, uploads } from '../api/app.ts';

export const media = app('media', python('./apps/media'), {
    needs: { db: postgres({ structure: './sql' }), files: bucket(), uploads: receive(uploads), transcoded, activity, jobs: queue() },
    processes: { work: { entry: 'media/work.py' } },
});

// backend.ts
const box = machine('box', hetzner.server({ size: '<plan>', region: '<region>' }));
export default backend('<name>', { apps: [api, media], environments: [environment('production', { machines: [box] })] });
```

App code, as `SHAPE.md` section 05.2 draws it, each transactional call in the app's own SQL and each name read from its record:

```typescript
// apps/api/src/server.ts: the upload row, its send, and its event commit together
const r = resources();
await sql.begin(async (tx) => {
    await tx`insert into upload (id, path) values (${id}, ${path})`;
    await tx`select zirbana.send(${r.uploads.name}, ${{ id }}, ${id})`;
    await tx`select zirbana.send(${r.activity.name}, ${{ kind: 'uploaded', id }})`;
});
// a person approves in the web app: an event for the run waiting on it
await sql`select zirbana.emit(${r.uploads.name}, ${'approved:' + id}, ${{ by }})`;
```

```python
# apps/media/media/work.py: the run waits on its own correlated event, and its result commits with its completion
async def transcode(upload: Upload, ctx: Context) -> None:
    rendition = await ctx.step("render", lambda: render(upload))
    if await ctx.wait(f"approved:{upload.id}", timeout="7d") is None:
        return await ctx.fail("not approved")
    async with pool.connection() as conn, conn.transaction():
        await conn.execute("insert into rendition (upload, path) values (%s, %s)", (upload.id, rendition))
        await conn.execute("select zirbana.complete(%s, %s)", (ctx.id, ctx.delivery))
        await conn.execute("select zirbana.send(%s, %s)", (r.transcoded.name, Jsonb({"id": upload.id})))

await run(worker("transcode", source=queue(r.uploads, Upload), handle=transcode),
          worker("feed", source=stream(r.activity, Activity, from_="start"), handle=index))
```

- `receive(<queue>)` under `needs` makes its app the queue's one receiver, and every other app naming the queue sends to it; `mail({ receive })` of `shape-whole.md` uses the word for the same concept, an app taking what arrives
- A private queue (`jobs: queue()`) is received by its own app, with no word
- An app holding two PostgreSQL requests and receiving any queue states `queues: true` on the one where its handlers commit, and holds no such field otherwise
- A stream has no receiver: every app naming it sends to it, and each worker over it reads as its own group
- `zirbana.send`, `zirbana.emit`, `zirbana.step`, and `zirbana.complete` are SQL functions of the work schema in every database of an app that names a queue or a stream, so each joins whichever transaction app code opens, in any language, with no library
- An event name holds its correlation (`approved:<id>`), which app code alone knows, and `emit` names the queue whose runs wait on it

### [02.2]-[GROWN]

The same company at fifty people, a cluster of three machines, and PostgreSQL at Neon:

```typescript
environment('production', {
    machines: [one, two, three], scheduling: 'cluster', servers: [one],
    forms: [neon.postgres()],
});
```

- Difference: environment rows alone, and no app row, app code, or test changes
- `forms: [neon.postgres()]` moves each PostgreSQL instance by the move `shape-whole.md` [new-5] derives, carrying every work table and stream log as ordinary rows; transfers fail during the fence and resume against the new `URL`, and receipts make each retry safe (section 03.1 row [04])
- A stream grown past its instance's disk takes `instance(postgres, 'events', { serves: [activity] })`, one environment row, since a stream sits in a database of its own
- No word names a home database, an outbox, a mover, a receipt, or a timeout: each is derived from `receive`, the app's requests, and the restore window of each form
- `shape-whole.md` [new-1] and [new-4] move `forms` to the backend and `servers` and `on` into `place`, which changes no line of this topic

## [03]-[ENGINE]

### [03.1]-[JOINS]

| [INDEX] | [JOIN]                            | [STATED_BY]                         | [ENGINE_DOES]                                                                                                     |
| :-----: | :-------------------------------- | :---------------------------------- | :---------------------------------------------------------------------------------------------------------------- |
|  [01]   | Queue and its home database       | `receive`, or a private queue       | Picks the receiving app's one PostgreSQL request, the one stating `queues`, or a database of the app's own        |
|  [02]   | Stream and its home database      | A `stream()` request                | Makes a database of the stream's own on the environment's PostgreSQL instance                                     |
|  [03]   | App data and its sends            | Any queue or stream in `needs`      | Installs the work schema in each PostgreSQL database of the app, with one row per queue and stream it names       |
|  [04]   | Sender and receiver               | One named value in two apps' needs  | Makes the receiver's role in each sending database, granted `take` and `ack` alone, and lists its URL             |
|  [05]   | Outbox and home                   | Same                                | Receiving core takes under a lock, accepts with a receipt in one home transaction, then acknowledges              |
|  [06]   | Sender with no PostgreSQL request | A queue or stream in its `needs`    | Gives it a role in the home granted `send` and `emit` alone, its record's `URL` naming the home                   |
|  [07]   | Receipt and the source's restores | Each source's form                  | Keeps each receipt for its source's restore window plus a day                                                     |
|  [08]   | Outbox and the home's restores    | The home's form                     | Keeps acknowledged rows for the home's restore window plus a day; `ack` deletes older ones                        |
|  [09]   | Vendor event and its subscribers  | Each app's `<vendor>.events`        | Relay commits the event and one outbox row per subscribing queue in one transaction before it answers             |
|  [10]   | Schedule and its slot             | `schedule(cron, { into })`          | Nothing new: the slot row and the job commit in one statement in the queue's home                                 |
|  [11]   | Durable run and an event          | `emit(queue, name)` from any app    | Event takes the send's path to the queue's home, where the first emission per name wakes every waiting run        |
|  [12]   | Role and its idle transactions    | Every PostgreSQL request            | Sets `idle_in_transaction_session_timeout` on each runtime role                                                   |
|  [13]   | Roles and the instance            | Processes, replicas, and senders    | Sets each role's `CONNECTION LIMIT` and `temp_file_limit` from its connections, and `max_connections` above       |
|  [14]   | Two kept Valkey requests          | Each `kv()`                         | Derives one Valkey server per request, its `maxmemory` from its machine's memory, every cache sharing one         |
|  [15]   | Instance and a database's restore | `zirbana restore` naming a database | Restores the instance beside it, copies that database back, and resets the acknowledgments it holds no receipt of |

- Row [07]'s window is the restore window of the source's form: the environment's backup retention on a machine, and the vendor's own history at Neon, 6 hours on its free plan and up to 30 days paid (`neon.com/docs/introduction/plans`)
- A restore point older than its window does not exist, so a revived outbox row was accepted within one window before the restore, and a receipt held one window after acceptance still drops it (trial C5)
- Row [15]'s reset compares receipts with acknowledgments and no clock: each acknowledgment within the window whose id holds no receipt in the restored home returns to none, so two instances' clocks never meet (trial C4 ran the clock form on one instance)
- Row [09] closes `behind/second-round-shape-whole.md` F5: each subscriber's row is acknowledged by its own receiver alone (trial C6)

### [03.2]-[DERIVED_FACTS]

| [INDEX] | [FACT]                                         | [OWNER]                                  | [WRITTEN]                     | [CHANGED_BY]                                                 |
| :-----: | :--------------------------------------------- | :--------------------------------------- | :---------------------------- | :----------------------------------------------------------- |
|  [01]   | Home of each queue and stream                  | Rows of `zirbana.queue` in each database | Apply that adds the request   | A `receive` or `queues` changed; the plan shows it as a move |
|  [02]   | Receiving and sending roles                    | Same rows, and the secret store          | Apply that adds a sender      | A sender or receiver added or removed                        |
|  [03]   | Receipt and acknowledgment windows             | Same rows                                | Apply                         | Backup retention, or a form's history window                 |
|  [04]   | `SENDERS` of each receiving record             | Each app's file                          | Each command                  | Row [02]                                                     |
|  [05]   | Role bounds, `max_connections`, `maxmemory`    | Instance and role settings               | Apply                         | Replicas, pool size, senders, the machine's memory, volume   |
|  [06]   | Receipts, outbox rows, jobs, runs, events, log | Work schema of each database             | Each send, transfer, and step | Retention, the windows of row [03], and the restore act      |

A change of a queue's home (a `receive` moved, a private queue made named, `queues` moved) is a move of waiting work: the plan shows it, the engine copies waiting jobs, events, and runs into the new home with their ids, the receipts holding each copy once, and the old home's table empties before its row leaves.

## [04]-[MEMBERS_AND_VENDORS]

### [04.1]-[SELF_HOSTED]

| [INDEX] | [MEMBER]                  | [RELEASE]          | [LICENSE]    | [MEASURED_HERE]                                                                               |
| :-----: | :------------------------ | :----------------- | :----------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL                | 19.0, 2026-11-19   | PostgreSQL   | 34.2 MiB working set idle with the work schema at `shared_buffers = 128MB`; section 05.2      |
|  [02]   | Work schema               | This product's SQL | MIT          | Sections 05.2 to 05.4; no extension, no preload                                               |
|  [03]   | pgBackRest                | 2.60.1, 2026-11-16 | MIT          | `research/queue-model.md` section 03.6: `--db-include` still recovers the whole instance      |
|  [04]   | Valkey                    | 9.2.0, 2026-11-19  | BSD-3-Clause | 3.66 MiB fresh (round two); 85.4 MiB of `used_memory` for 300,000 stream entries of 290 bytes |
|  [05]   | NATS server, as candidate | 2.15.3, 2026-11-11 | Apache-2.0   | 17.6 MiB idle, 38.2 MiB after 20,000 entries; section 05.4                                    |

- pgmq 1.13.2 and pg_partman 5.5.1 leave the member, and Valkey serves caches and kept keys alone: sections 05.3 and 05.4 give the facts
- Cost to the company with no money: its machine and nothing else signed up for; the work schema and each stream add no process, and each `kv()` request adds a Valkey server of about 4 MiB idle, so `api`'s sessions and one shared cache hold two servers under 10 MiB
- Disk: an acknowledged outbox row takes about 473 bytes and a receipt 108 (R3), so 100 sends a second under a 7-day window hold about 33 GB in a source and 7.5 GB in its home, and 1 send a second about 330 MB; the plan prints each window's disk at the rate it cannot know as a table per 1, 10, and 100 sends a second

### [04.2]-[HOSTED]

The vendor table of the second round stands (Neon, Supabase, RDS, Cloud SQL, Crunchy Bridge, PlanetScale), with these corrections:
- Every vendor installs the work schema as plain SQL, since it is functions in `plpgsql` and `sql` over tables, `uuidv7()` of PostgreSQL 18 and later, and no extension
- A vendor offering no major 19 is refused under the held major; Neon offers 19 (`neon.com/blog/postgres-19-is-out-try-it-on-neon`)
- Neon suspends a compute after five minutes with no query (`neon.com/docs/introduction/scale-to-zero`), so any poll shorter than that keeps it awake, a home's and every source's alike: 0.25 CU for a 30-day month is 180 CU-hours against the free plan's 100, and the plan states that cost for each Neon database a worker polls
- LISTEN fails through every vendor's transaction-mode pooler, and no part of this form uses it
- `ALTER ROLE … SET` and `SET ON PARAMETER temp_file_limit` stay unverified at each vendor (section 07)

## [05]-[QUESTIONS]

### [05.1]-[FAULTS_OF_THE_EARLIER_ROUNDS]

Each fault of the five reports, its outcome here, and the fact or row that carries it. WM, QM, WT, SW, and S2 name `second-round-work-model.md`, `-queue-model.md`, `-work-tools.md`, `-shape-whole.md`, and `-s2-gaps.md`:

| [INDEX] | [FAULT]                                                     | [OUTCOME]                                                                                                  |
| :-----: | :---------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | WM F1, QM F1, WT F1: delete before acceptance loses work    | Landed: receipt and job in one home transaction, acknowledgment after, trial C1; [new-4]                   |
|  [02]   | WM F2, SW F5: no receiver is knowable at a worker's start   | Landed: `receive(<queue>)`, refused at check with none or two; [new-1]                                     |
|  [03]   | QM F9: `receive` repeats a worker's source                  | Refused: decision [19] keeps sources out of every plan, and a claim at start needs a shared coordinator    |
|  [04]   | WM F3, SW F4: independent restores lose or repeat work      | Landed: uuidv7 identities, windows per form, the restore's reset by receipts, trials C4, C5                |
|  [05]   | WM F4, QM F4: a stale completion still commits its effect   | Landed: `zirbana.complete` raises `ZW001`, aborting the handler's transaction, trial C3; [new-5]           |
|  [06]   | WM F5, QM F2: two sources each claim one key                | Landed: a send returns its own id, and a key merges at acceptance into the waiting holder, trial C2        |
|  [07]   | WM F6, QM F3: home picked by key order                      | Landed: the one request, `queues: true` of several, or a database of the app's own; [new-1]                |
|  [08]   | WM F7: floor read unproved                                  | Landed: the floor leaves; a partial index over waiting rows reads; section 05.3                            |
|  [09]   | WM F8: bounds are no isolation                              | Landed: `temp_file_limit` per process times connections, `max_connections` derived; [new-8]                |
|  [10]   | QM F8: the sharing rule forbids its own default             | Landed: a shared instance is a placement outcome the plan prints with what it shares; [new-11]             |
|  [11]   | WM F9: a one-minute backoff keeps Neon awake                | Landed: no backoff claim; decision [305]'s poll stands, and the plan prices the compute it keeps awake     |
|  [12]   | WM F10: hosting one app's database alone has no form        | Landed in part: section 02.2 moves every instance; a form per instance stays open with SW section 04       |
|  [13]   | WM F11: pgmq's versioned SQL install was not weighed        | Refused: section 05.3 weighs it; the `pgmq` crate fails the bans, so its versioning is not reachable       |
|  [14]   | WM F12, QM F6, WT F2: Valkey isolation and stream replay    | Landed: a Valkey server per `kv()`, and streams leave Valkey for a log of their own; [new-10], [new-14]    |
|  [15]   | WM F12: events matched by name alone                        | Landed: names hold their correlation, first emission wins, kept for later waiters; [new-7]                 |
|  [16]   | WM F12: SeaweedFS quotas are not strict                     | Moved: no request states a bucket's size, and the fact belongs to object storage's topic                   |
|  [17]   | QM F5: schemas per request                                  | Stands as the second round left it: database per share, decisions [277] and [329]                          |
|  [18]   | QM F7: replication capacity per pair                        | Moot: no slot, publication, or subscription remains                                                        |
|  [19]   | WT F3: NATS fences no attempt                               | Moot: queues stay on PostgreSQL, and NATS cannot enter for streams (section 05.4)                          |
|  [20]   | WT F4: webhook acceptance is not durable                    | Landed: the relay commits before its 200 and keeps event ids past the redelivery window, 30 days at Stripe |
|  [21]   | WT F5: durable execution priced as a schema                 | Landed: section 05.5 states each semantic against Absurd and Temporal                                      |
|  [22]   | WT F6: hosted capabilities are not composable               | Landed: one work schema serves every form, so no combination differs by form                               |
|  [23]   | WT F7: cron scheduling is not unique slot delivery          | Stands: decision [304]'s one statement writes the slot and the job together                                |
|  [24]   | WT F8: benchmark accounting                                 | Landed: this round's runs state their window and counts                                                    |
|  [25]   | S2 F1 to F3: the convert fails on `-`, at 47, on `_default` | Removed with pgmq: a queue name is a column value, so no identifier is built from it                       |

### [05.2]-[TRANSFER_AND_COMPLETION]

`trials/work.sql` holds the schema, `trials/run.sh` the cases, with databases `api` and `web` sending and `media` the home of `uploads`, and the receiving role `recv_media` holding `EXECUTE` on `take` and `ack` alone (`trials/run.out`, `trials/fanout.out`):

| [INDEX] | [CASE]                                                            | [RESULT]                                                                                 |
| :-----: | :---------------------------------------------------------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | Send in a rolled-back and in a committed transaction of `api`     | Outbox held the committed two alone                                                      |
|  [02]   | Crash after the home's commit, before the source's acknowledgment | Two jobs, two unacknowledged; next transfer: two jobs, two receipts, none unacknowledged |
|  [03]   | Key `k1` sent from `api` and from `web`                           | One waiting job, `web`'s receipt naming `api`'s job                                      |
|  [04]   | Attempt 1's lease lapsed, attempt 2 leased, both write an effect  | Attempt 1's `complete` raised `ZW001` and rolled back; one effect, attempt 2's           |
|  [05]   | Home restored to before accepting three jobs                      | 5, then 2 after the restore and after a plain transfer, 5 after the reset, 5 distinct    |
|  [06]   | Sender restored to before acknowledging three rows                | Three revived and dropped by receipts; one new send arrived                              |
|  [07]   | Relay commits one event to two subscribing queues                 | Each receiver took its own row; `recv_api` read none of `media`'s and no table           |
|  [08]   | Two receivers drain 50,000 rows of one source at once             | Unlocked `take`: 22 of 140 calls failed on `job_pkey`, 16,000 left; locked: all moved    |
|  [09]   | Delivery 1 lapsed, delivery 2 waited, delivery 1 completed        | One column as fence and budget let the stale completion commit; [new-7] splits it        |

Transfer under load, three sending databases at a paced 700 sends a second each through pgbench with four clients, one transfer loop per source, 60 s (`trials/load-free.out`, `trials/load-held.out`):

| [INDEX] | [RUN]                                   | [SENT_PER_SOURCE] | [UNACKED_AT_END] | [DEAD_IN_S1] | [LAG_P50] | [LAG_P99]  |
| :-----: | :-------------------------------------- | ----------------: | ---------------: | -----------: | :-------- | :--------- |
|  [01]   | No snapshot held                        |  22,735 to 22,828 |                0 |           38 | 57–62 ms  | 593–758 ms |
|  [02]   | `REPEATABLE READ` held in `s1` for 65 s |  25,060 to 25,642 |                0 |       25,352 | 52–53 ms  | 754–877 ms |

- Sends reached about 400 a second per source, the guest's commit flush bounding four clients, so 1,150 to 1,280 a second were moved in total
- A held snapshot kept every dead row of its own outbox and slowed no transfer at that size, since `take` reads a partial index over unacknowledged rows
- Lag includes a `psql` process per transfer call, which the core's held connection removes
- These loops ran one transfer per source with the unlocked `take`; R1 shows two at once need the lock [new-4] states

### [05.3]-[BASE_OF_THE_WORK_SCHEMA]

pgmq against the work schema, the strongest contrary form being pgmq installed as versioned SQL with this product's pieces beside it:
- `research/work-tools.md` section 12 measured the work schema's table form (`own`) at 120,000 sends a second against pgmq's 55,600 unpaced, and at 4,506 against 3,463 paced at 5,000; a held snapshot slowed both alike
- What pgmq gives the form is `create`, `read`, and `send` without a key; the key, the slot, the fence, grants, retention, outbox, receipts, and steps are this product's own under both forms, written against pgmq's tables and columns, which its upgrade scripts alter (`research/queue-store.md` section 13)
- pgmq's retention needs pg_partman, whose `convert_archive_partitioned` fails on every queue spelled with `-`, at 47 characters, and beside a `_default` or `_p<date>` name (S2 F1 to F3, 2026-11-25), and pg_partman is not offered on Neon at 19
- pgmq's versioned SQL install is a function of its Rust client, and the `pgmq` crate needs `chrono` and a license the bans refuse (`STANDARD.md` ledger row [19])
- One table per database for every queue (River, Oban, Graphile Worker, pg-boss) builds no identifier from a queue's name, so decision [111]'s limit for a queue becomes a share name's own

The floor read of round two leaves:
- Sequences give no commit order, so a floor needs `CACHE 1` sequences, a ticker waiting on running transaction ids, and a table apart for delayed and retrying work: three invariants no trial has held
- Its gain is reads behind a snapshot held in the home's own database, a coupling of one app with itself (`research/queue-model.md` section 05 row [07])
- A partial index over waiting rows by `(queue, visible_at)` is the read, as the work-tools `own` form ran

### [05.4]-[STREAMS]

What a stream is held to: replay from a kept position, a later group reading from the start, retention by age, and a bound no other request shares:

| [INDEX] | [STORE]                            | [LATER_GROUP_REPLAYS] | [SEND_IN_SENDER_TX]     | [HOLDS_7_DAYS_AT_10_PER_S]               | [ENTERS]                     |
| :-----: | :--------------------------------- | :-------------------- | :---------------------- | :--------------------------------------- | :--------------------------- |
|  [01]   | Valkey, `XACKDEL … ACKED`, today   | No: acknowledged go   | No                      | Yes, since entries go                    | Yes                          |
|  [02]   | Valkey, `XACK`, `MINID` at send    | Yes, inside retention | No                      | No: 1.8 GiB against decision [264]'s 1gb | Yes                          |
|  [03]   | NATS JetStream file store          | Yes: ran              | No                      | Yes, on disk                             | No: `jetstream` needs `time` |
|  [04]   | Log table in a database of its own | Yes: R5               | Yes, through the outbox | Yes, on disk                             | Yes                          |

- Row [02] fills decision [264]'s `maxmemory 1gb` after about four days at 10 entries a second, refusing every send after, and its stream send joins no PostgreSQL transaction (decision [313])
- NATS 2.15.3 (`trials/natsc/js.py`): stream `a` at `max_bytes` 2 MiB took 20,000 sends, refused none, and kept the newest 6,553; stream `b` took 100 of 100 after; group `g1` acknowledged all and the stream still held 6,553; group `g2`, made after, read from the first kept entry
- `async-nats` 0.53.0 turns on `dep:time` with feature `jetstream`, and `cargo deny check bans` answered `crate 'time = 0.3.55' is explicitly banned`; its `chrono` feature swaps in `chrono`, also banned
- R5 (`design-work-2-second/trials/log.sh`): a log table fed through the outbox, the home's core taking each stream's positions under one advisory lock, two movers and eight senders wrote 10,731 entries, and a reader reading `position > kept` skipped none, where senders taking their own positions let it skip 7,392 of 12,451
- Row [04] is the form: a stream sits in a database of its own, so its dead rows and its disk are its own database's and `serves` moves it to an instance of its own; daily partitions of the log, made by the work schema through `format('%I')`, drop at `retention`, so no row of a stream is ever deleted one by one
- One send reaches every group, so an event several apps read is one `send` (section 10, F10)
- A stream's writer is one mover per stream at a time; its rate past R5's is unread (section 07)

### [05.5]-[DURABLE_STEPS]

Each semantic `behind/second-round-work-tools.md` F5 names, the form, and its peer:

| [INDEX] | [SEMANTIC]            | [FORM]                                                                                                                                                          | [PEER]                                 |
| :-----: | :-------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------- |
|  [01]   | Step                  | `zirbana.step(id, delivery, name, result)` in app SQL, fenced as `complete`; `ctx.step` in the core's own for a step with no database effect                    | Inngest `step.run`, Absurd checkpoints |
|  [02]   | Correlated wait       | `ctx.wait(name, { timeout })`, the name holding the correlation app code supplies                                                                               | Absurd `await_event`                   |
|  [03]   | Early event           | The first `emit` per queue and name is kept for retention, and a later wait finds it at once                                                                    | Absurd `emit_event`, first write wins  |
|  [04]   | Timeout               | A wait's job is visible at its deadline, and the wait returns none                                                                                              | Cloudflare `waitForEvent`              |
|  [05]   | Sleep                 | `ctx.sleep(d)` sets the job visible after `d`                                                                                                                   | Every engine                           |
|  [06]   | Child work            | A send inside a step's transaction, its result an event the parent waits on                                                                                     | Temporal children                      |
|  [07]   | External effect       | `ctx.key(name)`, `<job>:<step>`, passed to a vendor as its idempotency key and taken as the id of a send made in that step, so a rerun's send meets its receipt | Temporal activity contract             |
|  [08]   | Delivery and attempt  | `delivery` rises at every lease and fences every call; `attempt` rises at a failure or a lapse alone                                                            | Hatchet durable tasks                  |
|  [09]   | Deploy between steps  | A rerun reads steps by name; a renamed step runs again, which the binding's doc comment states                                                                  | Inngest, Absurd                        |
|  [10]   | Cancellation, redrive | Owed, as `SHAPE.md:527` plans redrive                                                                                                                           | Temporal, Absurd `cancel_task`         |

- A run is a job of its queue, so leases, fences, retries, the dead place, and the transfer serve steps with no second lease model
- Absurd 0.5.1 is not used whole: it holds no delay at spawn and no priority, makes five tables per queue, runs CI on 16 alone, and its SDKs are TypeScript, Python, and Go (`research/queue-alternatives.md` sections 02 and 03), where the job table this form needs holds delay, key, and fence
- `emit` names a queue so the event takes the send's path to that queue's home, and an app emitting to a queue it does not name is refused at check

### [05.6]-[SHARING]

Where two requests share a server, a limit, or a failure under this form, against `research/queue-model.md` section 05:

| [INDEX] | [SHARING]                                   | [BOUND]                                                                      | [HOLDS]                                |
| :-----: | :------------------------------------------ | :--------------------------------------------------------------------------- | :------------------------------------- |
|  [01]   | An app's data and the queues it receives    | None; both are the app's                                                     | Taken on purpose                       |
|  [02]   | A sender's outbox and the receiver's intake | A sender's long transaction holds its own outbox's dead rows                 | In part: it slows its own sends alone  |
|  [03]   | Every app's databases on one instance       | Connections and temporary files per role; disk, WAL, crash none              | Placement outcome, printed by the plan |
|  [04]   | A stream and the apps on its instance       | Dead rows per database; disk none                                            | Placement outcome; `serves` splits it  |
|  [05]   | Two kept Valkey requests                    | A server each                                                                | Yes                                    |
|  [06]   | Every app's caches                          | One server, `allkeys-lru`                                                    | Yes: eviction is a cache's contract    |
|  [07]   | A Valkey server and its process             | `maxmemory` bounds data; replication buffers and a fork's copies sit outside | The container's limit sits above it    |

- `transaction_timeout` leaves every runtime role: R2 ended one `pg_sleep(3)` read's session under a 2 s limit, which ends the analytics product's rollups and the tenant SaaS's imports, and the dead rows it bounded are the app's own (row [01])
- `temp_file_limit` holds per process and leaves explicit temporary tables out (`runtime-config-resource`), so each role takes the limit that keeps its connections' sum, summed over every role, under half the instance's free volume at apply
- `CONNECTION LIMIT` is approximate under a race (`CREATE ROLE`), so `max_connections` sits above the sum of every role's limit with the superuser reserve
- `max_prepared_transactions` is 0 on 19.0 (run)

### [05.7]-[COMPANIES]

| [INDEX] | [COMPANY]          | [SERVED_WITH_NO_SECOND_FILE]                                                                     | [GAP]                                         |
| :-----: | :----------------- | :----------------------------------------------------------------------------------------------- | :-------------------------------------------- |
|  [01]   | Marketplace        | Relay row per subscribing queue, payout sent in the payment's transaction, keyed by event id     | Limits per seller account                     |
|  [02]   | Tenant SaaS        | Imports and reports per tenant on private queues; restores of one database reconciled            | Cells: `shape-whole.md` section 05.3 row [05] |
|  [03]   | AI product         | Node API sends, Python GPU app `receive`s, long runs as durable steps with checkpoints           | None read                                     |
|  [04]   | Ledger             | Posting and completion in one transaction, a stale lease aborting the posting                    | A TigerBeetle effect, below                   |
|  [05]   | Device fleet       | Commands by queue, telemetry on a stream of its own instance by `serves`                         | A stream's rate at tens of thousands a second |
|  [06]   | Media pipeline     | Upload, transcode, thumbnail apps each `receive` the next hop, waits correlated by upload id     | None read                                     |
|  [07]   | Analytics product  | Capture as a stream sent with no PostgreSQL request of the ingest app's own, rollups by schedule | Same rate as row [05]                         |
|  [08]   | Mobile backend     | Push and mail per message, keyed per recipient                                                   | Push stays at least once outward              |
|  [09]   | Shop               | Delayed reservation release, abandoned cart by key, order events one send read by each app       | None read                                     |
|  [10]   | Developer platform | Customer webhooks through `webhooks()` (`integrations.md`), usage metering by schedule           | Rate limits per customer                      |

The central assumption is that every effect a handler must commit with its completion sits in one PostgreSQL database of the receiving app. A ledger posting into TigerBeetle beside PostgreSQL breaks it: no PostgreSQL transaction reaches TigerBeetle, so completion cannot join the posting. Traced through the form, the handler posts with `ctx.key('post')` as TigerBeetle's transfer id, which TigerBeetle answers `exists` on a second create, then completes in PostgreSQL; a crash between the two repeats the delivery, and the repeat changes no balance. The form serves it at least once with an idempotent effect, the contract of every external effect (section 05.5 row [07]), and a stale lease's posting is held by that id alone, never by the fence.

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16. Each names what it replaces or amends; round two's rows of this file and `research/queue-model.md` [new-1] to [new-8] are replaced whole by these, and `shape-whole.md` [new-12] and its section 02.6 row [10] are replaced by [new-1]:

> | [new-1] | Each queue has one home database: a private queue's is its app's, and a named queue's is that of the one app whose `needs` holds it as `receive(<queue>)`, every other app naming it a sender; within the receiving app the home is its one PostgreSQL request, the one stating `queues: true` where it holds several, or a database of the app's own where it holds none; a sender holding no PostgreSQL request sends into the home under a role granted `send` and `emit` alone; a named queue with no or two `receive`, and an app receiving a queue with several PostgreSQL requests and no or two `queues: true`, are refused at check, naming the queue or the app; replaces decisions [282] and [371] and `shape-whole.md` [new-12], amends decisions [109], [153], and [511] | A completion joins only a transaction on the home's database, decision [19] keeps a worker's sources out of every plan, and a claim made at a worker's start has no coordinator two independent databases share (`behind/second-round-work-model.md` F2, F6; `behind/second-round-shape-whole.md` F5) (work model, 2026-11-25) |

> | [new-2] | The work schema is one SQL file of the worker's own, versioned by the engine, installed by the engine in every PostgreSQL database of every app that names a queue or a stream, and in each stream's database, and by `install` in a program with no backend: `zirbana.queue` rows of the engine's, one `zirbana.job` table for every queue homed there, `zirbana.outbox`, `zirbana.received`, `zirbana.slot`, `zirbana.step`, `zirbana.event`, `zirbana.wait`, and a stream's log and positions, every identity a `uuidv7()`, and a queue's name a column value; pgmq and pg_partman leave the PostgreSQL member, its image, and its preload; replaces decisions [122], [300], [302], and [342], the pgmq and pg_partman lines of decisions [64] and [326], and `BRIEF.md` decisions [38] and [53], and amends decision [111], whose queue limit becomes a share name's own | The table form outran pgmq's (`research/work-tools.md` section 12), every promise pgmq lacks is already this product's own SQL, pg_partman's convert fails on `-`, at 47 characters, and beside `_default` (`behind/second-round-s2-gaps.md` F1 to F3), and the `pgmq` crate fails the bans (work model, 2026-11-25) |

> | [new-3] | `zirbana.send(name, message, key, delay, headers)` returns the send's own id, or the step's key where the send is made inside a step: in a queue's home it inserts a job, a key held by a waiting job merging the send into that job, and elsewhere it inserts an outbox row; a stream's send refuses `key` and `delay` by name; a name the database does not know raises `ZW002` naming it; a key holds per waiting job of its queue in the home, at acceptance; amends decisions [131] and [301] | A key sent from two databases is decided where the home accepts, so an answer naming the holder exists only in the home; the definition, never placement, decides whether a send is accepted at once, so growth changes no answer (trial C2, `behind/second-round-work-model.md` F5) (work model trials, 2026-11-25) |

> | [new-4] | The receiving app's core, and the relay for what it receives, takes each sending database's rows through `zirbana.take(n)`, `FOR UPDATE SKIP LOCKED` in a transaction of that source, inserts each row's receipt and job in one transaction of the home and commits, then acknowledges by `zirbana.ack(ids)` in that source transaction, which also deletes its own acknowledged rows older than the home's window, and commits; a receipt is kept for its source's restore window and a day, the window being the environment's backup retention on a machine and the vendor's history on a hosted form; a restore of a home sets every acknowledgment within the window whose id holds no receipt there back to none before that home's cores resume; the receiving role in each source holds `EXECUTE` on `take` and `ack` alone | A crash between the two commits repeated the take and the receipts kept one job; a restored home took back what it lost and a restored sender's revived rows were dropped (trials C1, C4, C5); two receivers of one source moved every row under the lock and lost 16,000 without it (R1) (work model trials, 2026-11-25) |

> | [new-5] | `zirbana.complete(id, delivery)` inside a handler's transaction raises `ZW001` where that delivery no longer holds its lease, aborting the transaction and its effect, and the core's completion of a lease already completed changes nothing; amends decision [129] for the call inside a handler's transaction | A lapsed attempt's effect and its completion rolled back together while the attempt holding the lease committed one effect (trial C3) (work model trials, 2026-11-25) |

> | [new-6] | A queue's or a stream's record holds `STORE`, `URL` naming its app's home database or, for a sender with no PostgreSQL request, the queue's home, `NAME`, and `SENDERS`, the URL of each sending database under the receiving role there, empty on every other record; a worker over a queue not homed at its `URL` is refused at its first lease, naming the receiving app; amends decisions [283], [287], [376], and [498], and `crates/catalog/src/lib.rs:69` | The worker reads only its link (`SHAPE.md:518`), and the home's own rows name the receiver (work model, 2026-11-25) |

> | [new-7] | A handler's steps, sleeps, and waits belong to its job: a job holds `delivery`, raised by every lease and named by `complete`, `renew`, and `zirbana.step`, and `attempt`, raised by a delivery ending in a failure or a lapse alone; `zirbana.step(id, delivery, name, result)` keeps a step's result in the transaction app code opens, fenced as `complete` is, and `ctx.step` keeps one with no database effect; `ctx.sleep(d)` and `ctx.wait(name, { timeout })` return the job to its queue until its time or its event; `emit(queue, name, payload)` sends an event to that queue's home, where the first emission per queue and name is kept for the queue's retention and wakes every run waiting on it; durable multi-step work enters the first build; replaces round two's [new-8] and amends decisions [95] and [129] | One column as both fence and budget let a stale delivery's completion commit after a wait (R4); a step and its effect commit together only in one transaction (`behind/second-round-work-tools.md` F5); a name holding its correlation keeps two uploads from waking each other's waits (work model, 2026-11-25) |

> | [new-8] | Each runtime role is set by `ALTER ROLE … IN DATABASE … SET` to `idle_in_transaction_session_timeout = '1min'`, takes `CONNECTION LIMIT` of its processes' replicas times decision [306]'s pool and two more, a receiving role in a source every process's replicas of its app and two more, and a `temp_file_limit` whose product with that limit, summed over the instance's roles, stays under half its free volume at apply; `max_connections` sits above every limit's sum; amends decisions [277] and [329] | `transaction_timeout` ended a long read's session (R2), which an analytics rollup is; `temp_file_limit` holds per process and `CONNECTION LIMIT` is approximate (`behind/second-round-work-model.md` F8); decision [19] hides which process transfers (work model trials, 2026-11-25) |

> | [new-9] | The core polls its home and each source as decision [305] states, one transfer connection per source per process beside decision [306]'s pool, and no send notifies; a plan placing a polled database on a scale-to-zero form states the compute it keeps awake | A notifying commit cut commits from 12,257 to 7,360 a second and LISTEN holds a session no pooler serves (round two), and Neon suspends only after five minutes with no query (`behind/second-round-work-model.md` F9) (work model, 2026-11-25) |

> | [new-10] | A derived Valkey server serves one `kv()` request, its `maxmemory` drawn from its machine's memory as placement records it, with a container limit above it, and every app's cache shares one server; amends decisions [109], [264], and [484], and `SHAPE.md:227` | Two kept requests on one server refused each other's writes (round two), and a fixed `maxmemory 1gb` ignores the machine (section 10, F9) (work model, 2026-11-25) |

> | [new-11] | Every app's databases on one derived instance share its disk, WAL, restore point, and crash, which the plan prints beside each request it holds, and an instance with `serves` splits them; a restore of one database restores its instance beside it, copies that database back, and runs [new-4]'s reset for each queue homed there; replaces round two's [new-11] and `research/queue-model.md` [new-8]'s absolute rule | No PostgreSQL setting bounds disk, WAL, or a crash per database, pgBackRest's `--db-include` recovers the whole instance, and a shared instance is the one placement the company with no money affords (`behind/second-round-queue-model.md` F8) (work model, 2026-11-25) |

> | [new-12] | Within one test scope, a fixture of a PostgreSQL share is one copy of that share's template database holding its work schema, and a queue fixture of the same app and scope names that copy, its transfers taking from the scope's other copies; amends decision [291] | A template copy carried queues, messages, the key index, and grants, and gave `PUBLIC` `CONNECT` until revoked (`research/queue-model.md` section 03.5) (work model, 2026-11-24) |

> | [new-13] | The home's core deletes finished and dead jobs past their queue's `retention`, receipts past their window, and events past retention, each in batches once a minute, and drops a stream's daily partitions past its `retention`; amends decision [340] | No partition maintainer and no extension removes rows by age on 19 (`research/queue-store.md` section 07), and a batched delete holds no lock a send waits on (work model, 2026-11-25) |

> | [new-14] | A stream is a log in a database of its own on the environment's PostgreSQL instance: each app naming it sends through its outbox, any core reading it moves rows into the log under one advisory lock per stream, which gives each entry its position, and each worker over it reads `position` past its group's kept one, keeping that position and a lease row per group in that database; `from: 'start'` reads from the first kept entry; Valkey serves no stream; replaces decisions [311] and [313], and amends decisions [29], [264], and [470] and `SHAPE.md:225` | A log fed this way skipped no entry where senders taking their own positions let a reader skip 7,392 of 12,451 (R5); Valkey's `XACKDEL` deletes what a later group replays, its memory held 300,000 entries in 85.4 MiB so a 7-day stream at 10 a second fills 1gb in four days, and NATS's Rust client needs `time`, which the bans refuse (section 05.4) (work model trials, 2026-11-25) |

> | [new-15] | The relay receives each app's `webhooks()` and `mail` sends as any receiving core does, its role in each app database executing `take` and `ack` alone; amends `integrations.md` [new-7], whose relay holds no other role in an app's database, and its row [17], which named `research/queue-model.md` [new-4] | An internet-facing process reads only rows of queues it receives, through two functions (trial C6) (work model trials, 2026-11-25) |

## [07]-[OPEN]

| [INDEX] | [QUESTION]                                                                         | [CLOSED_BY]                                                                        |
| :-----: | :--------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | A stream's rate through one mover at the device fleet's tens of thousands a second | R5's `log.sh` at 10,000 sends a second from eight senders on a rented machine      |
|  [02]   | `ALTER ROLE … SET` and `SET ON PARAMETER` at Neon, Supabase, RDS                   | One `ALTER ROLE` and `SHOW` per signed-in vendor                                   |
|  [03]   | Whether an idle held connection keeps a Neon compute awake                         | One worker idle six minutes on a free project, its compute's state read            |
|  [04]   | Transfer at 2,000 sends a second from three sources                                | Section 05.2's scripts on a rented machine, where commits do not wait on the guest |
|  [05]   | A locked transfer held across a cold Neon home's commit                            | R1's `race.sh locked` timed against a Neon home under the 1-minute idle limit      |
|  [06]   | A form for one instance's vendor, as `neon.postgres()` for `media`'s alone         | `behind/second-round-shape-whole.md` section 04, a form per instance               |
|  [07]   | Priority and limits per key in the job table                                       | `SHAPE.md:527` plans them; a column enters with its consumer                       |
|  [08]   | Cancellation and redrive of dead work                                              | The same plan                                                                      |

## [08]-[CHANGES]

Lines of `SHAPE.md`:
- `:169-177`: `receive` joins the imports, and the sketch's `uploads` reads `uploads: receive(uploads)` where `portfolio` works it
- `:215-218`: a named queue's one receiver is the app holding `receive(<queue>)`, and `queues: true` on a `postgres` request names the home among several
- `:225`: a stream is a log in a database of its own, kept for `retention`, every app naming it a sender and each worker over it a group
- `:227`: a server of its own per `kv()` request
- `:519`: a queue's and a stream's link is `{ store, url, name, senders }`, and `store` is `postgres` for both
- `:523-524`: sending is `zirbana.send`, this product's own SQL function, and a key merges at the queue's home
- `:540`: a worker over a queue another app receives is refused by name, beside a second worker of one program
- `:544`: a stream worker's position and lease sit in rows of the stream's database
- `:551`: durable multi-step work enters the first build, as `ctx.step`, `ctx.sleep`, `ctx.wait`, and `zirbana.step`, with `emit` beside `send`

Landed code:
- `crates/catalog/src/relational_database/postgres.rs:86-90`: `pg_partman_bgw` leaves `shared_preload_libraries`, and its three settings go
- `crates/catalog/src/postgres.Dockerfile:6-7`, `:23`, `:41-43`: the pgmq stage, its three copies, and `postgresql-19-partman` go
- `crates/catalog/src/lib.rs:69`, `:74-75`: `QUEUE` gains `SENDERS`, `Some(47)` becomes the share name's limit, and `Category::Stream` sits on the PostgreSQL instance
- `crates/resolver/src/parts.rs:143-205`: a queue share resolves to its home database and a receiving role per sending database, and a stream share to a database of its own
- `crates/document/src/app.rs`: `Request::Receive` over a named queue, and `queues` on `Postgres`
- `STANDARD.md` ledger rows [19] and [20]: SQL of the worker's own through `sqlx` and `jiff-sqlx` with no pgmq, and `redis` for caches and kept keys alone

## [09]-[PHASES]

| [INDEX] | [SLICE]                                   | [PHASE]                                   | [WAITS_ON]                          |
| :-----: | :---------------------------------------- | :---------------------------------------- | :---------------------------------- |
|  [01]   | Work schema SQL, `install`, its versions  | [W2], PostgreSQL store                    | Decisions [new-2], [new-3], [new-5] |
|  [02]   | Lease, fence, retry, kill, retention      | [W2]                                      | Slice [01], [new-7], [new-13]       |
|  [03]   | Transfer and receipts                     | [W2]                                      | Slice [01], [new-4]                 |
|  [04]   | Stream log, mover, groups                 | [W2], in place of its Valkey stream store | Slice [03], [new-14]                |
|  [05]   | `receive` and `queues` in `document`      | [06] S2                                   | [new-1]                             |
|  [06]   | Queue and stream shares, roles per source | [06] S9                                   | Slices [01], [05], S7               |
|  [07]   | Role bounds                               | [06] S7                                   | [new-8]                             |
|  [08]   | `SENDERS` in each app's file              | [06] S10                                  | [new-6]                             |
|  [09]   | Fixture copy per scope                    | [06] S12                                  | Slice [06], [new-12]                |
|  [10]   | Valkey server per `kv()`                  | [06] S8                                   | [new-10]                            |
|  [11]   | Steps, sleeps, waits, events              | New [W4] after [W3]                       | Slices [02], [03], [new-7]          |
|  [12]   | Restore of one database and its reset     | [09]                                      | Slice [03], [new-11]                |

- Slice [06] takes S9's row of `research/phase-06-plan.md`, and its live case keeps decision [324]'s send-once check over the transfer
- Slice [01]'s first test is section 05.2's cases C0 to C6, R1, and R4 as a live case of `live-tests` over the worker's `postgres` store

## [10]-[SECOND_ROUND]

A fresh Opus reader took the draft and its purpose with none of this author's reasons, returned `fix`, and ran five trials; each fault landed but where a line says refused:
- F1, landed: one `attempt` column as fence and budget let a stale delivery commit after a wait (R4), so a job holds `delivery` and `attempt` apart ([new-5], [new-7])
- F2, landed: no function let app SQL write a step, so `zirbana.step` joins the work schema ([new-7])
- F3, landed: the receiving role could not delete what [new-13] had it delete, so `ack` deletes its own rows past the window ([new-4])
- F4, landed: `transaction_timeout` ended long reads (R2), so it leaves every runtime role ([new-8], section 05.6)
- F5, landed: a sender with no PostgreSQL request had no path, and now sends into the home under a role of `send` and `emit` ([new-1], [new-6])
- F6, landed as option (a): the windows' disk is printed by the plan at three rates (section 04.1); option (b), one consistent restore point across instances, is refused, since a home restored alone then loses what it accepted after its point
- F7, landed: the reset compares receipts with acknowledgments, so no two clocks meet ([new-4], section 03.1)
- F8, landed: the relay is a receiver with `take` and `ack` alone ([new-15])
- F9, landed: `maxmemory` is drawn from the machine ([new-10]), and the stream's memory limit left with the stream
- F10, landed: one send reaches every group of a stream (section 05.4)
- F11, landed as the form, not left to the owner: R5's log is [new-14], since Valkey with `XACK` fills its server in four days at 10 entries a second and joins no transaction, and NATS needs a ban lifted; only a stream's rate stays open (section 07 row [01])
- F12, landed: every sketch reads a name from its record, as `SHAPE.md` rule [02] asks
- F13, landed: section 01 promises no acceptance twice, and a send made in a step takes the step's key as its id (section 05.5 row [07])
- F14, landed: sources are polled and priced too ([new-9]), a receiving role's limit counts every process ([new-8]), a hosted form's window is its vendor's history (section 03.1), and `receive`'s use by `mail` is the same concept (section 02.1)
- R1 closed the draft's open row on concurrent receivers: the locked `take` is required

## [11]-[UNVERIFIED]

- Unverified: the floor read's correctness, which leaves the form; a trial of late commits, delayed messages, and a held snapshot settles it if a home's held snapshot ever needs it
- Unverified: the transfer, fence, and mover as Rust in the core rather than `dblink` procedures, settled by slice [01]'s live case
- Unverified: R5's log under daily partitions dropped while a group reads, settled by `log.sh` with a drop inside its run
- Unverified: Valkey's resident memory past `maxmemory` under an append-only rewrite, settled by one rewrite at a full server with `docker stats`
