# [WORK_TOOLS]

Facts behind the base of background work: what each queue on PostgreSQL, each durable execution engine, each broker, and each hosted queue provides at its newest release for sending, scheduling, keys, retries, leases, ordering, priority, limits, batches, fan-out, durable steps, waits on events, and inbound webhooks, what each costs one small machine, which languages each reaches, what breaks under load, and what users ask for. Each project was read on 2026-11-24 at its newest tag, a prerelease included, in source shallow-cloned at that tag and in its documentation and changelog, by three research agents whose notes and clones sit under `<scratchpad>/agents/work-tools/` (`pg-queues/`, `durable/`, `brokers/`); a row cites `repo@tag:path:line`, a page, or a run. Runs took place that day on this Mac (Apple silicon, Docker 29.5.2 in a Colima guest of 4 vCPU and 6 GB) in containers named `zirbana-trial-jobs-*` and removed after. Facts of `research/worker-contract.md`, `research/queue-store.md`, `research/queue-alternatives.md`, `research/queue-model.md`, and `research/postgres-19.md` sections 02 and 08 are not repeated. The file decides nothing: no row picks a base, closes a gap, or proposes a type.

## [01]-[RELEASES]

| [INDEX] | [CANDIDATE]          | [NEWEST]                                                          | [LICENSE]                                                                     | [RUNS_ON]                                    |
| :-----: | :------------------- | :---------------------------------------------------------------- | :---------------------------------------------------------------------------- | :------------------------------------------- |
|  [01]   | pgmq                 | `v1.13.2`, 2026-11-18                                             | PostgreSQL                                                                    | SQL in PostgreSQL                            |
|  [02]   | River                | `v0.51.2`, 2026-11-09; crate `riverqueue` 0.6.0, 2026-11-05       | MPL-2.0; Pro paid                                                             | Library in the app, tables in its database   |
|  [03]   | Oban                 | `v2.24.2`, 2026-10-14; oban-py 0.8.0; Pro 1.8.6, 2026-11-23       | Apache-2.0; Pro paid                                                          | Library in the app, tables in its database   |
|  [04]   | pg-boss              | `12.39.0`, 2026-11-21                                             | MIT                                                                           | Library in a Node process                    |
|  [05]   | Graphile Worker      | `v0.18.0`, 2026-09-08; crate `graphile_worker` 0.15.0, 2026-11-24 | MIT; Worker Pro closed source                                                 | Library, schema `graphile_worker`            |
|  [06]   | Solid Queue          | `v1.7.2`, 2026-11-03                                              | MIT                                                                           | Supervisor forking Ruby processes            |
|  [07]   | Hatchet              | `v0.120.25-alpha.0`, 2026-11-24; `v0.120.24`, 2026-11-23          | MIT                                                                           | Own engine over PostgreSQL                   |
|  [08]   | pgflow               | `0.18.0`, 2026-11-24                                              | Apache-2.0                                                                    | pgmq, pg_net, supabase_vault, pg_cron        |
|  [09]   | Procrastinate        | `3.12.0`, 2026-11-19                                              | MIT                                                                           | Library in a Python process                  |
|  [10]   | Temporal             | Server `v1.32.2`, 2026-11-02; CLI `v1.10.1`, 2026-11-13           | MIT                                                                           | Own multi-service server over SQL or SQLite  |
|  [11]   | Restate              | `v1.8.1-hotfix.3`, 2026-11-20                                     | Server BSL 1.1, Apache-2.0 four years after each release; SDKs MIT            | Own server on RocksDB                        |
|  [12]   | Inngest              | `v1.53.0`, 2026-11-12                                             | Server SSPL 1.0, Apache-2.0 three years after each release; JS SDK Apache-2.0 | Own server, SQLite or PostgreSQL             |
|  [13]   | DBOS Transact        | Python 3.7.0 and TypeScript 5.7.0, 2026-11-24; crate `dbos` 0.6.0 | MIT; `dbos-enterprise` proprietary                                            | Library over a PostgreSQL system database    |
|  [14]   | Vercel Workflow      | `workflow` 5.8.0, `@workflow/world-postgres` 5.5.0, 2026-11-24    | Apache-2.0                                                                    | Library; PostgreSQL world on graphile-worker |
|  [15]   | Trigger.dev          | `v4.8.10`, 2026-11-23                                             | Server Apache-2.0, SDK MIT                                                    | Nine services                                |
|  [16]   | Cloudflare Workflows | Hosted; local in wrangler 4.168.0                                 | Proprietary service                                                           | Cloudflare alone                             |
|  [17]   | NATS server          | `v2.15.3`, 2026-11-11                                             | Apache-2.0                                                                    | One Go binary, file store                    |
|  [18]   | Valkey               | `9.2.0`, 2026-11-19                                               | BSD-3-Clause                                                                  | One server, memory with append-only file     |
|  [19]   | Redis                | `8.12.0`, 2026-11-22                                              | RSALv2, SSPLv1, or AGPLv3                                                     | One server                                   |
|  [20]   | Apache Kafka         | `4.4.0`, 2026-10-22                                               | Apache-2.0                                                                    | JVM brokers in KRaft                         |
|  [21]   | Redpanda             | Tag `v26.2.2`, 2026-08-22; images `v26.3.1`, 2026-11-20           | BSL 1.1 to `v26.2.2`, then a source-unavailable Community Edition License     | C++ brokers                                  |
|  [22]   | RabbitMQ             | `v4.4.1`, 2026-11-16                                              | MPL-2.0; older-series patches to paying users                                 | Erlang cluster                               |
|  [23]   | Apache Iggy          | `server-0.10.0`, 2026-11-07                                       | Apache-2.0                                                                    | One Rust server, io_uring                    |
|  [24]   | SQS, Pub/Sub         | Hosted                                                            | Proprietary services                                                          | AWS, Google Cloud                            |
|  [25]   | Cloudflare Queues    | Hosted                                                            | Proprietary service                                                           | Cloudflare                                   |
|  [26]   | Upstash QStash       | Hosted                                                            | Proprietary service                                                           | Upstash, push over HTTP                      |

- Redpanda archived its GitHub repository on 2026-11-12 and published `v26.3.1` as images with no public source; its license caps use at 50 cores and names no change date (`brokers/kafka-redpanda.md`)
- Restate's grant forbids "a Public Restate Platform Service" (`restate@v1.8.1-hotfix.3:LICENSE:8-15`, `:38`, `:40`); Inngest's change to Apache-2.0 falls "on the third anniversary" of each release (`inngest@v1.53.0:LICENSE.md:561-566`)
- DBOS keeps auto-upgrade, sharding, suspending a workflow during `sleep` or `recv`, external storage, and archive in `dbos-enterprise` (`dbos-py@3.7.0:dbos/_enterprise.py:7-9`)
- Prices of paid tiers: River Pro $125 a month for up to 20 developers, Oban Pro $150 a month per app, Graphile Worker Pro early access for sponsors at $25 a month (riverqueue.com/pro, oban.pro/pricing, `graphile/worker@v0.18.0:website/docs/pro/index.md:6`, `:21`)

## [02]-[QUEUES_ON_POSTGRESQL]

What each queue on PostgreSQL provides beyond the dedup, slot, lease fence, retention, and dead place rows of `research/postgres-19.md` section 08. `Paid` is a feature of the paid tier alone:

| [INDEX] | [CAPABILITY]         | [PGMQ]                          | [RIVER]                                                           | [OBAN]                                      | [PG_BOSS]                                | [HATCHET]                                                    |
| :-----: | :------------------- | :------------------------------ | :---------------------------------------------------------------- | :------------------------------------------ | :--------------------------------------- | :----------------------------------------------------------- |
|  [01]   | Send in sender's tx  | Yes                             | Yes, `InsertTx` (`client.go:1946`)                                | Yes (`lib/oban.ex:282`)                     | Yes, adapters (`docs/api/adapters.md:3`) | No: gRPC to the engine, #3565 closed not planned             |
|  [02]   | Cron once per slot   | No                              | Leader alone (`periodic_job.go:66`); durable Paid                 | Leader alone (`cron.ex:236`); Pro Cron Paid | Yes                                      | Yes; mechanism unverified                                    |
|  [03]   | Priority             | No, #202 open                   | 1 to 4 (`insert_opts.go:43`)                                      | 0 to 9 (`job.ex:79`)                        | Yes (`docs/api/jobs.md:23`)              | 1 to 3                                                       |
|  [04]   | Ordered group        | `x-pgmq-group` (`pgmq.sql:163`) | Sequences, Paid                                                   | Chain, Paid                                 | `key_strict_fifo` (`queues.md:43`)       | `GROUP_ROUND_ROBIN`                                          |
|  [05]   | Concurrency per key  | No                              | Partitioned limits, Paid                                          | Partitioning, Paid                          | `groupConcurrency` (`workers.md:187`)    | CEL key, six strategies (`v1-core.sql:309`)                  |
|  [06]   | Rate limit           | No                              | No                                                                | Three algorithms, Paid                      | One per `singletonSeconds` slot per key  | Static and per key (`rate-limits.mdx:16`)                    |
|  [07]   | Batch send           | `send_batch` (`pgmq.sql:836`)   | `InsertManyFast` by `COPY` (`client.go:2224`)                     | `insert_all`                                | `insert(Job[])`                          | Up to 1000 per call                                          |
|  [08]   | Batch handling       | `read(qty)`                     | Paid                                                              | Chunk, Paid                                 | `batchSize` (`workers.md:20`)            | Yes (`v1-core.sql:791`)                                      |
|  [09]   | Fan-out              | Topics (`pgmq.sql:2128`)        | Workflows, Paid                                                   | Paid                                        | Pub/sub (`pubsub.md:5`)                  | Events                                                       |
|  [10]   | Durable steps, waits | No                              | Step cursor (`resumable.go:1`); DAG with signals and timers, Paid | Workflows with `await_signal`, Paid         | `flow()` DAG, no waits (`jobs.md:382`)   | Durable sleep (`v1-core.sql:2485`), event waits              |
|  [11]   | Verified webhook     | No                              | No                                                                | No                                          | No                                       | Basic, API key, HMAC; five vendors (`v1-core.sql:1140-1230`) |

| [INDEX] | [CAPABILITY]         | [GRAPHILE_WORKER]              | [SOLID_QUEUE]                                | [PGFLOW]                                         | [PROCRASTINATE]                  |
| :-----: | :------------------- | :----------------------------- | :------------------------------------------- | :----------------------------------------------- | :------------------------------- |
|  [01]   | Send in sender's tx  | Yes, `add_job` in SQL          | In a shared database alone (`README.md:849`) | Yes, `start_flow` in SQL                         | Yes (`external_connection.md:4`) |
|  [02]   | Cron once per slot   | Yes                            | Yes                                          | Through pg_cron                                  | Yes                              |
|  [03]   | Priority             | Yes (`sql-add-job.md:36`)      | Yes (`README.md:316`)                        | No                                               | Yes                              |
|  [04]   | Ordered group        | `queue_name`                   | Semaphore, not FIFO                          | No                                               | `lock`                           |
|  [05]   | Concurrency per key  | No                             | `limits_concurrency` (`README.md:538`)       | No                                               | One per lock                     |
|  [06]   | Rate limit           | No                             | No                                           | No                                               | No, #1674 open                   |
|  [07]   | Batch send           | `add_jobs`                     | Yes                                          | No                                               | `batch_defer`                    |
|  [08]   | Batch handling       | Array payload (`tasks.md:199`) | Tracking and callbacks                       | Map steps                                        | No                               |
|  [09]   | Fan-out              | No                             | No                                           | DAG and map                                      | No                               |
|  [10]   | Durable steps, waits | No                             | No                                           | Static DAG and start delay; signals open as #660 | No, #1198 open                   |
|  [11]   | Verified webhook     | No                             | No                                           | No                                               | No                               |

- Hatchet's idempotency key is a CEL expression released by TTL or by status, and a collision raises (`hatchet@v0.120.24:frontend/docs/pages/v1/idempotency.mdx`); Hatchet #4778, open, admits more than `maxRuns` per key
- Procrastinate fences no stalled holder (#1633, open)
- pgflow sends a daily usage report to `telemetry.pgflow.dev` through pg_net unless turned off (`pgflow@0.18.0:pkgs/core/schemas/0135_function_report.sql:69`), and support for PostgreSQL outside Supabase is open as #665
- River completes finished jobs in one statement per 50 ms batch (`river@v0.51.2:internal/jobcompleter/job_completer.go:329`, `:395`), fetches every second and at most every 100 ms (`client.go:46`, `:49`), and holds no renewal (`research/postgres-19.md` section 08.3)
- River, Oban, and pg-boss each rebuild bloated indexes themselves: River's reindexer (`river@v0.51.2:CHANGELOG.md:480`), Oban's daily `REINDEX CONCURRENTLY` (`oban@v2.24.2:lib/oban/reindexer.ex:3`), and pg-boss's rebuild with `xmin_horizon`, `autovacuum_disabled`, and `index_bloat` events (`pg-boss@12.39.0:docs/api/constructor.md:215`, `:258`, `docs/api/events.md:61-65`)
- Hatchet's database holds about 20 time-partitioned tables, needs `btree_gist`, keeps 30 days by default, and calls `hatchet-lite` a form "for development and low-volume use-cases"

## [03]-[DURABLE_EXECUTION]

Programming model of each engine:

| [INDEX] | [ENGINE]        | [STEP_SLEEP_WAIT]                                                                                                                                             | [RECOVERY]                                       | [DEPLOY]                                                                                          |
| :-----: | :-------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------ | :----------------------------------------------- | :------------------------------------------------------------------------------------------------ |
|  [01]   | Temporal        | Activity, timer, signal and update; 2,000 pending children or activities per run                                                                              | Replay of full history, deterministic code       | Worker Deployments and `patched` (`sdk-rust@v1.3.0:crates/workflow/src/workflow_context.rs:2075`) |
|  [02]   | Restate         | `ctx.run` journal entry, `ctx.sleep`, awakeables, `promise(name)`, `orTimeout`                                                                                | Journal replay                                   | Immutable deployments, long sleeps as delayed calls                                               |
|  [03]   | Inngest         | `step.run`, `sleep`, `waitForEvent`, `waitForSignal` (`InngestStepTools.ts:893`, `:983`, `:1060`)                                                             | Rerun from the top, saved step results reused    | Resumes on current code by step id                                                                |
|  [04]   | DBOS            | `@step`, `sleep`, `recv(topic, timeout_seconds=60)`, events, streams                                                                                          | Deterministic workflow over checkpointed steps   | Dequeue filtered by `app_version`, and `patch` (`_queue.py:768`)                                  |
|  [05]   | Hatchet         | Durable tasks checkpoint waits and child spawns; event wait with lookback; or-groups                                                                          | Code between checkpoints deterministic           | No patching (`v1/from-temporal-to-hatchet.mdx:964`)                                               |
|  [06]   | Vercel Workflow | `"use step"`, `sleep("7d")`, `createHook`, `createWebhook`                                                                                                    | Sandboxed replay, `Math.random` and `Date` fixed | Runs pinned to their deployment                                                                   |
|  [07]   | Trigger.dev     | Task, `wait.for`, `wait.forToken` with timeout                                                                                                                | CRIU checkpoint, absent when self-hosted         | Run locked to its version (`docs/versioning.mdx:25`)                                              |
|  [08]   | Cloudflare      | `step.do`, sleep up to 365 days, `waitForEvent` with a 24 h default timeout                                                                                   | Step name as cache key                           | Unverified                                                                                        |
|  [09]   | Absurd          | `await_event(…, p_timeout)`; `emit_event` per queue by name, first write wins, kept for later waiters (`absurd@0.5.1:sql/absurd.sql:1700-1707`, `:1887-1912`) | Checkpoint per step                              | One SQL file per version                                                                          |

Queue features each engine holds beside its steps:
- Transactional enqueue: DBOS alone among engines, `enqueue_in_transaction` on its system database (`dbos-py@3.7.0:dbos/_client.py:679`, `dbos-ts@v5.7.0:src/client.ts:430`); Absurd and pgflow through plain SQL; Temporal, Restate, Inngest, Hatchet, and Trigger.dev none
- Once per cron slot: Temporal suffixes a schedule's workflow id with its nominal time (`temporal@v1.32.2:service/worker/scheduler/workflow.go:1479`), DBOS names a run `sched-{name}-{time}` (`_scheduler.py:182`), Restate has no cron, Cloudflare allows 100 schedules per account
- Idempotency: Restate `idempotency-key` for 24 h per scope, Inngest event `id` for 24 h, Trigger.dev scope `run`, `attempt`, or `global` for 30 days, DBOS `deduplication_id` cleared when its run finishes (`_sys_db.py:1779`), Vercel a start-hook token raising `HookConflictError`
- Retries: Restate 500 ms doubling to 60 s over 70 attempts, then a pause (`restate@v1.8.1-hotfix.3:crates/types/src/config/invocation.rs:201-241`); Vercel 3; Cloudflare 5 at 10 s
- Limits per key: Inngest concurrency key, throttle, rate limit, singleton, debounce, priority, and batch (`inngest-js@4.27.0:src/types.ts:1836-1901`); Hatchet CEL keys; Trigger.dev `concurrencyKey` and `debounce`; DBOS queue, worker, and partition concurrency with a limiter and debouncer; Temporal five priority levels and fairness keys, off by default (`temporal@v1.32.2:common/dynamicconfig/constants.go:1576-1611`); Restate concurrency per scope with rate limits "planned"; Vercel `experimental_rateLimit` in 5.8.0
- Temporal 1.32.0 of 2026-09-11 made standalone activities generally available with a delayed start, a job queue with no workflow around it

Limits each engine states:
- Temporal: 2 MiB per payload, 50 MiB or 51,200 events of history, 4 MB per gRPC message, shard count fixed at first start
- Inngest: 4 MiB per step, 32 MiB of run state, 512 KiB per event by default
- Cloudflare Workflows: 1 MiB per step result and event, 1 GB of state, 10,000 steps (`durable/web/cf-limits.md:32-36`)
- Vercel PostgreSQL world: runs fail after 25,000 events

## [04]-[BROKERS]

| [INDEX] | [CAPABILITY]        | [NATS_2_15_3]                                                                                                         | [VALKEY_9_2_0]                                        | [KAFKA_4_4_SHARE_GROUPS]                                       | [RABBITMQ_4_4]                          |
| :-----: | :------------------ | :-------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------- | :------------------------------------------------------------- | :-------------------------------------- |
|  [01]   | Send in DB tx       | No, an outbox                                                                                                         | No                                                    | No                                                             | No; AMQP transactions cover the broker  |
|  [02]   | Cron once per slot  | `Nats-Schedule` `@at`, `@every`, six-field cron, one fire after a restart (`server/scheduler.go:320`, `:347`, `:374`) | None                                                  | None                                                           | None                                    |
|  [03]   | Delay               | `@at` schedule, `-NAK` with a delay, `BackOff`                                                                        | None                                                  | None; KIP-1395 under discussion                                | `x-opt-delivery-time`, native           |
|  [04]   | Send-once key       | `Nats-Msg-Id`, 2 min per stream (`server/stream.go:744`, `:1935`)                                                     | None; `XADD … IDMP` refused                           | Idempotent producer, no business key                           | Streams by producer name                |
|  [05]   | Retries, dead place | `max_deliver`, `backoff`, an advisory and no dead stream (`server/consumer.go:98`, `:1289`)                           | Pending delivery count                                | Delivery count 2 to 10, dead-letter topic at `share.version=2` | Delivery limit 20, dead-letter exchange |
|  [06]   | Lease, renewal      | `ack_wait`, renewed by `+WPI` (`server/consumer.go:97`, `:410`)                                                       | Lease key by `SET IFEQ`; `XREADGROUP … CLAIM` refused | 30 s lock, 15 s to 1 h, `RENEW`                                | Consumer timeout 30 min, no renewal     |
|  [07]   | Ordered group       | Priority groups `overflow`, `pinned_client`, `prioritized`                                                            | Stream id, one reader                                 | None inside a share group                                      | Single active consumer, super streams   |
|  [08]   | Priority            | Per client                                                                                                            | None                                                  | None                                                           | 32 levels                               |
|  [09]   | Limits per key      | None; `max_ack_pending`, `rate_limit_bps`                                                                             | None                                                  | Quotas per user or client                                      | Prefetch                                |
|  [10]   | Batch               | Atomic batch of 1000 (`server/stream.go:528-535`)                                                                     | Pipeline                                              | 500 records per poll                                           | Link credit or prefetch                 |
|  [11]   | Fan-out             | Consumers sharing a stream                                                                                            | Several groups                                        | Several groups                                                 | Exchanges                               |
|  [12]   | Workflow, webhook   | None                                                                                                                  | None                                                  | None                                                           | None                                    |

- Valkey 9.2.0 answered `XREADGROUP … CLAIM` with a syntax error, `XADD … IDMP` with an invalid id, and `XNACK` as an unknown command, and accepted `SET NX PX`, `SET IFEQ`, `DELEX IFEQ`, and `XACKDEL … ACKED` (run); `XNACK` is an open proposal, valkey-io/valkey#4561
- Redis 8.12.0 holds each of them: `IDMP <pid> <iid>` with 100 s and 100 ids per producer by default, up to 24 h and 10,000 (`redis@8.12.0:src/config.c:4387`, `src/server.h:169`), `XREADGROUP … CLAIM` (`src/commands/xreadgroup.json:93`), and `XNACK FAIL` and `FATAL`
- Kafka share groups are production-ready from 4.2 and gain a dead-letter topic in 4.4.0 by KIP-1191 under feature `share.version=2` (`kafka@4.4.0:server-common/src/main/java/org/apache/kafka/server/common/ShareVersion.java:28`, `:35`; group config `errors.deadletterqueue.topic.name`)
- Only kafka-clients 4.4.0 in Java holds a share consumer with `RENEW`; librdkafka v2.16.0 previews one without `RENEW` and says it "should not be used in production"
- Redpanda has no share groups, and Iggy 0.10 has no dead place
- RabbitMQ's delayed-message plugin is archived, and quorum queues dead-letter at most once by default

## [05]-[HOSTED]

None of the four takes part in a database transaction, and AWS alone documents an outbox (`brokers/hosted.md` section 1):

| [INDEX] | [SERVICE]         | [SEND_ONCE]       | [DELAY]                | [LEASE]                                  | [LIMITS]                                                  | [PRICE]                       |
| :-----: | :---------------- | :---------------- | :--------------------- | :--------------------------------------- | :-------------------------------------------------------- | :---------------------------- |
|  [01]   | SQS               | FIFO alone, 5 min | 15 min                 | Visibility, 12 h from first receipt      | 1 MiB; FIFO 3,000 msg/s batched, 70,000 calls/s at most   | $0.40 per million, $0.50 FIFO |
|  [02]   | Pub/Sub           | None              | None                   | Ack deadline 10 to 600 s, clients to 1 h | 10 MB; 1 MBps per ordering key                            | $40 per TiB                   |
|  [03]   | Cloudflare Queues | None              | 24 h                   | Pull visibility to 12 h, no extension    | 5,000 msg/s per queue, 128 KB, one consumer per queue     | $0.40 per million operations  |
|  [04]   | QStash            | 10 min            | 7 days to none by plan | None, push over HTTP                     | Rate and parallelism per flow-control key, cron, Workflow | $1 per 100,000 messages       |

- SQS fair queues of 2025-07-21 return quiet groups first on standard queues and add $0.10 per million; SQS holds no priority and no server backoff (`brokers/hosted.md` section 2)
- Pub/Sub's Rust crate reached 1.0.0 on 2026-05-06; Cloudflare has no C# client, and QStash none for C# or Rust

## [06]-[INBOUND_WEBHOOKS]

Which candidate turns an outside HTTP call into work:

| [INDEX] | [CANDIDATE]     | [RECEIVES]                       | [VERIFIES]                                                | [ONCE]                             | [SOURCE]                                              |
| :-----: | :-------------- | :------------------------------- | :-------------------------------------------------------- | :--------------------------------- | :---------------------------------------------------- |
|  [01]   | Trigger.dev     | 123 sources, self-hosted         | HMAC, Ed25519, shared secret, Standard Webhooks           | Provider event id for 6 h in Redis | `durable/webhooks.md`, from 4.8.0                     |
|  [02]   | Hatchet         | Route per tenant                 | HMAC, API key, Basic; GitHub, Stripe, Slack, Linear, Svix | No dedup                           | `hatchet@v0.120.24:sql/schema/v1-core.sql:1140-1230`  |
|  [03]   | Inngest         | Cloud alone                      | Cloud alone                                               | Event id, 24 h                     | Open-source server: "Webhooks not implemented in OSS" |
|  [04]   | Vercel Workflow | `createWebhook`                  | URL token alone                                           | Hook token                         | `durable/webhooks.md`                                 |
|  [05]   | Restate         | Every handler over HTTP          | None                                                      | `idempotency-key` header           | `durable/webhooks.md`                                 |
|  [06]   | Svix Bridge     | Receives and forwards to a queue | Svix signature or none, none by default                   | No                                 | `durable/webhooks.md`                                 |
|  [07]   | Others          | App's own route                  | App's own code                                            | App's own key                      | DBOS, Temporal, Cloudflare, every queue and broker    |

Standard Webhooks at `v1.3.0` of 2026-11-17 (spec Apache-2.0, libraries MIT):
- Headers `webhook-id`, `webhook-timestamp`, `webhook-signature` over `msg_id.timestamp.payload`, HMAC-SHA256 as `v1` with a `whsec_` secret and Ed25519 as `v1a` (`standard-webhooks@v1.3.0:spec/standard-webhooks.md:143`, `:173-176`, `:211-213`)
- `webhook-id` stays across retries and "is often used as an idempotency key" (`spec/standard-webhooks.md:137`, `:234`)
- Senders retry with backoff over about 75 hours, honor `retry-after`, and disable an endpoint on `410` (`spec/standard-webhooks.md:254-286`)
- Libraries at 1.3.0 in TypeScript (`standardwebhooks`), Python (`standardwebhooks`), C# (`StandardWebhooks.StandardWebhooks`, owner `svix`), and Rust (`standardwebhooks`), each with a 5-minute window and none implementing `v1a`
- 1.3.0 fixed signature parsing that let `v1,<sig>,junk` pass in JS, Go, and Java (`CHANGELOG.md:26-33`)
- Svix and Hookdeck Outpost send outbound webhooks alone

## [07]-[CLIENTS]

Official unless marked third-party, at the version read:

| [INDEX] | [CANDIDATE]     | [TYPESCRIPT]                 | [PYTHON]                            | [CSHARP]                        | [RUST]                                                      |
| :-----: | :-------------- | :--------------------------- | :---------------------------------- | :------------------------------ | :---------------------------------------------------------- |
|  [01]   | pgmq            | Third-party pgmq-js 1.3.1    | pgmq 1.1.5                          | Third-party Npgmq 1.13.0        | `pgmq` 0.33.7, 0.34.0-alpha.7                               |
|  [02]   | River           | 0.3.2, inserts and works     | 0.7.0 of 2024, inserts              | None                            | `riverqueue` 0.6.0 on sqlx 0.9 and jiff 0.2                 |
|  [03]   | Oban            | None                         | 0.8.0                               | None                            | None                                                        |
|  [04]   | pg-boss         | Yes                          | HTTP proxy                          | None                            | None                                                        |
|  [05]   | Graphile Worker | Yes                          | SQL alone                           | SQL alone                       | Third-party 0.15.0                                          |
|  [06]   | Hatchet         | 1.49.0                       | 1.46.0; 2.0.0a7                     | None                            | Third-party 0.2.8                                           |
|  [07]   | Temporal        | 1.26.0                       | 1.37.0                              | 1.22.0                          | `temporalio-sdk` 1.3.0, 2026-11-23                          |
|  [08]   | Restate         | 1.18.4                       | 1.5.5                               | Third-party `Restate.Sdk` 0.5.0 | 0.13.0                                                      |
|  [09]   | Inngest         | 4.27.0                       | 0.5.20                              | Third-party 1.4.0               | 0.1.1 of 2024                                               |
|  [10]   | DBOS            | 5.7.0                        | 3.7.0                               | Third-party alpha               | `dbos` 0.6.0 on sqlx 0.9                                    |
|  [11]   | NATS            | `@nats-io/jetstream` 3.5.0   | `nats-py` 2.17.0                    | `NATS.Net` 3.4.1                | `async-nats` 0.53.0                                         |
|  [12]   | Valkey          | `@valkey/valkey-glide` 2.6.0 | `valkey-glide` 2.6.0                | `Valkey.Glide` 1.2.0            | None: `glide-core` 0.3.0 "not intended to be used directly" |
|  [13]   | Kafka share     | None                         | Preview, no `RENEW`                 | None                            | Third-party `krafka` 0.32.0                                 |
|  [14]   | RabbitMQ        | `amqplib` 2.4.1              | `rabbitmq-amqp-python-client` 1.0.2 | `RabbitMQ.AMQP.Client` 1.5.0    | `lapin` 4.13.0, third-party                                 |
|  [15]   | SQS             | `@aws-sdk/client-sqs`        | `boto3`                             | `AWSSDK.SQS`                    | `aws-sdk-sqs` 1.122.0                                       |

- Temporal holds official clients in every language of section 07, and its Rust SDK is the core its other SDKs bind to (`research/packaging-and-workers.md` section 05)
- Hatchet's SDK poll (discussion #436, 99 votes) ranks Java and Kotlin 38, Rust 31, .NET 17, Ruby 13
- Restate's maintainer answered C# request restate#1677 that it would be reconsidered "in presence of a commercial partnership"

## [08]-[TELEMETRY]

- OpenTelemetry built in: pg-boss spans and metrics with trace context in the job (`pg-boss@12.39.0:docs/opentelemetry.md:3`), Temporal, Restate, DBOS, Hatchet, Vercel Workflow, Trigger.dev; Inngest through `@inngest/otel`
- Contrib packages: River `otelriver` for Go alone, Oban through `opentelemetry_oban` 1.2.0
- SQL or views alone: pgmq `metrics()`; Graphile Worker, Solid Queue, and Procrastinate hold no OpenTelemetry
- Brokers: NATS monitoring endpoint and W3C `traceparent` tracing, Prometheus through an exporter; Kafka JMX and client metrics; RabbitMQ and Iggy Prometheus endpoints; Valkey through an exporter
- Hatchet's tenant Prometheus metrics come on custom cloud plans alone (`v1/prometheus-metrics.mdx:9`)

## [09]-[FOOTPRINT]

Resident memory at idle, read by `docker stats` after 40 to 60 s with no work, except where marked:

| [INDEX] | [SERVER]                                                       | [MEMORY]            | [PROCESSES]                               | [ALSO_NEEDS]                                                                   |
| :-----: | :------------------------------------------------------------- | :------------------ | :---------------------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Valkey 9.2.0, decision [264] settings                          | 4.6 MiB             | One server                                | Nothing                                                                        |
|  [02]   | NATS 2.15.3 with `-js`                                         | 3.3 MiB             | One server                                | Nothing; 19 MB on macOS, 87 MB after 150,000 messages of 512 B (`brokers` run) |
|  [03]   | hatchet-lite `v0.120.24`                                       | 40 MiB              | One binary                                | A PostgreSQL database, given 308 tables at start                               |
|  [04]   | Inngest `v1.53.0`, `inngest start`                             | 42 MiB              | One binary, embedded miniredis and SQLite | A signing key and an event key, refused without                                |
|  [05]   | Restate 1.8.1                                                  | 225 MiB             | One server, 62 threads                    | Nothing; 2 GiB memory default (`config/common.rs:1124`)                        |
|  [06]   | Temporal CLI 1.10.1 `start-dev`, Server 1.32.2 on SQLite       | 155 MB RSS on macOS | One process                               | Production: several services over PostgreSQL                                   |
|  [07]   | PostgreSQL 19.0 with pgmq, `shared_buffers` 512 MB, after load | 342 MiB             | 33 processes                              | Baseline of every PostgreSQL queue                                             |

- Engines' own sizing: Hatchet's "4 CPU, 8GB RAM" handles hundreds of runs per second with database CPU as the first bottleneck; Redpanda asks 2 GB per core and at least 2 cores; RabbitMQ asks 4 cores and 4 GiB in production; Kafka's start script defaults to a 1 GB heap; Iggy's memory pool reaches 4 GiB and needs pinned cores
- Trigger.dev self-hosted is nine compose services, PostgreSQL, Redis, Electric, ClickHouse, MinIO, and S2 among them
- DBOS and every queue library of section 02 add no process: their work runs in the app's own process

## [10]-[LOAD]

What issues and changelogs state breaks:
- PostgreSQL 19.0: each committing transaction that issued `NOTIFY` takes an `AccessExclusiveLock` on "database 0" until after commit (`postgres@REL_19_0:src/backend/commands/async.c:1280-1296`), so notifying senders serialize at commit; 19 narrowed which backends wake, not the lock, and River debounces notifications per client (discussion #977)
- Index bloat: pg-boss states "autovacuum never shrinks a btree" and names a pinned xmin horizon as the cause behind most reports of a slowing queue; River #59 (open) and #995 report autovacuum starvation and rising IO wait
- Size: pg-boss #228 at 3 million rows; Graphile Worker #348 asks for a small, vacuumed jobs table; Solid Queue #508 ran its polling query 500,000 times in 15 minutes
- pgmq #583: a burst past the premake runway breaks `run_maintenance` for that queue for good
- pgflow #110: one task run by several workers at once
- Hatchet: #2538 nearly saturated a 2 vCPU, 8 GB PostgreSQL at about 10 tasks; #3823 overloaded its database after 4 to 7 days from a cleanup query never scheduled; #1540 a retry spiral
- Vercel PostgreSQL world: named queues fell from about 1,200 jobs/s to 7 jobs/s as rows grew (`world-postgres` `CHANGELOG.md:80`), one step ran on several replicas (discussion #2736), and non-transactional writes can wedge a run (#3081)
- Inngest self-hosted: resident memory grew from 500 MiB to over 10 GiB in two to three days (#3892)
- NATS: #8795 a work-queue consumer skipped thousands of messages in 2.15.0, fixed in 2.15.1; open #8789 an R1 consumer ignores acknowledgements after a stall, #8738 R3 followers loop on snapshot replay near 1,400 msg/s, #8485 memory grows with dedup cardinality
- Kafka: KAFKA-21626 dropped acknowledgements, due in 4.4.1; open KAFKA-21315 a partition stops delivering, KAFKA-21356 slow share fetch with a dead-letter topic
- RabbitMQ open #16652 at-least-once dead-lettering stranded; Iggy open #4853 a lagging group fills the disk and stops the server
- Published throughput: River about 46,000 jobs/s burning down a million no-op jobs on an 8-core M2 Air; Graphile Worker about 183,000 jobs/s on an i9-14900K with database and tests on one machine (`performance.md:10-12`); Hatchet 2,000 runs/s at 83% CPU on RDS m7g.2xlarge with engine v0.55.26; pg-boss cites outside figures alone

## [11]-[DEMAND]

What users ask for, by reactions or votes on each tracker read:

| [INDEX] | [ASK]                     | [EVIDENCE]                                                                                           |
| :-----: | :------------------------ | :--------------------------------------------------------------------------------------------------- |
|  [01]   | Waits on outside work     | temporal#680, 76, the top open Temporal issue; Trigger.dev board event triggers 72; pgflow #660 open |
|  [02]   | Rate limits and throttles | Trigger.dev board 152; restate#3291, 16; hatchet#4237, 8; Procrastinate #1674 open                   |
|  [03]   | Self-hosted workers       | Trigger.dev board 189, planned                                                                       |
|  [04]   | Pause and resume          | temporal#3006, 69, shipped 2026-11-19                                                                |
|  [05]   | Priority and fairness     | temporal#1507, 55, shipped 2026-11-12; pgmq #202, 4, open                                            |
|  [06]   | Cron                      | Solid Queue #104, 50, shipped                                                                        |
|  [07]   | Batches                   | Solid Queue #87, 31, shipped; Hatchet #3577, 6, shipped                                              |
|  [08]   | Unique jobs and dedup     | Solid Queue #105 and #176, 19 each; Hatchet #666, 8, shipped; vercel/workflow#85, 12                 |
|  [09]   | Heartbeat and groups      | pg-boss #436 and #446, 14 each, shipped                                                              |
|  [10]   | Workflows on a queue      | Procrastinate #1198, 4, open; pg-boss discussion #717, 3                                             |
|  [11]   | Transactional enqueue     | Hatchet #3565, closed not planned                                                                    |
|  [12]   | SDK languages             | Hatchet discussion #436 as section 07; restate#1677 C#, 15; Rust asks 0 to 4 on every tracker        |

- `research/coverage.md` counts, across its ten companies, a queue in all ten, durable steps in seven, outbound webhooks in seven, payment webhooks in seven, and inbound webhooks in six (`coverage.md:125`, `:153`, `:154`, `:156`, `:159`)
- Hatchet and Trigger.dev publish roadmaps; Temporal, Restate, and DBOS publish none found, and Inngest's renders in a browser alone

## [12]-[RUNS]

Setup of every PostgreSQL run: `zq:19`, an image of `postgres:19-trixie` (19.0-2.pgdg13+1, arm64) with pgmq 1.13.2 as an extension, at 2 CPUs and 2 GB with `shared_buffers = 512MB` and every other setting the image's own, `synchronous_commit = on` and autovacuum at its one-minute naptime included; pgbench 19.0 in a second container at 2 CPUs on one Docker network. A message is `{"id": 1, "kind": "resize"}` with a `traceparent` header. A send is one statement in its own transaction. A consumer reads 16 by `pgmq.read(…, 30, 16)` and completes them in one statement that moves rows matching `msg_id` and `read_ct` into `a_jobs`, decision [303]'s form; the table it is compared with (`own`) holds a state, an attempt, and a `uuidv7()` lease, claims by `UPDATE … WHERE id IN (SELECT … FOR UPDATE SKIP LOCKED LIMIT 16)` over a partial index of waiting rows, and completes by an update matching id and lease, keeping finished rows as River does. A consumer that reads nothing sleeps 50 ms, which bounds the p99 of wait near 50 ms. Wait is read time less enqueue time, from the rows.

### [12.1]-[PACED]

Eight producers paced to a rate and four consumers, 60 s:

| [INDEX] | [STORE]                                          | [RATE] | [SENT_PER_S] | [SEND_P50] | [SEND_P99] | [WORKED] | [WAIT_P50] | [WAIT_P99] |
| :-----: | :----------------------------------------------- | -----: | -----------: | ---------: | ---------: | -------: | ---------: | ---------: |
|  [01]   | pgmq                                             |  2,000 |        2,004 |    0.38 ms |    21.6 ms |  120,191 |     6.9 ms |    48.6 ms |
|  [02]   | pgmq                                             |  5,000 |        3,463 |    0.50 ms |    20.1 ms |  208,026 |     3.1 ms |    46.7 ms |
|  [03]   | `own`                                            |  2,000 |        2,000 |    0.59 ms |    17.6 ms |  119,920 |     4.8 ms |    47.6 ms |
|  [04]   | `own`                                            |  5,000 |        4,506 |    0.29 ms |     6.7 ms |  279,096 |     1.6 ms |    45.7 ms |
|  [05]   | pgmq, `synchronous_commit = off` for sends, 30 s |  5,000 |        5,017 |    0.10 ms |     2.2 ms |  150,281 |    20.6 ms |    49.2 ms |

- Rows [02] and [04] fell short of their rate: eight producers each waiting on a commit's flush bound sends near 3,500 to 4,500 a second on this guest's disk, and row [05], with no flush wait, reached the rate
- Every run's maximum send latency reached 0.4 to 8 s at moments, the guest's disk stalling all sessions at once
- One message per read with eight consumers gave 580 to 1,597 completed reads a second across 30 s runs at 2,000 sends a second, where sixteen per read kept up in every row

### [12.2]-[CEILING]

Unpaced, two producers of 500 per statement and four consumers of 500, 30 s, against River's own benchmark on the same server:

| [INDEX] | [STORE]                                  | [SENT_PER_S] | [WORKED_PER_S] |
| :-----: | :--------------------------------------- | -----------: | -------------: |
|  [01]   | pgmq, `send_batch` and fenced move       |       55,600 |         26,750 |
|  [02]   | `own`                                    |      120,000 |         51,950 |
|  [03]   | River `river bench`, 60 s                |       34,330 |         33,118 |
|  [04]   | River `river bench -n 200000`, burn-down |            — |         56,881 |

- `river bench` of `cmd/river@v0.51.2`, built for linux/arm64 with Go 1.27.4 and run in the client container, inserts in batches of 5,000 (`riverbench/river_bench.go:328`) to 2,000 workers (`:112`) and completes in batches every 50 ms; PostgreSQL ran at 195% CPU and 797 MiB during it
- Rows [01] and [02] left 865,500 and 2,044,500 messages waiting: producers outran consumers in both

### [12.3]-[LONG_TRANSACTION]

Paced at 2,000 a second for 120 s with and without one session holding a `REPEATABLE READ` snapshot open from the start, sampled every 20 s:

| [INDEX] | [STORE] | [HELD] | [READS_PER_S] | [DEAD_ROWS_LAST] | [SIZE_LAST] | [WAITING_LAST] | [WAIT_P50] | [WAIT_P99] |
| :-----: | :------ | :----- | :------------ | ---------------: | ----------: | -------------: | ---------: | ---------: |
|  [01]   | pgmq    | No     | 268 to 321    |           52,301 |       27 MB |              2 |     9.0 ms |    48.5 ms |
|  [02]   | pgmq    | Yes    | 410, then 50  |          345,946 |       98 MB |         67,301 |     132 ms |     32.3 s |
|  [03]   | `own`   | No     | 237 to 273    |           72,990 |       85 MB |             43 |    12.4 ms |    49.0 ms |
|  [04]   | `own`   | Yes    | 221, then 55  |          346,830 |      138 MB |         66,668 |     283 ms |     31.1 s |

- Reads are batches of up to 16; with the snapshot held, batches a second fell at every sample (410, 194, 107, 80, 54, 50 for pgmq) while sends held 2,000, and the backlog grew from the third sample on
- Without it, autovacuum cleared dead rows between samples (pgmq 42,000 to 200,000), and the backlog stayed under 100
- Both tables fell alike, so neither pgmq's move into an archive nor an update in place escapes a held horizon while its read scans from the oldest row; `research/queue-model.md` section 03.4 measured the same horizon on one read, and PgQue's rotation by `TRUNCATE` (`research/queue-alternatives.md` section 05) removes dead rows with no vacuum
- Under a 140 s held snapshot plain pgmq fell to 35 batches a second with 135,293 waiting and a p99 wait of 52.3 s
- Same table read with `msg_id >= <floor>` held 279 to 294 batches a second, a backlog of 5 to 76, and a p99 wait of 48.4 ms, every message archived
- Floor sits in a sequence, and a ticker advances it to the first live id once every transaction older than its tick has ended
- Dead rows still grew to 561,053 under the floor
- Cursor over an insert-only log, PgQ's form, held 201 to 204 batches a second with 0 dead rows

### [12.4]-[VALKEY_STREAM]

Valkey 9.2.0 at 2 CPUs with `appendonly yes`, `appendfsync everysec`, `maxmemory 1gb`, `maxmemory-policy noeviction`, and `save ""`; eight producers in Python 3 with `redis` 6.1.0 and hiredis, each `XADD jobs MINID ~ <now − 7 days> * payload … headers …` one command, and one consumer of decision [311]'s form reading `COUNT 16 BLOCK 1000` and acknowledging by `XACKDEL … ACKED`, 30 s:

| [INDEX] | [RATE] | [SENT_PER_S] | [SEND_P50] | [SEND_P99] | [WORKED] | [WAIT_P50] | [WAIT_P99] | [LEFT] |
| :-----: | -----: | -----------: | ---------: | ---------: | -------: | ---------: | ---------: | -----: |
|  [01]   |  2,000 |        2,000 |    0.11 ms |     5.1 ms |   60,008 |     0.4 ms |     9.5 ms |      0 |
|  [02]   |  5,000 |        5,000 |    0.08 ms |     3.5 ms |  150,008 |     0.7 ms |   227.7 ms |      0 |

- `used_memory` stayed at 1.36 MB, since `XACKDEL … ACKED` removed each entry its one group acknowledged, and the server held 4.6 MiB
- `appendfsync everysec` loses up to a second of acknowledged sends on a crash, the durability class of row [05] of section 12.1, where every other PostgreSQL row loses none

## [13]-[ARRANGEMENTS]

What each arrangement makes a consumer write and this repository maintain, from the sections above:

| [INDEX] | [ARRANGEMENT]                                 | [CONSUMER_WRITES]                                                               | [REPOSITORY_MAINTAINS]                                                                                                 | [LOST]                                                                                           |
| :-----: | :-------------------------------------------- | :------------------------------------------------------------------------------ | :--------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------- |
|  [01]   | Own core over pgmq, Valkey, and memory, today | `worker`, `send`, `schedule`, `stream`; a webhook route and an outbox by hand   | Core, four bindings, pgmq plus four pieces of own SQL (decision [122]), a stream store, and refusals per store         | Steps, waits, limits per key, priority, webhooks; `key` and `delay` on a stream (decision [313]) |
|  [02]   | Own core over one SQL schema on PostgreSQL 19 | Same, with steps, sleeps, and waits inside a handler, and a webhook as a source | Core, four bindings, one SQL schema with tasks, runs, checkpoints, waits, and keys, as Absurd's 3,158-line file shapes | A store outside PostgreSQL; a held horizon slows every queue of its database                     |
|  [03]   | Client of Hatchet                             | Hatchet's task and workflow model through this library                          | Wrappers over its TypeScript and Python SDKs, and C# and Rust clients over its gRPC protocol                           | Send in the sender's transaction; a second server; dedup of webhooks                             |
|  [04]   | Client of Temporal                            | Deterministic workflow code and activities                                      | Wrappers over four official SDKs                                                                                       | Send in the sender's transaction; a multi-service server; history limits                         |
|  [05]   | Client of DBOS                                | Workflow and step functions over its system database                            | Wrappers over TypeScript, Python, and Rust libraries, and a C# library of its own                                      | Suspension during `sleep` and `recv` without `dbos-enterprise`                                   |
|  [06]   | Own core over PostgreSQL and a broker         | Same as [02], and a store choice per source                                     | Row [02] and a broker store with its own leases, dead place, and refusals                                              | A send in the sender's transaction on the broker side; one restore point                         |

- Every PostgreSQL arrangement keeps a send inside the sender's own transaction, and every broker and hosted queue of sections 04 and 05 needs an outbox for it
- Absurd's SQL holds no delay at send, no priority, and no rate limit (`research/queue-alternatives.md` section 02), and its SDKs are TypeScript, Python, and Go
- NATS JetStream holds every promise of `research/worker-contract.md` section 01 but a dead place and a send in a database transaction (section 04)

## [14]-[CONTRADICTIONS]

| [INDEX] | [LINE]                                                                            | [SAYS]                                                                | [FACT]                                                                                                                                      |
| :-----: | :-------------------------------------------------------------------------------- | :-------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `SHAPE.md:550`, `DESIGN.md:990`                                                   | No source listens for HTTP, and no worker library read has a listener | Hatchet and Trigger.dev verify and turn inbound webhooks into work (section 06); `BRIEF.md:306` decision [72] has no app verify one by hand |
|  [02]   | `SHAPE.md:551`                                                                    | Durable multi-step work is outside the first build                    | `BRIEF.md:181` lists background work with durable steps among first-year categories, and seven of ten companies need it (section 11)        |
|  [03]   | `BRIEF.md:154`                                                                    | Temporal stops at durable workflows alone                             | Temporal 1.32.0 made standalone activities generally available, a job queue with a delayed start (section 03)                               |
|  [04]   | `research/packaging-and-workers.md:204`                                           | Kafka share groups plan a dead-letter queue and hold none             | Kafka 4.4.0 ships one by KIP-1191 under `share.version=2` (section 04)                                                                      |
|  [05]   | `research/queue-alternatives.md` section 07, `research/postgres-19.md` section 08 | Oban `v2.24.0`, crate `graphile_worker` 0.14.2, pgflow 0.17.2         | Newest are `v2.24.2`, 0.15.0, and 0.18.0 (section 01)                                                                                       |
|  [06]   | `research/postgres-19.md` section 02 [06]                                         | 19 wakes only listening backends                                      | A committing transaction that issued `NOTIFY` still takes a lock on "database 0" until after commit (section 10)                            |

## [15]-[UNVERIFIED]

- Unverified: each run on a Linux machine of a vendor, where disk flushes differ from the Colima guest's; the same scripts on one rented 2 vCPU machine settle it
- Unverified: Hatchet, Restate, Inngest, Temporal, and NATS under load on this Mac, since only idle memory was read; one paced run of 2,000 a second through each settles it
- Unverified: Temporal over PostgreSQL in production form, since its dev server ran on SQLite
- Unverified: pgmq with `pg_partman` partitions and PgQue under a held snapshot, which section 12.3's script with those stores settles
- Unverified: how Hatchet enqueues each cron slot once across engines; its ticker under `internal/services` at `v0.120.24` settles it
- Unverified: River Pro, Oban Pro, and Graphile Worker Pro beyond their public pages, since their source is private
- Unverified: whether River fences the old holder of a rescued job; `rg -n attempt internal/dbsqlc/river_job.sql` at `v0.51.2` settles it
- Unverified: Solid Queue, Hatchet, pgflow, River, and Oban on PostgreSQL 19.0 beyond hatchet-lite's migrations and `river migrate-up`, which both ran on 19.0 here
- Unverified: Cloudflare Workflows' answer to a duplicate instance id, its child workflows, and its versioning
- Unverified: DBOS payload limits, Inngest's roadmap, and Svix Bridge 1.103.0's verifiers
- Unverified: the NATS `@at` schedule's furthest time, which a header far ahead settles
- Unverified: Valkey's resident memory under sustained load of a stream many groups read, since section 12.4 ran one group
