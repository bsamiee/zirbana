# [WORK_MODEL]

Design of background work as one form for a company built from nothing, fourth round: what holds a queue, where a queue lives and what a consumer writes for a named one, what holds a stream and what bounds it, and when durable steps enter, the questions [09] and [11] to [14] of `behind/open-questions.md`. This round answers `behind/second-round-work-model-2.md` (`overturn`, F1 to F12) and holds the three readers of `behind/answers.md` (`answers-opus.md`, `answers-agy.md`, `answers-codex.md`) as reports to test: each fault is landed or refused in section 05.1, and the readers' split on streams is settled by one load run on both stores. Specs and code were read at `BASE` `36cfd3e`; `HEAD` moved to `add0809` during the round and changed no file this one reads. No file of `READS` was being written at the start or before the second round. Trials ran on 2026-11-25 on this Mac's Colima guest (4 CPUs, 6 GiB) in containers named `zirbana-trial-design-work-3-*`, removed after: `postgres:19` (19.0-2.pgdg13+1, arm64), `nats:2.15.3-alpine`, and `natsio/nats-box:0.20.2` (natscli 0.5.1), the one image pulled; scripts and outputs sit under `<scratchpad>/agents/design-work-3/trials/` (`stream/` and `work/`). Another agent's containers ran on the same guest before the stream runs and none during them. Drafted rows of section 06 use `[new-N]`, and this file decides nothing.

## [01]-[TOPIC]

Companies with no money run a first year on one machine: one PostgreSQL holding a database per app, a Valkey server per kept request, and apps that send work inside the transactions that cause it, to themselves and to each other, wait on events another app emits, publish events several apps read, and run schedules. Background work is where apps meet: a payment event starts a payout in another app, an upload app hands a file to a transcoder, a durable step waits for an approval a person records in a third app. The topic is where each piece of work sits so its send joins its sender's transaction and its completion joins its handler's, how it crosses from one database to another with none lost and none accepted twice across a crash, and what keeps one request's load from failing another's, from one machine to a cluster and a hosted vendor with no app row moved. A restore is the one act that rolls a database back on purpose: it keeps every transfer it can prove, sends nothing twice that its handlers send again, and lists what other databases hold that it no longer does (section 03.3).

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
const box = machine('box', <vendor>.server({ size: '<plan>', region: '<region>' }));
export default backend('<name>', { apps: [api, media], environments: [environment('production', { machines: [box] })] });
```

An app holding two PostgreSQL requests names, per queue it receives, the one its handlers commit in:

```typescript
// apps/billing/app.ts: invoices commit in the ledger, imports in the warehouse
const ledger = postgres({ structure: './sql/ledger' });
const warehouse = postgres({ structure: './sql/warehouse' });
export const billing = app('billing', node('./apps/billing'), {
    needs: { ledger, warehouse, invoices: receive(invoices, { database: ledger }), imports: queue({ database: warehouse }) },
});
```

App code, each transactional call in the app's own SQL and each name read from its record:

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
# apps/media/media/work.py: the run waits on its own correlated event; completion opens the transaction its result commits in
async def transcode(upload: Upload, ctx: Context) -> None:
    rendition = await ctx.step("render", lambda: render(upload))
    if await ctx.wait(f"approved:{upload.id}", timeout="7d") is None:
        return await ctx.fail("not approved")
    async with pool.connection() as conn, conn.transaction():
        await conn.execute("select zirbana.complete(%s, %s)", (ctx.id, ctx.delivery))
        await conn.execute("insert into rendition (upload, path) values (%s, %s)", (upload.id, rendition))
        await conn.execute("select zirbana.send(%s, %s)", (r.transcoded.name, Jsonb({"id": upload.id})))

await run(worker("transcode", source=queue(r.uploads, Upload), handle=transcode),
          worker("feed", source=stream(r.activity, Activity, from_="start"), handle=index))
```

- `receive(<queue>)` under `needs` makes its app the queue's one receiver, and every other app naming the queue sends to it; `mail({ receive })` of `shape-whole.md` uses the word for the same concept
- A private queue (`jobs: queue()`) is received by its own app, with no word
- `database` names, by value, the PostgreSQL request a queue's work commits in, on `receive(...)` or a private `queue(...)`, and only where the receiving app holds several; one value per queue, since a queue has one home
- `in`, which all three readers proposed, is a keyword of Python, C#, and Rust, and `SHAPE.md` section 07.1 holds that no field needs a reserved word
- A stream has no receiver: every app naming it sends to it, and each worker over it reads as its own group, named by its app and its worker
- `zirbana.send`, `zirbana.emit`, `zirbana.complete`, and `zirbana.step` are SQL functions of the work schema in every database of an app naming a queue or a stream, so each joins whichever transaction app code opens, in any language, with no library
- `zirbana.complete` or `zirbana.step` is the first call of a handler's transaction: it fences at once and names the job for each send after it, which then takes an identity a rerun repeats (section 05.5 row [07])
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
- `forms: [neon.postgres()]` moves each PostgreSQL instance by the move `shape-whole.md` [new-5] derives, carrying every work table and stream log as ordinary rows; sends commit into their own outboxes during the fence and move after it, and receipts make each retry safe (section 03.1 row [05])
- The mover runs as two replicas in the cluster; admission by receipt keeps two at once correct (trial W2)
- A stream grown past its share of its instance's volume takes `instance(postgres, 'events', { serves: [activity] })`, one environment row, since a stream sits in a database of its own
- No word names a home database, an outbox, a mover, a receipt, a window, or an allocation: each is derived from `receive`, `database`, the app's requests, placement, and each form's restore window
- `shape-whole.md` [new-1] and [new-4] move `forms` to the backend and `servers` and `on` into `place`, which changes no line of this topic

## [03]-[ENGINE]

### [03.1]-[JOINS]

| [INDEX] | [JOIN]                            | [STATED_BY]                            | [ENGINE_DOES]                                                                                                                            |
| :-----: | :-------------------------------- | :------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Queue and its home database       | `receive`, a private queue, `database` | Picks the receiving app's one PostgreSQL request, the one `database` names, or a database of the app's own where it holds none           |
|  [02]   | Stream and its log                | A `stream()` request                   | Makes a database of the stream's own on the environment's PostgreSQL instance, with its intake, head, log, and group rows                |
|  [03]   | App data and its sends            | Any queue or stream in `needs`         | Installs the work schema in each PostgreSQL database of the app, with one row per queue and stream it names                              |
|  [04]   | Sources, homes, and the mover     | Named values in two apps' needs        | Runs one derived mover per environment, the worker core's own program, with a role in each database it takes from or admits into         |
|  [05]   | Outbox and home                   | Same                                   | Mover reads a source with no lock held, admits by receipt in one home transaction, then acknowledges with the home's acceptance number   |
|  [06]   | Sender with no PostgreSQL request | A queue or stream in its `needs`       | Gives it a role in the home or the stream's database granted `send` and `emit` alone, its record's `URL` naming that database            |
|  [07]   | Receipt and its source            | Each source's form                     | Retires a receipt only once its source reports the row settled: acknowledged earlier than the source's own restore window, or gone       |
|  [08]   | Outbox and its home               | The home's form                        | Keeps acknowledged rows past the larger of both windows and a day                                                                        |
|  [09]   | Home restore and its sources      | `zirbana restore`                      | Reopens in each source the rows whose acceptance number passes the restored home's high-water                                            |
|  [10]   | Vendor event and its subscribers  | Each app's `<vendor>.events`           | Relay commits the event and one outbox row per subscribing queue in its own database before it answers, and the mover takes them         |
|  [11]   | Schedule and its slot             | `schedule(cron, { into })`             | Nothing new: the slot row and the job commit in one statement in the queue's home                                                        |
|  [12]   | Durable run and an event          | `emit(queue, name)` from any app       | Event takes the send's path to the queue's home, where an emission and a wait on one name take one lock                                  |
|  [13]   | Roles and the instance            | Processes, replicas, the mover         | Sets each role's `CONNECTION LIMIT`, `idle_in_transaction_session_timeout`, and `temp_file_limit`, and `max_connections` above their sum |
|  [14]   | Stream and its allocation         | Placement of its instance              | Splits a quarter of the instance volume's free space at apply evenly among its streams; past it the mover drops the oldest partition     |
|  [15]   | Two kept Valkey requests          | Each `kv()`                            | Derives one Valkey server per request, its `maxmemory` from its machine's memory, every cache sharing one                                |
|  [16]   | Queue home moved                  | A `receive` or `database` changed      | Moves the queue's whole state with `shape-whole.md` [new-5]'s move, fencing the old home (section 03.2)                                  |

- Row [04] answers WM2 F4, F8, and F11 together: transfer and retention run whether or not any handler runs, a stream with no reader still drains its senders, and connections count one mover per database, never every replica of every receiving app times every source
- Decision [19] stands: the mover's work is derived from `receive`, `database`, and stream requests of the definition, never from a worker's sources
- Row [07]'s window is the oldest point `zirbana restore` accepts for that form: the environment's backup retention on a machine, and the vendor's history at Neon, 6 hours on its free plan, 7 days on Launch, and 30 on Scale (`neon.com/docs/introduction/plans`, updated 2026-11-24); a Neon snapshot the engine did not take is no restore point of this product's, and `zirbana restore` refuses a point past the window by name
- Row [09] compares acceptance numbers and no clock: a row whose number passes the high-water was accepted after the restore point, and one at or below it was either held by a receipt the restore kept or retired by its source's word (trial W4)
- Row [14] is the answer to question [09] (section 05.4)

### [03.2]-[DERIVED_FACTS]

| [INDEX] | [FACT]                                       | [OWNER]                                  | [WRITTEN]                   | [CHANGED_BY]                                                   |
| :-----: | :------------------------------------------- | :--------------------------------------- | :-------------------------- | :------------------------------------------------------------- |
|  [01]   | Home of each queue and log of each stream    | Rows of `zirbana.queue` in each database | Apply that adds the request | A `receive` or `database` changed; the plan shows it as a move |
|  [02]   | Mover and sender roles                       | Same rows, and the secret store          | Apply that adds a database  | A source, home, or sender added or removed                     |
|  [03]   | Restore windows of each database             | `zirbana.self` and `zirbana.queue` rows  | Apply                       | Backup retention, or a form's history window                   |
|  [04]   | Role bounds, `max_connections`, `maxmemory`  | Instance and role settings               | Apply                       | Replicas, pool size, mover replicas, memory, volume            |
|  [05]   | Each stream's allocation                     | The stream database's head row           | Apply                       | Free volume at apply, streams placed on the instance           |
|  [06]   | Receipts, acceptance numbers, high-water     | Work schema of each home                 | Each admission              | Retirement by the source's word, and the restore's reset       |
|  [07]   | Outbox rows, jobs, operations, waits, events | Work schema of each database             | Each send, lease, and step  | Retention, the windows of row [03], and the restore act        |

A change of a queue's home (a `receive` moved, a private queue made named, `database` changed) moves the queue's complete live and recovery state, never its waiting work alone (WM2 F10): the mover stops admitting into the old home and its `zirbana.queue` row turns to `home = false`, so later sends there commit into its outbox; waiting and finished jobs within retention, receipts with their acceptance numbers, the high-water, slots, operations, waits, and events copy into the new home with their ids; holders of old deliveries are fenced, since every delivery token is unknown in the new home; records change; the mover resumes, and the old home's rows go once the target is verified. The move is a phase of `shape-whole.md` [new-5]'s move, never a second mechanism.

### [03.3]-[RESTORE]

Crash recovery keeps every committed transfer. A restore of one database rolls back its recovery domain on purpose, and promises no causal order across databases or outside systems (WM2 F2):
- Before it acts, `zirbana restore` lists from other databases' rows what its point drops: receipts in other homes naming outbox rows the restored database no longer holds, acknowledgments its sources will reopen by the high-water, and jobs of other homes accepted from it after its point
- Handlers it reruns send the same identities as their first run, so other homes answer `duplicate` (trial W6)
- Work accepted elsewhere from rows it no longer holds stays accepted, and the list is the reconciliation the owner acts on
- A restore of every database of an environment to one point is the coordinated form, which costs independent restores and changes no line of app code

## [04]-[MEMBERS_AND_VENDORS]

### [04.1]-[SELF_HOSTED]

| [INDEX] | [MEMBER]             | [RELEASE]          | [LICENSE]    | [MEASURED_HERE]                                                                                     |
| :-----: | :------------------- | :----------------- | :----------- | :-------------------------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL           | 19.0, 2026-11-19   | PostgreSQL   | 29.6 MiB fresh; a stream at 6,911 durable sends a second held 279 MiB at most; section 05.4         |
|  [02]   | Work schema          | This product's SQL | MIT          | Sections 05.2 and 05.4; no extension, no preload                                                    |
|  [03]   | Mover                | The worker core    | MIT          | Not measured: a Rust process of the core, measured by `docker stats` in slice [03]'s live case      |
|  [04]   | pgBackRest           | 2.60.1, 2026-11-16 | MIT          | `research/queue-model.md` section 03.6: `--db-include` still recovers the whole instance            |
|  [05]   | Valkey               | 9.2.0, 2026-11-19  | BSD-3-Clause | 3.66 MiB fresh (round two), for caches and kept keys alone                                          |
|  [06]   | NATS server, refused | 2.15.3, 2026-11-11 | Apache-2.0   | 3.2 MiB fresh, 65 to 417 MiB under the same load; 199 bytes of memory per message id kept for dedup |

- pgmq 1.13.2 and pg_partman 5.5.1 leave the member and the image S1 landed; pg_partman stays a consumer-requestable extension (`postgres.extensions`) where it is in the image's list, which `research/postgres-19.md` owns
- Cost to the company with no money: its machine and nothing signed up for; the work schema and each stream add no server, the mover adds one small process, and each `kv()` request a Valkey server of about 4 MiB idle
- Disk: an acknowledged outbox row about 473 bytes and a receipt 108 (round three's R3), and a stream entry of 256 bytes 360 bytes in its log (section 05.4); the plan prints each window's and each stream's disk at 1, 10, and 100 sends a second

### [04.2]-[HOSTED]

The vendor table of the second round stands (Neon, Supabase, RDS, Cloud SQL, Crunchy Bridge, PlanetScale), with these corrections:
- Every vendor installs the work schema as plain SQL: functions in `plpgsql` and `sql` over tables, `uuidv7()` and `md5()` of the core server, and no extension
- A vendor offering no major 19 is refused under the held major; Neon offers 19 (`neon.com/blog/postgres-19-is-out-try-it-on-neon`)
- Neon bills compute, not databases (WM2 F11): the databases of one project share one compute, and any poll shorter than five minutes keeps it awake, 0.25 CU for 30 days being 180 CU-hours against the free plan's 100 per project; the free plan holds 1 GB of storage per project, which outboxes, receipts, and logs count against, and the plan states both
- LISTEN fails through every vendor's transaction-mode pooler, and no part of this form uses it
- NATS's one hosted form is Synadia Cloud, whose Personal plan reads as $0 with 10 connections, 5 GiB of storage, and 10 GiB of traffic, in secondary listings (`docs.synadia.com/cloud/pricing` did not render its table); no machine or database vendor of this product offers it
- `ALTER ROLE … SET` and `SET ON PARAMETER temp_file_limit` stay unverified at each vendor (section 07)

## [05]-[QUESTIONS]

### [05.1]-[FAULTS_OF_THE_SECOND_ROUND_AND_THE_READERS]

Each fault of `behind/second-round-work-model-2.md` (WM2) and each point where a reader of `behind/answers.md` departs, with its outcome here:

| [INDEX] | [FAULT]                                                            | [OUTCOME]                                                                                                                     |
| :-----: | :----------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | WM2 F1: receipts retired by age repeat work with no restore        | Landed: a receipt retires by its source's word alone; trial W3 accepted once where the age rule accepted twice; [new-4]       |
|  [02]   | WM2 F1: unequal windows reopen retired work after a home restore   | Landed: acceptance numbers and the home's high-water; W4 reopened B alone where the receipt rule re-accepted A; [new-4]       |
|  [03]   | WM2 F1: Neon snapshots outlive the history window                  | Landed: a point past the window is refused by `zirbana restore`; section 03.1                                                 |
|  [04]   | WM2 F2: restores promise causal consistency they cannot keep       | Landed: section 03.3's contract and list; [new-11]                                                                            |
|  [05]   | WM2 F3: `<job>:<step>` is no uuid and names one send per step      | Landed: the n-th send under a step is `md5(job/step/n)` as a uuid, distinct per send and repeated by a rerun; W6; [new-3]     |
|  [06]   | WM2 F3: TigerBeetle's id is a u128, not text                       | Landed: `ctx.key(name)` returns that uuid's 128 bits; section 05.7                                                            |
|  [07]   | WM2 F4: a source lock held across a home commit                    | Landed: the read holds no lock, admission inserts the receipt first; W2 moved 50,000 under two movers with no error           |
|  [08]   | WM2 F4: `coalesce(j.id, f.id)` names no holder                     | Landed: a merge records the holder's id and disposition `merged`                                                              |
|  [09]   | WM2 F5: an expired lease no one replaced still completes           | Landed: a token and a deadline checked against `clock_timestamp()` under the row's lock; W5 raised `ZW001`; [new-5]           |
|  [10]   | WM2 F6: wait and emit race; sleeps recomputed; timeouts not fixed  | Landed: one lock per queue and name, a sleep's first deadline kept, an outcome recorded once; W7, W8; [new-7]                 |
|  [11]   | WM2 F6: a renamed step makes a new external operation              | Landed: a replay meeting a step name other than its next recorded one fails the run as `diverged`; [new-7]                    |
|  [12]   | WM2 F7: `queues: true` homes every queue of an app in one database | Landed as `database` per queue; the readers' `in` refused by `SHAPE.md` section 07.1; [new-1]                                 |
|  [13]   | WM2 F8: a stream's record cannot name both endpoints               | Landed: app code sends through its own database, the record's `URL` is the log, groups are `(app, worker)`; [new-6], [new-14] |
|  [14]   | WM2 F9: the log trial was an ordering mechanism                    | Landed: partitioned by `(stream, position)`, groups fenced, partitions dropped under load; section 05.4                       |
|  [15]   | WM2 F10: a home move left receipts behind                          | Landed: the whole state moves inside [new-5]'s move; section 03.2; [new-17]                                                   |
|  [16]   | WM2 F11: costs priced per database and per process                 | Landed: Neon per compute, connections per mover, retained bytes per window and stream; section 04                             |
|  [17]   | WM2 F12: the pgmq comparison was a producer ceiling                | Landed as a correction; the throughput claim leaves and the reason is control of the job table; section 05.3                  |
|  [18]   | `codex` [13]: JetStream holds streams                              | Refused by section 05.4's run and facts                                                                                       |
|  [19]   | `codex` [09]: bound by bytes, refusing new entries when full       | Landed in part: a derived byte bound; refusal at the log refused, since outbox rows fill the same volume; section 05.4        |
|  [20]   | `agy` [14]: steps in a phase [W4] after [W3]                       | Refused: steps are functions of the same schema and land in [W2]; [W4] leaves; section 09                                     |
|  [21]   | `opus` [11]: pg_partman stays a requestable extension              | Landed: it leaves the queue alone; section 04.1                                                                               |

### [05.2]-[TRANSFER_AND_COMPLETION]

`trials/work/work3.sql` holds the schema, `mover.sql` the mover's stand-in over `dblink`, and `cases.sh` the cases, with database `api` home of `transcoded` and source of `uploads`, and `media` the reverse; a restore is a template copy made at the point and renamed back (`cases.out`, `cases-w3w4.out`, `w3b.out`):

| [INDEX] | [CASE]                                                              | [RESULT]                                                                                               |
| :-----: | :------------------------------------------------------------------ | :----------------------------------------------------------------------------------------------------- |
|  [W1]   | Crash after the home's commit, before the acknowledgment            | Two jobs, receipts `job,job`, none unacknowledged after the next transfer                              |
|  [W2]   | Two movers draining 50,000 rows of one source at once, no lock held | No error, 50,000 jobs of 50,000 distinct ids, 50,000 receipts                                          |
|  [W3]   | An acknowledgment that never commits, past the source's 2 s window  | Source let go no receipt while unacknowledged; one acceptance; the age rule accepted it twice          |
|  [W4]   | Home restored after A's receipt retired and before B's acceptance   | High-water 1 reopened B alone, jobs `B`; reopening by missing receipt re-accepted `A`                  |
|  [W5]   | A lease lapsed with no other delivery, then completed               | `ZW001`: the delivery no longer holds its lease                                                        |
|  [W6]   | A completion sending twice, its home restored before it, then rerun | Rerun sent the same two ids; api answered both `duplicate` and held two jobs                           |
|  [W7]   | An emission between a wait's lookup and its registration            | Locked: the emission waited 1,316 ms and woke the run; unlocked: woke none, the run asleep for 3,597 s |
|  [W8]   | A 3 s sleep replayed at 1 s and past it                             | Replay at 1 s kept the first deadline; past it the sleep returned and the attempt count stayed 1       |

- Round three's C2 to C6 and R1 stand where this schema keeps their mechanism: a key merging at acceptance (C2), the relay's rows read by their own receiver (C6)
- C4's clock reset and R1's locked read leave, replaced by W4 and W2
- In W7 the unlocked replay still found the event once forced awake, since an event committed at or before the deadline wins, so the race costs liveness and never the outcome
- W6's api held both receipts as `job`, and the second admission returned `duplicate` without changing them

### [05.3]-[QUESTION_11_WHAT_HOLDS_A_QUEUE]

The form: one SQL file of the worker's own in every PostgreSQL database that names a queue or a stream, with one job table per database holding every queue homed there, and no extension. pgmq and pg_partman leave the queue, the member's preload, and the image S1 landed.

The strongest contrary form is pgmq installed as SQL alone at its tag (`pgmq@v1.13.2:INSTALLATION.md`), with no crate linked into the worker (WM2 F12, `codex` [11]). It fails on what this form must own:
- Every contract the job needs is a column pgmq's table lacks: a delivery token and deadline, a key, an acceptance number, operations, and suspension
- `pgmq.read` fences by `read_ct`, the one column round three's R4 showed lets a stale completion commit after a wait
- pgmq's upgrade scripts alter its tables (`research/queue-store.md` section 13), so columns of this product's own beside them break at its next release
- pgmq's archive retention is pg_partman's convert, which fails on every queue spelled with `-`, at 47 characters, and beside `_default` or `_p<date>` names (`behind/second-round-s2-gaps.md` F1 to F3)
- A table per queue builds an identifier from a queue's name, where River, Oban, Graphile Worker, and pg-boss hold one table per database

The second round's correction stands: `research/work-tools.md` section 12's 120,000 against 55,600 sends a second were producer ceilings over backlogs, so no throughput claim selects the form. What it costs: this product owns the schema's upgrades and its batched deletes, and finished rows held in the table took 85 MB where pgmq's took 27 MB (`answers-agy.md` [11], from `work-tools.md` section 12).

### [05.4]-[QUESTIONS_13_AND_09_WHAT_HOLDS_A_STREAM_AND_WHAT_BOUNDS_IT]

One load on both stores: eight senders of 256-byte entries for 60 s, one group reading 5,000 at a time as it goes, and entries kept 25 s, so retention ran during every read. PostgreSQL ran `trials/stream/st.sql`: senders insert into the stream database's intake, one mover gives positions under the head row's lock 5,000 at a time, the log is partitioned by `(stream, position)` in ranges of 200,000 attached ahead, and whole partitions older than retention are detached `CONCURRENTLY` and dropped while the group reads. NATS ran a file stream with `max_age` 25 s and `max_bytes` 1 GB, published by `nats bench js pub` and read by `nats bench js fetch` on one durable consumer (`run-pg.sh`, `run-nats.sh`, `*.out`):

| [INDEX] | [RUN]                                                   | [ACKNOWLEDGED_ENTRY_LOST_ON_A_HOST_CRASH] | [SENDS_PER_S] | [READ]        | [GAPS] | [LAG_P50_P99] | [SERVER_MEMORY_MAX] |
| :-----: | :------------------------------------------------------ | :---------------------------------------- | :------------ | :------------ | :----- | :------------ | :------------------ |
|  [01]   | PostgreSQL, one send per commit                         | None                                      | 6,911         | All 1,243,158 | 0      | 20 ms, 95 ms  | 279 MiB             |
|  [02]   | NATS, `sync_interval: always`                           | None                                      | 1,795         | All 107,711   | —      | —             | 65 MiB              |
|  [03]   | PostgreSQL, `synchronous_commit = off`                  | At most three `wal_writer_delay`, 600 ms  | 25,781        | All 4,528,173 | 0      | 33 ms, 204 ms | 936 MiB             |
|  [04]   | NATS, default `sync_interval` of 2 minutes              | Up to 2 minutes                           | 33,989        | All 2,039,356 | —      | —             | 417 MiB             |
|  [05]   | PostgreSQL, paced at 10,000, one send per commit        | None                                      | 3,558         | All 640,614   | 0      | 21 ms, 146 ms | 232 MiB             |
|  [06]   | PostgreSQL, paced at 10,000, ten sends per commit       | None                                      | 9,997         | All 599,700   | 0      | 16 ms, 103 ms | 229 MiB             |
|  [07]   | PostgreSQL, paced at 10,000, `synchronous_commit = off` | 600 ms                                    | 9,440         | All 1,702,491 | 0      | 20 ms, 180 ms | 243 MiB             |
|  [08]   | NATS, paced at 10,000, default                          | Up to 2 minutes                           | 10,000        | All 600,000   | —      | —             | 202 MiB             |

- Disk per entry: 360 bytes in the log with its key, 290 bytes in NATS's file store
- Partition drops under reading took 25 to 570 ms each over 33 drops in the PostgreSQL runs, with no read refused and no gap
- One earlier run of row [06] stalled its mover with 440,620 entries waiting and one detach of 10,229 ms; its rerun, sampling every session's wait each 4 s, held 9,997 a second and saw no lock wait, so the stall stays unexplained (section 07 row [01])
- Row [05] paced one commit per send below row [01]'s unpaced rate, which pgbench's schedule lag gives at eight clients; row [06] is the form a sender with no database uses, the core's send gathering one process's concurrent sends into one statement
- Memory includes each server's active file pages; PostgreSQL's rows are the instance every app already runs, and NATS's are a server of its own
- NATS refused a duplicate window above `max_age` (`duplicates window can not be larger then max age`, 10052), and a million message ids held for an hour raised its memory from 36.7 MiB to 235.7 MiB (`nats-dedup.out`)

The form is the PostgreSQL log: a stream sits in a database of its own on the environment's PostgreSQL instance, and NATS JetStream does not enter. What selects it:
1. At the same durability the log took 3.85 times NATS's rate (row [01] against [02]), PostgreSQL's group commit flushing many senders at once where `sync_interval: always` flushes each write
2. At each store's lossy setting NATS took 1.32 times the log's rate (row [04] against [03]), while losing up to 2 minutes of acknowledged entries on a host crash against PostgreSQL's 600 ms
3. A send that joins its sender's transaction needs an outbox and receipts under both stores; under NATS the receipts are message ids held in memory at 199 bytes each for a window no longer than `max_age`, 1.2 GB for 7 days at 10 a second, or a PostgreSQL database beside it, and the log is that database
4. The log restores with its instance by pgBackRest and resets as a queue's home does (section 03.1 row [09]); a NATS stream needs a snapshot and a reset of its own
5. Every PostgreSQL vendor hosts the log, and NATS's one hosted form is a vendor no other part of the product reaches
6. The log adds no server; NATS adds a member, an image, accounts per app, and a backup path

What the log gives up, each with its fact:
- NATS compresses a file stream with `s2`, and the log compresses no row under 2 KB; unread, a cost of disk alone
- JetStream replicates a stream across three servers, and the log replicates as its instance does, which is that instance's form for every other share
- `async-nats` 0.53.0 needs `time` only through feature `jetstream` (`Cargo.toml:99-104`), and its core client builds without it, so the bans never decided this: `codex` [13]'s exception is moot
- Each fact above is from one guest whose commit flush bounds PostgreSQL; a rented NVMe machine raises row [01], unread

Question [09] answered: `retention` is the one word a consumer writes, and every stream is also bounded by bytes, derived. The streams of one instance share a quarter of its volume's free space at apply, evenly, recorded in each stream's head row; when the mover attaches a partition and the stream's partitions pass that allocation, it drops the oldest, counting the entries no group read in the stream's `dropped` metric and its alert. Kafka (`retention.bytes`), NATS (`max_bytes` with `discard: old`), and Valkey (`MAXLEN`) each bound a log by size beside age. Refusing new entries at the bound, `codex` [09]'s form, is refused: a transactional send commits into its sender's outbox on the same instance's volume, so refusal moves the bytes and bounds none. `serves` gives a stream an instance of its own, whose volume's quarter it takes whole.

### [05.5]-[QUESTION_14_DURABLE_STEPS]

Durable steps enter the first build. Every semantic `behind/second-round-work-tools.md` F5 and WM2 F6 name, with its form and the case that ran it:

| [INDEX] | [SEMANTIC]            | [FORM]                                                                                                                                       | [CASE]                  |
| :-----: | :-------------------- | :------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------- |
|  [01]   | Step                  | `zirbana.step(id, delivery, name, result)` in app SQL, fenced; its first result kept in `zirbana.op` and returned to every replay            | Round three, `op` table |
|  [02]   | Correlated wait       | `ctx.wait(name, { timeout })`; the outcome is the event emitted at or before the wait's deadline, else `timeout`, recorded once              | W7                      |
|  [03]   | Early event           | The first `emit` per queue and name is kept, and a later wait finds it at once                                                               | W7's replay             |
|  [04]   | Wait and emit at once | Both take one advisory lock per queue and name, so neither commits unseen by the other                                                       | W7                      |
|  [05]   | Sleep                 | `ctx.sleep(d)` records its deadline at its first call, and a replay reads it                                                                 | W8                      |
|  [06]   | Suspension            | A sleep or wait clears the delivery token and the deadline in its transaction, and gives back its attempt                                    | W7, W8                  |
|  [07]   | Operation identity    | The n-th send after `complete` or `step` in one transaction is `md5(job/step/n)` as a uuid; `ctx.key(name)` is `md5(job/key:name)` as a uuid | W6                      |
|  [08]   | Delivery and attempt  | A lease sets a token and a deadline; `attempt` counts leases not ended by suspension                                                         | W5, W8                  |
|  [09]   | Deploy between steps  | A replay consumes recorded steps in order, and a step name other than its next recorded one fails the run as `diverged`                      | Unread                  |
|  [10]   | Retention             | Operations, waits, and events of a run not yet finished are kept whatever their age                                                          | Unread                  |
|  [11]   | Cancellation, redrive | Owed, as `SHAPE.md:527` plans redrive                                                                                                        | —                       |

- A run is a job of its queue, so leases, fences, retries, the dead place, and the transfer serve steps with no second lease model
- Row [09] is Temporal's non-determinism error in this form's terms: a new step after the recorded ones runs, and a renamed one never makes a second payment
- `emit` names a queue so the event takes the send's path to that queue's home, and an app emitting to a queue it does not name is refused at check
- Absurd 0.5.1 is not used whole: five tables per queue, no delay at spawn, CI on 16 alone, and SDKs in three of the four languages (`research/queue-alternatives.md` sections 02 and 03); its lock order between event and run rows is the one row [04] takes
- Why the first build: seven of ten companies meet durable steps in their first year (`coverage.md` section 02), `BRIEF.md` places background work with durable steps inside, and the functions are the same schema's, so a later phase would rewrite the job table they read

### [05.6]-[SHARING]

Where two requests share a server, a limit, or a failure under this form, against `research/queue-model.md` section 05:

| [INDEX] | [SHARING]                                | [BOUND]                                                                      | [HOLDS]                                                                  |
| :-----: | :--------------------------------------- | :--------------------------------------------------------------------------- | :----------------------------------------------------------------------- |
|  [01]   | An app's data and the queues it receives | None; both are the app's                                                     | Taken on purpose                                                         |
|  [02]   | A sender's outbox and the home's intake  | A sender's long transaction holds its own outbox's dead rows                 | In part: it slows its own sends alone                                    |
|  [03]   | Every app's databases on one instance    | Connections and temporary files per role; disk, WAL, crash none              | Placement outcome, printed by the plan                                   |
|  [04]   | A stream and the apps on its instance    | Its derived byte allocation, enforced by its one writer                      | Yes for disk; `serves` splits the rest                                   |
|  [05]   | Every transfer of an environment         | One task and connection per database inside the mover, each with a deadline  | In part: a mover crash pauses all, `keep` restarts it, and no send fails |
|  [06]   | Two kept Valkey requests                 | A server each                                                                | Yes                                                                      |
|  [07]   | Every app's caches                       | One server, `allkeys-lru`                                                    | Yes: eviction is a cache's contract                                      |
|  [08]   | A Valkey server and its process          | `maxmemory` bounds data; replication buffers and a fork's copies sit outside | Unverified past `maxmemory` (WM2 F11)                                    |

- Row [04] is a bound the server does not state: the mover is the log's only writer, so its allocation holds to within one partition's width, which is why the byte bound needs no consumer word
- `transaction_timeout` stays off every runtime role, since round three's R2 ended a long read's session
- `temp_file_limit` holds per process and leaves explicit temporary tables out, so each role takes the limit that keeps its connections' sum under half the instance's free volume at apply, beside the streams' quarter
- `CONNECTION LIMIT` is approximate under a race (`CREATE ROLE`), so `max_connections` sits above the sum of every role's limit with the superuser reserve

### [05.7]-[COMPANIES]

| [INDEX] | [COMPANY]          | [SERVED_WITH_NO_SECOND_FILE]                                                                                      | [GAP]                                         |
| :-----: | :----------------- | :---------------------------------------------------------------------------------------------------------------- | :-------------------------------------------- |
|  [01]   | Marketplace        | Relay rows per subscribing queue, payout sent in the payment's transaction, keyed by event id                     | Limits per seller account                     |
|  [02]   | Tenant SaaS        | Imports and reports per tenant on private queues; one database restored with its list                             | Cells: `shape-whole.md` section 05.3 row [05] |
|  [03]   | AI product         | Node API sends, Python GPU app `receive`s, long runs as steps with recorded outcomes                              | None read                                     |
|  [04]   | Ledger             | Posting and completion in one transaction, a stale lease aborting the posting                                     | A TigerBeetle effect, below                   |
|  [05]   | Device fleet       | Commands by queue, telemetry on a stream of its own instance by `serves`, sends gathered per process              | A rate past one primary's write rate          |
|  [06]   | Media pipeline     | Upload, transcode, thumbnail apps each `receive` the next hop; a restored transcoder resends same ids             | None read                                     |
|  [07]   | Analytics product  | Capture as a stream with no PostgreSQL of the ingest app's own; billing and events in two databases by `database` | Same rate as row [05]                         |
|  [08]   | Mobile backend     | Push and mail per message, keyed per recipient                                                                    | Push stays at least once outward              |
|  [09]   | Shop               | Delayed reservation release with its sleep's deadline kept, abandoned cart by key                                 | None read                                     |
|  [10]   | Developer platform | Customer webhooks through `webhooks()` (`integrations.md`), usage metering by schedule                            | Rate limits per customer                      |

The central assumption is that every effect a handler must commit with its completion sits in one PostgreSQL database of the receiving app. A ledger posting into TigerBeetle beside PostgreSQL breaks it: no PostgreSQL transaction reaches TigerBeetle. Traced through the form, the handler passes `ctx.key('post')`, a uuid's 128 bits, as TigerBeetle's transfer `id`, a u128 that may be neither 0 nor its maximum (`docs.tigerbeetle.com/reference/transfer`), then completes in PostgreSQL. A crash between the two repeats the delivery, the repeat derives the same key, and TigerBeetle answers `exists` where every field matches, which the handler takes as done, and an `exists_with_different_*` result, which it fails as a conflict. The form serves it at least once with an idempotent effect, and a stale lease's posting is held by that id alone, never by the fence.

The stream's central assumption is that a stream's writes fit one PostgreSQL primary. A device fleet grown to 100,000 entries a second breaks it: one primary on this guest held 25,781 a second at its lossy setting, `serves` buys a machine of its own, and past that primary's rate this form has none. JetStream's cluster or Kafka would enter there as a second member of the stream category under the same consumer words, which no company of section 01 reaches in its first year.

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16. Each names what it replaces or amends; round three's rows of this file are replaced whole by these:

> | [new-1] | Each queue has one home database: a private queue's is its app's, and a named queue's is that of the one app whose `needs` holds it as `receive(<queue>)`, every other app naming it a sender; within the receiving app the home is its one PostgreSQL request, the request `database` names on `receive(<queue>, { database })` or `queue({ database })` where it holds several, or a database of the app's own where it holds none; a sender holding no PostgreSQL request sends into the home under a role granted `send` and `emit` alone; a named queue with no or two `receive`, an app receiving a queue among several PostgreSQL requests with no `database`, and a `database` naming no PostgreSQL request of that app are refused at check, naming the queue or the app; replaces decisions [282] and [371], `shape-whole.md` [new-12], and round three's `queues: true`, and amends decisions [109], [153], and [511] | A completion joins only a transaction on the home's database, decision [19] keeps a worker's sources out of every plan, two queues of one app can commit in two databases, and `in` is a keyword of Python, C#, and Rust (`behind/second-round-work-model-2.md` F7, `SHAPE.md` section 07.1) (work model, 2026-11-25) |

> | [new-2] | The work schema is one SQL file of the worker's own, versioned by the engine, installed by the engine in every PostgreSQL database of every app that names a queue or a stream and in each stream's database, and by `install` in a program with no backend: `zirbana.self` and `zirbana.queue` rows of the engine's, one `zirbana.job` table per database holding every queue homed there, `zirbana.outbox` ordered by a sequence, `zirbana.received`, `zirbana.high`, `zirbana.slot`, `zirbana.op`, `zirbana.wait`, and `zirbana.event`, and in a stream's database its intake, head, log, and readers; a queue's name is a column value; pgmq and pg_partman leave the queue, the PostgreSQL member's preload, and the image of slice S1; replaces decisions [122], [300], [302], [303], and [342], the pgmq and pg_partman lines of decisions [64] and [326], and `BRIEF.md` decisions [38] and [53], and amends decision [111], whose queue limit becomes a share name's own | Every contract a job needs is a column pgmq's table lacks, pgmq fences by `read_ct`, its upgrades alter its tables, and pg_partman's convert fails on `-`, at 47 characters, and beside `_default` (`behind/second-round-s2-gaps.md` F1 to F3, `behind/second-round-work-model-2.md` F12) (work model, 2026-11-25) |

> | [new-3] | `zirbana.send(name, message, key, delay, headers)` returns the send's id: outside a handler's transaction a `uuidv7()`, and after `zirbana.complete` or `zirbana.step` in one, the n-th send under that step is `md5(<job>/<step>/<n>)` as a uuid, so a rerun after a rollback or a restore sends the same ids; in a queue's home it inserts a job, a key held by a waiting job merging into that job, and elsewhere an outbox row with a digest of its message; a stream's send refuses `key` and `delay` by name; a name the database does not know raises `ZW002` naming it; amends decisions [131] and [301] | Two sends in one step need two identities and a restored handler's resend must meet its receipt (trial W6, `behind/second-round-work-model-2.md` F3) (work model trials, 2026-11-25) |

> | [new-4] | One mover per environment, the worker core's own program as a derived process, two replicas in a cluster, takes each source's unacknowledged rows by a read holding no lock, admits them in one transaction of the home by inserting each receipt first with `ON CONFLICT DO NOTHING`, making a job, a merge, or a log entry only for an id admitted then and recording its disposition (`job`, `merged`, `duplicate`, or `conflict` where the digest differs) and the home's acceptance number, raising the home's high-water in that transaction, then acknowledges each row with its number in the source; a home drops a receipt only for an id its source reports settled, acknowledged earlier than the source's own restore window or gone, and a source deletes acknowledged rows past the larger of both windows and a day; after a home is restored, each source reopens the rows whose acceptance number passes the restored high-water before the mover resumes; a window is the oldest point `zirbana restore` accepts for its form, which refuses a point past it; replaces round three's [new-4] and decision [305]'s transfer by a receiving core | Two movers moved 50,000 rows with no error and no lock held (W2); a receipt kept until its source's word accepted once where retirement by age accepted twice (W3); the high-water reopened what the restore lost and nothing retired (W4) (work model trials, 2026-11-25) |

> | [new-5] | A lease sets the job's `delivery` to a new `uuidv7()` and its `lease_until`; `complete`, `renew`, `fail`, `step`, `sleep`, and `wait` lock the job's row and raise `ZW001` unless that delivery holds it and `lease_until` is past `clock_timestamp()`, aborting the transaction and its effect; a sleep or wait clears both in its transaction; `complete` or `step` called first in a handler's transaction names its job for the sends after it; amends decisions [129] and [303] | A lapsed lease no one replaced completed under the round-three predicate and raises `ZW001` here (W5), and `now()` holds the transaction's start (`behind/second-round-work-model-2.md` F5) (work model trials, 2026-11-25) |

> | [new-6] | A queue's record holds `STORE`, `URL`, and `NAME`, where `URL` names the home for its receiver and for a sender holding no PostgreSQL request, and the sender's own database for any other; a stream's record holds `STORE`, `URL` naming the stream's database, `NAME`, and `RETENTION`; app code sends through its own database's connection, and a worker over a queue not homed at its `URL` is refused at its first lease, naming the receiving app; amends decisions [283], [287], [333], [376], and [498], and `crates/catalog/src/lib.rs:69` | The worker reads only its link (`SHAPE.md:518`), a sender's transaction sits in its own database, and the log is the stream's reading endpoint (`behind/second-round-work-model-2.md` F8) (work model, 2026-11-25) |

> | [new-7] | A handler's steps, sleeps, and waits belong to its job and enter the first build: `zirbana.step` keeps a step's first result in `zirbana.op` inside the transaction app code opens and returns it to every replay; `ctx.sleep(d)` records its deadline at its first call; `ctx.wait(name, { timeout })` and `emit(queue, name, payload)` take one advisory lock per queue and name, the wait's outcome being the event emitted at or before its deadline, else `timeout`, recorded once; the first emission per queue and name is kept for the queue's retention; a replay meeting a step name other than its next recorded one fails the run as `diverged`; `ctx.key(name)` is `md5(<job>/key:<name>)` as a uuid; operations, waits, and events of an unfinished run outlive every retention; replaces round three's [new-7] and amends decisions [95] and [129] | An emission between a wait's lookup and registration left the run asleep 3,597 s unlocked and woke it locked (W7), a replayed sleep kept its first deadline (W8), and a renamed payment step would make a second payment (`behind/second-round-work-model-2.md` F6) (work model trials, 2026-11-25) |

> | [new-8] | Each runtime role is set by `ALTER ROLE … IN DATABASE … SET` to `idle_in_transaction_session_timeout = '1min'`, takes `CONNECTION LIMIT` of its processes' replicas times decision [306]'s pool and two more, the mover's role in each database two per mover replica and one more, and a `temp_file_limit` whose product with that limit, summed over the instance's roles, stays under half its free volume at apply; `max_connections` sits above every limit's sum; amends decisions [277] and [329] | `transaction_timeout` ended a long read's session (round three's R2), `temp_file_limit` holds per process, `CONNECTION LIMIT` is approximate, and the mover replaces every receiving replica's connection to every source (`behind/second-round-work-model-2.md` F11) (work model, 2026-11-25) |

> | [new-9] | The mover polls each source and each home's workers poll it as decision [305] states, with no `LISTEN`; a plan placing a polled database on a scale-to-zero form states the compute it keeps awake per compute, the databases of one Neon project sharing one | Neon bills compute, not databases, and suspends after five minutes with no query (`neon.com/docs/introduction/plans`, 2026-11-24) (work model, 2026-11-25) |

> | [new-10] | A derived Valkey server serves one `kv()` request, its `maxmemory` drawn from its machine's memory as placement records it, with a container limit above it, and every app's cache shares one server; Valkey serves no stream; amends decisions [109], [264], and [484], and `SHAPE.md:227` | Two kept requests on one server refused each other's writes (round two), and a fixed `maxmemory 1gb` ignores the machine (work model, 2026-11-25) |

> | [new-11] | Every app's databases on one derived instance share its disk, WAL, restore point, and crash, which the plan prints beside each request it holds, and an instance with `serves` splits them; a restore of one database restores its instance beside it, copies that database back, runs [new-4]'s reopening for each source, and lists before it acts the receipts, acknowledgments, and jobs other databases hold of rows it drops, promising no causal order across databases; a restore of every database of an environment to one point is its coordinated form; replaces round three's [new-11] | Independent restores leave work accepted elsewhere, which no window repairs, and a rerun's same ids keep its own resends single (`behind/second-round-work-model-2.md` F2, trial W6) (work model, 2026-11-25) |

> | [new-12] | Within one test scope, a fixture of a PostgreSQL share is one copy of that share's template database holding its work schema, and a queue fixture of the same app and scope names that copy; amends decision [291] | A template copy carried queues, messages, the key index, and grants (`research/queue-model.md` section 03.5) (work model, 2026-11-24) |

> | [new-13] | The mover deletes finished and dead jobs past their queue's `retention`, receipts their source settled, and operations, waits, and events of finished runs past retention, each in batches once a minute, and detaches `CONCURRENTLY` and drops each log partition whose newest entry passes its stream's `retention`; amends decision [340] | No extension removes rows by age on 19 (`research/queue-store.md` section 07), and 33 detaches under reading took 25 to 570 ms with no read refused (section 05.4) (work model trials, 2026-11-25) |

> | [new-14] | A stream is a log in a database of its own on the environment's PostgreSQL instance: an app holding a PostgreSQL request sends through its outbox and one holding none into the stream's intake, the core gathering one process's concurrent sends into one statement; the mover gives each entry its position under the stream's head row lock, into a log partitioned by `(stream, position)` in fixed ranges attached ahead; each worker reads as group `(app, worker)` past its kept position under a token and a deadline in that database, replicas sharing the group; `from: 'start'` reads from the first kept entry; NATS JetStream is no member of the stream category; replaces decisions [310], [311], [312], [313], and [470], and amends decisions [29], [264], and [333], `BRIEF.md` decision [38], and `SHAPE.md:225` and `:544` | The log took 6,911 sends a second at full durability where JetStream took 1,795, read every entry with no gap while partitions dropped, and needs the receipts a transactional send needs anyway, which NATS holds at 199 bytes of memory per id (section 05.4) (work model trials, 2026-11-25) |

> | [new-15] | The relay commits each vendor event and one outbox row per subscribing queue in its own database, which the mover takes as any source; its role in an app's database leases and completes that app's integration queues alone; amends `integrations.md` [new-7] and its row [17] | An internet-facing process reads only rows of queues it works (round three's C6), and the mover holds every transfer (work model, 2026-11-25) |

> | [new-16] | `retention` is the one word bounding a stream; the streams of one instance share a quarter of its volume's free space at apply evenly, recorded in each head row and printed by the plan with its time to fill at 1, 10, and 100 entries a second, and when the mover attaches a partition past that allocation it drops the oldest, counting unread entries in the stream's `dropped` metric and its alert; `serves` gives a stream its own instance's quarter whole; amends decisions [264] and [470] | Refusing new entries at a bound moves a transactional sender's bytes into its outbox on the same volume, and Kafka, NATS, and Valkey each bound a log by size beside age (section 05.4) (work model, 2026-11-25) |

> | [new-17] | A change of a queue's home moves its waiting and finished jobs, receipts with their acceptance numbers, high-water, slots, operations, waits, and events with their ids, as a phase of `shape-whole.md` [new-5]'s move: the old home stops admitting and sends there commit into its outbox, every old delivery is fenced, records change, and the mover resumes once the target is verified | A retry after cutover meets its receipt only where receipts moved (`behind/second-round-work-model-2.md` F10) (work model, 2026-11-25) |

## [07]-[OPEN]

| [INDEX] | [QUESTION]                                                              | [CLOSED_BY]                                                                                  |
| :-----: | :---------------------------------------------------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | The mover stall of one run of section 05.4 row [06]                     | `run-pg.sh 10000 on 10` five times with `log_lock_waits = on`, reading the log of each stall |
|  [02]   | A stream's rate on a rented NVMe machine, one send per commit           | `run-pg.sh 0 on 1` on that machine                                                           |
|  [03]   | `ALTER ROLE … SET` and `SET ON PARAMETER` at Neon, Supabase, RDS        | One `ALTER ROLE` and `SHOW` per signed-in vendor                                             |
|  [04]   | Whether an idle held connection keeps a Neon compute awake              | One mover idle six minutes on a free project, its compute's state read                       |
|  [05]   | The mover's memory and its transfer as Rust rather than `dblink`        | Slice [03]'s live case, with `docker stats`                                                  |
|  [06]   | A replay's `diverged` failure and retention of an unfinished run's rows | Slice [04]'s live cases                                                                      |
|  [07]   | A home move carrying receipts, then a retry after cutover               | Slice [12]'s live case over `shape-whole.md` [new-5]                                         |
|  [08]   | Priority, limits per key, cancellation, and redrive                     | `SHAPE.md:527` plans them; a column enters with its consumer                                 |

## [08]-[CHANGES]

Lines of `SHAPE.md`:
- `:169-177`: `receive` joins the imports, the sketch's `uploads` reads `uploads: receive(uploads)` where `portfolio` works it, and a two-database app's sketch shows `database`
- `:215-218`: a named queue's one receiver is the app holding `receive(<queue>)`, and `database` names its home among several PostgreSQL requests
- `:225`: a stream is a log in a database of its own, kept for `retention` and a derived share of its instance's volume
- `:227`: a server of its own per `kv()` request
- `:519`: a queue's link is `{ store, url, name }` with `url` as [new-6] states, and `store` is `postgres` for queues and streams
- `:523-524`: sending is `zirbana.send`, this product's own SQL function, and a key merges at the home
- `:540`: a worker over a queue another app receives is refused by name, beside a second worker of one program
- `:544`: a stream worker's group is its app and its name, and its position and lease sit in rows of the stream's database
- `:551`: durable multi-step work enters the first build, as `ctx.step`, `ctx.sleep`, `ctx.wait`, `ctx.key`, and `zirbana.step`, with `emit` beside `send`
- `:562-567`: transfer and retention are the mover's, a derived process of the environment, which no consumer writes

`DESIGN.md`:
- Section 06.5: a stream's default is a PostgreSQL log in a database of its own, Valkey serves caches and kept keys, and a link is `{ store, url, name }` with `store` `postgres`
- Section 10 row [02]: a stream's group is `(app, worker)`, its position and a lease token in the stream's database
- Decisions [303], [310], [312], and [333], which state pgmq leases and Valkey streams, change as [new-2], [new-5], and [new-14] state (WM2 section 6)

Landed code:
- `crates/catalog/src/relational_database/postgres.rs:86-90`: `pg_partman_bgw` leaves `shared_preload_libraries`, and its three settings go
- `crates/catalog/src/postgres.Dockerfile:6-7`, `:23`, `:41-43`: the pgmq stage and its three copies go, and `postgresql-19-partman` stays only where `research/postgres-19.md` keeps it requestable
- `crates/catalog/src/lib.rs:69`, `:74-75`: `QUEUE` keeps `STORE`, `URL`, `NAME`; `Some(47)` becomes the share name's limit; `Category::Stream` sits on the PostgreSQL instance
- `crates/resolver/src/parts.rs:143-205`: a queue share resolves to its home database and a stream share to a database of its own, with the mover's role in each database
- `crates/document/src/app.rs`: `Request::Receive` over a named queue with `database`, and `database` on a private `Queue`
- `STANDARD.md` ledger rows [19] and [20]: SQL of the worker's own through `sqlx` and `jiff-sqlx` with no pgmq, and `redis` for caches and kept keys alone; open row [182] closes with [new-1], [new-4], and [new-6]

## [09]-[PHASES]

| [INDEX] | [SLICE]                                                    | [PHASE]                     | [WAITS_ON]                     |
| :-----: | :--------------------------------------------------------- | :-------------------------- | :----------------------------- |
|  [01]   | Work schema SQL, `install`, its versions                   | [W2], PostgreSQL store      | [new-2], [new-3], [new-5]      |
|  [02]   | Lease, token, deadline, retry, kill                        | [W2]                        | Slice [01]                     |
|  [03]   | Mover: admission, acknowledgment, retirement, high-water   | [W2]                        | Slice [01], [new-4]            |
|  [04]   | Steps, sleeps, waits, events, operations                   | [W2]                        | Slice [02], [new-7]            |
|  [05]   | Stream log, head, groups, partitions, allocation           | [W2], in place of Valkey's  | Slice [03], [new-14], [new-16] |
|  [06]   | Retention by the mover                                     | [W2]                        | Slices [03], [05], [new-13]    |
|  [07]   | `ctx.step`, `ctx.sleep`, `ctx.wait`, `ctx.key` in bindings | [W3]                        | Slice [04]                     |
|  [08]   | `receive` and `database` in `document`                     | [06] S2                     | [new-1]                        |
|  [09]   | Image without pgmq and pg_partman's preload                | [06] S1, reopened           | [new-2]                        |
|  [10]   | Queue and stream shares, the mover's roles                 | [06] S9                     | Slices [01], [08], S7          |
|  [11]   | Role bounds                                                | [06] S7                     | [new-8]                        |
|  [12]   | Records, Valkey per `kv()`, a stream's record              | [06] S8 and S10             | [new-6], [new-10]              |
|  [13]   | Fixture copy per scope                                     | [06] S12                    | Slice [10], [new-12]           |
|  [14]   | The mover as a derived process of `up` and of a machine    | [06] beside `up`, then [07] | Slice [03]                     |
|  [15]   | Restore of one database, its reopening and its list        | [09]                        | Slice [03], [new-11]           |
|  [16]   | Home move                                                  | [09], with [new-5]'s move   | Slice [03], [new-17]           |

- Phase [W4] of round three leaves: steps are functions of the same schema and land in [W2], and their surfaces in [W3]
- Slice [01]'s first test is section 05.2's cases W1 to W8 as a live case of `live-tests` over the worker's `postgres` store, and slice [05]'s is section 05.4's PostgreSQL run
- Slice [10] takes S9's row of `research/phase-06-plan.md`, and its live case keeps decision [324]'s send-once check over the mover

## [10]-[SECOND_ROUND]

None ran: the owner cut the second round from every design of 2026-11-25, and the reader sent before that word arrived was stopped unread. Its place was taken by the author's own audit against `behind/second-round-work-model-2.md` (section 05.1), and by runs: the stream question rests on section 05.4's eight loads, and the transfer and step forms on section 05.2's eight cases.

## [11]-[UNVERIFIED]

- Unverified: the transfer, fence, and log as Rust in the mover and core rather than `dblink` and pgbench loops, settled by slices [01], [03], and [05]
- Unverified: Valkey's resident memory past `maxmemory` under an append-only rewrite, settled by one rewrite at a full server with `docker stats`
- Unverified: Synadia Cloud's Personal plan limits at their own page, settled by reading `synadia.com`'s pricing table signed in; no choice here rests on it
- Unverified: whether the guest's commit flush, rather than PostgreSQL, bounds section 05.4 rows [01] and [05], settled by section 07 row [02]
