# [QUEUE_MODEL]

Facts behind where background work lives and how apps share it: every place the specs tie to a queue, each placement of a queue tried on PostgreSQL 19, forms beyond placement, what the same question means for the stores beside a queue, and what ten different new companies ask of it. Specs and code were read at `HEAD` `cc3ce7b` on 2026-11-24 through `git show`. Trials ran that day on this Mac's Docker (Colima) in two containers of `postgres:19` (19.0-2.pgdg13+1, arm64), named `zirbana-trial-queue-a` and `-b` and removed after, with pgmq copied in as an extension at `v1.13.2` (`51468f6`), PGDG's `postgresql-19-partman` 5.5.1-1.pgdg13+1, PgBouncer 1.26.1-1.pgdg13+1 in `pool_mode = transaction`, and `autovacuum_naptime = 1`. Peer facts rest on notes under `<scratchpad>/agents/queue-model/peers/`, each citing a file and line at the release named. Drafted rows of section 07 use `[new-N]` for their index, and this file decides nothing.

## [01]-[INVENTORY]

Each concern the specs tie to a queue, the line that states it, and what it assumes about where a queue sits:

| [INDEX] | [CONCERN]           | [STATED_AT]                                       | [ASSUMES]                                                                       |
| :-----: | :------------------ | :------------------------------------------------ | :------------------------------------------------------------------------------ |
|  [01]   | Declaring           | `SHAPE.md:171`, `:177`, `:217`                    | A named queue belongs to the backend and no app                                 |
|  [02]   | Sending             | `SHAPE.md:524`, `DESIGN.md:429`                   | In the sender's own transaction, which needs the sender's database              |
|  [03]   | Send's answer       | Decision [301]                                    | The keyed send returns the holder's id at once, so the queue answers in place   |
|  [04]   | Receiving           | Decisions [303], [306]                            | The core completes through its own pool, so never in the handler's transaction  |
|  [05]   | Key                 | Decisions [122], [131], [302]                     | A unique index on `pgmq.q_<q>`, so the key is checked where the queue sits      |
|  [06]   | Delay and lease     | Decisions [97], [128], [129], [303]               | `vt` and `read_ct` of the queue's own row                                       |
|  [07]   | Schedule            | Decisions [71], [304]                             | Table `zirbana.slot` in the queue's database                                    |
|  [08]   | Retry and dead      | Decisions [96], [303]                             | Archive of the queue's database, header `dead` naming the cause                 |
|  [09]   | Retention           | Decisions [340], [342], `postgres.rs:88`          | pg_partman's worker names one database, `pg_partman_bgw.dbname=queue`           |
|  [10]   | Where a worker runs | `SHAPE.md` 05.3, decision [19]                    | Nothing: a worker's sources never reach a deploy, so no plan knows a receiver   |
|  [11]   | Shared queue        | Decisions [153], [282], [371], [511]              | One `queue` database per instance, and `serves` places a queue on an instance   |
|  [12]   | Roles and grants    | Decisions [282], [283]                            | A login role per request, `CONNECT` on `queue`, grants per queue                |
|  [13]   | PgBouncer           | `DESIGN.md:367`, decisions [269], [494]           | A queue reached at the direct endpoint alone                                    |
|  [14]   | Properties          | `DESIGN.md:212`, decisions [287], [498]           | `URL` naming database `queue`, apart from `ZIRBANA_<KEY>_URL` of a database     |
|  [15]   | Fixture             | Decision [291], `SHAPE.md:618`                    | A fresh queue share per test on a shared server, apart from the test's database |
|  [16]   | Backup and restore  | `DESIGN.md` 06.6 row [08]                         | pgBackRest per instance, so a queue restores with its instance                  |
|  [17]   | Major upgrade       | `DESIGN.md` 06.6 row [11], decision [300]         | `ALTER EXTENSION pgmq UPDATE` in one `queue` database per instance              |
|  [18]   | Hosted PostgreSQL   | Decision [450]                                    | None enters, so no vendor database holds a queue today                          |
|  [19]   | Cluster             | `BRIEF.md` 05, `DESIGN.md` 07.4                   | Nothing: an instance is a StatefulSet, and no line names a queue                |
|  [20]   | Telemetry           | `SHAPE.md` 05.2 `traceparent`, decision [52]      | Trace context in headers; pgmq's `metrics_all()` reads one database             |
|  [21]   | Second store        | Decisions [264], [313], [470], `SHAPE.md:567`     | A Valkey stream refuses `key` and `delay`, and holds no PostgreSQL transaction  |
|  [22]   | No store            | `SHAPE.md:539`                                    | `memory()` holds nothing durable and sits in no database                        |
|  [23]   | Accessors           | Decisions [376], [495] to [503]                   | A queue's record is `{ store, url, name }` apart from a database's record       |
|  [24]   | Open row            | `STANDARD.md` row [182], `open-rows-7.md` item 05 | Whether `URL` names `queue`, left to this question                              |

## [02]-[PLACEMENTS]

Five placements, each tried as roles `a_rt` (app a) and `b_rt` (app b), each with a table of its own. Section 03 holds each trial's numbers:

| [INDEX] | [PLACEMENT]                         | [SEND_IN_SENDER_TX]                | [COMPLETE_IN_RECEIVER_TX]          | [TWO_APPS]                            | [DEAD_ROWS]              |
| :-----: | :---------------------------------- | :--------------------------------- | :--------------------------------- | :------------------------------------ | :----------------------- |
|  [01]   | Each app's own database             | Yes                                | Yes, receiver of its own app alone | Not reached: one database per session | Held by its app's own tx |
|  [02]   | Receiver's database, sender granted | No; through `postgres_fdw` partly  | Yes                                | Sender holds a second connection      | Held by receiver's tx    |
|  [03]   | Sender's database, receiver granted | Yes                                | No: two effects of one message     | Receiver holds a second connection    | Held by sender's tx      |
|  [04]   | One database every app shares       | Yes                                | Yes                                | Both atomic, apps apart by schema     | Held by any app's tx     |
|  [05]   | Separate database `queue`, today    | No: cross-database reference fails | No                                 | Each app holds a second pool          | Held by no app's tx      |

What each placement asks of the engine and a consumer:
- [A]: needs a rule for an app with two database requests or none, and gives a shared queue no home, since a connection reaches one database (`manage-ag.sgml:36-38`)
- [B]: needs the receiver known, and decision [19] keeps a worker's source out of every plan, so the definition names no receiver
- [C]: makes a receiver of another app connect to every sending app's database, and its dead rows sit in the sender's
- [D]: reaches every app of one PostgreSQL instance and no further: an app on a second instance under `serves` holds another server, and no transaction spans two servers
- [E]: keeps queues out of every app's transaction and every app's vacuum horizon

## [03]-[TRIALS]

### [03.1]-[TRANSACTIONS]

| [INDEX] | [CASE]                                                                        | [RESULT]                                                           |
| :-----: | :---------------------------------------------------------------------------- | :----------------------------------------------------------------- |
|  [01]   | [a] insert and `pgmq.send` in one transaction, `ROLLBACK`, then `COMMIT`      | 0 rows and 0 messages, then 1 and 1, direct and through PgBouncer  |
|  [02]   | [e] a reference to `queue.pgmq.q_jobs` from `app_a`                           | `cross-database references are not implemented`                    |
|  [03]   | [b] insert into a `postgres_fdw` foreign table over `pgmq.q_inbox`            | `ROLLBACK` left none remote, `COMMIT` kept both                    |
|  [04]   | [b] foreign table lacking `vt`                                                | `null value in column "vt"`: the foreign write skips pgmq's `send` |
|  [05]   | [c] receiver writes its effect in `app_b`, stops before completing in `app_a` | Two deliveries of one message, two effects                         |
|  [06]   | [a] effect and fenced `DELETE` in one transaction, `ROLLBACK`, then `COMMIT`  | One effect, queue empty, the second attempt completed              |
|  [07]   | [d] `a_rt` sends inside its transaction, `b_rt` completes inside its own      | Rollback sent nothing, `results=1 queue=0 archive=1`               |

- `postgres_fdw` needs a superuser for `CREATE EXTENSION` and a user mapping holding a password, and commits its remote side apart with no two-phase commit (`postgres-fdw.sgml:1123-1131`), so a failure between the remote commit and the local one keeps the message alone
- Rows the receiver writes under [c] commit before their completion, so a crash between them repeats the effect, as case [05] shows
- Completion inside the receiver's transaction is one statement fenced by `msg_id` and `read_ct` (decision [129]), and the core's later completion of the same lease matches no row

### [03.2]-[GRANTS]

Under [d], with `a_rt` granted `INSERT` and `SELECT (msg_id)` on `pgmq.q_inbox` alone:
- `pgmq.send` succeeded, and `SELECT message` failed with `permission denied for table q_inbox`
- `SELECT` on `b.results`, on `a.orders` by `b_rt`, and on `pgmq.a_inbox` by `a_rt` each failed with `permission denied`
- `pg_class` showed `a_rt` the names of schema `b`'s table and index, and no row of either
- Keyed sends of decision [301], `INSERT … ON CONFLICT ((headers->>'key')) DO SELECT RETURNING msg_id`, failed until `SELECT (msg_id, headers)`, then returned the holder's id with `found = t`
- Senders granted that much read every message's headers, `traceparent` and `key` among them, and no message body
- Default `search_path` of a role, set by `ALTER ROLE a_rt IN DATABASE backend SET search_path = a`, applied at login, direct and through PgBouncer

### [03.3]-[POOLING]

`SHOW POOLS` after one session per case:

| [INDEX] | [PLACEMENT] | [POOLS]                           |
| :-----: | :---------- | :-------------------------------- |
|  [01]   | [a]         | `app_a/a_rt`                      |
|  [02]   | [e]         | `app_a/a_rt` and `queue/a_rt`     |
|  [03]   | [d]         | `backend/a_rt` and `backend/b_rt` |

- PgBouncer keeps one pool per database and user (`pgbouncer@f03e9bf:doc/usage.md:419`), so [e] gives each app a second pool and a second set of server connections
- `pgmq.send`, `pgmq.read`, and each fenced statement are single statements with no session state (`research/queue-store.md` section 10), and each ran through transaction pooling

### [03.4]-[DEAD_ROWS]

50,000 messages sent by `send_batch` and deleted, one live message left last, 21 reads by `pgmq.read` and the median taken, then `VACUUM (VERBOSE) pgmq.q_inbox` in database `backend`:

| [INDEX] | [OPEN_TRANSACTION]                         | [READ_MEDIAN] | [VACUUM]                            |
| :-----: | :----------------------------------------- | :------------ | :---------------------------------- |
|  [01]   | None                                       | 0.102 ms      | 63 removed, 0 not yet removable     |
|  [02]   | Repeatable read of `b_rt` in `backend`     | 4.877 ms      | 0 removed, 50,043 not yet removable |
|  [03]   | Same, in database `app_b` of that instance | 0.209 ms      | 59 removed, 0 not yet removable     |

- Transactions hold back removal of dead rows in its own database alone, cluster-wide catalogs aside (`postgres@5c839a2a:src/backend/storage/ipc/procarray.c:1778-1803`)
- Under [d] one app's long transaction slows every queue of every app in that database, case [02] by about 48 times
- Under [a] an app's long transaction slows its own queues alone, and under [e] none
- Autovacuum had removed nearly all rows of case [01] before the read, at a one-second naptime the default of one minute does not give

### [03.5]-[COPIES_AND_DUMPS]

- `CREATE DATABASE fx TEMPLATE app_a` copied pgmq 1.13.2, queue `jobs` with its waiting message, index `q_jobs_expr_idx` on the key, and table grants to `a_rt`
- Database grants did not copy: `fx` held a null `datacl`, so `PUBLIC` held `CONNECT` until revoked
- Sends inside `fx` reached `fx` alone: 2 messages in `fx`, 1 in `app_a`
- `pg_dump -Fc app_a` restored into a new database with `pgmq.meta`, the waiting message, and the message sequence, the next send taking id 7, since pgmq marks `meta`, `notify_insert_throttle`, and `topic_bindings` for dump (`pgmq.sql:105-107`)

### [03.6]-[SETTINGS]

- `pg_partman_bgw.dbname` is `sighup`, so a list of several databases changes by a reload with no restart
- `max_logical_replication_workers` and `max_replication_slots` are `postmaster`, so raising either restarts the instance
- 19.0's defaults: `wal_level` replica, `max_wal_senders` 10, `max_replication_slots` 10, `max_logical_replication_workers` 4, `max_sync_workers_per_subscription` 2, `max_slot_wal_keep_size` -1, `idle_replication_slot_timeout` 0
- pgschema v2.0.0 plans and applies one schema, `--schema` defaulting to `public` (`pgplex/pgschema@v2.0.0:cmd/plan/plan.go:61`, `cmd/apply/apply.go:82`)
- pgBackRest 2.60.1 restores the whole instance, and `--db-include` restores every other database as "sparse, zeroed files" that "will not be accessible" (`pgbackrest@release/2.60.1:doc/xml/reference.xml:1775`)

## [04]-[BEYOND_PLACEMENT]

### [04.1]-[PEERS]

How each peer meets the sender's transaction, at its newest release:

| [INDEX] | [PEER]                 | [RELEASE]                | [TABLES]                              | [SEND_IN_TX]                                                                 |
| :-----: | :--------------------- | :----------------------- | :------------------------------------ | :--------------------------------------------------------------------------- |
|  [01]   | Debezium outbox router | v3.7.1.Final, 2026-11-06 | `outbox` in the service's database    | Plain `INSERT`, read by logical decoding                                     |
|  [02]   | pg-boss                | 12.39.0, 2026-11-21      | Schema `pgboss` of the app's database | `send(name, data, { db })` (`src/types.ts:21-22`)                            |
|  [03]   | River                  | v0.51.2, 2026-11-09      | App's database, `Schema` field        | `InsertTx` (`client.go:1940-1946`), Rust crate 0.6.0 by `.tx`                |
|  [04]   | Oban                   | v2.24.0, 2026-08-25      | App's Repo, `prefix` a schema         | `Oban.insert(multi, …)` (`lib/oban.ex:709-716`)                              |
|  [05]   | Solid Queue            | v1.7.2, 2026-11-03       | Separate `queue` database by default  | Only in a shared database, called "a sharp tool" (`README.md:850`)           |
|  [06]   | Hatchet                | v0.120.24, 2026-11-23    | Its own PostgreSQL                    | No: gRPC (`hatchet_sdk/clients/admin.py:7`)                                  |
|  [07]   | Inngest                | v1.53.0, 2026-11-12      | Its own store                         | No: HTTP `send`, dedup by event id for 24 hours                              |
|  [08]   | Graphile Worker        | v0.18.0, 2026-09-08      | Schema `graphile_worker` of the app   | `add_job()` in SQL (`sql-add-job.md:6-12`)                                   |
|  [09]   | Temporal               | v1.32.2, 2026-11-02      | Its own stores                        | No transactional start                                                       |
|  [10]   | DBOS Transact          | 3.7.0, 2026-11-24        | System database, schema `dbos`        | `enqueue_in_transaction` on the system database alone (`_client.py:679-694`) |
|  [11]   | Absurd                 | 0.5.1, 2026-10-20        | Schema `absurd` of the app            | `bindToConnection(client).spawn` (`docs/sdks/typescript.md:341-348`)         |

- Debezium's outbox inserts and removes each row in one transaction, so the table "will always be empty", and its router drops `DELETE` events (`EventRouterDelegate.java:111-115`)
- Debezium states a slot retains "all WAL segments required … even during Debezium outages" (`postgresql.adoc:2780-2781`)
- Inngest's Neon integration reads logical replication and "can eliminate the need for … the transactional outbox pattern" (`features/events-triggers/neon.mdx:15`)
- River states "River encourages the use of the same database for application data and job queue" (`doc.go:7-12`), and Oban that jobs are "backed up together with the data that they relate to" (`README.md:78-79`)
- Solid Queue warns that logic resting on a shared transaction changes "if you simply move Solid Queue to its own database" (`README.md:850`), and Rails' `enqueue_after_transaction_commit` defaults to `false` in v8.1.4.1 (`activejob/lib/active_job/enqueuing.rb:23`)
- DBOS 3.0 of 2026-09-16 removed `@DBOS.transaction` and its application database in favor of datasources
- Oban documents `oban_jobs` bloat and autovacuum tuning (`guides/advanced/scaling.md:73-74`), and pg-boss warns when idle transactions hold back the horizon (`docs/api/constructor.md:266`)

### [04.2]-[LOGICAL_REPLICATION]

A sender's outbox in `app_a` on container `a`, forwarded into pgmq on container `b`. Sender: table `zirbana.outbox (id, queue, message, headers, deliver)` and `CREATE PUBLICATION outbox FOR TABLE zirbana.outbox WITH (publish = 'insert')`. Receiver: the same table with a `BEFORE INSERT` trigger that calls `pgmq.send` with the origin id in `headers` and returns `NULL`, `ENABLE ALWAYS TRIGGER`, and `CREATE SUBSCRIPTION`:

| [INDEX] | [CASE]                                                                      | [RESULT]                                                                   |
| :-----: | :-------------------------------------------------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | `effective_wal_level` before and after the subscription's slot              | `replica`, then `logical`, with `wal_level` still `replica` and no restart |
|  [02]   | Insert and outbox row, `ROLLBACK`                                           | Nothing forwarded                                                          |
|  [03]   | Outbox insert and its `DELETE` as two statements of one transaction         | Sender's outbox empty, message forwarded with `origin`                     |
|  [04]   | Same in one statement through a data-modifying `WITH`                       | Row kept: the outer `DELETE` sees no row its `WITH` inserted               |
|  [05]   | `deliver` one hour ahead                                                    | Hidden on arrival, `vt` past now plus 59 minutes                           |
|  [06]   | 20 sends 50 ms apart, `enqueued_at` against the sender's clock              | Median 0.3 ms, largest 237.6 ms                                            |
|  [07]   | Receiver stopped, 100 sends, receiver started                               | Slot held 51 kB as `reserved`; 100 arrived, 100 distinct                   |
|  [08]   | Receiver killed by `SIGKILL` during 1000 sends                              | 1000 arrived, 1000 distinct                                                |
|  [09]   | Two databases of one instance, `WHERE (queue = 'inbox')` on the publication | Only the `inbox` row forwarded                                             |

- Exactly-once forwarding in cases [07] and [08] follows from apply committing its replication origin's progress with the trigger's send in one transaction
- Subscriptions to a database of their own instance need their slot made apart and `create_slot = false`, or `CREATE SUBSCRIPTION` waits on itself
- Both clocks are one guest's, so case [06] measures forwarding and no clock skew
- Apply runs with `session_replication_role=replica`, so a `BEFORE INSERT` trigger fires only as `ENABLE ALWAYS` or `ENABLE REPLICA`
- Under apply row triggers fire and statement triggers do not
- Subscription's initial table copy fires row and statement triggers for `INSERT`, so one made over a non-empty outbox forwards each held row again
- Publication row filters carry one home's queues, so a sender instance publishing to two homes holds two publications and two slots
- Slots left unread hold WAL with no bound while `max_slot_wal_keep_size` is -1

## [05]-[STORES]

Decision [484] as amended at `HEAD` gives a `kv()` a Valkey instance of its own, since kept keys and stream entries under one `maxmemory` and `noeviction` let one request's load refuse the other's writes. Two requests sharing one server are measured here by whether a failure of one reaches the other through each thing a server holds once. Each server's own bound for each such thing, read from its settings:

| [INDEX] | [SHARED_THING]                 | [POSTGRESQL_BOUND]                                                         | [VALKEY_BOUND]                    | [OBJECT_STORE_BOUND]  |
| :-----: | :----------------------------- | :------------------------------------------------------------------------- | :-------------------------------- | :-------------------- |
|  [01]   | Memory                         | Per session (`work_mem`, `temp_file_limit`), connections per role          | None per user: one `maxmemory`    | Not read              |
|  [02]   | Eviction                       | None: rows never evict                                                     | One `maxmemory-policy` per server | None                  |
|  [03]   | Disk                           | None per database or role; one volume per instance                         | One append-only file per server   | Unverified per bucket |
|  [04]   | Dead rows behind a transaction | Per database (section 03.4)                                                | None                              | None                  |
|  [05]   | WAL held by a slot             | `max_slot_wal_keep_size`, -1 by default, per instance                      | None                              | None                  |
|  [06]   | Restore point                  | Per instance: pgBackRest restores no database alone (`reference.xml:1775`) | Per server: one file              | Per server            |
|  [07]   | Connections                    | `CONNECTION LIMIT` per role and per database                               | `maxclients` per server           | Not read              |

How each request meets that measure today:

| [INDEX] | [REQUESTS_SHARING]                            | [SERVER]   | [REACHES_THE_OTHER]                                                 | [WHAT_WOULD_BOUND_IT]                         |
| :-----: | :-------------------------------------------- | :--------- | :------------------------------------------------------------------ | :-------------------------------------------- |
|  [01]   | Cache and stream                              | Valkey     | One eviction policy, so apart since decision [264]                  | Nothing: one policy per server                |
|  [02]   | `kv()` and stream                             | Valkey     | One `maxmemory` under `noeviction`, so apart since [484] as amended | Nothing: no memory bound per user             |
|  [03]   | Two apps' streams                             | Valkey     | One fills `maxmemory`, the other's `XADD` answers `-OOM`            | `MAXLEN` per stream, summed under `maxmemory` |
|  [04]   | Two apps' caches                              | Valkey     | One evicts the other's keys, which a cache already promises         | None needed: eviction is a cache's contract   |
|  [05]   | Two apps' databases                           | PostgreSQL | Disk, WAL, and restore point; not dead rows                         | An instance per app; no setting bounds disk   |
|  [06]   | Two apps' schemas in one database             | PostgreSQL | Disk, WAL, restore point, and dead rows: 4.877 ms against 0.209 ms  | Nothing: the horizon is per database          |
|  [07]   | An app's data and its own queue, one database | PostgreSQL | Its own long transaction holds its own queue's dead rows            | Nothing; both are the one app's               |
|  [08]   | Any queue in database `queue` of an instance  | PostgreSQL | Disk, WAL, restore point; no app's dead rows                        | As row [05]                                   |
|  [09]   | Two apps' buckets                             | SeaweedFS  | One volume's disk                                                   | Unverified: a quota per bucket                |

- Sends join their sender's transaction only in one database, so a queue holding that promise shares its database's dead rows with the data it commits beside, and row [07] is that coupling taken on purpose
- Row [06] reaches across apps, so a database of every app fails the measure where row [07] keeps it inside one app
- Rows [05] and [08] hold today's derived instance of decision [109]: every app's database on one PostgreSQL instance shares one disk and one restore point, which no PostgreSQL setting bounds
- Valkey connections authenticate as one user, so two shares of one app join one `MULTI` only under one user and only on one server
- No PostgreSQL transaction reaches Valkey or S3, so a send in its sender's transaction belongs to a queue alone, and a stream's send stays outside it as decision [313] states
- Bucket objects written before a row that names them outlive a rolled-back row, and no store joins the two

## [06]-[COMPANIES]

Ten new companies, the background work each holds, and which form serves it with no code moved and no second system. Form [f] is [a] with section 04.2's forwarding: each app's queues in its own database, and a send to another app's queue written to the sender's outbox and forwarded into the receiver's database:

| [INDEX] | [COMPANY]                              | [WORK]                                                                  | [SERVED_BY]                                                  |
| :-----: | :------------------------------------- | :---------------------------------------------------------------------- | :----------------------------------------------------------- |
|  [01]   | Marketplace taking payments by webhook | Webhook route records a payment and enqueues payout, keyed by event id  | [a], [d], [f]: send in the webhook's transaction             |
|  [02]   | B2B product, a tenant per customer     | Imports, exports, nightly reports per tenant; schema per tenant         | [a], [f] keep `CREATE` on the app's database; [d] lacks it   |
|  [03]   | AI product with long jobs              | API app in Node sends, GPU app in Python receives and writes results    | [d], [f]: both ends atomic; [a] neither across apps          |
|  [04]   | Ledger                                 | Posting requests applied once, notifications after                      | [a], [d], [f]: completion in the posting's transaction       |
|  [05]   | Real-time device fleet                 | Telemetry by stream, commands and firmware rollouts by queue            | Stream for telemetry, any in-database form for commands      |
|  [06]   | Media pipeline                         | Upload app, transcoder app, thumbnail app in a chain                    | [d], [f]: each hop atomic with its row; object written first |
|  [07]   | Analytics product                      | Ingest, rollups on a schedule, long analytical queries                  | [a], [f]: its long reads hold its own queues alone; [d] all  |
|  [08]   | Mobile backend                         | Push, email, resizes, account deletion, schedules                       | Any form                                                     |
|  [09]   | Shop                                   | Order email, reservation released after a delay, abandoned cart by key  | [a], [d], [f]                                                |
|  [10]   | API platform                           | Customer webhook delivery with retries and a dead place, usage metering | [a], [d], [f]; a dead place redrive is planned and undrawn   |

- Today's [e] serves rows [05] and [08] as written, and every other row writes an outbox table and a forwarder of its own, or accepts lost or repeated work
- Rows [03] and [06] send between apps, which [a] cannot serve in one transaction, [d] serves only while both apps hold one database, and [f] serves on any placement
- Row [07]'s long transactions reach every app's queues under [d] (section 05 row [06]) and its own alone under [a] and [f]
- Row [02]'s schema per tenant needs `CREATE` on its database, which a database owner holds and a schema owner lacks
- Rows [01], [04], and [09] keep a key per provider event, posting, or order, which section 10 leaves untried across forwarding

## [07]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16, for the directing session, written for form [f] of section 06, and replaced on 2026-11-25: a queue's one home and its receiver by decision [559], pgmq and its preload by the work schema of [560], a completion by delivery by [563] and [641], a queue's `URL` by [564], logical replication and its slots by the mover of [562], the fixture by [570], and a stream instance by [572] and [574]:

> | [new-1] | Each app holds one database on each PostgreSQL instance it has shares on, named from the app, and each of its database requests there is a schema of that database, owned by its migrator where it states `structure`; each queue the app receives sits in that database's `pgmq` schema, and pgmq, pg_partman, and its requests' extensions are created in it; `pg_partman_bgw.dbname` lists every such database; replaces decision [282] and the database per request of decisions [277] and [329], amending decisions [330] and [365] | A transaction reaches one database, and an app's write with its send or its completion committed or rolled back as one (section 03.1 cases [01] and [06]); a long transaction held dead rows of its own database alone, 0.209 ms against 4.877 ms beside it (section 03.4); pgschema plans one schema by `--schema` (`pgplex/pgschema@v2.0.0:cmd/plan/plan.go:61`); `pg_partman_bgw.dbname` reloads by `sighup` (queue model trials, 2026-11-24) |

> | [new-2] | An app reaches its database on an instance as one login role spelled from the app, its `search_path` set to its schemas by `ALTER ROLE … IN DATABASE … SET`, so `URL` and `POOL_URL` of each of its database and queue requests there name one database and one user, and a queue's `URL` is its app's database `URL`; replaces decision [283]'s role per request, amending decisions [287] and [498] | A send joins a transaction only on the connection that holds it, a role's `search_path` applied through transaction pooling, and one pool per database and user served data and work (section 03.3, 2026-11-24) |

> | [new-3] | A queue has one receiving app: a private queue its own, and a named queue the one app whose `needs` holds it as `receive(<queue>)`, where every other app naming it sends alone; a named queue that no app or two apps receive is refused at check, naming the queue | A completion joins the receiver's transaction only in the receiver's database (section 03.1 case [05] against [06]), and the definition names no receiver today (decision [19]) (queue model trials, 2026-11-24) |

> | [new-4] | `zirbana.send(queue, message, key, delay, headers)` runs in the sender's database and sends into the queue there where the sender receives it, and otherwise inserts into `zirbana.outbox` and deletes that row in the same transaction; each receiving database subscribes to one publication of each sending database, `publish = 'insert'` with a row filter of its queues, through a `BEFORE INSERT` trigger set `ENABLE ALWAYS` that sends with the key and the origin id; `send` returns nothing, amending decisions [301] and [326] | Logical replication forwarded once through a stopped and a killed receiver, between two instances and between two databases of one, kept a delay, left the sender's outbox empty, and needed no restart on 19 (section 04.2); the server does the job, as decision [64] asks; a forwarded send holds no id at its commit, so an answer holding one differs by placement (queue model trials, 2026-11-24) |

> | [new-5] | `zirbana.complete(queue, id, attempt)` archives a message matched by `msg_id` and `read_ct`, so a handler completes inside its own transaction, and the core's completion of that lease after it changes nothing | The handler's effect and its completion commit or roll back together (section 03.1 case [06]), and decision [129]'s fence already makes a late completion match no row (queue model trials, 2026-11-24) |

> | [new-6] | Every instance holding a slot of decision [new-4] states `max_slot_wal_keep_size` and `idle_replication_slot_timeout`, and the engine raises `max_replication_slots`, `max_wal_senders`, and `max_logical_replication_workers` past the counts its plan derives, a change that restarts the instance | A slot holds WAL with no bound at -1 (section 04.2), slots and workers are `postmaster` settings at 10 and 4 (section 03.6), and a bound past which a slot is dropped loses what it held (section 10) (queue model trials, 2026-11-24) |

> | [new-7] | Within one test scope, every fixture of one app's PostgreSQL shares is one database copied from that app's template, holding its schemas, pgmq, and its queues, with `PUBLIC` revoked on the copy, so a test's send and write join one transaction as deployed, amending decisions [291] and [503] | A template copy carried pgmq, queues, messages, the key index, and table grants, and gave `PUBLIC` `CONNECT` (section 03.5, 2026-11-24) |

> | [new-8] | Two requests share one server only where its own settings bound each one's use of what the other needs, memory, eviction, disk, the WAL a slot holds, and dead rows behind a transaction, or where they must commit in one transaction; a stream sharing a stream instance with another app's stream sends with `MAXLEN ~` its share of `maxmemory`, amending decision [313] | Section 05 rows [01] to [09]; a stream's `retention` trims by age and bounds no size, and decision [484] as amended applied that measure to a `kv()` (queue model trials, 2026-11-24) |

Where form [f] puts two things on one server, what bounds each:
- App data and its queues share one database and its dead rows, bounded by nothing and owned by one app
- Two apps' databases on one instance share disk, WAL, and a restore point, bounded by nothing PostgreSQL sets and by an instance per app under `serves`
- Slots of a sending database hold WAL on the sender's disk, bounded by decision [new-6]'s `max_slot_wal_keep_size`

## [08]-[CODE]

What the drafted rows change in code at `HEAD`, each row standing only as far as decisions [559] to [564], [570], and [572] keep it:

| [INDEX] | [FILE]                                                  | [CHANGE]                                                                                                                                                     |
| :-----: | :------------------------------------------------------ | :----------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `crates/catalog/src/relational_database/postgres.rs:88` | `pg_partman_bgw.dbname=queue` leaves with the preload (decision [560])                                                                                       |
|  [02]   | `crates/catalog/src/lib.rs:71-75`                       | A database's limit measures a schema and its migrator; `Category::Queue` keeps no limit, pgmq's 47 leaving (decision [560])                                  |
|  [03]   | `crates/resolver/src/lib.rs` `requested`                | A named queue's role per request (`Some(owner)`) leaves, but for a sender holding no PostgreSQL request (decision [559])                                     |
|  [04]   | `crates/resolver/src/lib.rs` `ShareKind::Database`      | A schema in its app's database, its extensions created per app database                                                                                      |
|  [05]   | `crates/document/src/app.rs`                            | `receive(<queue>)` as a request form of a named queue                                                                                                        |
|  [06]   | `crates/worker`, owed `postgres.sql`                    | Adds `zirbana.outbox`, the routing of `send`, and `zirbana.complete`                                                                                         |
|  [07]   | `crates/worker/tests/messages`                          | None: `work.json` holds `id`, `delivery`, and `attempt`, and `complete` takes `id` and `delivery` (decision [641])                                           |
|  [08]   | Accessors of decisions [495] to [503]                   | A queue's `url` names its home for its receiver and for a sender holding no PostgreSQL request, and the sender's own database for any other (decision [564]) |

## [09]-[CONTRADICTIONS]

| [INDEX] | [LINE]                          | [SAYS]                                                                  | [FACT]                                                                                     |
| :-----: | :------------------------------ | :---------------------------------------------------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | `SHAPE.md:524`, `DESIGN.md:429` | A process sends inside its own transaction                              | Decision [287]'s `queue` database is unreachable from that transaction (section 03.1 [02]) |
|  [02]   | `DESIGN.md:367`                 | A queue is reached at the direct endpoint, never the pooled             | Send, read, and fenced statements ran through transaction pooling (section 03.3)           |
|  [03]   | `DESIGN.md:1011`                | River, pg-boss, and Graphile Worker enqueue in the caller's transaction | Each does so in the app's own database, which decision [282] gives no queue                |
|  [04]   | Decision [301]                  | A keyed send returns the holder's id                                    | A send forwarded to another instance holds no id at its commit (section 04.2)              |

## [10]-[UNVERIFIED]

- Unverified: whether a timeout per role (`transaction_timeout`, `idle_in_transaction_session_timeout`) bounds section 03.4's case [02] without ending a consumer's long reads, settled by the churn of section 03.4 under each setting
- Unverified: Django and `sqlx` against a role whose tables sit in a schema of its `search_path`, settled by each one's migration and query against such a role; Prisma 8, Drizzle 1.0, SQLAlchemy, and EF Core ran on 19.0, and Prisma and Drizzle failed to migrate as a role owning its schema alone
- Unverified: a keyed send forwarded by section 04.2's trigger, its `ON CONFLICT … DO SELECT` under apply, settled by two forwarded sends of one key
- Unverified: a receiver down past a bounded `max_slot_wal_keep_size`, whose slot is invalidated and whose unsent outbox rows are lost, settled by the case [07] run with a small bound
- Unverified: logical replication publisher and subscriber at Neon, Supabase, and RDS, with `pg_create_subscription` and pgmq present, settled by each vendor's extension and replication pages and one subscription each
- Unverified: logical slots across `pg_upgrade` to the next major and across a pgBackRest restore of a sender instance, settled by one upgrade and one restore with a subscription live
- Unverified: a schedule whose queue sits on another instance, whose slot row must sit at the queue's home, settled by decision [304]'s statement run against an outbox
- Unverified: logical replication between two instances on K3s, settled by the case [07] run under a cluster
- Unverified: a fixture scope that groups one app's shares in one database, settled by the S12 client of each language
- Unverified: a quota per bucket in SeaweedFS 4.55 and whether a full volume refuses every bucket's writes, settled by its `s3.bucket.quota` command and one filled volume
- Unverified: `XADD … MAXLEN ~` bounding two apps' streams under one `maxmemory`, settled by filling one stream past its share and sending to the other
- Unverified: whether one receiving app per named queue fits every consumer, since decision [new-3] refuses two receiving apps of one queue, settled by the owner
