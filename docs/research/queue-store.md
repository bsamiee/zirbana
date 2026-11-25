# [QUEUE_STORE]

Facts behind the default queue store: how far pgmq alone holds each queue promise of `SHAPE.md` sections 05.2 and 05.3 on PostgreSQL 19, and what closes each promise it does not hold, in order of preference: a setting or mode of pgmq, a feature of PostgreSQL 19, a module included with the server, or a maintained extension beside pgmq. pgmq was read on 2026-11-24 at tag `v1.13.2` (commit `51468f6`), which is also the head of `main`, together with its open issues, open pull requests, branches, and discussions. pg_cron was read at `v1.6.8`, pg_partman at `v5.5.1`, and the PGDG trixie index of 2026-11-24. Every trial ran on 2026-11-24 in an image built from `postgres:19-trixie` (19.0-2.pgdg13+1, arm64, Colima) with PGDG `postgresql-19-cron` 1.6.8-1.pgdg13+3 and `postgresql-19-partman` 5.5.0-1.pgdg13+2 added, pgmq copied in as an extension, and PgBouncer 1.26.1 from PGDG. A pgmq row cites `pgmq.sql:<line>` under `pgmq-extension/sql/` at `v1.13.2`. This file repeats nothing `research/worker-contract.md` sections 01, 05, and 17, `research/postgres-19.md` section 08, or `research/parts.md` section 05.3 already record, and it decides nothing: no row picks an arrangement or closes a gap. Decisions [560], [563], and [571] of `DESIGN.md` section 16 took the queue off pgmq on 2026-11-25: one `zirbana.job` table per database holds every queue homed there, a lease fences by `delivery`, and the mover deletes work past `retention`, so sections 02 and 13 record what pgmq would need and no form the product holds.

## [01]-[RELEASES]

| [INDEX] | [PROJECT]    | [NEWEST]                                                                                | [MAIN_BRANCH]                                               | [LICENSE]            | [ON_19]                                                                            |
| :-----: | :----------- | :-------------------------------------------------------------------------------------- | :---------------------------------------------------------- | :------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | pgmq         | `v1.13.2`, 2026-11-18                                                                   | `main` at `51468f6`, the tag's commit; last push 2026-11-18 | PostgreSQL           | README "15-18" (`README.md:24`); every trial below ran on 19.0                     |
|  [02]   | pg_cron      | `v1.6.8`, 2026-09-08                                                                    | `5cedfa4`, 2026-09-08, the release merge                    | PostgreSQL           | Stated, #430 (`CHANGELOG.md:3`); trial below                                       |
|  [03]   | pg_partman   | `v5.5.1`, 2026-11-17, and PGDG's `postgresql-19-partman` 5.5.1-1.pgdg13+1 of 2026-11-24 | Not read                                                    | PostgreSQL           | CI 14 to 18 (`.github/workflows/ci.yml:12`); 5.5.0 background worker fails on 19.0 |
|  [04]   | PgBouncer    | 1.26.1, 2026-10-14                                                                      | Not read                                                    | ISC                  | Trial below, transaction mode against 19.0                                         |
|  [05]   | pg_ttl_index | `v3.0.0`, 2026-03-20                                                                    | Last push 2026-03-21, 24 stars                              | Not stated by GitHub | Pigsty builds it for 19; no PGDG package                                           |

- pgmq branches besides `main`: `add-read-fifo`, `diesel-benches`, `feat/pgmq-admin`, `multi-arch-test-ci`, `upgrade-test`, `gh-pages`; none touches a promise below
- pgmq has no milestone, no roadmap file, and no discussion that matches dedup, idempotency, duplicate, retention, or lease by a GraphQL search; the only plans named in its source are removals in "PGMQ v2.0" (`pgmq.sql:1013`, `:1125`)
- pgmq is SQL alone: no function is `LANGUAGE c`, its `Makefile` copies `sql/pgmq.sql` to `pgmq--<version>.sql`, and `pgmq.control` states `superuser = false`, `schema = pgmq`, `relocatable = false`
- pgmq states "No background worker or external dependencies, just Postgres SQL objects" (`README.md:16`)

## [02]-[PROMISES]

Each promise, the standing pgmq alone gives it, and every candidate this reading found to close it. Sections 03 to 11 hold the sources and trials of each row:

| [INDEX] | [PROMISE]                                    | [PGMQ_ALONE]                                            | [CANDIDATES]                                                                                                                                      |
| :-----: | :------------------------------------------- | :------------------------------------------------------ | :------------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `send` with `delay`                          | Held: `send(…, headers, delay timestamptz)`             | None needed                                                                                                                                       |
|  [02]   | `send` with a dedup `key`                    | Not held                                                | Unique expression index on `pgmq.q_<q>`, duplicate raises 23505; `ON CONFLICT … DO SELECT` of 19 on that index; no extension found                |
|  [03]   | One enqueue per slot under replicas          | Not held                                                | pg_cron enqueues each slot from one scheduler; a slot table with a primary key and `ON CONFLICT DO NOTHING`; a queue-table key alone fails        |
|  [04]   | Lease renewed while a handler runs           | Held: `set_vt`                                          | None needed                                                                                                                                       |
|  [05]   | Lapsed holder cannot renew, complete, remove | Not held                                                | `read_ct` as fence in three guarded statements; row security policies that fence pgmq's own `set_vt`, `delete`, and `archive`; no extension found |
|  [06]   | Attempts as read count                       | Held: `read_ct`                                         | None needed                                                                                                                                       |
|  [07]   | A dead place after attempts                  | Held as `archive`, one table for finished and dead work | A second queue through `send` and `delete` in one transaction; issue #427 asks for a move function                                                |
|  [08]   | `retention` of finished and dead work        | Held only beside pg_partman                             | `convert_archive_partitioned` with pg_partman; a `DELETE` by `archived_at` run by pg_cron; pg_ttl_index                                           |
|  [09]   | Sending in an app's own transaction          | Held: `send` is one `INSERT`                            | A dedup index turns a duplicate into an aborted transaction unless the app holds a savepoint                                                      |
|  [10]   | Grants for an app role that is not owner     | Not held: no grant to any role but `pg_monitor`         | `ALTER DEFAULT PRIVILEGES IN SCHEMA pgmq` of PostgreSQL, run by the owner (`research/parts.md` section 05.3)                                      |
|  [11]   | Direct endpoint, no pooling-broken feature   | Held: no pgmq call holds session state                  | `LISTEN` for `enable_notify_insert` needs the direct endpoint                                                                                     |

## [03]-[SEND_WITH_KEY]

pgmq's `send` is `INSERT INTO pgmq.q_<q> (vt, message, headers) VALUES ($2, $1, $3) RETURNING msg_id` with no conflict clause (`pgmq.sql:737`). Facts that bear on a key:

| [INDEX] | [ROUTE]                                                                                                                             | [DUPLICATE_ANSWER]                                                                                                      | [KEY_LIFETIME]                                                     | [SOURCE]                               |
| :-----: | :---------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------- | :------------------------------------- |
|  [01]   | `CREATE UNIQUE INDEX ON pgmq.q_<q> ((headers->>'key'))`, then `pgmq.send(q, msg, headers, delay)`                                   | `23505 duplicate key value violates unique constraint`, raised from inside `pgmq.send`; the caller's transaction aborts | While the row sits in `q_<q>`; `archive` and `delete` free the key | Maintainer's answer in issue #407; run |
|  [02]   | Same index, sent by `INSERT INTO pgmq.q_<q> … ON CONFLICT ((headers->>'key')) DO SELECT RETURNING msg_id, (old.msg_id IS NOT NULL)` | The existing `msg_id` with `true`, and the transaction stays open                                                       | Same                                                               | Run                                    |
|  [03]   | Same index on a partitioned queue                                                                                                   | Refused at `CREATE INDEX`: "UNIQUE constraint on partitioned table must include all partitioning columns"               | None                                                               | Run                                    |
|  [04]   | `UNIQUE (enqueued_at, (headers->>'key'))` on a partitioned queue                                                                    | Accepted, and dedups nothing, since `enqueued_at` differs per send                                                      | None                                                               | Run                                    |

- A key absent from `headers` is `NULL`, and a unique index holds many `NULL`s, so sends without a key pass beside keyed ones (run)
- A refused send still takes a value of the `msg_id` identity sequence (run: ids 1, then 3 after the refused one)
- `pgmq.create` re-run on a queue keeps an index it did not make: it creates its own two indexes only when `to_regclass` finds them missing (`pgmq.sql:1278`, `:1287`)
- `ALTER EXTENSION pgmq UPDATE` from 1.13.1 to 1.13.2 kept such an index and the queue's rows (run)
- `send_topic` writes to every queue bound to a pattern through `send` (`pgmq.sql:2128`), so a duplicate in one bound queue aborts the whole fan-out
- No pgmq issue or pull request, open or closed, matches `dedup`, `deduplication`, or `idempot`; issue #407 was closed after the maintainer named pg_cron and the index of row [01]
- Pigsty's catalog of 627 extensions (`pgsty/pgext` `db/extension.csv`) names no dedup or idempotency extension by name or description

## [04]-[SLOT_ONCE]

A key of section 03 exists only while its message sits in `q_<q>`. Decision [98] of `DESIGN.md` has each replica enqueue the newest slot at or before now, so a replica that enqueues a slot after its message was finished enqueues it again. Routes that hold across completion:

| [INDEX] | [ROUTE]                                                                                                                                            | [WHAT_ENQUEUES]                    | [ONCE_BY]                                 | [SOURCE]                                                        |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------- | :---------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | `cron.schedule('<name>', '<cron>', $$SELECT pgmq.send(…)$$)`                                                                                       | pg_cron's launcher, one per server | One scheduler; no worker replica enqueues | Run: a `2 seconds` job as the app role sent one message per run |
|  [02]   | `CREATE TABLE <schema>.slot (name text PRIMARY KEY)`, then `WITH s AS (INSERT … ON CONFLICT DO NOTHING RETURNING name) SELECT pgmq.send(…) FROM s` | Each replica                       | Primary key of the slot table             | Run: a second replica's statement returned no row               |
|  [03]   | Unique key of section 03 alone                                                                                                                     | Each replica                       | Only until the slot's message is finished | Run: archive freed key `k1`, and a later send of `k1` succeeded |

pg_cron at `v1.6.8`:
- `cron.schedule` with a name upserts on `(jobname, username)` (`src/job_metadata.c:249`), so a worker that registers its schedule at start replaces its own earlier row
- Cron is read in `cron.timezone`, `GMT` by default (`src/pg_cron.c:350`); five fields, or `[1-59] seconds` (`README.md:65`); `cron.dom_dow_and_logic` is new in 1.6.8
- One database per cluster holds jobs (`README.md:340`); `cron.schedule_in_database` is revoked from `public` (`pg_cron--1.3--1.4.sql:44`), and an app role calling it got `permission denied` (run)
- A role runs jobs as itself once a superuser grants it `USAGE ON SCHEMA cron` (`README.md:357`); a job for another role needs a superuser (`src/job_metadata.c:283`)
- Jobs connect to `cron.host` (`localhost`) through libpq unless `cron.use_background_workers = on`, and need `trust` for localhost or a `.pgpass` file (`README.md:363`, `:378`); the official image trusts `127.0.0.1/32`, which is why the trial ran
- No job runs on a standby (`README.md:324`), missed slots are not run after downtime, and `cron.job_run_details` grows until deleted or `cron.log_run = off` (`README.md:454`)
- `CREATE EXTENSION pg_cron` needs a superuser (run), and its library loads through `shared_preload_libraries`
- Its launcher blocks `CREATE DATABASE … TEMPLATE` (`research/parts.md` section 06.2 [03])

## [05]-[LEASE_HOLDER]

`set_vt`, `delete`, and `archive` match `msg_id` alone (`pgmq.sql:1056`, `:690`, `:630`). Each `read` raises `read_ct` by one (`pgmq.sql:404`), so `(msg_id, read_ct)` names one lease: a later reader holds a higher `read_ct`. Routes that use it, each run with a lease of one second, a sleep past it, a second read, and calls by the first holder:

| [INDEX] | [ROUTE]                                                                                                                                                                                                                                                                                 | [STALE_HOLDER]                                                         | [CURRENT_HOLDER]                 | [OWN_SQL]                                                 |
| :-----: | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------- | :------------------------------- | :-------------------------------------------------------- |
|  [01]   | `UPDATE pgmq.q_<q> SET vt = $3 WHERE msg_id = $1 AND read_ct = $2`, a `DELETE` with the same predicate, and archive as `WITH d AS (DELETE … RETURNING …) INSERT INTO pgmq.a_<q> …`                                                                                                      | Renew and archive matched no row                                       | Archive moved the row            | Three statements over pgmq's table and column names       |
|  [02]   | Row security on `pgmq.q_<q>`: `SELECT` and `INSERT` policies of `true`, `UPDATE` and `DELETE` policies of `coalesce(current_setting('<name>', true), '') = '' OR read_ct = current_setting('<name>', true)::int`, and `set_config('<name>', '<read_ct>', true)` before pgmq's own calls | `pgmq.set_vt` returned no row, `delete` and `archive` returned `false` | `set_vt` and `archive` succeeded | Four policies per queue, one `set_config` per transaction |

- Route [02] leaves pgmq's functions untouched: they run as `SECURITY INVOKER` (`research/parts.md` section 05.3 [07]), so policies bind an app role that neither owns the table nor holds `BYPASSRLS`
- Route [02] lets `read` pass while the setting is unset, and `read`'s new `read_ct` passes its own `UPDATE` check
- A first holder whose lease lapsed with no second read still renews under both routes, since `read_ct` is unchanged
- No pgmq issue or pull request matches `lease`, `fence`, or `heartbeat`; issue #354 asks how to avoid two readers on one message and is open with no answer from the project
- pgmq-rs, read in `research/worker-contract.md` section 06, offers no guarded call either

## [06]-[ATTEMPTS_AND_DEAD]

- `read` raises `read_ct` on every read (`pgmq.sql:404`), a read after `set_vt` for a retry among them, which decision [95] of `DESIGN.md` names as an attempt
- pgmq decides nothing from `read_ct`: maintainers answer issues #274 and #447 that a consumer archives once `read_ct` passes its limit
- `archive` moves a row unchanged into `a_<q>` and sets `archived_at` (`pgmq.sql:615`, `:1266`), so finished and dead work share one table when success archives, and `read_ct` and `headers` are what tells them apart
- A dead place apart from the archive is a second queue, reached by `pgmq.send('<q>_dead', …)` and `pgmq.delete('<q>', id)` in one transaction; issue #427, open since 2025-08-28, offers a `pgmq.move` function the project has not merged

## [07]-[RETENTION]

pgmq names two partitioned forms, each handing retention to pg_partman:

| [INDEX] | [FORM]                                                                          | [PARTITIONED]                                       | [RETENTION_DROPS]                                            | [DEDUP_INDEX_FITS]          | [SOURCE]                                         |
| :-----: | :------------------------------------------------------------------------------ | :-------------------------------------------------- | :----------------------------------------------------------- | :-------------------------- | :----------------------------------------------- |
|  [01]   | `create_partitioned(q, '<interval>', '<retention>')`                            | `q_<q>` by `enqueued_at`, `a_<q>` by `archived_at`  | Partitions of both, pending messages included                | No                          | `pgmq.sql:1491`, `:1527`, `:1551`, `:1596`; run  |
|  [02]   | `create(q)`, then `convert_archive_partitioned(q, '<interval>', '<retention>')` | `a_<q>` alone by `archived_at`; `q_<q>` stays plain | Archive partitions alone                                     | Yes                         | `pgmq.sql:1690`, `:1731`, `:1774`; run           |
|  [03]   | Either, with an integer interval                                                | By `msg_id`                                         | Rows below `max(msg_id) - <retention>`, by count and not age | Form [01] no, form [02] yes | `pgmq.sql:1409`, `docs/partitioned-queues.md:20` |

- Form [01] dropped a message sent with a one-hour delay, never read, once its `enqueued_at` partition passed a two-minute retention (run)
- Form [02] dropped an archived row once its `archived_at` partition passed a two-minute retention, and left `q_<q>` and its unique key index untouched (run)
- Form [02] renames the old archive to `a_<q>_old` and leaves it in place with its rows and its primary key, and on a time interval the new archive has no primary key (`pgmq.sql:1736`, `:1742`)
- `docs/partitioned-queues.md:20` says retention "does not apply to messages … archived with `pgmq.archive()`", which moves them "forever"; the code sets `retention` on the archive (`pgmq.sql:1598`), and the trial saw archived rows dropped
- Issue #132, "Add retention period configuration", is open since 2023-10-02; a maintainer comment there and in #229 points to partitioned queues, and #229 shows users deleting by `archived_at` themselves

pg_partman maintenance on 19.0:
- `pg_partman_bgw` from PGDG 5.5.0 failed on every run with `cannot drop portal "<unnamed portal 1>" while it is being set up` (run); upstream issue #891 reports the same on 18.7, and 5.5.1 "Fix portal lifecycle management in background worker" (`CHANGELOG.md:9`)
- `SELECT partman.run_maintenance()` by hand and `CALL partman.run_maintenance_proc()` from a pg_cron job each succeeded on 19.0 with 5.5.0 (run)
- 5.5.0 sets `pg_partman_bgw.role` to `partman_maintainer` by default and advises a role that is no superuser and holds each table owner's role (`README.md:74`, `:77`, `CHANGELOG.md` of 5.5.0)
- `pg_partman.control` states `superuser = false`, and `create_partitioned` by a non-superuser owner worked once granted `partman` schema privileges (run)

Retention without partitions:
- PostgreSQL 19 has no time-based removal (`research/postgres-19.md` section 02 [13]); a `DELETE FROM pgmq.a_<q> WHERE archived_at < now() - '<interval>'` per queue is the statement issue #229 shows, and pg_cron runs such a statement on a schedule
- pg_ttl_index 3.0.0 deletes rows past a stated age on a timestamp column from a preloaded background worker (`ttl_create_index(table, column, seconds, batch)` in its README); Pigsty builds it for 19, PGDG does not, and GitHub reports no license it can match

## [08]-[SEND_IN_A_TRANSACTION]

- `pgmq.send` is one `INSERT … RETURNING msg_id` (`pgmq.sql:725`), so a caller's own `BEGIN … COMMIT` holds the message until commit, through the direct and the pooled endpoint (run)
- With the index of section 03 [01], a duplicate aborts the caller's transaction; a `SAVEPOINT` before the send keeps it, a step the app writes
- An app role sends with `USAGE` on `pgmq` and `INSERT` and `SELECT` on `q_<q>` (`research/parts.md` section 05.3 [09])

## [09]-[GRANTS]

- pgmq's file grants to `pg_monitor` alone: `USAGE` on the schema, `SELECT` on `meta`, and per queue column `SELECT (vt, enqueued_at)` and the `msg_id` sequence (`pgmq.sql:56`, `:57`, `:1313`, `:1316`); #594 removed table-wide `SELECT` for `pg_monitor` in 1.13.1
- Queue tables are owned by the role that calls `create`, and they are no members of the extension (`_belongs_to_pgmq` returned `false` for `q_<q>` and `a_<q>` and `true` for `meta`, run)
- A database owner that is no superuser ran `CREATE EXTENSION pgmq` and `pgmq.create`, and an app role holding table grants sent, read, and archived (run)
- Grants an app role needs per call, and `ALTER DEFAULT PRIVILEGES IN SCHEMA pgmq` covering later queues, are in `research/parts.md` section 05.3 [09] to [15]
- Row security of section 05 [02] applies only to a role that is not the table owner, which is the role `DESIGN.md:375` gives an app at runtime

## [10]-[ENDPOINT_AND_POOLING]

Through PgBouncer 1.26.1 in `pool_mode = transaction` against 19.0, as the app role:
- `send` inside `BEGIN … COMMIT` with a `timestamptz` delay 250 ms ahead, then `read_with_poll(q, 30, 1, 2, 100)`, returned the message (run)
- `LISTEN x` was accepted with no error (run), and a later notification has no session to reach, which is why `enable_notify_insert` needs the direct endpoint `DESIGN.md:408` names
- `read_with_poll` sleeps inside the server between tries (`pgmq.sql:606`), so it holds one server connection for up to `max_poll_seconds` through any pooler
- pgmq functions set `search_path` as a function option, and `acquire_queue_lock` takes a transaction advisory lock (`pgmq.sql:154`), so no pgmq call leaves session state

## [11]-[INSTALL_AND_UPGRADE]

pgmq names three install forms (`INSTALLATION.md:142`):

| [INDEX] | [FORM]                                                                       | [VERSION_TRACKED] | [UPGRADE]                                                          | [NEEDS]                                      |
| :-----: | :--------------------------------------------------------------------------- | :---------------- | :----------------------------------------------------------------- | :------------------------------------------- |
|  [01]   | Extension: `pgmq.control` and `pgmq--*.sql` in the server's extension folder | Yes               | `ALTER EXTENSION pgmq UPDATE` through 76 upgrade scripts           | Files in the image; `CREATE` on the database |
|  [02]   | SQL file run once (`psql -f pgmq.sql`)                                       | No                | None: "only works for a fresh installation" (`INSTALLATION.md:83`) | Nothing on disk                              |
|  [03]   | Versioned SQL by a client, the Rust CLI among them                           | By the client     | By the client                                                      | The client                                   |

- Form [01] needs no compiler: the extension is SQL files the image copies, and a non-superuser database owner created it at 1.13.1 and updated it to 1.13.2 on 19.0 (run)
- No PGDG apt package exists for pgmq (`research/postgres-19.md` section 06), so form [01] in this repository's image is a copy of two files from the tag
- pgmq recommends form [01] "when your environment allows it" (`INSTALLATION.md:151`)

## [12]-[COMPANIONS]

What each candidate beside pgmq costs. Install levels are image (a package or files in the image), preload (`shared_preload_libraries`, a restart), and create (`CREATE EXTENSION` per database):

| [INDEX] | [COMPANION]                        | [CLOSES]                  | [LEVELS]                              | [CREATE_BY]            | [UPGRADE_ADDS]                                                          |
| :-----: | :--------------------------------- | :------------------------ | :------------------------------------ | :--------------------- | :---------------------------------------------------------------------- |
|  [01]   | Unique expression index            | Key, while queued         | None: PostgreSQL                      | Table owner            | None; survives `ALTER EXTENSION pgmq UPDATE`                            |
|  [02]   | `INSERT … ON CONFLICT … DO SELECT` | Key answer without error  | None: PostgreSQL 19                   | Any role with `INSERT` | None                                                                    |
|  [03]   | Row security policies              | Lease fence on pgmq calls | None: PostgreSQL                      | Table owner            | None                                                                    |
|  [04]   | `ALTER DEFAULT PRIVILEGES`         | Grants for later queues   | None: PostgreSQL                      | Schema owner           | None                                                                    |
|  [05]   | pg_cron 1.6.8                      | Slot once, maintenance    | Image, preload, create                | Superuser              | `ALTER EXTENSION pg_cron UPDATE`; a restart for its library             |
|  [06]   | pg_partman 5.5.1 from PGDG         | Retention by age          | Image, create; preload for its worker | Non-superuser          | `ALTER EXTENSION pg_partman UPDATE`; worker role grants per table owner |
|  [07]   | pg_ttl_index 3.0.0                 | Retention by age          | Image, preload, create                | Not read               | Not read; one maintainer, no PGDG package                               |

- pg_cron and pg_partman each have a PGDG package built for 19 (`research/postgres-19.md` section 06), and PGDG's `postgresql-19-partman` 5.5.1-1.pgdg13+1 of 2026-11-24 is among them
- Extensions found and not fitting a promise: pg_later 0.4.0 runs queries later on top of pgmq, pgmb 1.0.0 and ulak 0.3.0 are brokers or outboxes of their own, pg_task 3.0.0 and pg_background 2.0.5 run SQL in the background with no dedup, and pg_durable 0.2.9 has no PGDG or Pigsty build for 19 (Pigsty `db/extension.csv`)

## [13]-[OWN_SQL]

What stays as SQL of this product's own for each promise pgmq does not hold, in its smallest form found before decision [560] wrote the work schema in its place:

| [INDEX] | [PROMISE]        | [SMALLEST_FORM]                                                                                  | [SIZE]                                               | [WHAT_WOULD_RETIRE_IT]                                         |
| :-----: | :--------------- | :----------------------------------------------------------------------------------------------- | :--------------------------------------------------- | :------------------------------------------------------------- |
|  [01]   | Key              | Unique expression index on `headers->>'key'`; a sender wanting the found id uses section 03 [02] | One DDL per queue; one statement                     | Nothing open in pgmq; no issue or pull request asks for a key  |
|  [02]   | Slot once        | A slot table and one `INSERT … ON CONFLICT DO NOTHING` joined to `pgmq.send`, or a pg_cron job   | One table and one statement, or one job per schedule | Nothing in pgmq: #407 closed pointing to pg_cron and the index |
|  [03]   | Lease fence      | Three statements guarded by `read_ct`, or four policies per queue                                | Three statements, or four DDL per queue              | Nothing open in pgmq                                           |
|  [04]   | Retention        | `convert_archive_partitioned` with pg_partman, or one `DELETE` by `archived_at` per queue        | One pgmq call per queue, or one statement            | Issue #132, open since 2023                                    |
|  [05]   | Dead place apart | `pgmq.send` to a second queue and `pgmq.delete` in one transaction                               | Two pgmq calls                                       | Issue #427, open                                               |
|  [06]   | Grants           | `GRANT` and `ALTER DEFAULT PRIVILEGES` on schema `pgmq`                                          | Four statements per runtime role                     | Nothing in pgmq; no issue asks for role guidance               |

- Rows [01] and [03] route [01] name pgmq's tables `q_<q>` and `a_<q>` and their columns, which pgmq created through `format_table_name` (`pgmq.sql:362`) and changed across releases: `headers` arrived in 1.5.0 and `last_read_at` in 1.10.0, each added by `ALTER TABLE` in an upgrade script (`pgmq--1.4.5--1.5.0.sql:773`, `pgmq--1.9.0--1.10.0.sql:19`)
- Section 03 [02] and section 05 [01] write pgmq's tables without its functions, so `enable_notify_insert`'s trigger still fires on an `INSERT` (`pgmq.sql:1865`) and on nothing else

## [14]-[CONTRADICTIONS]

| [INDEX] | [LINE]                                            | [SAYS]                                                                                         | [FACT]                                                                                                                                                  |
| :-----: | :------------------------------------------------ | :--------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `SHAPE.md:487`, `DESIGN.md:923`, `DESIGN.md:1228` | A slot is deduplicated per time slot by the store                                              | A key on `q_<q>` frees once the slot's message is finished, so a replica that enqueues the newest slot after that enqueues it again (section 04 [03])   |
|  [02]   | `SHAPE.md:469`, `SHAPE.md:470`                    | `send` takes a key, and sending is one SQL function `pgmq.send` in a process's own transaction | With a key index, a duplicate `pgmq.send` aborts that transaction; the found row comes back only from an `INSERT … ON CONFLICT` that is not `pgmq.send` |
|  [03]   | `STANDARD.md:186`                                 | pgmq keeps work by age only for a partitioned queue, which needs pg_partman                    | `convert_archive_partitioned` partitions the archive alone; a partitioned queue's retention drops pending work and refuses a key index (section 07)     |
|  [04]   | `DESIGN.md:395`                                   | pg_partman 5.5.0 confirmed for 19 in PGDG                                                      | Its background worker fails on every run on 19.0; 5.5.1 fixes it and is not in PGDG; maintenance called by hand or by pg_cron runs                      |
|  [05]   | `DESIGN.md:378`, `DESIGN.md:389`                  | A SQL-only install, and pgmq is SQL                                                            | pgmq's SQL-file form has no upgrade path, and its extension form is the same SQL as files in the image with `ALTER EXTENSION pgmq UPDATE` (section 11)  |
|  [06]   | `BRIEF.md:261`, `DESIGN.md:384`                   | One tool each for queue, structure, backup, and pooling, and those four tools alone            | pg_cron and pg_partman are a second and third tool for the queue concern wherever a schedule or retention takes them                                    |
|  [07]   | `SHAPE.md:516`, `DESIGN.md:939`                   | Nothing of a worker's schedule reaches a deploy                                                | A pg_cron schedule is a row of `cron.job` in the database, written by whoever calls `cron.schedule`                                                     |
|  [08]   | `pgmq/docs/partitioned-queues.md:20`              | Retention does not apply to archived messages                                                  | `pgmq.sql:1598` sets retention on the archive, and the trial saw archived rows dropped                                                                  |

## [15]-[RUN_ON_19]

What this reading ran on 2026-11-24, each as SQL through `psql` inside the trial container:
- `CREATE EXTENSION pgmq` by a database owner that is no superuser, `pgmq.create`, a unique index on `headers->>'key'`, and an app role sending a duplicate inside `BEGIN`: 23505, then "current transaction is aborted"
- `ON CONFLICT ((headers->>'key')) DO SELECT RETURNING msg_id, (old.msg_id IS NOT NULL)` on `pgmq.q_jobs`: the existing id with `true`, the transaction still open
- `pgmq.archive` of a keyed message, then a send with the same key: accepted
- `create_partitioned` with a unique key index: refused; `(enqueued_at, key)`: accepted
- `convert_archive_partitioned(q, '1 minute', '2 minutes')`, archive of a message, and `partman.run_maintenance()` after the window: the archived row's partition dropped, `q_<q>` kept
- `create_partitioned(q, '1 minute', '2 minutes')`, a send delayed one hour, and `CALL partman.run_maintenance_proc()` from a 20-second pg_cron job: the pending message's partition dropped
- `pg_partman_bgw` 5.5.0 with `pg_partman_bgw.role = postgres`: `cannot drop portal` on every run
- Row security fence of section 05 [02] and guarded statements of section 05 [01], each with a stale and a current holder
- `cron.schedule` by the app role with `USAGE ON SCHEMA cron`, a `2 seconds` job calling `pgmq.send`: one message per run, four runs in nine seconds; `cron.schedule_in_database` by that role: `permission denied`
- Slot table insert with `ON CONFLICT DO NOTHING` joined to `pgmq.send`, run twice: one message
- `CREATE EXTENSION pgmq VERSION '1.13.1'`, a queue with a key index, `ALTER EXTENSION pgmq UPDATE`: 1.13.2 with rows and index kept
- PgBouncer 1.26.1 in transaction mode: `send` in a transaction, `read_with_poll`, and `LISTEN` as section 10 states

## [16]-[UNVERIFIED]

- Unverified: two replicas inserting one slot or one key at the same instant, which a run with two sessions and `pg_sleep` inside an open transaction settles; `research/postgres-19.md` section 10 ran the arbiter sequentially as well
- Unverified: pg_partman 5.5.1's background worker on 19.0, which a build of its tag into the trial image settles
- Unverified: pg_cron with `cron.use_background_workers = on` under a `pg_hba.conf` that trusts no localhost connection, which a run with that file settles
- Unverified: row security policies' cost on `read` under load, since the trial read one message; `EXPLAIN (ANALYZE)` of `pgmq.read` with and without policies over many rows settles it
- Unverified: pg_ttl_index's license and its behavior on 19.0; its `LICENSE` file at `v3.0.0` and a run settle both
- Unverified: whether Supabase's `pgmq_public` schema, which its linter tests name (`supabase/splinter` `test/sql/0019_insecure_queue_exposed_in_api.sql`), publishes a grant set for app roles; its source was not found in a public repository
