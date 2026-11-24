# [QUEUE_ALTERNATIVES]

Facts behind a choice of the queue store on PostgreSQL 19 other than pgmq as it stands: every maintained queue whose schema and functions are its interface, every queue or job extension built for 19, what 19.0 and the development branch of 20 hold natively, how the peers the specs cite meet each promise of `research/worker-contract.md` section 01, and what each arrangement means for a consumer and for this repository. Each project was read on 2026-11-24 at its newest tag, a prerelease included, from its source; crates were read from their published `.crate` archives; `postgres/postgres` was read from `master` at `5fbff0e0` (2026-11-24) back to its branch point from `REL_19_STABLE`; and Absurd 0.5.1, PgQue 0.2.2 and 0.3.0-rc.2, Workhorse 0.17.0, stampeded 0.13.0, postgremq 0.6.0, Graphile Worker v0.18.0, and apalis-postgres v1.2.0 were installed in `postgres:19-trixie` (19.0-2.pgdg13+1, arm64, Colima), with Absurd, PgQue, and Workhorse run through their promises. A row cites `project@tag:path:line` or a command. pgmq itself and what sits beside it are read in `research/queue-store.md`, and the facts of `research/worker-contract.md` and `research/postgres-19.md` section 08 are not repeated: this file extends them. It decides nothing: no row picks a store, closes a gap, or proposes a type.

## [01]-[CANDIDATES]

Each store read, with its newest release and its standing on 19. Interface is `Public SQL` where the project documents its SQL functions as the API for any language, `Enqueue only` where only sending is public SQL, and `Private` where the SQL is strings or migrations inside one language's library:

| [INDEX] | [STORE]                   | [NEWEST]                                           | [LICENSE]  | [ON_19]                                                                                                   | [INTERFACE]  | [KIND]                                                                |
| :-----: | :------------------------ | :------------------------------------------------- | :--------- | :-------------------------------------------------------------------------------------------------------- | :----------- | :-------------------------------------------------------------------- |
|  [01]   | Absurd                    | `0.5.1`, 2026-10-20; `main` 7 commits ahead        | Apache-2.0 | CI on 16 alone (`absurd@0.5.1:.github/workflows/test.yml:49`); installs and runs on 19.0 (section 11)     | Public SQL   | Task queue with attempts as rows, one SQL file                        |
|  [02]   | PgQue                     | `v0.3.0-rc.2`, 2026-11-21; `v0.2.2`, 2026-10-04    | Apache-2.0 | CI 14 to 19 (`PgQue@v0.3.0-rc.2:.github/workflows/ci.yml:15`); runs on 19.0 (section 11)                  | Public SQL   | Event log with consumer cursors, PL/pgSQL                             |
|  [03]   | PgQ                       | `v3.5.2`, 2026-07-09                               | ISC        | CI 9.4 to 19 (`pgq@v3.5.2:.github/workflows/ci.yml:38`); no `postgresql-19-pgq*` in PGDG trixie           | Public SQL   | Event log, C extension and the `pgqd` daemon                          |
|  [04]   | Workhorse                 | `v0.17.0`, 2026-11-24; repository since 2026-07-22 | Apache-2.0 | States 15 to 18 (`stablemates/workhorse@v0.17.0:support.json:76`); installs and runs on 19.0 (section 11) | Public SQL   | Task queue of versioned SQL functions with workers in eight languages |
|  [05]   | pgmq                      | `v1.13.2`, 2026-11-18                              | PostgreSQL | `research/postgres-19.md` section 07 [01]                                                                 | Public SQL   | Baseline, read in `research/queue-store.md`                           |
|  [06]   | Graphile Worker           | Section 07                                         | MIT        | Section 07                                                                                                | Enqueue only | Job queue, Node                                                       |
|  [07]   | pg-boss, River, Oban      | Section 07                                         | Section 07 | Section 07                                                                                                | Section 07   | Job queues, one language each                                         |
|  [08]   | Rust crates on PostgreSQL | Section 08                                         | Section 08 | Section 08                                                                                                | Section 08   | Libraries in the language of the core                                 |

- PgQue's frozen installer `sql/pgque.sql` at `v0.3.0-rc.2` is version 0.2.2 (`sql/release-manifest.txt:2`, `sql/pgque.sql:4573`), and the candidate 0.3.0-rc.2 sits in `devel/sql/pgque.sql` (`docs/release-candidate-0.3.md:30`)
- PgQue's README badge reads "PostgreSQL 14-18" (`README.md:7`) while its requirements read "Supported Postgres 14–19" (`README.md:131`)
- Absurd's `main` adds SDK fixes and transactional spawning in Go after 0.5.1 and no change to `sql/absurd.sql` (`gh api repos/earendil-works/absurd/compare/0.5.1...main`)
- Searched and not a store for an app's handler: pg_task 1.0.0 (2026-11-21), pg_background 2.0.5, pg_dispatch 0.1.5, and pg_durable 0.2.9 (2026-10-07) each run SQL inside the server, and pg_durable states PostgreSQL 17 and 18 (`microsoft/pg_durable` `README.md:8`); ulak 0.3.0 (2026-11-12) is an outbox that delivers to HTTP, Kafka, MQTT, Redis, AMQP, and NATS; pgmb 1.0.0 had its last push on 2026-03-10 with no license
- Section 09 lists the extensions built for 19

## [02]-[PROMISES_BY_STORE]

Which promise of `research/worker-contract.md` section 01 each store carries by itself, read from the sections that follow. `Yes` is carried by the store's own SQL, `No` is absent, and a note names what is partial:

| [INDEX] | [PROMISE]                                              | [ABSURD_0_5_1]                                                             | [WORKHORSE_0_17_0]                                                                                                           | [PGQUE_0_3_0_RC_2]                                                       | [PGQ_3_5_2]             | [PGMQ_1_13_2]            |
| :-----: | :----------------------------------------------------- | :------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------- | :---------------------- | :----------------------- |
|  [01]   | Send with a dedup key                                  | Yes: `idempotency_key`, held until the task is cleaned up                  | Yes: `idempotency` scope, key, and TTL; an identical request replays, and one that differs in a field such as `runAt` raises | Yes in the candidate alone: `send_idem` with a TTL, 1 hour by default    | No                      | No                       |
|  [02]   | Send with a delay                                      | No: a spawned run is available at once                                     | Yes: `runAt` to the millisecond, claimable once `promote_v1` or `tick_v1` runs                                               | No in the default install; `send_at` is experimental                     | No                      | Yes, any `timestamptz`   |
|  [03]   | One enqueue per schedule slot                          | Yes, with the slot's name as `idempotency_key`; no scheduler               | Yes: `schedule_occurrence` inserted `on conflict do nothing`, slots to the second                                            | Yes within the TTL, with the slot's name as `idem_key`; no scheduler     | No                      | No                       |
|  [04]   | Lease per message, renewed while a handler runs        | Yes: `claim_timeout` and `extend_claim`, whole seconds                     | Yes: `heartbeat_v2(task, worker, fence, lease_ms)`, milliseconds                                                             | No: a lease per page of one consumer, renewed by `renew_page`            | No lease                | Yes: `set_vt`            |
|  [05]   | A lapsed holder cannot renew, complete, or remove work | Yes: each attempt is a run with its own id, and a lapsed run is failed     | Yes: `heartbeat_v2` answers `stale` and `complete_v1` refuses once the lease passed, by fence token                          | Yes for pages: a replaced token raises `PQP01`                           | No                      | No                       |
|  [06]   | Attempts as a read count                               | Yes: `attempt` of the run, one per claim that ended                        | Yes: `attempt`, raised when `tick_v1` recovers a lapsed lease                                                                | Partial: `retry_count`, null on first delivery                           | Partial: `ev_retry`     | Yes: `read_ct`           |
|  [07]   | Dead place after attempts                              | Yes: task state `failed`, in the same table                                | Yes: terminal tasks past `maxAttempts` (25 by default), read by `list_dead_letters_v1`                                       | Yes: `pgque.dead_letter`                                                 | No                      | No                       |
|  [08]   | Retention of finished and dead work by age             | Yes: `cleanup_tasks` by `cleanup_ttl`, 30 days, run by a caller or pg_cron | Yes: `retention_policy` in days, applied by `run_maintenance_v1`                                                             | No for finished work, which rotation truncates; dead rows by `dlq_purge` | No                      | Partitioned queues alone |
|  [09]   | Send as one SQL function in the caller's transaction   | Yes: `absurd.spawn_task`                                                   | Yes: `workhorse.enqueue_many_v1(jsonb)`, `workhorse.enqueue_v1`                                                              | Yes: `pgque.send`, `pgque.send_idem`                                     | Yes: `pgq.insert_event` | Yes: `pgmq.send`         |
|  [10]   | No server-side runner needed                           | Yes; cleanup needs a caller                                                | No: a caller of `tick_v1` promotes delayed work and recovers lapsed leases                                                   | No: a ticker must run, by pg_cron, pg_timetable, or an outside caller    | No: `pgqd` or a ticker  | Yes                      |
|  [11]   | No session feature that transaction pooling breaks     | Yes                                                                        | Yes; no session advisory lock, and `LISTEN` only to wake                                                                     | Yes for calls; the ticker is a procedure that commits between ticks      | Yes                     | Yes                      |
|  [12]   | Payload bytes kept as sent                             | No: `params jsonb`                                                         | No: `payload jsonb`                                                                                                          | Yes through the `text` overloads: `ev_data text`                         | Yes: `ev_data text`     | No: `jsonb`              |

## [03]-[ABSURD]

`earendil-works/absurd` at tag `0.5.1`, one file `sql/absurd.sql` of 3158 lines whose functions are the interface its TypeScript, Python, and Go SDKs call:

| [INDEX] | [FUNCTION]                                                              | [DOES]                                                                                                                                                                                       | [SOURCE]                                      |
| :-----: | :---------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------- |
|  [01]   | `create_queue(queue_name)`                                              | Creates per-queue tables `t_` (tasks), `r_` (runs), `c_` (checkpoints), `w_` (waits), and a `queues` row                                                                                     | `sql/absurd.sql:374`, `:413`, `:184`          |
|  [02]   | `spawn_task(queue, task_name, params jsonb, options jsonb)`             | Options `headers`, `retry_strategy`, `max_attempts`, `cancellation`, `idempotency_key`; returns `task_id`, `run_id`, `attempt`, `created`                                                    | `sql/absurd.sql:764`, `:803` to `:811`        |
|  [03]   | Duplicate spawn                                                         | `insert … on conflict (idempotency_key) do nothing`, then returns the existing task with `created = false`; the key is `unique` on `t_<queue>`, or a side table `i_<queue>` when partitioned | `sql/absurd.sql:866`, `:219`, `:826`          |
|  [04]   | `claim_task(queue, worker_id, claim_timeout integer = 30, qty = 1)`     | Fails each lapsed run it finds (`$ClaimTimeout`), then claims pending runs `for update skip locked`, setting `claimed_by` and `claim_expires_at`                                             | `sql/absurd.sql:915`, `:918`, `:994`, `:1006` |
|  [05]   | `extend_claim(queue, run_id, extend_by integer)`                        | Moves `claim_expires_at` to now plus whole seconds; raises unless the run is `running`                                                                                                       | `sql/absurd.sql:1555`                         |
|  [06]   | `complete_run(queue, run_id, state jsonb)`                              | Locks the run and raises `AB002` when it is `failed`, or another error when not `running`                                                                                                    | `sql/absurd.sql:1081`, `:1108`                |
|  [07]   | `fail_run(queue, run_id, reason jsonb, retry_at timestamptz)`           | Fails the run; below `max_attempts` inserts a new run with a new id at `retry_at`, or after `retry_delay_seconds`, else marks the task `failed`                                              | `sql/absurd.sql:1189`, `:1268` to `:1284`     |
|  [08]   | `retry_delay_seconds(strategy, attempt)`                                | `none`, `fixed`, or `exponential` with `base_seconds`, `factor`, `max_seconds`, capped at one day, as `double precision`                                                                     | `sql/absurd.sql:56`                           |
|  [09]   | `schedule_run(queue, run_id, wake_at)`                                  | Puts a running run to sleep until a time; no function delays a run at spawn                                                                                                                  | `sql/absurd.sql:1143`                         |
|  [10]   | `cancel_task(queue, task_id)`                                           | Ends a task as `cancelled`                                                                                                                                                                   | `sql/absurd.sql:1984`                         |
|  [11]   | `cleanup_tasks(queue, ttl_seconds, limit = 1000)`, `cleanup_all_queues` | Deletes terminal tasks, runs, checkpoints, and idempotency rows older than the TTL                                                                                                           | `sql/absurd.sql:2113`, `:2052`                |
|  [12]   | `set_queue_policy`, `get_queue_policy`                                  | `cleanup_ttl` (30 days), `cleanup_limit`, partition lookahead and lookback, detach mode                                                                                                      | `sql/absurd.sql:511`, `:471`, `:142`          |
|  [13]   | `enable_cron(queue, partition, cleanup, detach schedules)`              | Schedules partition, cleanup, and detach jobs through `cron.schedule`, and raises without pg_cron                                                                                            | `sql/absurd.sql:2929`, `:2994`, `:3057`       |
|  [14]   | `set_task_checkpoint_state`, `await_event`, `emit_event`                | Durable steps and events of a multi-step task                                                                                                                                                | `sql/absurd.sql:1468`, `:1700`, `:1887`       |
|  [15]   | `get_schema_version()`                                                  | Returns `'0.5.1'`                                                                                                                                                                            | `sql/absurd.sql:156`                          |

- `max_attempts` and `retry_strategy` are written by the sender into the task at spawn, and `fail_run` reads them from the task; a null `max_attempts` retries without end (`sql/absurd.sql:803`, `:1268`)
- Time comes from `absurd.current_time()`, which reads `clock_timestamp()` unless the setting `absurd.fake_now` is set (`sql/absurd.sql:37`)
- Identifiers come from `absurd.portable_uuidv7()`, its own function (`sql/absurd.sql:2296`)
- Install is the one file or `absurdctl init`; upgrade is a file per step under `sql/migrations` (eleven, `0.0.3-0.0.4.sql` to `0.5.0-0.5.1.sql`) applied by `absurdctl migrate` or by a project's own migration tool (`docs/database.md:1`, `:56`, `:82`)
- Each queue may be `partitioned`, with weekly partitions that `ensure_partitions` creates and `drop_detached_partition` drops (`sql/absurd.sql:2424`, `:2655`)

## [04]-[WORKHORSE]

`stablemates/workhorse` at tag `v0.17.0`, read from its repository and its crate `workhorse` 0.17.0. It states itself "versioned SQL functions inside the database you already run", with TypeScript, Python, Go, Rust, Ruby, Java, Kotlin, and C# workers on one SQL protocol, and a "Public beta" whose 0.x minors can change behavior (`README.md:1`, `:6`, `:10`). Its schema is one file, `sql/releases/0106.sql` (26515 lines, schema version 106, identical to `sql/schema/current.sql`):

| [INDEX] | [FUNCTION]                                                                                 | [DOES]                                                                                                                                                                                              | [SOURCE]                                                  |
| :-----: | :----------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------- |
|  [01]   | `enqueue_v1(queue, type, payload jsonb, run_at = clock_timestamp(), max_attempts = 25, …)` | One task; returns its id                                                                                                                                                                            | `sql/releases/0106.sql:9045`                              |
|  [02]   | `enqueue_many_v1(requests jsonb)`                                                          | A batch of requests with `runAt`, `maxAttempts`, `retryPolicy`, `idempotency {scope, key, ttlMs}`, `concurrencyKey`, `priority`; returns `ordinal`, `task_id`, `outcome` (`accepted` or `replayed`) | `sql/releases/0106.sql:9511`; `protocol/v1/requests.json` |
|  [03]   | Idempotency                                                                                | Keys with scope under transaction advisory locks, beside `debounce` and `throttle` keys; a retained key with a differing request raises with `conflictingFields`                                    | `sql/releases/0106.sql:9557` to `:9607`                   |
|  [04]   | `promote_v1(limit)`                                                                        | Moves due `scheduled` tasks to ready; a delayed task is not claimable before it runs                                                                                                                | `sql/releases/0106.sql:11181`                             |
|  [05]   | `claim_v1(queue, worker, lease_ms = 30000)`, `claim_many_v1`                               | Returns the task with `attempt`, `max_attempts`, `retry_policy`, `trace_context`, `fence_token`, `lease_expires_at`                                                                                 | `sql/releases/0106.sql:13173`                             |
|  [06]   | `heartbeat_v2(task, worker, fence_token, lease_ms)`, `heartbeat_many_v2`                   | Renews the lease, and answers `stale` once it passed                                                                                                                                                | `sql/releases/0106.sql:13859`, `:13775`                   |
|  [07]   | `complete_v1(task, worker, fence_token, result jsonb)`                                     | Accepts only an `active` task of that worker and fence token whose `expires_at`, deadline, and attempt timeout are still ahead                                                                      | `sql/releases/0106.sql:16931`, `:16944` to `:16950`       |
|  [08]   | `fail_v2(task, worker, fence_token, error jsonb, delay)`                                   | Retries by the task's policy while `attempt < max_attempts`, else ends it                                                                                                                           | `sql/releases/0106.sql:17089`                             |
|  [09]   | `tick_v1(promote_limit, recover_limit)`                                                    | Runs the promote and recover phases; recover returns lapsed leases to ready with the attempt raised                                                                                                 | `sql/releases/0106.sql:17441`                             |
|  [10]   | `fire_schedule_v1`, `fire_due_schedules_v2`                                                | Enqueues each cron occurrence once, by `schedule_occurrence` `on conflict do nothing` under `pg_try_advisory_xact_lock`                                                                             | `sql/releases/0106.sql:6755`, `:6839`                     |
|  [11]   | `list_dead_letters_v1`                                                                     | Terminal tasks that used their attempts                                                                                                                                                             | `sql/releases/0106.sql:9761`                              |
|  [12]   | `prune_terminal_storage_v1`, `run_maintenance_v1`                                          | Removes terminal tasks and history past `retention_policy`, whose periods are days                                                                                                                  | `sql/releases/0106.sql:19768`, `:20002`, `:2778`          |

- Inside a major line a migration only adds, a superseded function gets the next `_vN` beside it, and the old one leaves at the next major, so a deployment migrates before new processes start while old ones keep running (`docs/schema-lifecycle.md:20` to `:30`)
- The governed SQL surface is recorded in `protocol/v1/governed-surface.json`, and a check fails a removed or retyped entry (`protocol/README.md:8`, `docs/versioning.md:112`)
- Every SDK runs the same SQL scenarios and refusal table, `retention-maintenance` among them (`protocol/README.md:20`, `:27`)
- Install is `psql -f` of the release file, or `npx @stablemates/workhorse workhorse schema install` with Node 22; upgrade is 100 ordered files under `sql/migrations`, recorded in `workhorse.schema_version` (`docs/schema-lifecycle.md:5`)
- The crate `workhorse` 0.17.0 reads it through `tokio-postgres` with `chrono` and `deadpool-postgres`, non-optional, with `sqlx = "=0.8.6"` behind a feature (`workhorse-0.17.0/Cargo.toml:71`, `:75`, `:130`)
- Contributions are under a contributor license agreement with Stablemates (`CLA.md:1`)
- Releases came daily in the week read: `v0.15.0` on 2026-11-21, `v0.16.0` on 2026-11-22, `v0.17.0` on 2026-11-24

## [05]-[PGQUE]

`NikolayS/PgQue` at tag `v0.3.0-rc.2`. It rebuilds PgQ in PL/pgSQL, states itself an event queue closer to Kafka than to a job queue, and names unique jobs and cron as outside it (`README.md:24`, `README.md:118`). Functions of the candidate installer `devel/sql/pgque.sql` (9828 lines), with their documentation in `docs/reference.md`:

| [INDEX] | [FUNCTION]                                                                                | [DOES]                                                                                                                                             | [SOURCE]                                                                           |
| :-----: | :---------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | `create_queue(queue)`, `subscribe(queue, consumer)`                                       | A queue of three rotating event tables, and a consumer cursor                                                                                      | `devel/sql/pgque.sql:1422`; `docs/reference.md:408`, `:420`                        |
|  [02]   | `send(queue, [type,] payload jsonb or text [, partition_key])`, `send_batch`              | Appends an event; the `jsonb` overload canonicalizes, and storage is `ev_data text`                                                                | `devel/sql/pgque.sql:7240`, `:7165`, `:213`                                        |
|  [03]   | `send_idem(queue, type, payload, idem_key, ttl = '1 hour', partition_key)`                | Returns `(event_id, deduped)`; a live key returns the first id and does not extend its window                                                      | `devel/sql/pgque.sql:8779`; `docs/reference.md:147`                                |
|  [04]   | `maint_idem(queue)`                                                                       | Deletes up to 10,000 expired keys, registered as a maintenance hook                                                                                | `devel/sql/pgque.sql:8911`                                                         |
|  [05]   | `ticker()`, `ticker_loop()`, `start()`                                                    | A tick closes a batch; `start()` schedules a one-second pg_cron job whose procedure ticks every 100 ms, plus retry, maintenance, and rotation jobs | `devel/sql/pgque.sql:798`; `devel/sql/pgque-additions/lifecycle.sql:136` to `:170` |
|  [06]   | `receive(queue, consumer, max_return = 100)`, `ack(batch_id)`                             | Whole next batch for a consumer, or an error past `max_return`; `ack` finishes the batch                                                           | `devel/sql/pgque.sql:5578`; `docs/reference.md:192`, `:224`                        |
|  [07]   | `nack(batch_id, msg, retry_after interval = '60 seconds', reason)`                        | Below `coalesce(queue_max_retries, 5)` re-queues after the delay, else writes `pgque.dead_letter`                                                  | `devel/sql/pgque.sql:5742`, `:5701`                                                |
|  [08]   | `receive_page(queue, consumer, worker, page_size = 100, lease = '60 seconds')`            | A page of at most `page_size` events under a lease for one worker; another worker gets `busy`                                                      | `devel/sql/pgque.sql:9556`; `docs/paged-batches.md:85`                             |
|  [09]   | `renew_page(token, worker)`, `ack_page(token, worker, failures jsonb)`                    | Renews, or acknowledges with per-event retry delay in whole seconds; a token a successor replaced raises `PQP01`                                   | `devel/sql/pgque.sql:9622`, `:9637`; `docs/paged-batches.md:115`                   |
|  [10]   | `receive_coop(queue, consumer, subconsumer, max_return, dead_interval)`                   | Several workers share one cursor, each holding its own batches; marked experimental                                                                | `devel/sql/pgque.sql:7039`; `docs/reference.md:354`                                |
|  [11]   | `claim_slot`, `receive_partitioned`                                                       | Workers own hash slots of a partition key under a lease                                                                                            | `docs/reference.md:284`, `:300`                                                    |
|  [12]   | `dlq_inspect`, `dlq_replay`, `dlq_replay_all`, `dlq_purge(queue, older_than = '30 days')` | Reads, replays, and deletes dead events by age                                                                                                     | `devel/sql/pgque.sql:5079`; `docs/reference.md:670` to `:692`                      |
|  [13]   | `register_consumer_at(queue, consumer, tick_pos)`                                         | Starts a cursor at a tick, so a consumer replays from a position                                                                                   | `docs/reference.md:716`                                                            |

- `send` → `ticker` → `receive` must each commit in its own transaction, and an event is visible after the next tick: median 52 ms at the default 100 ms tick (`docs/reference.md:190`, `README.md:96`)
- Finished events are not kept by age: rotation every `queue_rotation_period` (2 hours by default) truncates a table every consumer has passed (`devel/sql/pgque.sql:101`)
- Roles `pgque_reader` and `pgque_writer` are siblings, and a batch id is a bearer token across every queue (`docs/reference.md:813` onward)
- Upgrade of the plain SQL install is a re-run of the newer `pgque.sql` in one transaction, which keeps queues, consumers, retry, and dead rows (`docs/installation.md:380`); a pg_tle install takes `alter extension pgque update` (`docs/release-candidate-0.3.md:42`)
- Clients: `pgque` on npm, `pgque-py` 0.3.0rc2 on PyPI, a Ruby gem, and a Go module, each over the same SQL (`clients/typescript/package.json:2`, `clients/python/pyproject.toml:2`)
- A consumer cursor kept in the store, batches in order for one reader, replay from a tick, and a lease on a page are the promises of a `stream` source of `SHAPE.md` section 05.3 [02]

## [06]-[PGQ]

`pgq/pgq` at tag `v3.5.2`, the C extension PgQue is derived from:
- Its functions `pgq.insert_event`, `pgq.next_batch`, `pgq.get_batch_events`, `pgq.event_retry`, and `pgq.finish_batch` are the interface (`functions/`, `lowlevel/` at the tag)
- Ticks come from the `pgqd` daemon of Skytools or a caller of `pgq.ticker()`, and no dead-letter table exists, which PgQue adds (`PgQue@v0.3.0-rc.2:docs/reference.md:644`)
- PGDG trixie `main` of 2026-11-23 holds no `postgresql-19-pgq*`, while Pigsty's catalog lists pgq 3.5.2 for 15 to 19 with repository `PGDG` (`pgsty/pgext@9f5f0e23cb:db/extension.csv`, row `pgq`)

## [07]-[LANGUAGE_BOUND_PEERS]

What `research/postgres-19.md` section 08 does not record for the peers the specs cite: whether a process of another language enqueues by SQL with no library, whether that SQL is a stated public interface, and how the schema moves. Each was read at its newest tag, and Graphile Worker's and Apalis's migrations were run on 19.0:

| [INDEX] | [PEER]          | [NEWEST]                                                                                        | [CI_ON_19]                                    | [ENQUEUE_BY_SQL]                                                                                                                                                                                                                                                                          | [CLAIM_AND_COMPLETE]                                                                                                                       | [SCHEMA_MOVES_BY]                                                                                                                                                                                        |
| :-----: | :-------------- | :---------------------------------------------------------------------------------------------- | :-------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | pg-boss         | `12.39.0`, 2026-11-21, MIT                                                                      | Untagged `postgres`, 19.0 today (`ci.yml:39`) | No send function; "Job table" allows a direct `INSERT` or `COPY` with `name` alone (`docs/sql/job-table.md:3`); `pgboss.create_queue(name, options)` is documented SQL (`docs/sql/queue-functions.md:3`); `@pg-boss/proxy` serves send, fetch, and complete over HTTP (`docs/proxy.md:3`) | Private strings (`src/plans.ts`)                                                                                                           | Schema version 47 (`src/schema.json:3`), `pg-boss migrate`, `rollback`, `plans` (`docs/cli.md:24`); an older instance keeps running against a newer schema (`src/contractor.ts:110`)                     |
|  [02]   | River           | `v0.51.2`, 2026-11-09, MPL-2.0; ports `java/v0.4.1`, `js/v0.3.2`, `ruby/v0.16.1`, `rust/v0.6.0` | 14 to 18 (`ci.yaml:85`)                       | No function; each port and `riverqueue-python` 0.7.0 (2024-08-31) keeps its own copy of the insert SQL and of migrations `001` to `008` (`java/river/src/main/resources/com/riverqueue/postgres.sql:11`, `js/src/internal/postgres-inserter.ts:139`)                                      | Private strings; the schema's functions are `river_job_notify` and `river_job_state_in_bitmask`                                            | `river migrate-up`; its documentation asks for one migration process at a version every client supports, before workers start; ports agree by fixtures generated from Go (`ruby/docs/conformance.md:39`) |
|  [03]   | Graphile Worker | `v0.18.0`, 2026-09-08, MIT                                                                      | 14 to 18 (`ci.yml:20`)                        | Public: `graphile_worker.add_job(identifier, payload, queue_name, run_at, max_attempts, job_key, priority, flags, job_key_mode)`, which the JavaScript `addJob` calls (`website/docs/sql-add-job.md:14`, `:17`); tables are "not a public interface" (`website/docs/schema.md:9`)         | Claim is a private string (`src/sql/getJobs.ts`); `complete_jobs` and `permanently_fail_jobs` are functions (`sql/000016.sql:176`, `:202`) | `sql/000001.sql` to `000020.sql`; a worker older than a `--! breaking` migration exits with code 57 (`src/migrate.ts:198`); live migration is a paid feature (`website/docs/pro/migration.md:6`)         |
|  [04]   | Oban, oban-py   | `v2.24.0`, 2026-08-25; oban-py `v0.8.0`, 2026-11-16; Apache-2.0                                 | 14 to 18 for both                             | No documented SQL enqueue; oban-py's SQL is private files (`oban/queries/insert_job.sql`)                                                                                                                                                                                                 | Private                                                                                                                                    | Elixir: migrations V01 to V14, version in a table comment (`lib/oban/migrations/postgres.ex:85`); oban-py: one idempotent `install.sql` that writes no version                                           |
|  [05]   | apalis-postgres | `v1.2.0`, 2026-11-22, MIT; `apalis-cron` `v1.2.0`                                               | 17 alone (`ci.yml:21`)                        | Undocumented: a plain `INSERT INTO apalis.jobs(id, job_type, job)` ran on 19.0; the legacy `apalis.push_job` fails on 19.0 because `job` became `bytea` (`migrations/20251018165007_move_to_bytes.sql:1`)                                                                                 | Claim is `apalis.get_jobs(worker_id, job_type, count)`; completion is a private query file                                                 | sqlx migrations run by `PostgresStorage::setup()` (`src/backend.rs:105`); the schema needs `hstore` (`migrations/20260826101335_metadata_hstore.sql:1`)                                                  |

- oban-py adds enum value `'suspended'` after `'scheduled'` (`oban/queries/install.sql:27`), where Oban's V14 adds it before (`lib/oban/migrations/postgres/v14.ex:8`), while oban-py states that both share one schema (`README.md:241`)
- On 19.0, Graphile Worker's `add_job(…, run_at := now() + interval '250 ms', job_key := 'k2')` ran, and a second call with `job_key_mode := 'unsafe_dedupe'` returned the same id; migration `000011` needs its own transaction, since it takes `LOCK TABLE`

apalis-postgres at `v1.2.0` against each promise, new to the record:
- Dedup: `UNIQUE (job_type, idempotency_key)` with no predicate, held while the row exists, and the insert has no `ON CONFLICT`, so a duplicate raises and fails its whole `UNNEST` batch (`migrations/20260508093314_idempotency_key.sql:6`, `queries/task/sink.sql`)
- Delay: `run_at timestamptz`, written as `to_timestamp(unnest($5::bigint[]))`, whole seconds (`queries/task/sink.sql:20`)
- Slot once: none; `apalis-cron` names a tick `Ulid::from_datetime(timestamp)`, whose random bits differ per replica (`apalis-cron@v1.2.0:src/backend.rs:186`, `ulid-3.0.0/src/time.rs:48`)
- Lease: a heartbeat per worker in `apalis.workers.last_seen`, not per job, and orphans return to `Pending` after missed beats (`queries/backend/keep_alive.sql:1`, `queries/backend/reenqueue_orphaned.sql:1`); completion matches `id` and `lock_by` (`queries/task/handle_result.sql:13`)
- Attempts and dead place: `max_attempts` 25, `Failed` rows picked again while below it with no backoff kept in the store, and `Killed` and exhausted rows stay in `apalis.jobs`
- Retention: `queries/backend/vacuum.sql` exists and no source file calls it
- LISTEN: optional, on a trigger for rows due now (`migrations/20251018165121_notify_run_at.sql:4`)

Newer PostgreSQL queues of 2025 and 2026, each bound to one language:
- pgqueuer `v2.1.0` (2026-11-22, MIT, Python, CI 14 to 18): partial unique `dedupe_key` over queued and picked rows, sub-second `execute_after`, a heartbeat per job, completion matching the manager process, no documented SQL interface (`pgqueuer/domain/schema/queue.py:33`, `pgqueuer/adapters/persistence/qb.py:711`)
- chancy `v0.26.0` (2026-10-14, MIT, Python, CI 14 and 18): partial unique `unique_key` with `ON CONFLICT … DO UPDATE … RETURNING id`, and since v0.26.0 a per-claim `claim_id` that every update matches (`chancy/migrations/v1.py:41`, `chancy/worker.py:696`); a pruner deletes finished rows by rule, 1 day by default (`chancy/plugins/pruner.py:120`)
- postgres-tq `1.2.1` (2025-01-08) predates the window; queuety runs on MySQL alone

## [08]-[RUST_CRATES]

Every maintained Rust crate on PostgreSQL found by `crates.io` search (`postgres queue`, `job queue`, `background jobs postgres`, sorted by recent update), read from its `.crate` at the newest release. A crate on `sqlx` 0.8 links beside 0.9.1, and its Rust API cannot take a 0.9 transaction:

| [INDEX] | [CRATE]           | [NEWEST]                                  | [LICENSE]         | [DRIVER]                                   | [CHRONO_OR_TIME]                              | [POSTGRESQL_STATED] | [STORE_SQL]                                                                                                                                         |
| :-----: | :---------------- | :---------------------------------------- | :---------------- | :----------------------------------------- | :-------------------------------------------- | :------------------ | :-------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `workhorse`       | 0.17.0, 2026-11-24                        | Apache-2.0        | `tokio-postgres`; `sqlx =0.8.6` by feature | `chrono`, non-optional                        | 15 to 18            | Public functions, section 04                                                                                                                        |
|  [02]   | `stampeded`       | 0.13.0, 2026-11-21                        | BSD-3-Clause      | `sqlx` 0.9, `jiff` 1                       | `time` by default features, none without them | 18 and newer        | Functions `stampeded_claim`, `_complete`, `_fail`, `_touch`, `_expire`, `_reap`, `_prune`, `_fire_schedule` (`schema/0001_init.sql:330` to `:1022`) |
|  [03]   | `postgremq`       | 0.6.0, 2026-10-26                         | MIT               | `sqlx` 0.9                                 | None                                          | 15 and newer        | Functions `publish_message`, `consume_message`, `ack_message`, `set_vt`, shared with its Go and TypeScript clients                                  |
|  [04]   | `apalis-postgres` | 1.2.0, 2026-11-22                         | MIT               | `sqlx` 0.9                                 | None                                          | 17                  | Claim `apalis.get_jobs`; the rest private query files (section 07)                                                                                  |
|  [05]   | `graphile_worker` | 0.14.2, 2026-11-10                        | MIT               | `sqlx` 0.9 or `tokio-postgres`             | `chrono`, non-optional; `time` on `main`      | 14 to 18            | Graphile Worker's functions, its schema run to migration 22 where Node's stops at 20 (`m000022.sql:1`)                                              |
|  [06]   | `awa`             | 0.6.18, 2026-11-18                        | MIT OR Apache-2.0 | `sqlx` 0.8                                 | `chrono`, non-optional                        | 17, 18              | Enqueue `awa.insert_job_compat`; the rest strings in `queue_storage.rs`                                                                             |
|  [07]   | `pgqueue`         | 0.3.4, 2026-11-02                         | MIT               | `sqlx` 0.9, `jiff` 0.2                     | None                                          | 18 and newer        | Strings in `src/database.rs`                                                                                                                        |
|  [08]   | `underway`        | 0.2.0, 2025-07-16; `main` on `sqlx` 0.9.0 | MIT OR Apache-2.0 | `sqlx` 0.8.2, `jiff` 0.1                   | None                                          | Untagged `postgres` | Strings; tables `underway.task`, `task_attempt`, `task_queue`, `task_schedule`                                                                      |
|  [09]   | `sqlxmq`          | 0.6.0, 2025-05-25                         | MIT OR Apache-2.0 | `sqlx` 0.8                                 | `chrono`, non-optional                        | Not stated          | Functions `mq_insert`, `mq_poll`, `mq_keep_alive`, `mq_delete`, `mq_commit` (`setup.up.sql:163` to `:268`)                                          |
|  [10]   | `pgqrs`           | 0.15.3, 2026-04-11                        | MIT OR Apache-2.0 | `sqlx` 0.8.6                               | `chrono`, non-optional                        | 16                  | Strings; `research/postgres-19.md` section 08                                                                                                       |
|  [11]   | `fang`            | 0.11.0, 2026-07-02                        | MIT               | `sqlx` 0.8 and diesel                      | `chrono`, non-optional                        | Untagged `postgres` | Strings; table `fang_tasks`                                                                                                                         |
|  [12]   | `backie`          | 0.9.0, 2023-07-12, archived               | MIT               | `diesel-async`                             | `chrono`                                      | None                | Diesel; table `backie_tasks`                                                                                                                        |

What each carries of the promises, by its own source:

| [INDEX] | [CRATE]           | [DEDUP]                                            | [DELAY]                            | [SLOT_ONCE]                                                           | [LAPSED_HOLDER_FENCED]                                                                                                 | [DEAD_AND_RETENTION]                                                                    | [SESSION_FEATURES]                                             |
| :-----: | :---------------- | :------------------------------------------------- | :--------------------------------- | :-------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------- | :------------------------------------------------------------- |
|  [01]   | `stampeded`       | sha256 key unique per queue                        | Sub-second                         | `UNIQUE (cron_key, occurrence_token)` (`0001_init.sql:927`)           | No until `stampeded_expire` runs: `touch` matches worker, attempt, and state with no expiry test (`0001_init.sql:601`) | Discarded state, optional copy; `stampeded_prune` by age (`:730`)                       | Session leader lock and `LISTEN` in its daemon                 |
|  [02]   | `postgremq`       | None                                               | Sub-second; lease in whole seconds | None                                                                  | Partial: `set_vt` refuses once expired; `ack` matches a token per delivery with no expiry test                         | Dead-letter table; completed rows by whole hours                                        | `LISTEN`; session lock in migrate                              |
|  [03]   | `graphile_worker` | `job_key` with a transaction advisory lock         | Sub-second                         | `known_crontabs` compare-and-set                                      | No: completion deletes by id alone (`complete_job.rs:23`)                                                              | Row stays at `max_attempts`; no retention                                               | `LISTEN` with a 1 s poll                                       |
|  [04]   | `awa`             | blake3 key; a duplicate raises                     | Sub-second                         | Leader check-and-set on `last_enqueued_at`                            | Partial: id and `run_lease`, until a rescue runs                                                                       | Dead-letter queue; retention by age                                                     | `LISTEN`; session lock for leader                              |
|  [05]   | `pgqueue`         | `on conflict do nothing`                           | Milliseconds                       | Primary key on the occurrence                                         | Yes: id, attempts, worker, and running state                                                                           | `failed`; TTL per job                                                                   | Session leader lock; `LISTEN`                                  |
|  [06]   | `underway`        | `concurrency_key` partial unique; duplicate raises | Sub-second                         | No: one scheduler per queue under a session lock (`scheduler.rs:262`) | No: completion by id alone (`queue.rs:1231`)                                                                           | Dead queue by rename; deletes after `ttl` 14 d, pending rows included (`queue.rs:1587`) | `LISTEN`; session lock; a transaction open for a whole handler |
|  [07]   | `sqlxmq`          | None                                               | Sub-second                         | None                                                                  | No: `mq_keep_alive` and `mq_delete` by id alone                                                                        | None                                                                                    | `LISTEN`                                                       |
|  [08]   | `fang`            | Read then insert on a non-unique hash              | Sub-second                         | None                                                                  | No lease                                                                                                               | `failed`; none                                                                          | None                                                           |

- Install: `stampeded` embeds `sqlx::migrate!` with a public `schema::migrate`; `postgremq` embeds golang-migrate files; `graphile_worker` embeds numbered migrations with breaking markers; `workhorse` ships none in the crate
- On 19.0, `stampeded`'s ten schema files installed in order, creating 25 `stampeded_*` functions, and `postgremq`'s five migrations installed, its `0.3.0` step only inside a transaction since it takes `LOCK TABLE`

## [09]-[EXTENSIONS_FOR_19]

Queue and job extensions with a build for 19, from Pigsty's catalog (`pgsty/pgext` `db/extension.csv` at `9f5f0e23cb`, 2026-11-24) checked against PGDG trixie `main` of 2026-11-23:

| [INDEX] | [EXTENSION]   | [VERSION] | [LICENSE]  | [LANGUAGE] | [DEBIAN_BUILD_FOR_19] | [IN_PGDG_FOR_19] | [DOES]                                             |
| :-----: | :------------ | :-------- | :--------- | :--------- | :-------------------- | :--------------- | :------------------------------------------------- |
|  [01]   | pgmq          | 1.13.2    | PostgreSQL | SQL        | Pigsty                | No               | Message queue, the baseline                        |
|  [02]   | pgq           | 3.5.2     | ISC        | C          | Listed                | No               | Event queue, section 06                            |
|  [03]   | pg_cron       | 1.6.8     | PostgreSQL | C          | PGDG                  | Yes              | Schedule of SQL, one database per server           |
|  [04]   | pg_task       | 3.0.0     | MIT        | C          | Pigsty                | No               | Runs SQL at a stated time in background workers    |
|  [05]   | pg_background | 2.0.5     | PostgreSQL | C          | Pigsty; PGDG 2.0.3    | Yes              | Runs SQL in a background worker                    |
|  [06]   | pg_dispatch   | 0.1.5     | PostgreSQL | SQL        | Pigsty                | No               | Asynchronous SQL over pg_cron                      |
|  [07]   | pg_ttl_index  | 3.0.0     | PostgreSQL | C          | Pigsty                | No               | Deletes rows past a TTL by a background worker     |
|  [08]   | ulak          | 0.3.0     | Apache-2.0 | C          | Pigsty                | No               | Transactional outbox to outside brokers            |
|  [09]   | pgmb          | 1.0.0     | PostgreSQL | SQL        | Pigsty                | No               | Message broker; repository has no license file     |
|  [10]   | cron_utils    | 0.1.0     | MIT        | SQL        | Pigsty                | No               | Previous and next time of a cron expression in SQL |
|  [11]   | pg_jobmon     | 1.4.1     | PostgreSQL | SQL        | Pigsty                | No               | Logging of job runs                                |

- Built by Pigsty for 18 and not for 19: pg_later 0.4.0, pg_durable 0.2.9, pg_when 0.1.10; pgagent 4.2.3 is in PGDG for 15 to 18 alone
- PgQue and Absurd are SQL files and need no build: both installed on 19.0 by `psql -f` (section 11)
- `pg_task`'s repository tags `v1.0.0` (2026-11-21), where Pigsty names 3.0.0

## [10]-[NATIVE]

What PostgreSQL holds that a queue stands on beyond `research/postgres-19.md` section 02, read from `master` (20):
- `master` holds 1530 commits after its branch point from `REL_19_STABLE` (`9cfd19bc`, 2026-06-29), to `5fbff0e0` of 2026-11-24
- No subject among them adds a scheduler, a row TTL, a queue, a lease, or retention of partitions by age; subjects that touch queue primitives are fixes of `ON CONFLICT` arbiters and `SIREAD` locks (`dc5f8cb9`, `fb60892f`, `62e46c00`), of the notify reader (`6e9e5681`, `871dee0c`), and of `RETURNING OLD` (`8e0c2527`)
- Added on `master` alone: `uuid_extract_timestamp` reads UUIDv6 (`451871b7`), `min` and `max` over `uuid` (`2e606d75`), and an `xid` argument to logical decoding message callbacks (`7bb8cc29`)
- Command: `git log --format='%h %cs %s' $(git merge-base master REL_19_STABLE)..master` over a blob-less clone since 2026-05-01

## [11]-[RUN_ON_19]

What this reading ran on 2026-11-24 in `postgres:19-trixie` (19.0-2.pgdg13+1, arm64):
- Absurd 0.5.1's `absurd.sql` installed, and `get_schema_version()` returned `0.5.1`
- `spawn_task` with `idempotency_key` `k1` returned `created = t`, and a second call returned the same attempt with `created = f`
- `claim_task(…, 1, 1)` held a run for one second; after 1.5 s a second `claim_task` failed the lapsed run, inserted attempt 2, and returned no row, and the next `claim_task` returned attempt 2: a call that sweeps a lapsed lease does not claim the retry it creates
- `complete_run` and `extend_claim` on the lapsed run each raised `AB002 Run … has already failed`, and `complete_run` on attempt 2 left the task `completed` with `attempts = 2`
- `cleanup_tasks('jobs', 0)` deleted the task, after which `spawn_task` with key `k1` created a new task
- PgQue 0.2.2 (`sql/pgque.sql`) and 0.3.0-rc.2 (`devel/sql/pgque.sql`) installed with `psql --single-transaction`
- On 0.3.0-rc.2, `send_idem` with key `k1` returned `(1, f)` and then `(1, t)`; after `force_next_tick` and `ticker`, `receive_page(…, 'w1', 10, '1 second')` returned a page, a second worker got `busy`, and after 1.5 s the second worker received the page
- `ack_page` and `renew_page` with the first worker's token each raised `stale page token`
- A 0.2.2 install holding one unread event took the 0.3.0-rc.2 file in place, reported `0.3.0-rc.2`, and delivered the event after a tick
- With subconsumers `s1` and `s2` registered before a send, `s1` received batch 2; after 2 s `receive_coop(…, 's2', 10, '1 second')` took it over as batch 3, `ack(2)` returned `0` with the warning `finish_batch: batch 2 not found`, and `ack(3)` returned `1`
- A `receive_coop` that registered its group on first call did not see an event sent before that call
- Workhorse's `sql/releases/0106.sql` installed by `psql -f`, and `workhorse.schema_version` read 106
- `enqueue_many_v1` with `runAt` 300 ms ahead and idempotency key `k1` returned `accepted`; the same request built again, whose `runAt` now differed, raised `enqueue idempotency conflict with a retained request` naming `conflictingFields: ["runAt"]`; two identical requests with a fixed `runAt`, or with none, returned `accepted` and then `replayed`
- The delayed task stayed `scheduled` in `workhorse.task_runtime` and `claim_v1` returned no row until `promote_v1()` returned 1
- `claim_v1(…, 'w1', 1000)` returned fence token 1; after 1.5 s `heartbeat_v2` from `w1` answered `stale` and a claim by `w2` returned no row; `tick_v1()` reported one expired lease recovered, after which `w2` claimed attempt 2 with fence token 2
- `heartbeat_v2` and `complete_v1` from `w1` with fence token 1 then answered `stale` and `false`, and `complete_v1` from `w2` answered `true`
- stampeded 0.13.0's ten schema files and postgremq 0.6.0's five migrations installed, postgremq's `000030000_0.3.0.up.sql` only with `--single-transaction`
- By the peers' reader: Graphile Worker's `000001` to `000020` and `add_job` with a 250 ms `run_at` and a `job_key` ran, and `apalis-postgres`'s migrations and a plain insert ran while `apalis.push_job` failed

## [12]-[REPOSITORY_WORK]

What this repository would write and keep with each store, against the promises of section 02:

| [INDEX] | [STORE]           | [WRITTEN_AND_KEPT_HERE]                                                                                                                                                                                                                                                                                      |
| :-----: | :---------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | pgmq as it stands | A dedup key and slot table with its SQL, a renewal and completion that only the holder may make, and removal by age for a queue that is not partitioned (`research/worker-contract.md` section 16 [02], [04], [08], [09], [11])                                                                              |
|  [02]   | Absurd            | A delay at send, which no function offers; a caller of `cleanup_tasks` or pg_cron for retention; the store's values of `max_attempts` and `retry_strategy`, which a sender writes into each task                                                                                                             |
|  [03]   | PgQue             | A delay at send; a lease per message, where its lease is per page of one consumer; retention of finished work by age; a ticker, by pg_cron or by the core                                                                                                                                                    |
|  [04]   | PgQ               | Everything of [03], plus a dead place, plus a C extension built for 19 into the image                                                                                                                                                                                                                        |
|  [05]   | Workhorse         | A caller of `tick_v1` and `run_maintenance_v1` in the core, since delayed work, lapsed leases, and retention wait on them; its SQL called through `sqlx`, since its crate needs `chrono` and `tokio-postgres`; a key's request kept identical across sends, since a retained key with another `runAt` raises |
|  [06]   | Own SQL on 19     | Every function, table, index, and migration of the store                                                                                                                                                                                                                                                     |

## [13]-[ARRANGEMENTS]

Each arrangement as a consumer meets it. The TypeScript line is the same in every arrangement, since the worker library's `send` is the interface (`SHAPE.md:449`); what differs is the SQL its core issues, the SQL a service with no library writes, and what this repository owns.

### [13.1]-[PGMQ_WITH_COMPANIONS]

The baseline, whose companions `research/queue-store.md` reads:

```typescript
await send(uploads, { id: '<id>' }, { key: '<id>', delay: '10s' });
```

```sql
-- A Python service with no library, inside its own transaction
select pgmq.send('uploads', '{"id": "<id>"}'::jsonb, '{}'::jsonb, clock_timestamp() + interval '10 seconds');
-- no argument takes a key: a key reaches the store only through SQL this repository adds beside pgmq
```

- `install` in a program with no backend: `pgmq.sql` (2354 lines at 1.13.2), `pgmq.create('uploads')`, and this repository's own SQL for keys and guarded calls
- Upgrade: pgmq's next SQL file, and this repository's own migration of its added tables and functions
- Owned here: row [01] of section 12

### [13.2]-[ABSURD]

```typescript
await send(uploads, { id: '<id>' }, { key: '<id>', delay: '10s' });
// the core calls absurd.spawn_task; `delay` has no argument to reach
```

```sql
-- A Python service with no library, inside its own transaction
select task_id, created
  from absurd.spawn_task('uploads', 'uploads', '{"id": "<id>"}'::jsonb,
                         jsonb_build_object('idempotency_key', '<id>', 'max_attempts', 5,
                                            'retry_strategy', '{"kind": "exponential", "base_seconds": 1, "factor": 2, "max_seconds": 300}'::jsonb));
```

- A duplicate key returns the first task with `created = false` until `cleanup_tasks` removes it
- `install` in a program with no backend: `absurd.sql` (3158 lines) and `absurd.create_queue('uploads')`; retention by `absurd.set_queue_policy` and `absurd.enable_cron`, which needs pg_cron in that database
- Read by the core: `claim_task(queue, worker, 30)`, `extend_claim(queue, run_id, 15)`, `complete_run`, `fail_run(…, retry_at)`, with `run_id` as the envelope id and `attempt` as the attempt
- Upgrade: the next file of `sql/migrations` in order, checked by `get_schema_version()`
- Owned here: row [02] of section 12

### [13.3]-[PGQUE]

```typescript
await send(uploads, { id: '<id>' }, { key: '<id>', delay: '10s' });
// the core calls pgque.send_idem; `delay` has no argument to reach in the default install
```

```sql
-- A Python service with no library, inside its own transaction
select event_id, deduped from pgque.send_idem('uploads', 'upload', '{"id": "<id>"}'::text, '<id>', interval '7 days');
```

- The event is visible to a consumer after the transaction commits and the next tick closes a batch
- `install` in a program with no backend: `pgque.sql`, `pgque.create_queue('uploads')`, `pgque.subscribe('uploads', 'resize')`, and `pgque.start()` with pg_cron, or a ticker the core runs
- Read by the core: `receive_page(queue, worker_name, worker_instance, n, '30 seconds')`, `renew_page`, and `ack_page` with failures, or `receive_coop` for several replicas of one worker
- Upgrade: a re-run of the newer `pgque.sql` in one transaction
- Owned here: row [03] of section 12

### [13.4]-[WORKHORSE]

```typescript
await send(uploads, { id: '<id>' }, { key: '<id>', delay: '10s' });
// the core calls workhorse.enqueue_many_v1 with runAt and idempotency, and runs tick_v1 while it polls
```

```sql
-- A Python service with no library, inside its own transaction
select ordinal, task_id, outcome
  from workhorse.enqueue_many_v1(jsonb_build_array(jsonb_build_object(
         'queue', 'uploads', 'type', 'upload', 'payload', '{"id": "<id>"}'::jsonb,
         'runAt', clock_timestamp() + interval '10 seconds',
         'idempotency', jsonb_build_object('scope', 'uploads', 'key', '<id>', 'ttlMs', 604800000))));
```

- A repeat of the same request returns `replayed`, and a repeat whose `runAt` was computed again raises, since the retained request differs
- `install` in a program with no backend: `psql -f sql/releases/0106.sql` or `npx @stablemates/workhorse workhorse schema install`; no queue is created ahead, since a request names its queue
- Read by the core: `claim_v1(queue, worker, 30000)`, `heartbeat_v2(task, worker, fence, 30000)`, `complete_v1`, `fail_v2`, with `task_id` as the envelope id, `attempt` as the attempt, and `trace_context` beside the payload
- Upgrade: the ordered files of `sql/migrations`, which only add inside a major line, so old processes keep running
- Owned here: row [05] of section 12

### [13.5]-[OWN_SQL_ON_19]

The store written by this repository on the primitives `research/postgres-19.md` sections 02 and 10 record (`INSERT … ON CONFLICT … DO SELECT`, `FOR UPDATE SKIP LOCKED`, a `uuidv7()` lease column):

```sql
-- A Python service with no library, inside its own transaction: the statement the send function of
-- this repository would wrap, with a partial unique index over (queue, key) of live rows as arbiter
insert into <queue_table> (queue, key, payload, visible_at)
values ('uploads', '<id>', '{"id": "<id>"}'::jsonb, clock_timestamp() + interval '10 seconds')
on conflict (queue, key) where <live_predicate> do select
returning id, (old.id is not null) as found;
```

- `install` in a program with no backend: this repository's SQL file
- Upgrade: this repository's own migrations
- Owned here: row [06] of section 12

## [14]-[CONTRADICTIONS]

Where a fact of this reading differs from a line of a governing document:

| [INDEX] | [SPEC_SAYS]                                                       | [SOURCE_SHOWS]                                                                                                                                                               | [SPEC_LINE]                      | [SOURCE_LINE]                                                                              |
| :-----: | :---------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | `retry` with `attempts` and `backoff` is a field of a worker      | Absurd and Workhorse store `max_attempts` and a retry policy per task, written by the sender at enqueue, so a sender with no library sets them, and Workhorse defaults to 25 | `SHAPE.md:460`, `DESIGN.md:1253` | `absurd@0.5.1:sql/absurd.sql:803`, `:1268`; `workhorse@v0.17.0:sql/releases/0106.sql:9045` |
|  [02]   | `send` takes a dedup key and a `delay`, as two independent values | Workhorse compares a retained key's whole request, so a resend with the same key and a delay computed again raises instead of answering the first task                       | `SHAPE.md:469`                   | Section 11; `workhorse@v0.17.0:sql/releases/0106.sql:9557`                                 |

## [15]-[UNVERIFIED]

- Unverified: Absurd's SDKs against 19.0, since only its SQL was run; its CI runs 16 alone
- Unverified: PgQue's ticker under pg_cron 1.6.8 on 19.0, since the trial ticked by hand with `force_next_tick` and `ticker`
- Unverified: whether a PGDG yum package `pgq_19` exists; `dnf list 'pgq*_19'` against the PGDG RHEL 9 repository settles it
- Unverified: PgQ 3.5.2 built and run on 19.0 beyond its CI matrix, since no Debian package for 19 was found
- Unverified: whether Absurd's partitioned storage and `enable_cron` run on 19.0, since the trial used an unpartitioned queue and no pg_cron
- Unverified: Workhorse's schedules, `fail_v2` retry delays, and `run_maintenance_v1` on 19.0, since the trial ran enqueue, promote, claim, heartbeat, tick, and complete alone; its protocol scenarios run against a 19 server settle it (`protocol/v1/scenarios.json`)
- Unverified: stampeded's and postgremq's promises on 19.0 beyond installing, and every row of section 08 that cites a reader's notes and not a run
- Unverified: whether `sqlx` 0.8 crates (`sqlxmq`, `underway`, `pgqrs`, `fang`, `awa`) resolve beside `sqlx` 0.9.1 under this repository's `deny.toml`; `cargo deny check bans` in a probe crate settles it
- Unverified: whether Node Graphile Worker v0.18.0 runs on a schema the Rust `graphile_worker` 0.14.2 migrated to 22; `graphile-worker --schema-only` against that database settles it
- Unverified: a sweep of GitHub for unnamed 2025 and 2026 queues past the named candidates, cut short by the search rate limit; `gh search repos "job queue" --language=plpgsql --sort updated` settles it
