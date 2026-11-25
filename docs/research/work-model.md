# [WORK_MODEL]

Facts behind where background work and the stores beside it sit for a company built from nothing, second round: each path between two apps' work taken to its end, the nine items `research/queue-model.md` left unsettled, the bound PostgreSQL, Valkey, and SeaweedFS each give one request against another on one server, and how `research/work-tools.md` and `research/queue-model.md` join. Specs and code were read at `HEAD` `8686498` on 2026-11-24 through `git show`. Trials ran that day on this Mac's Docker (Colima, 4 vCPU, 6 GB) in containers named `zirbana-trial-work-model-*`, removed after: `postgres:19` (19.0-2.pgdg13+1, arm64) with pgmq `v1.13.2` copied in as an extension, PGDG's `postgresql-19-partman` 5.5.1, `postgresql-18`, and pgBackRest 2.60.1; `valkey/valkey:9.2.0`; and `chrislusf/seaweedfs:4.55`. Load runs used `research/work-tools.md` section 12's scripts and container shape (2 CPUs, 2 GB, `shared_buffers = 512MB`, pgbench in a second container). Hosted vendor and CloudNativePG facts were read by one research agent from each vendor's pages and from CloudNativePG's source at `v1.30.2`, ORM runs by a second, and an adversarial second reading with its own runs by a third, with notes and every command's output under `<scratchpad>/agents/work-model/` (`vendors/`, `orm/`, `trials/`, `round2/`). Drafted rows of section 06 use `[new-N]`, and this file decides nothing.

## [01]-[TOPIC]

Companies with no money run a first year on one small machine: one PostgreSQL holding every app's data, a few Valkey servers, one SeaweedFS, and apps that send work to themselves and to each other inside the transactions that cause it, wait on events another app emits, and run schedules. Background work is where apps meet: a payment webhook in one app starts a payout in another, an upload app hands a file to a transcoder, a durable step waits for a signature that a third app records. The topic is where each such piece of work sits, how it crosses from one app to another without a second system or a word a consumer writes, and what keeps one app's load, long transaction, or full store from reaching another app that shares its server, from one machine to a cluster and a hosted vendor with no app row moved.

## [02]-[CONSUMER_WRITES]

Company with no money, two apps and one machine, in the form `SHAPE.md` section 03.3 gives:

```typescript
// apps/api/app.ts
export const uploads = queue('uploads');
export const signed = queue('signed');

export const api = app('api', node('./apps/api'), {
    needs: { db: postgres({ structure: './sql' }), files: bucket(), cache: cache(), sessions: kv(), uploads, signed },
    processes: { web: { entry: 'dist/server.js', port: 3000 }, work: { entry: 'dist/work.js' } },
});

// apps/media/app.ts
export const media = app('media', python('./apps/media'), {
    needs: { db: postgres({ structure: './sql' }), files: bucket(), uploads, signed, jobs: queue() },
    processes: { work: { entry: 'media/work.py' } },
});

// backend.ts
const box = machine('box', hetzner.server({ size: '<plan>', region: '<region>' }));
export default backend('<name>', { apps: [api, media], environments: [environment('production', { machines: [box] })] });
```

App code stays as `SHAPE.md` section 05.2 draws it: `api` sends `uploads` inside its own transaction, `media` names `uploads` as a worker's source, `media` sends `signed` and `api` receives it, and a durable step of `api` waits on an event that arrives on `signed`.

Same company at fifty people, several machines, a cluster, and a hosted PostgreSQL for one app:

```typescript
environment('production', {
    machines: [one, two, three], scheduling: 'cluster', servers: [one],
    instances: [instance(postgres, 'media', { serves: [media], on: three })],
    forms: [neon.postgres()],
});
```

Difference between the two: environment rows alone. No app row, app code, or test changes, and no word names a receiver, a forwarder, an outbox, or a timeout: `media`'s database moves to an instance of its own by one `instance` row, `api`'s send into `uploads` keeps its transaction because it writes into `api`'s own database on every instance, and `media`'s core moves that message into `media`'s own database before leasing it (section 03).

## [03]-[ENGINE]

What the engine derives from those lines, and each join between two services:

| [INDEX] | [JOIN]                            | [STATED_BY]                        | [ENGINE_DOES]                                                                                                         |
| :-----: | :-------------------------------- | :--------------------------------- | :-------------------------------------------------------------------------------------------------------------------- |
|  [01]   | App data and its sends            | `needs` holding a queue            | Installs the work schema in each database of the app and makes the queue's table there, so a send joins its tx        |
|  [02]   | Sender and receiver of a queue    | One named value in two apps' needs | Grants each app naming the queue `SELECT` and `DELETE` on every other naming app's table of it                        |
|  [03]   | Receiver and its senders          | Same                               | Writes `SENDERS`, the URL of each other naming app's table, into each naming app's file                               |
|  [04]   | Receiving core and its messages   | A worker over the queue            | Core moves each message from every sender's table into its own app's table, leases it there, and completes it there   |
|  [05]   | Schedule and its slot             | `schedule(cron, { into })`         | Nothing new: the slot row sits beside the schedule's queue table in the worker's own database                         |
|  [06]   | Durable step and another app      | Named queue both apps name         | Emitted event is a send on that queue, moved into the waiter's table and matched by event name                        |
|  [07]   | Role and its database's dead rows | Every PostgreSQL request           | Sets `transaction_timeout` and `idle_in_transaction_session_timeout` on each runtime role in its database             |
|  [08]   | Role and the instance's resources | `replicas` and process rows        | Sets `CONNECTION LIMIT` from replicas and pool size, and `temp_file_limit` per role                                   |
|  [09]   | Two apps' kept Valkey requests    | Each `kv()` and `stream()`         | Derives one Valkey server per app and category, each with its own `maxmemory`; caches share one server                |
|  [10]   | Instance and one app's restore    | Restore act naming a database      | Restores the instance into a side instance and copies that database back, since pgBackRest restores no database alone |
|  [11]   | Vendor and the work schema        | `forms` naming a PostgreSQL vendor | Installs the work schema as plain SQL, so no vendor extension or `pg_partman` is needed                               |
|  [12]   | Bucket and its quota              | A bucket with a size bound         | Adds `s3.bucket.quota.enforce -apply` to SeaweedFS's master maintenance scripts                                       |

- Receiving app is the app whose process runs a worker over the queue: the definition states none (decision [19]), and none needs stating, since the core learns it at the worker's start and every naming app's table is readable by every other
- A second app starting a worker over a named queue that another app already receives is refused at that worker's start, naming the queue and the receiving app, as `SHAPE.md:540` refuses a second worker within one program
- Sends outside a transaction of the app's own go into the app's table on its record's `URL`, the database of its first PostgreSQL request in key order, or a database of the app's own where it holds none
- Completion joins the handler's transaction for every message, since every leased message sits in the handler's own database

## [04]-[MEMBERS_AND_VENDORS]

### [04.1]-[SELF_HOSTED]

| [INDEX] | [MEMBER]                   | [RELEASE]                        | [LICENSE]       | [MEASURED_HERE]                                                                           |
| :-----: | :------------------------- | :------------------------------- | :-------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL                 | 19.0, 2026-11-19                 | PostgreSQL      | 77.6 to 90.3 MiB idle at `shared_buffers = 128MB`, 141 MiB at 52 tps of 4 pgbench clients |
|  [02]   | pgmq                       | `v1.13.2`, 2026-11-18            | PostgreSQL      | Sections 05.2 and 05.3                                                                    |
|  [03]   | pg_partman                 | 5.5.1, 2026-11-17                | PostgreSQL      | Section 05.3                                                                              |
|  [04]   | pgBackRest                 | 2.60.1, 2026-11-16               | MIT             | Section 05.5                                                                              |
|  [05]   | Valkey                     | 9.2.0, 2026-11-19                | BSD-3-Clause    | 3.66 MiB fresh, 6.5 MiB after 600,000 entries came and went; section 05.9                 |
|  [06]   | SeaweedFS                  | 4.55, 2026-11-23                 | Apache-2.0      | Section 05.9                                                                              |
|  [07]   | CloudNativePG              | `v1.30.2`, 2026-11-17            | Apache-2.0      | Read in source, section 04.3                                                              |
|  [08]   | Prisma                     | CLI 8.0.0-rc.35, ORM 8.0.0-rc.25 | Apache-2.0      | Section 05.4                                                                              |
|  [09]   | Drizzle ORM, drizzle-kit   | 1.0.0-rc.6, 2026-11-20           | Apache-2.0      | Section 05.4                                                                              |
|  [10]   | SQLAlchemy, Alembic        | 2.1.9, 1.20.1                    | MIT             | Section 05.4                                                                              |
|  [11]   | EF Core, Npgsql's provider | 11.0.0, 2026-11-20               | MIT, PostgreSQL | Section 05.4                                                                              |

Cost to the company with no money: one machine of the plan it chooses, nothing signed up for beyond its machine vendor, about 90 MiB for its PostgreSQL, and 4 to 7 MiB for each Valkey server, so two apps with a `kv()` and a stream each and one shared cache hold five Valkey servers for under 35 MiB.

### [04.2]-[HOSTED]

| [INDEX] | [VENDOR]       | [MAJOR_19]               | [PGMQ]              | [PG_PARTMAN]     | [SUBSCRIBER]               | [INACTIVE_SLOT]                | [FREE_OR_CHEAPEST]                |
| :-----: | :------------- | :----------------------- | :------------------ | :--------------- | :------------------------- | :----------------------------- | :-------------------------------- |
|  [01]   | Neon           | Yes, from 2026-11-19     | Plain SQL           | 5.5.0, not on 19 | Yes, not within one branch | Removed after about 40 h       | Free: 100 projects, 1 GB each     |
|  [02]   | Supabase       | No: 15 and 17            | 1.5.1, or plain SQL | 5.3.1            | Unverified                 | Kept                           | Free: 2 projects; Pro $25 a month |
|  [03]   | RDS            | Preview alone            | Plain SQL           | 5.4.3            | Yes                        | Kept, dropped by hand          | Credits; t4g.micro about $12      |
|  [04]   | Cloud SQL      | No, within 90 days of GA | Plain SQL           | 5.4.3, no worker | Yes, not on HA             | A major upgrade deletes all    | Trial credit alone                |
|  [05]   | Crunchy Bridge | No: 15 to 18             | Plain SQL           | Offered          | Yes, customer is superuser | Unverified                     | Hobby-0 $9 a month                |
|  [06]   | PlanetScale    | No: 17 and 18            | Plain SQL           | 5.5.0 on 17, 18  | Yes                        | Notice, then lost after 3 days | PS-5 $5 a month                   |

- pgmq 1.13.2's file holds no `LANGUAGE c` function, and its guide calls the plain SQL install "compatible with most managed services", which loses version tracking and `ALTER EXTENSION` upgrades (`pgmq@v1.13.2:INSTALLATION.md:144-147`)
- Neon's free plan holds 1 GB per project, 20 GB per account, and 100 CU-hours a month with scale-to-zero always on (`neon.com/pricing`), so a worker polling every 50 ms keeps a 0.25 CU compute awake through 180 CU-hours a month and suspends the project after about 17 days
- Neon gives 500 databases per branch with `CREATE DATABASE`, and Supabase keeps one `postgres` database per project, where `CREATE DATABASE` runs and its tooling ignores the rest (`neon.com/docs/manage/databases`, `supabase.com/docs/guides/database/connecting-to-postgres`)
- LISTEN fails through every vendor's transaction-mode pooler (Neon's PgBouncer, Supavisor port 6543, Cloud SQL's managed pool, Crunchy's port 5431), RDS Proxy pins the session, and each vendor offers a direct endpoint
- `ALTER ROLE … SET` of `statement_timeout`, `idle_in_transaction_session_timeout`, and `transaction_timeout` is documented at PlanetScale and of `statement_timeout` at Supabase; `temp_file_limit` per role needs `SET` on that parameter, which a superuser grants, and each vendor's grant is unverified
- Point-in-time restore takes a whole branch, instance, or cluster at every vendor, to the millisecond at Neon and the minute at Crunchy Bridge
- Upstash's free Redis plan holds one database and its cheapest fixed plan is $10 a month per database (`upstash.com/pricing/redis`)

### [04.3]-[CLUSTER]

CloudNativePG `v1.30.2`, read in source:
- `Database` declares `owner`, `schemas` with owners, and `extensions` with a version and a schema (`api/v1/database_types.go:82`, `:186-198`, `:219-244`)
- Managed roles take `connectionLimit` and role flags (`api/v1/cluster_types.go:2675-2763`), and no field sets `ALTER ROLE … SET`: the reconciler emits `ALTER ROLE <name>` with options and a password alone (`internal/management/controller/roles/postgres.go:123`)
- Defaults are `wal_level=logical`, `max_replication_slots=32`, `wal_keep_size=512MB`, and no `max_slot_wal_keep_size`, so -1 (`pkg/postgres/configuration.go:572-577`)
- `Subscription` requires `externalClusterName` and has no slot step, so a subscription inside one cluster needs a slot made by hand and `create_slot: 'false'` (`api/v1/subscription_types.go:54-80`)
- In-place major upgrade by `pg_upgrade --link` from 1.26.0 sets `max_slot_wal_keep_size=-1` and, on 18 and later, `idle_replication_slot_timeout=0` during the upgrade (`internal/cmd/manager/instance/upgrade/execute/cmd.go:421-432`)
- `Pooler` runs PgBouncer in session or transaction mode (`api/v1/pooler_types.go:80-84`)

## [05]-[QUESTIONS]

### [05.1]-[FORMS_BETWEEN_APPS]

Each path between two apps' work, taken to its end:

| [INDEX] | [FORM]                                                             | [SEND_IN_TX] | [NEW_WORD] | [MOVING_PARTS]                                    | [FAILS_WHERE]                                                                           |
| :-----: | :----------------------------------------------------------------- | :----------- | :--------- | :------------------------------------------------ | :-------------------------------------------------------------------------------------- |
|  [01]   | Outbox forwarded by logical replication                            | Yes          | `receive`  | Publication, slot, subscription, trigger per pair | A bounded slot drops every unsent message, Neon drops idle slots, a restore drops slots |
|  [02]   | One database, a schema and role per app                            | Yes          | None       | None                                              | Prisma 8 and Drizzle 1.0 cannot migrate; one app's long transaction reaches every app   |
|  [03]   | Queue owned by one app, senders granted in                         | No           | Owner      | Second connection per sender                      | Send outside the sender's transaction, which `SHAPE.md:524` promises                    |
|  [04]   | Queue's table in each sender's database, leased there              | Yes          | None       | Receiver leases across every table                | Sender's long tx slows receiver; no priority or key limit across tables; restore splits |
|  [05]   | Queue's table in each naming app's database, moved by the receiver | Yes          | None       | Receiver's core moves rows into its own table     | One receiving app per named queue; a poll per sender table                              |

- Form [05] is form [04] with the lease moved home: the sender's table is written in the sender's transaction and read only by the receiver's move, which reads above a floor (section 05.3) and so never slows behind a sender's long transaction
- Form [05] keeps every lease, retry, dead message, priority, and limit per key in one table in the receiver's database, where form [04] spreads them over every sender's database and advisory locks of one database do not reach another (`round2/r3-advisory.out`: app_b took key 42 while app_a held it)
- Form [05] completes every message in its handler's transaction, which `research/queue-model.md` section 03.1 case [05] shows form [04] cannot for a message of another database
- Form [05] keeps a message and its handler's effect in one database, so restoring the receiver restores both, and restoring a sender returns sends the receiver already moved, which its dedup by origin id drops while it holds them
- Form [05] grants a naming app `SELECT` and `DELETE` on other naming apps' tables, where form [04] needed `UPDATE` too, and `pg_class` shows each the other database's table names
- Form [05] needs no forwarder and no slot: the move is the receiving core's own statement, so no WAL is held for a stopped receiver
- Form [02] fails the rule of `research/queue-model.md` section 05: section 05.2 shows the only server setting bounding another app's long transaction is one that app can turn off, and section 05.4 shows two ORMs that cannot migrate in it

Cost of polling, empty queues, eight receiving processes, 50 ms sleep (`round2/poll/poll2.out`):

| [INDEX] | [DATABASES] | [POLLS_PER_S] | [CONNECTIONS] | [SERVER_CPU]  |
| :-----: | ----------: | ------------: | ------------: | :------------ |
|  [01]   |           1 |           149 |             8 | 11% of a core |
|  [02]   |           5 |           779 |            40 | 16% of a core |

- Form [05] polls each sender's table from one move task per receiving process, not from each worker, so its connections are one per sender table per process beside decision [306]'s pool on its own database
- Decision [306]'s four connections per URL over five URLs and eight processes would be 160, past 19.0's default `max_connections` of 100 (`postgresql.conf.sample:67`)

### [05.2]-[DEAD_ROWS_UNDER_A_BOUND]

`research/queue-model.md` section 03.4's churn of 50,000 messages, rerun in one database with schemas `a` and `b`, `b_rt` holding the horizon and each bound set by `ALTER ROLE b_rt IN DATABASE backend SET <setting> = '10s'`, then `VACUUM (VERBOSE) pgmq.q_inbox` at once and 12.5 s later:

| [INDEX] | [BOUND]                               | [IDLE_RR_TX] | [ACTIVE_STATEMENT] | [IDLE_WRITING_TX] | [REMOVED_AFTER_BOUND] |
| :-----: | :------------------------------------ | :----------- | :----------------- | :---------------- | :-------------------- |
|  [01]   | None                                  | Survives     | Not run            | Not run           | 0 of 50,043           |
|  [02]   | `statement_timeout`                   | Survives     | Cancelled          | Not run           | Active case alone     |
|  [03]   | `idle_in_transaction_session_timeout` | Terminated   | Survives           | Terminated        | Idle cases alone      |
|  [04]   | `transaction_timeout`                 | Terminated   | Terminated         | Terminated        | 50,043 in each case   |

- `transaction_timeout` alone bounds all three, ending the session with `FATAL: terminating connection due to transaction timeout`, and 19.0 gives it context `user`
- `b_rt` ran `SET transaction_timeout = 0` in its own session and kept it, and `REVOKE SET ON PARAMETER transaction_timeout FROM PUBLIC` changed nothing, so the bound holds against accident and never against code that turns it off
- `temp_file_limit` has context `superuser`: `a_rt` setting it got `permission denied to set parameter "temp_file_limit"`, and a sort past 1 MB got `temporary file size exceeds "temp_file_limit" (1024kB)`
- Non-superuser role `eng` granted `SET ON PARAMETER temp_file_limit` ran `ALTER ROLE a_rt IN DATABASE app_a SET temp_file_limit = '1MB'`, which `a_rt` then could not raise (`round2/r5-tempfile.out`)
- Third connection of a role with `CONNECTION LIMIT 2` got `FATAL: too many connections for role "a_rt"`

### [05.3]-[READS_AGAINST_A_HELD_SNAPSHOT]

`research/work-tools.md` section 12.3 found a held snapshot of 120 s took pgmq's reads from 410 to 50 batches a second and left "no table-based queue" escaping it. Same script, 2,000 sends a second, four consumers of 16, a `REPEATABLE READ` snapshot held 140 s; rows [01] to [05] ran in the first round of this file and rows [06] to [08] in the second (`round2/held2.out`):

| [INDEX] | [STORE]                                             | [SENT_PER_S] | [BATCHES_PER_S_BY_20_S]      | [DEAD_LAST] | [SIZE_LAST] | [WAITING_LAST] | [WAIT_P99] |
| :-----: | :-------------------------------------------------- | -----------: | :--------------------------- | ----------: | ----------: | -------------: | ---------: |
|  [01]   | pgmq                                                |        1,964 | 277, 108, 100, 72, 46, 42    |     316,709 |       93 MB |         78,584 |     38.3 s |
|  [02]   | pgmq partitioned, 20,000 ids, pg_partman dropping   |        1,861 | 140, 39, 86, 43, 20, 29      |     211,482 |       68 MB |        117,686 |     61.1 s |
|  [03]   | Same, each finished partition truncated every 5 s   |        1,863 | 137, 76, 110, 84, 143, 40    |       1,602 |      9.5 MB |         42,758 |     28.9 s |
|  [04]   | Three fixed partitions, oldest copied and truncated |          806 | 65, 80, 66, 38, 35, 27       |       4,832 |      2.9 MB |          6,975 |     35.7 s |
|  [05]   | Row [04] with no snapshot held, 40 s                |        2,001 | 143, 250                     |      52,619 |       11 MB |              0 |     0.13 s |
|  [06]   | pgmq again                                          |        2,003 | 375, 135, 35, 36, 51, 55, 54 |     290,852 |      102 MB |        135,293 |     52.3 s |
|  [07]   | pgmq's table read by `msg_id >= <floor>`            |        1,993 | 279 to 294 throughout        |     561,053 |      131 MB |              5 |    48.4 ms |
|  [08]   | Insert-only log read by a cursor, PgQ's form        |        2,004 | 201 to 204                   |           0 |       53 MB |          1,282 |     0.65 s |

- Rotation bounded dead rows and size (rows [03] and [04]) and did not keep reads up, since each read starts at the lowest `msg_id` whose `vt` passed and walks every version a held horizon keeps inside the live window
- Row [04]'s rotation copied every live row of the oldest slot into the current one under `ACCESS EXCLUSIVE` every 5 s, so it copied the growing backlog again each time and blocked readers, and its 806 sends a second measures that script
- Row [07] kept pgmq's table, lease update, and fenced delete, and changed only where the read starts: a floor in a sequence, which a ticker advances to the first live id once every transaction older than its tick has ended; reads held while dead rows and size grew
- Row [08] handled all 279,248 entries once and none twice, and its p99 is its shell ticker's lag
- Row [02]'s and row [03]'s pg_partman maintenance failed again and again on its 200 ms lock timeout (in `create_partition_id`, `drop_partition_id`, and `ATTACH PARTITION`), and with no snapshot held row [03]'s form sent 760 a second where 2,000 were asked
- `CREATE UNIQUE INDEX ON pgmq.q_kq ((headers->>'key'))` on a partitioned queue failed with `UNIQUE constraint on partitioned table must include all partitioning columns`, and an unpartitioned queue takes the index (`research/queue-model.md` section 03.5)
- A floor holds only while no live message sits far below the newest: a message delayed an hour or retrying with a long backoff pins the floor, so a floor read needs delayed and retrying messages held in a table apart and moved in when due
- `pgmq.read` takes no floor (`pgmq--1.13.2.sql:392-398`), so a floor read is a statement of the work schema's own

### [05.4]-[ORM_ON_A_SCHEMA_SHARE]

Each ORM's migrations and queries against database `backend` owned by `postgres`, app `a`'s migrator `a_owner` owning schema `a`, runtime role `a_rt` granted on it, and app `b` likewise:

| [INDEX] | [ORM]                            | [MIGRATES_AS_SCHEMA_OWNER]                                       | [HISTORY]                             | [NEEDS_ROLE_SEARCH_PATH]                                  |
| :-----: | :------------------------------- | :--------------------------------------------------------------- | :------------------------------------ | :-------------------------------------------------------- |
|  [01]   | SQLAlchemy 2.1.9, Alembic 1.20.1 | Yes, with no setting                                             | `a.alembic_version`                   | Yes, or four settings and a name filter                   |
|  [02]   | EF Core 11.0.0, Npgsql 11.0.0    | Yes, with no setting; no `CREATE DATABASE` or `CREATE SCHEMA`    | `a."__EFMigrationsHistory"`           | Yes, or `HasDefaultSchema` and the history table's schema |
|  [03]   | Drizzle 1.0.0-rc.6               | No: `CREATE SCHEMA IF NOT EXISTS` on every run                   | `a.__drizzle_migrations` once granted | No, with an unexported `pgSchema("a")`                    |
|  [04]   | Prisma 8.0.0-rc.35               | No: `CREATE SCHEMA IF NOT EXISTS "prisma_contract"` on every run | `prisma_contract`, one per database   | No, with `namespace a`                                    |

- PostgreSQL 19 checks `CREATE` on the database before it checks whether a schema exists, so `CREATE SCHEMA IF NOT EXISTS a` by its own owner failed with `permission denied for database backend` (`orm/31-pg-create-schema-if-not-exists.txt`)
- Drizzle runs that statement from `drizzle-orm/up-migrations/pg-program.js:95` with no option to skip it, and its `push` with `schemaFilter: ["a"]` and `pgTable` planned `DROP TABLE "a"."orders"; DROP SCHEMA "a"`
- Prisma 8 keeps one marker row per space in `prisma_contract`, every app's space is `app`, and app `b`'s `db update` overwrote `a`'s marker, after which `a`'s `db verify` and `db migrate` failed with `MIGRATION.MARKER_MISMATCH`
- Isolation held in every case: each role of `a` got `permission denied for schema b`, and `b`'s migrations left `a` unchanged
- Databases owned by their migrator, decision [329]'s form, give each ORM the `CREATE` it runs, so two ORMs of two apps never share a marker or a schema statement

### [05.5]-[LOGICAL_REPLICATION_CASES]

`research/queue-model.md` section 04.2's forwarding between two databases of one instance, the trigger calling decision [301]'s keyed insert:

| [INDEX] | [CASE]                                                               | [RESULT]                                                                                             |
| :-----: | :------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | Trigger naming table `landed` unqualified                            | Apply worker failed `relation "landed" does not exist` and restarted every 5 s                       |
|  [02]   | Same with `SET search_path` on the function, key `evt_1` twice       | One message per key, the second send answered the holder's id, 5                                     |
|  [03]   | `max_slot_wal_keep_size = 1MB`, subscription off, 20,000 sends       | Slot `lost` by `wal_removed`, then `can no longer access replication slot`; 0 of 20,000 arrived      |
|  [04]   | `pg_upgrade` from 18 to 19 with a slot that had not consumed its WAL | `--check` fatal: `The slot "extra" has not consumed the WAL yet`                                     |
|  [05]   | Same with every slot caught up                                       | Slot and subscription restored; after the subscription's connection was corrected, the next row came |
|  [06]   | pgBackRest full backup, a row after it, restore to a new folder      | `pg_replslot` empty and 0 slots; the subscription kept naming slot `sub_r`, which no longer exists   |

- Apply workers run with an empty `search_path`, so a forwarding trigger qualifies every name it reads
- Case [03] loses each message whose outbox row was deleted in its sending transaction, Debezium's form, with nothing left to send again: a WAL bound turns a stopped receiver into lost work
- Case [04] makes every major upgrade wait until every receiver has read its slot, and Cloud SQL's in-place major upgrade deletes every logical slot (section 04.2)
- Form [05] of section 05.1 holds no slot, so an upgrade and a restore keep its senders' tables as ordinary rows, as `research/queue-model.md` section 03.5's dump kept pgmq's

### [05.6]-[WAKE]

- 8 pgbench clients inserting one row each into a table on 19.0 committed 12,257 a second, and 7,360 a second with an `AFTER INSERT` trigger calling `pg_notify` and one session listening, 40 percent fewer, since a committing transaction that notified takes a lock on database 0 until after commit (`research/work-tools.md` section 10)
- LISTEN holds a session, which transaction pooling and every vendor pooler of section 04.2 refuse, so a listening connection goes to the direct endpoint
- pgmq's `enable_notify_insert(queue, throttle_interval_ms)` notifies at most once per 250 ms by default (`pgmq--1.13.2.sql:1838`)
- A poll that never sleeps longer than 50 ms keeps a scale-to-zero vendor awake (section 04.2), so an idle core's backoff sets what such a vendor bills

### [05.7]-[ITEMS_OF_THE_FIRST_ROUND]

| [INDEX] | [ITEM]                                                 | [ANSWER]                                                                                                                                        |
| :-----: | :----------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Timeout per role against dead rows                     | `transaction_timeout` bounds every case and a role can turn it off (section 05.2); a floor read keeps reads up without it (section 05.3)        |
|  [02]   | ORM on a schema share                                  | Prisma 8 and Drizzle 1.0 fail; SQLAlchemy and EF Core pass (section 05.4)                                                                       |
|  [03]   | Keyed send through what forwards                       | Through logical replication it holds (section 05.5 case [02]); under form [05] the key is checked at the send and again at the move             |
|  [04]   | Messages once a WAL bound drops a slot                 | Every unsent one is lost (section 05.5 case [03])                                                                                               |
|  [05]   | Logical replication at vendors and under CloudNativePG | Sections 04.2 and 04.3                                                                                                                          |
|  [06]   | Slots across `pg_upgrade` and a pgBackRest restore     | Kept by an upgrade only once caught up; dropped by every restore (section 05.5 cases [04] to [06])                                              |
|  [07]   | Schedule's slot when its queue sits elsewhere          | A schedule's queue belongs to its worker (`SHAPE.md:541`), so its table and slot sit in the worker's own database and decision [304] runs there |
|  [08]   | Bucket's quota in SeaweedFS                            | Section 05.9                                                                                                                                    |
|  [09]   | One test scope's fixtures in one database              | One template copy of a share's database holds its work schema, queue tables, messages, and grants; grouping by scope is client code of S12      |

### [05.8]-[ONE_INSTANCE_FOR_EVERY_APP]

What PostgreSQL 19 bounds per database and per role, measured in section 05.2 and by a 16 MB `tmpfs` tablespace for database `app_a`:

| [INDEX] | [RESOURCE]                                        | [BOUND]                                  | [HOLDS_AGAINST]              | [MEASURED]                                                                    |
| :-----: | :------------------------------------------------ | :--------------------------------------- | :--------------------------- | :---------------------------------------------------------------------------- |
|  [01]   | Connections                                       | `CONNECTION LIMIT` per role and database | Any role                     | Third connection refused                                                      |
|  [02]   | Temporary files                                   | `temp_file_limit` per role               | Any role lacking `SET` on it | Sort refused past 1 MB; raising it refused                                    |
|  [03]   | Dead rows of a database                           | `transaction_timeout` per role           | Accident alone               | Section 05.2                                                                  |
|  [04]   | Disk of a database                                | Tablespace on a volume of its own size   | Any role                     | `app_a` failed `could not extend file`; `app_b` wrote 100,000 rows; server up |
|  [05]   | WAL                                               | None per database                        | None                         | One `pg_wal` per instance                                                     |
|  [06]   | Restore point                                     | None per database                        | None                         | `research/queue-model.md` section 03.6                                        |
|  [07]   | Shared buffers, autovacuum workers, crash restart | None per database                        | None                         | One per instance                                                              |

- Rows [05] to [07] reach performance and availability, never a commit, a read, or a refusal of another app: one app's WAL rate slows checkpoints for all, and a backend's crash restarts every session
- Row [06] reaches correctness only for a restore, which section 03 row [10]'s act closes by restoring the instance beside it and copying one database back
- No field of a request states size or load, so the resolver has nothing to split an instance by: one derived instance per environment and member (decision [109]) holds every app, and a split is one `instance` row with `serves`, which form [05] keeps free of moved code
- Row [04] needs a sized volume per database, which no request states and a cluster's tablespace PVC does (CloudNativePG `tablespaces`), so one database's disk stays unbounded on one machine

### [05.9]-[OTHER_STORES]

Valkey 9.2.0 at decision [264]'s settings with `maxmemory 32mb`, entries of 200 bytes, and values of 1 kB:

| [INDEX] | [CASE]                                          | [OTHER_REQUEST]                            |
| :-----: | :---------------------------------------------- | :----------------------------------------- |
|  [01]   | Stream `a` filled with no trim                  | 100 of 100 sends to `b` refused `-OOM`     |
|  [02]   | Stream `a` filled with `MINID ~ <now − 7 days>` | Same as row [01]: age trims nothing young  |
|  [03]   | Both streams `MAXLEN ~ 20000`                   | 100 of 100 sends to `b` taken, 5.6 MB used |
|  [04]   | Stream `a` `MAXLEN ~ 20000`, entries of 2 kB    | Server full at 15,497 entries              |
|  [05]   | ACL user `app_a` on `~a:*` filled the server    | 690 of 1,000 sets of `app_b` refused       |

- `XADD … MAXLEN ~ 10 MINID ~ 0` answered `ERR syntax error, MAXLEN and MINID options at the same time are not compatible`, so decision [313]'s send trims by age alone and a size bound is a second command
- `ACL SETUSER app_b maxmemory 1mb` answered `Error in ACL SETUSER modifier 'maxmemory'`, and `maxmemory` is per server, so no Valkey setting bounds one share's memory against another's
- `MAXLEN` counts entries, so it bounds memory only for entries of bounded size (row [04])
- Under `noeviction`, one app's `kv()` or stream filling the server refuses another app's writes, a failure of one reaching the other
- Two apps' caches under decision [263]'s `allkeys-lru` evict each other's keys and never refuse a write, which a cache's contract allows (`research/queue-model.md` section 05 row [04])
- Valkey took 39,976 `XADD` a second from eight clients unpipelined and 318,725 with a pipeline of 16 (`round2/r4-valkey.out`)

SeaweedFS 4.55, buckets `app-a` with `s3.bucket.quota -name app-a -op set -sizeMB 2` and `app-b` with none, 512 kB objects:
- Writes to `app-a` past its quota answered 200 until `s3.bucket.quota.enforce -apply` ran, which reported `usage:475.08%` and "changing bucket app-a to read only!"
- After it, `app-a` writes answered 403 `AccessDenied`, reads 200, and deletes 204, and `app-b` writes 200
- Enforce also returns a bucket to writable once it is under quota (`seaweedfs@4.55:weed/shell/command_s3_bucket_quota_check.go:114-117`)
- Master maintenance scripts run every `sleep_minutes = 17` by default, omit enforce, and are skipped while an admin server is connected (`round2/sw-master.toml:14-29`), so a bucket can pass its quota for one interval
- No request field states a bucket's size, so a quota has no value to take until one does

### [05.10]-[STREAM_AFTER_WORK_TOOLS]

`research/work-tools.md` section 13 row [02] makes a stream a log table with a cursor per consumer. What a stream is for in `research/coverage.md` section 01: device telemetry at tens of thousands of entries a second (row [01.5]) and capture ahead of an analytical store (row [01.7]), each read by several groups, outside any transaction:
- PostgreSQL reached 120,000 inserts a second in batches of 500 (`research/work-tools.md` section 12.2) and Valkey 39,976 `XADD` a second unpipelined, so rate decides nothing
- Log tables of PostgreSQL hold their entries in the instance's one WAL and disk beside every app's data, which section 05.8 rows [04] and [05] leave unbounded per database, while a Valkey server of its own bounds a stream by its own `maxmemory`
- Section 05.3 row [08] shows a cursor over an insert-only log escapes a held snapshot, so such a log suits durable events, not volume
- Transactional events of one app for another (a payment recorded, a signature stored) are sends on a named queue under form [05], durable with their data, which a Valkey stream cannot be (decision [313])
- So `stream()` stays a Valkey request for entries in volumes outside a transaction, read by the `stream` source, and a durable event is a queue message

### [05.11]-[BASE_OF_THE_WORK_SCHEMA]

What pgmq gives the work schema against what the product writes beside it:

| [INDEX] | [NEED]                       | [PGMQ_V1_13_2]                                                | [PRODUCT_WRITES_TODAY_OR_NEXT]                                                 |
| :-----: | :--------------------------- | :------------------------------------------------------------ | :----------------------------------------------------------------------------- |
|  [01]   | Send, read with a lease      | `send`, `send_batch`, `read` from the lowest id               | Keyed send (decision [301]); renew, complete, kill fenced by `read_ct` ([303]) |
|  [02]   | Read above a floor           | None (section 05.3)                                           | Floor read, a ticker, and a table apart for delayed and retrying messages      |
|  [03]   | Move between apps            | None                                                          | Move with origin dedup (section 05.1 form [05])                                |
|  [04]   | Key                          | None; an index fits an unpartitioned queue                    | Index per queue (decision [302])                                               |
|  [05]   | Retention                    | Archive partitions through pg_partman                         | Retention per request (decision [342])                                         |
|  [06]   | Schedule slot                | None                                                          | `zirbana.slot` (decision [304])                                                |
|  [07]   | Priority, limits per key     | None, #202 open                                               | Owed: `research/work-tools.md` section 11                                      |
|  [08]   | Durable steps, waits, events | None                                                          | Owed: checkpoints, waits, events                                               |
|  [09]   | Other                        | Topics, `x-pgmq-group`, `metrics()`, notify throttle, clients | Core is the one client of every language                                       |
|  [10]   | Hosted                       | Plain SQL anywhere, extension at Supabase alone               | One SQL file installs anywhere                                                 |
|  [11]   | pg_partman                   | Needed for partitions                                         | Not offered on Neon at 19, no worker at Cloud SQL                              |

Peers' schemas, as the measure of owning one:
- Absurd 0.5.1: 3,158 lines, 39 functions, five tables per queue (tasks, runs, checkpoints, events, waits), weekly partitions made by its own SQL (`sql/absurd.sql:223-306`, `:2469-2522`)
- pgflow 0.18.0: 52 files, 5,180 lines, 51 functions, ten tables over pgmq, pg_net, and pg_cron
- River v0.51.2: seven tables, three of them unlogged; DBOS 3.7.0: twelve tables of its system database (`dbos/_schemas/system_database.py`)

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16, for the directing session. Each names the decision or first-round row it replaces or amends:

> | [new-1] | A named or private queue is one table in schema `zirbana` of each PostgreSQL database of each app whose `needs` holds it, made by the engine, and an app naming a queue with no PostgreSQL request holds one database of its own for it; a send writes into the table of the database its connection reaches, in that transaction; replaces decisions [282] and [371], and `research/queue-model.md` [new-3], [new-4], and [new-6], amending decisions [109] and [153] | A send joins only a transaction on its own database (`research/queue-model.md` section 03.1), and no slot is held, where a bounded slot lost all 20,000 unsent messages, a restore dropped every slot, Neon removes a slot idle 40 hours, and Cloud SQL's major upgrade deletes them (sections 04.2, 05.5) (work model trials, 2026-11-24) |

> | [new-2] | A process running a worker over a queue makes its app that queue's receiver: its core moves each message from every other naming app's table into its own app's table, reading above a floor, inserting with the origin and its id held for a day against a second move, and deleting what it moved, and leases only in its own table; a second app starting a worker over a queue another app receives is refused at that start, naming the queue and that app | A receiver read from other databases leased there splits leases, limits per key, priority, and completion over every sender (`round2/r3-advisory.out`), and a sender's long transaction slowed reads that start at the lowest id and spared reads above a floor (section 05.3) (work model trials, 2026-11-24) |

> | [new-3] | A queue's record holds `STORE`, `URL`, `NAME`, and `SENDERS`, the last listing the URL of each other naming app's table with the app's own queue role as user, and `URL` naming its app's first PostgreSQL request in key order or its database of decision [new-1]; each queue role holds `SELECT` and `DELETE` on those tables, and each runtime role of the app's own databases is a member of it; amends decisions [283], [287], [376], and [498], and `crates/catalog/src/lib.rs:69` | The worker reads only what its link states (`SHAPE.md:518`), a move reads and deletes, and membership gives a database's role the queue's grants with no second login (work model, 2026-11-24) |

> | [new-4] | A `key` is checked at the send in the sender's table, answering the holder's id there as decision [301] states, and again at the move into the receiver's table, which drops a duplicate | A unique index holds per table, and the receiver's table holds every sender's messages (section 05.3) (work model, 2026-11-24) |

> | [new-5] | A handler completes its message in its own transaction by `zirbana.complete(queue, id, attempt)`, and the core's later completion of that lease changes nothing; `research/queue-model.md` [new-5] stands | Every leased message sits in the handler's own database under decision [new-2], and decision [129]'s fence makes a late completion match no row (work model, 2026-11-24) |

> | [new-6] | Each runtime role of a PostgreSQL share is set by `ALTER ROLE … IN DATABASE … SET` to `idle_in_transaction_session_timeout = '1min'` and `transaction_timeout = '5min'`, takes `CONNECTION LIMIT` of its processes' replicas times decision [306]'s pool plus one per sender table and two more, and `temp_file_limit` of a tenth of its instance's volume, by SQL a role holding `SET` on that parameter runs under every form; amends decisions [277] and [329] | `transaction_timeout` alone ended an idle snapshot, an active statement, and an idle write, after which vacuum removed every dead row; a floor read keeps queue reads up behind a held snapshot, so the bound limits growth, 600,000 dead versions at 2,000 sends a second and 15,000 at 50; `CONNECTION LIMIT` and `temp_file_limit` refused past their value, and CloudNativePG's managed roles set no role setting (sections 04.3, 05.2, 05.3) (work model trials, 2026-11-24) |

> | [new-7] | `pg_partman` leaves the PostgreSQL member, and the work schema is one SQL file of the worker's own in place of pgmq: per queue a table read above a floor, holding key, lease, attempt, and priority, a table apart for delayed and retrying messages, an archive partitioned by day and dropped by the core, `slot`, and for durable steps checkpoints, waits, and events, installed as plain SQL by the engine and by `install`; replaces decisions [122], [300], [302], [326], and [342], the pgmq and pg_partman lines of decision [64], and `BRIEF.md` decisions [38] and [53] | `pg_partman` is not offered on Neon at 19 and its maintenance failed on its lock timeout; `pgmq.read` starts at the lowest id, which a held snapshot slows, and takes no floor; the move between apps, every fenced statement, the keyed send, and the slot are already the product's own, and steps and waits are owed (sections 04.2, 05.3, 05.11) (work model trials, 2026-11-24) |

> | [new-8] | A durable step's wait on an event of another app reads a named queue both apps name, the emitting app sending the event in its own transaction and the waiting app's core matching it by event name in its own table | An event between apps is a send between apps, which decision [new-2] already moves (work model, 2026-11-24) |

> | [new-9] | The core wakes by polling each table it reads, its own every 50 ms while it finds work and each sender's with a backoff to one minute when idle, and no send notifies | A notifying commit cut 12,257 commits a second to 7,360, LISTEN holds a session no pooler serves, and a 50 ms poll keeps a scale-to-zero vendor awake (sections 04.2, 05.6) (work model trials, 2026-11-24) |

> | [new-10] | A derived Valkey instance for `kv()` and for a stream is one per app and category in an environment, each with its own `maxmemory`, and every app's cache shares one cache instance; amends decisions [109], [264], and [484], and `SHAPE.md:227` | Under `noeviction` one share filling a server refused 100 of 100 stream sends and 690 of 1,000 sets of another, no ACL modifier bounds memory, and `MAXLEN` counts entries; a cache evicts and never refuses, which its contract allows (section 05.9) (work model trials, 2026-11-24) |

> | [new-11] | One derived PostgreSQL instance per environment and member serves every app, as decision [109] states, a database per share as decision [277] states, and a second instance is an `instance` row with `serves`; a restore of one database restores its instance into a side instance and copies that database back; replaces `research/queue-model.md` [new-1]'s schema per request | No request field states size or load, every per-database bound but disk is per role or database (section 05.8), Prisma 8 and Drizzle 1.0 cannot migrate on a schema share (section 05.4), pgBackRest restores no database alone (`research/queue-model.md` section 03.6), and decision [new-2] keeps each message beside its handler's effect (work model trials, 2026-11-24) |

> | [new-12] | Within one test scope, a fixture of a PostgreSQL share is one copy of that share's template database, holding its work schema and queue tables, and a queue fixture of the same app and scope names that copy; amends decision [291] and `research/queue-model.md` [new-7] | A template copy carried queues, messages, the key index, and grants, and gave `PUBLIC` `CONNECT` until revoked (`research/queue-model.md` section 03.5) (work model, 2026-11-24) |

Lines of `SHAPE.md` that change:
- `SHAPE.md:227`: "`kv()` data sits on a server of its own" becomes a server of its own per app, as each stream
- `SHAPE.md:519`: a queue's link is `{ store, url, name, senders }`
- `SHAPE.md:524`: "`pgmq.send`, or this product's own" becomes this product's own `zirbana.send`
- `SHAPE.md:540`: a second app's worker over a queue another app receives is refused by name, beside a second worker of one program
- `SHAPE.md:551`: durable multi-step work enters the first build as a source of the one builder
- No line gains `receive`, and `SHAPE.md:171-177` stand

Landed code that changes:
- `crates/catalog/src/relational_database/postgres.rs:86-90`: `pg_partman_bgw` leaves `shared_preload_libraries`, and its three settings go
- `crates/catalog/src/lib.rs:59-74`: `QUEUE` gains `SENDERS`, pgmq's 47-character limit of decision [111] becomes the work schema's own, and `Category::Queue` keeps `RelationalDatabase` as its instance
- `crates/resolver/src/lib.rs`: a queue share is a table in each database of each app naming it, and each `kv()` and stream share takes an instance per app and category
- `crates/document/src/app.rs`: none

## [07]-[PHASES]

Phases already open take each slice, test-first:

| [INDEX] | [SLICE]                       | [PHASE]                | [WAITS_ON]                                                        |
| :-----: | :---------------------------- | :--------------------- | :---------------------------------------------------------------- |
|  [01]   | Work schema SQL and `install` | [W2], PostgreSQL store | Decision [new-7]; a trial of the floor read with delayed messages |
|  [02]   | Move from senders' tables     | [W2]                   | Slice [01], decision [new-2]                                      |
|  [03]   | Queue table per app database  | [06] S9                | Slice [01], decisions [new-1] and [new-3]                         |
|  [04]   | Role bounds                   | [06] S7                | Decision [new-6]                                                  |
|  [05]   | `SENDERS` in each app's file  | [06] S10               | Decision [new-3]                                                  |
|  [06]   | Fixture copy per scope        | [06] S12               | Slice [03]                                                        |
|  [07]   | Valkey instance per app       | [04] owed rules        | Decision [new-10]                                                 |
|  [08]   | Durable steps, waits, events  | New [W4] after [W3]    | Slices [01] and [02], decision [new-8]                            |
|  [09]   | Restore of one database       | [09]                   | Decision [new-11]                                                 |

## [08]-[SECOND_ROUND]

A fresh reader given the draft and the purpose, told to assume it wrong, found thirteen faults with runs of its own, and each changed this file:
- Overturned: the draft's form leased each message in its sender's database, so a sender's long transaction slowed another app's work, the fault it used to refuse one database; section 05.1 form [05] now moves each message into the receiver's database, and rows [new-1] to [new-5] follow
- Overturned: "no table-based queue escapes" a held snapshot held only for reads that start at the lowest id; a floor read kept pgmq's own table at 279 to 294 batches a second and a cursor log at 201 to 204 (section 05.3 rows [07], [08]), and the draft's three-slot rotation script copied its own backlog every 5 s
- Corrected: pgmq installs as plain SQL at every vendor and its key index fits an unpartitioned queue, so row [new-7] rests on the floor read, the move, and pg_partman's absence
- Corrected: one Valkey server per cache was naive, since a cache evicts and never refuses, and a hosted vendor bills per database; row [new-10] keeps caches on one server
- Corrected: `temp_file_limit` needs `SET` on the parameter, not a superuser; Neon's free plan is 1 GB per project with scale-to-zero always on; the stream comparison set pipelined Valkey against single-row PostgreSQL; SeaweedFS's maintenance scripts run every 17 minutes and enforce also restores writes
- Added: the cost of polling five databases and the connection count, a poll backoff for scale-to-zero vendors (row [new-9]), and a timeout value tied to measured growth (row [new-6])
- Refused: none; the reader's form of a receiver-drained outbox and the draft's per-sender table joined as form [05], where each naming app's table serves as its outbox and the receiver needs no word

## [09]-[UNVERIFIED]

- Unverified: a floor read with delayed and retrying messages held apart, under section 05.3's held snapshot and with one message delayed an hour, which the round-2 script with that table settles
- Unverified: the move of decision [new-2] at 2,000 sends a second from three senders under a held snapshot in one sender, settled by the same script over three databases
- Unverified: per-role `transaction_timeout`, `idle_in_transaction_session_timeout`, and `SET ON PARAMETER temp_file_limit` at Neon, Supabase, RDS, and Cloud SQL, settled by one `ALTER ROLE … SET` on each signed-in vendor
- Unverified: a full SeaweedFS volume refusing every bucket's writes, settled by filling a small volume
- Unverified: a subscription inside one Neon branch with the slot made first, and Supabase as a subscriber, settled by one signed-in run each
- Unverified: values `1min` and `5min` of decision [new-6] against a real app's longest transaction, settled by `pg_stat_activity` over one app's test suite
