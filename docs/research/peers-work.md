# [PEERS_WORK]

Peer inventory for background work, daemons, lifetimes, and integrations, under the owner's ruling of 2026-11-29: Zirbana mines each peer for how it does the job (data model, lease, retry, and step algorithms, supervision model, failure modes) from its source and documents, then builds its own form in Rust that takes the best of each, and runs or calls a peer as itself only where the peer is a system or vendor (a substrate). Repository facts (license, newest release and its date, archive state, last push) were read on 2026-11-29 from GitHub's GraphQL API for every repository a row names, a tag newer than the newest release given as the tag. Rows marked `†` state a mechanism this round did not read in source or a dated page: each is unresolved until the mining pass reads the paths its row names. Rows marked `‡` carry facts this repository's research read at the project's tag on 2026-11-24 and 2026-11-25. Built code was read at `HEAD` `bd79ef3`. This file decides nothing.

## [01]-[CLAIM]

Workers and daemons are what the owner named as covered by no peer. Tested against every peer below:
- Workers are covered: Temporal, Restate, Hatchet, DBOS, Inngest, Trigger.dev, Windmill, and duroxide each run background work
  - Each runs work with retries, timers, and durable steps
  - Temporal and Restate each bind one Rust core under many language SDKs
- Daemons are covered:
  - Homebrew's `service do` block renders one declaration into a launchd property list on a Mac and a systemd unit on Linux (`Library/Homebrew/service.rb` beside `Library/Homebrew/services/system/systemctl.rb`)
  - `home-manager` renders launchd agents and systemd user units from one Nix module set †
  - `service-manager` (Rust) and `kardianos/service` (Go †) install one program under either supervisor
- What no peer covers is narrower, stated per category in sections 02.3 and 03.3:
  - Background work: a send that joins the sender's own database transaction from Node, Python, .NET, and Rust through one core
    - No server beyond PostgreSQL, and transfer between databases by receipt
  - Daemons: one daemon value applied to remote machines over SSH
    - Drift read by bytes, refusals per supervisor, a ready gate, and per-daemon log rotation on both supervisors

## [02]-[BACKGROUND_WORK]

### [02.1]-[INVENTORY]

`Core` states whether one core serves more than one language SDK; `PG` whether PostgreSQL is its only store:

| [INDEX] | [PEER]                             | [COVERS]                                                |
| :-----: | :--------------------------------- | :------------------------------------------------------ |
|  [01]   | Temporal                           | Durable workflows, standalone activities as a job queue |
|  [02]   | Restate                            | Durable handlers, journal, virtual objects, awakeables  |
|  [03]   | Inngest                            | Step functions, waits, flow control by key              |
|  [04]   | Hatchet                            | Tasks, DAGs, durable tasks, concurrency and rate keys   |
|  [05]   | DBOS Transact                      | Workflows and steps checkpointed in the app's database  |
|  [06]   | Trigger.dev                        | Tasks, waits, tokens, 123 webhook sources               |
|  [07]   | Windmill                           | Scripts and flows as jobs, workers by tag               |
|  [08]   | Absurd                             | Durable tasks, steps, events in one SQL file            |
|  [09]   | `pgmq`                             | Visibility-timeout queue                                |
|  [10]   | `pgflow`                           | Static DAG flows over pgmq                              |
|  [11]   | River                              | Job queue, unique jobs, periodic jobs                   |
|  [12]   | Graphile Worker                    | Job queue, cron, `add_job` in SQL                       |
|  [13]   | Oban                               | Job queue, cron, pruning, peers                         |
|  [14]   | `pg-boss`                          | Job queue, schedules, pub/sub, groups                   |
|  [15]   | Procrastinate                      | Job queue, locks, periodic tasks                        |
|  [16]   | PgQueuer                           | Job queue with `LISTEN`                                 |
|  [17]   | Solid Queue, GoodJob               | Active Job backends                                     |
|  [18]   | `duroxide`                         | Embeddable durable orchestrations in Rust               |
|  [19]   | Apalis                             | Job processing on tower services                        |
|  [20]   | Underway, Fang                     | PostgreSQL jobs in Rust                                 |
|  [21]   | Golem                              | Durable WASM workers                                    |
|  [22]   | Obelisk                            | Durable WASM workflows and activities                   |
|  [23]   | Resonate                           | Durable promises                                        |
|  [24]   | Rivet                              | Actors with state, schedules, workflows                 |
|  [25]   | BullMQ                             | Job queue, flows, rate groups, schedulers               |
|  [26]   | Celery, Dramatiq, Taskiq           | Python task queues over brokers                         |
|  [27]   | Sidekiq, Faktory                   | Ruby jobs on Redis; language-neutral job server         |
|  [28]   | Asynq                              | Go jobs on Redis                                        |
|  [29]   | Hangfire, Wolverine, Elsa          | .NET jobs, messaging with outbox, workflows             |
|  [30]   | Dapr Workflow                      | Workflows over a sidecar, actor reminders               |
|  [31]   | Durable Task Framework             | Orchestrations by replay                                |
|  [32]   | Cadence, Conductor, LittleHorse    | Workflow servers                                        |
|  [33]   | Airflow, Prefect, Kestra, Argo     | Pipeline and data orchestration                         |
|  [34]   | Vercel Workflow                    | `"use step"` workflows                                  |
|  [35]   | Effect Workflow †, Convex Workflow | Workflows in a TypeScript runtime                       |
|  [36]   | Cloudflare Workflows and Queues    | Steps, sleeps to 365 days, events; queues               |
|  [37]   | AWS Step Functions, SQS            | State machines, Standard and Express; queues            |
|  [38]   | Upstash QStash and Workflow        | HTTP push queue, schedules, workflows                   |
|  [39]   | Encore Pub/Sub and cron            | Topics, subscriptions, cron in app code                 |
|  [40]   | Aspire                             | App model: projects, executables, containers            |
|  [41]   | NATS JetStream                     | Streams, work queues, schedules                         |

Form of each peer:

| [INDEX] | [PEER]                             | [FORM]                                     |
| :-----: | :--------------------------------- | :----------------------------------------- |
|  [01]   | Temporal                           | Go server; Rust core `temporalio/sdk-rust` |
|  [02]   | Restate                            | Rust server on RocksDB; Rust shared core   |
|  [03]   | Inngest                            | Go server, SQLite or PostgreSQL            |
|  [04]   | Hatchet                            | Go engine over PostgreSQL                  |
|  [05]   | DBOS Transact                      | Library in the app process                 |
|  [06]   | Trigger.dev                        | Nine services                              |
|  [07]   | Windmill                           | Rust server and workers over PostgreSQL    |
|  [08]   | Absurd                             | SQL in PostgreSQL, thin SDKs               |
|  [09]   | `pgmq`                             | PostgreSQL extension or SQL                |
|  [10]   | `pgflow`                           | SQL and an edge worker                     |
|  [11]   | River                              | Go library, tables in the app's database   |
|  [12]   | Graphile Worker                    | Node library, schema `graphile_worker`     |
|  [13]   | Oban                               | Elixir library; Python port                |
|  [14]   | `pg-boss`                          | Node library                               |
|  [15]   | Procrastinate                      | Python library                             |
|  [16]   | PgQueuer                           | Python library                             |
|  [17]   | Solid Queue, GoodJob               | Ruby libraries                             |
|  [18]   | `duroxide`                         | Rust crate, `Provider` trait               |
|  [19]   | Apalis                             | Rust crates; backends in own repositories  |
|  [20]   | Underway, Fang                     | Rust crates                                |
|  [21]   | Golem                              | Rust server                                |
|  [22]   | Obelisk                            | Rust binary on SQLite or PostgreSQL        |
|  [23]   | Resonate                           | Go server                                  |
|  [24]   | Rivet                              | Rust engine                                |
|  [25]   | BullMQ                             | Redis Lua scripts under SDKs               |
|  [26]   | Celery, Dramatiq, Taskiq           | Python libraries                           |
|  [27]   | Sidekiq, Faktory                   | Ruby library; Go server                    |
|  [28]   | Asynq                              | Go library                                 |
|  [29]   | Hangfire, Wolverine, Elsa          | .NET libraries                             |
|  [30]   | Dapr Workflow                      | Go sidecar; `durabletask-go`               |
|  [31]   | Durable Task Framework             | .NET library                               |
|  [32]   | Cadence, Conductor, LittleHorse    | Go; Java; Java servers                     |
|  [33]   | Airflow, Prefect, Kestra, Argo     | Python; Python; Java; Kubernetes           |
|  [34]   | Vercel Workflow                    | TypeScript library, worlds                 |
|  [35]   | Effect Workflow †, Convex Workflow | TypeScript libraries                       |
|  [36]   | Cloudflare Workflows and Queues    | Hosted                                     |
|  [37]   | AWS Step Functions, SQS            | Hosted                                     |
|  [38]   | Upstash QStash and Workflow        | Hosted                                     |
|  [39]   | Encore Pub/Sub and cron            | Go and TypeScript framework                |
|  [40]   | Aspire                             | .NET app host                              |
|  [41]   | NATS JetStream                     | Go server                                  |

License and activity of each peer:

| [INDEX] | [PEER]                             | [LICENSE]                                               | [ACTIVITY]                       |
| :-----: | :--------------------------------- | :------------------------------------------------------ | :------------------------------- |
|  [01]   | Temporal                           | MIT                                                     | Maintained                       |
|  [02]   | Restate                            | Server BSL 1.1; shared core and SDKs MIT                | Maintained                       |
|  [03]   | Inngest                            | SSPL 1.0, Apache-2.0 after 3 years                      | Maintained                       |
|  [04]   | Hatchet                            | MIT                                                     | Maintained                       |
|  [05]   | DBOS Transact                      | MIT; `dbos-enterprise` proprietary                      | Maintained                       |
|  [06]   | Trigger.dev                        | Apache-2.0; SDK MIT                                     | Maintained                       |
|  [07]   | Windmill                           | Apache-2.0 and other licenses by file, EE proprietary † | Maintained, releases daily       |
|  [08]   | Absurd                             | Apache-2.0                                              | Maintained, last push 2026-11-08 |
|  [09]   | `pgmq`                             | PostgreSQL                                              | Maintained                       |
|  [10]   | `pgflow`                           | Apache-2.0                                              | Maintained                       |
|  [11]   | River                              | MPL-2.0; Pro paid                                       | Maintained                       |
|  [12]   | Graphile Worker                    | MIT; Pro closed                                         | Maintained                       |
|  [13]   | Oban                               | Apache-2.0; Pro paid                                    | Maintained                       |
|  [14]   | `pg-boss`                          | MIT                                                     | Maintained                       |
|  [15]   | Procrastinate                      | MIT                                                     | Maintained                       |
|  [16]   | PgQueuer                           | MIT                                                     | Maintained                       |
|  [17]   | Solid Queue, GoodJob               | MIT                                                     | Maintained                       |
|  [18]   | `duroxide`                         | MIT                                                     | Maintained by Microsoft, preview |
|  [19]   | Apalis                             | MIT                                                     | Maintained                       |
|  [20]   | Underway, Fang                     | Apache-2.0; MIT                                         | Slow                             |
|  [21]   | Golem                              | BSL 1.1                                                 | Maintained                       |
|  [22]   | Obelisk                            | AGPL-3.0                                                | Maintained                       |
|  [23]   | Resonate                           | Apache-2.0                                              | Slowing: no release since June   |
|  [24]   | Rivet                              | Apache-2.0                                              | Maintained                       |
|  [25]   | BullMQ                             | MIT                                                     | Maintained                       |
|  [26]   | Celery, Dramatiq, Taskiq           | BSD-style; LGPL-3.0; MIT                                | Maintained                       |
|  [27]   | Sidekiq, Faktory                   | LGPL-3.0 † with paid tiers; AGPL-3.0                    | Maintained                       |
|  [28]   | Asynq                              | MIT                                                     | Slow                             |
|  [29]   | Hangfire, Wolverine, Elsa          | Unresolved; MIT; MIT                                    | Maintained                       |
|  [30]   | Dapr Workflow                      | Apache-2.0                                              | Maintained                       |
|  [31]   | Durable Task Framework             | MIT                                                     | Maintained                       |
|  [32]   | Cadence, Conductor, LittleHorse    | Apache-2.0; Apache-2.0; AGPL-3.0                        | Maintained                       |
|  [33]   | Airflow, Prefect, Kestra, Argo     | Apache-2.0 each                                         | Maintained                       |
|  [34]   | Vercel Workflow                    | Apache-2.0                                              | Maintained                       |
|  [35]   | Effect Workflow †, Convex Workflow | MIT; Apache-2.0                                         | Maintained                       |
|  [36]   | Cloudflare Workflows and Queues    | Proprietary                                             | Maintained                       |
|  [37]   | AWS Step Functions, SQS            | Proprietary                                             | Maintained                       |
|  [38]   | Upstash QStash and Workflow        | Proprietary; SDK MIT                                    | Maintained                       |
|  [39]   | Encore Pub/Sub and cron            | MPL-2.0                                                 | Maintained                       |
|  [40]   | Aspire                             | MIT                                                     | Maintained                       |
|  [41]   | NATS JetStream                     | Apache-2.0                                              | Maintained                       |

Core of each peer:

| [INDEX] | [PEER]                             | [CORE]                                                            |
| :-----: | :--------------------------------- | :---------------------------------------------------------------- |
|  [01]   | Temporal                           | Rust core under TypeScript, Python, .NET, Ruby; Go and Java apart |
|  [02]   | Restate                            | Rust core shipped as WASM under every SDK, Java from 2026-07      |
|  [03]   | Inngest                            | No: SDK per language                                              |
|  [04]   | Hatchet                            | No: SDK per language                                              |
|  [05]   | DBOS Transact                      | No: a library per language                                        |
|  [06]   | Trigger.dev                        | No                                                                |
|  [07]   | Windmill                           | No: scripts in many languages run by Rust workers                 |
|  [08]   | Absurd                             | SQL is the core; SDKs TypeScript, Python, Go                      |
|  [09]   | `pgmq`                             | SQL is the core                                                   |
|  [10]   | `pgflow`                           | SQL                                                               |
|  [11]   | River                              | No; clients for Ruby, Java, JS, Python, Rust ‡                    |
|  [12]   | Graphile Worker                    | SQL `add_job` serves any language                                 |
|  [13]   | Oban                               | No                                                                |
|  [14]   | `pg-boss`                          | No                                                                |
|  [15]   | Procrastinate                      | No                                                                |
|  [16]   | PgQueuer                           | No                                                                |
|  [17]   | Solid Queue, GoodJob               | No                                                                |
|  [18]   | `duroxide`                         | Rust alone                                                        |
|  [19]   | Apalis                             | Rust alone                                                        |
|  [20]   | Underway, Fang                     | Rust alone                                                        |
|  [21]   | Golem                              | WASM components from more than one language                       |
|  [22]   | Obelisk                            | WASM components                                                   |
|  [23]   | Resonate                           | SDK per language                                                  |
|  [24]   | Rivet                              | TypeScript-first                                                  |
|  [25]   | BullMQ                             | Lua in Redis under Node, Python, Elixir, PHP, .NET                |
|  [26]   | Celery, Dramatiq, Taskiq           | No                                                                |
|  [27]   | Sidekiq, Faktory                   | Faktory: one server, a client per language                        |
|  [28]   | Asynq                              | No                                                                |
|  [29]   | Hangfire, Wolverine, Elsa          | No                                                                |
|  [30]   | Dapr Workflow                      | Sidecar under SDKs                                                |
|  [31]   | Durable Task Framework             | Protocol shared with Dapr                                         |
|  [32]   | Cadence, Conductor, LittleHorse    | Server under SDKs                                                 |
|  [33]   | Airflow, Prefect, Kestra, Argo     | Server under SDKs                                                 |
|  [34]   | Vercel Workflow                    | TypeScript alone                                                  |
|  [35]   | Effect Workflow †, Convex Workflow | TypeScript alone                                                  |
|  [36]   | Cloudflare Workflows and Queues    | Workers alone                                                     |
|  [37]   | AWS Step Functions, SQS            | Any AWS SDK                                                       |
|  [38]   | Upstash QStash and Workflow        | HTTP                                                              |
|  [39]   | Encore Pub/Sub and cron            | Its framework                                                     |
|  [40]   | Aspire                             | .NET app host †                                                   |
|  [41]   | NATS JetStream                     | Server under clients                                              |

PostgreSQL store of each peer:

| [INDEX] | [PEER]                             | [PG]                                                 |
| :-----: | :--------------------------------- | :--------------------------------------------------- |
|  [01]   | Temporal                           | No: SQL or SQLite ‡                                  |
|  [02]   | Restate                            | No: own log store                                    |
|  [03]   | Inngest                            | No                                                   |
|  [04]   | Hatchet                            | Yes                                                  |
|  [05]   | DBOS Transact                      | Yes                                                  |
|  [06]   | Trigger.dev                        | No: also Redis, ClickHouse                           |
|  [07]   | Windmill                           | Yes                                                  |
|  [08]   | Absurd                             | Yes                                                  |
|  [09]   | `pgmq`                             | Yes                                                  |
|  [10]   | `pgflow`                           | Yes, Supabase first                                  |
|  [11]   | River                              | Yes                                                  |
|  [12]   | Graphile Worker                    | Yes                                                  |
|  [13]   | Oban                               | Yes                                                  |
|  [14]   | `pg-boss`                          | Yes                                                  |
|  [15]   | Procrastinate                      | Yes                                                  |
|  [16]   | PgQueuer                           | Yes                                                  |
|  [17]   | Solid Queue, GoodJob               | GoodJob yes; Solid Queue unresolved                  |
|  [18]   | `duroxide`                         | No: SQLite built in, PostgreSQL provider             |
|  [19]   | Apalis                             | No: postgres, sqlite, mysql, redis, amqp, nats, pgmq |
|  [20]   | Underway, Fang                     | Yes                                                  |
|  [21]   | Golem                              | No                                                   |
|  [22]   | Obelisk                            | No                                                   |
|  [23]   | Resonate                           | No                                                   |
|  [24]   | Rivet                              | No                                                   |
|  [25]   | BullMQ                             | No: Redis                                            |
|  [26]   | Celery, Dramatiq, Taskiq           | No: brokers                                          |
|  [27]   | Sidekiq, Faktory                   | No                                                   |
|  [28]   | Asynq                              | No                                                   |
|  [29]   | Hangfire, Wolverine, Elsa          | No: more than one store                              |
|  [30]   | Dapr Workflow                      | No: state stores                                     |
|  [31]   | Durable Task Framework             | No                                                   |
|  [32]   | Cadence, Conductor, LittleHorse    | No                                                   |
|  [33]   | Airflow, Prefect, Kestra, Argo     | No                                                   |
|  [34]   | Vercel Workflow                    | PostgreSQL world on Graphile Worker                  |
|  [35]   | Effect Workflow †, Convex Workflow | No                                                   |
|  [36]   | Cloudflare Workflows and Queues    | No                                                   |
|  [37]   | AWS Step Functions, SQS            | No                                                   |
|  [38]   | Upstash QStash and Workflow        | No                                                   |
|  [39]   | Encore Pub/Sub and cron            | No                                                   |
|  [40]   | Aspire                             | No                                                   |
|  [41]   | NATS JetStream                     | No                                                   |

Newest release of each peer:
- [01]: Temporal — Server `v1.32.2` 2026-11-02, `v1.33.0` RC tag 2026-11-28; Rust `v1.3.0`, core `core-v0.12.0` 2026-11-23
- [02]: Restate — `v1.8.1-hotfix.3` 2026-11-20; shared core tag `v8.7.3`
- [03]: Inngest — `v1.53.0` 2026-11-12, tag `v1.54.0` 2026-11-20
- [04]: Hatchet — `v0.120.24` 2026-11-23, tag `v0.121.2` 2026-11-26
- [05]: DBOS Transact — Python `3.7.0`, TypeScript `v5.7` 2026-11-24; Rust `v0.6.0` 2026-11-10 (pre)
- [06]: Trigger.dev — `v4.8.10` 2026-11-23
- [07]: Windmill — `v1.891.0` 2026-11-29
- [08]: Absurd — `0.5.1` 2026-10-20
- [09]: `pgmq` — `v1.13.2` 2026-11-18
- [10]: `pgflow` — `0.18.0` 2026-11-24
- [11]: River — `v0.51.2` 2026-11-09
- [12]: Graphile Worker — `v0.18.0` 2026-09-08; Rust port `graphile_worker-v0.15.0` 2026-11-24
- [13]: Oban — Tag `v2.24.2` 2026-10-14; `oban-py` `v0.8.0` 2026-11-16
- [14]: `pg-boss` — `12.40.0` 2026-11-25
- [15]: Procrastinate — `3.12.0` 2026-11-19
- [16]: PgQueuer — `v2.2.0` 2026-11-27
- [17]: Solid Queue, GoodJob — Solid Queue `v1.7.2` 2026-11-03; GoodJob `v4.24.1` 2026-11-03
- [18]: `duroxide` — `v0.2.0` 2026-11-19, tag `v0.2.1` 2026-11-26; `duroxide-pg` beside
- [19]: Apalis — `v1.3.0` 2026-11-28
- [20]: Underway, Fang — Underway `v0.2.0` 2025-07-16; Fang `0.11.0` 2026-07-02
- [21]: Golem — `v1.6.4` 2026-11-25
- [22]: Obelisk — `v0.43.0-rc.20` 2026-11-24 (pre)
- [23]: Resonate — `v0.9.8` 2026-06-04
- [24]: Rivet — `v2.3.34` 2026-11-24, `v3.1.2-rc.9` 2026-11-26 (pre)
- [25]: BullMQ — Python `vpy3.7.0`, .NET `vnet1.4.0`, PHP, Elixir 2026-11-26
- [26]: Celery, Dramatiq, Taskiq — Celery `v5.7.0` 2026-11-05; Dramatiq `v2.2.1` 2026-09-02; Taskiq `0.13.0` 2026-09-26
- [27]: Sidekiq, Faktory — Sidekiq tag `v8.1.7` 2026-08-17; Faktory `v1.10.0` 2026-08-10
- [28]: Asynq — `v0.26.0` 2026-02-03
- [29]: Hangfire, Wolverine, Elsa — Hangfire `v1.8.25` 2026-08-28; Wolverine `V6.66.1` 2026-11-29; Elsa `3.10.3` 2026-11-26
- [30]: Dapr Workflow — `v1.19.2` 2026-11-19; `durabletask-go` `v0.16.0` 2026-11-06
- [31]: Durable Task Framework — `durabletask-dotnet` `v1.28.0` 2026-11-04
- [32]: Cadence, Conductor, LittleHorse — Cadence `v1.4.5` 2026-10-30; Conductor `v3.34.6-rc5` 2026-11-27; LittleHorse `v1.3.1` 2026-10-29
- [33]: Airflow, Prefect, Kestra, Argo — Airflow SDKs `1.0.0` 2026-11-13; Prefect `3.9.6.dev3`; Kestra `v2.0.13` 2026-11-24; Argo `v4.1.7` 2026-11-25
- [34]: Vercel Workflow — `workflow@5.8.0` 2026-11-24
- [35]: Effect Workflow †, Convex Workflow — `effect@4.1.7` 2026-11-27; Convex `v0.5.0` 2026-11-18
- [36]: Cloudflare Workflows and Queues — Hosted; per-workflow concurrency limit 2026-11-10
- [37]: AWS Step Functions, SQS — Hosted
- [38]: Upstash QStash and Workflow — `qstash-js` `v2.13.0` 2026-11-24
- [39]: Encore Pub/Sub and cron — `v1.58.10` 2026-11-23
- [40]: Aspire — `v17.0.0` 2026-11-18, repository now `microsoft/aspire`
- [41]: NATS JetStream — `v2.15.3` 2026-11-11 ‡; `v2.15.4-RC.1` 2026-11-27

- Temporal 1.32.0 of 2026-09 made Standalone Activities generally available, on by default, a job queue with no workflow around it
- Standalone Activities cannot yet start from a Schedule
- Restate's shared core is the client-side protocol state machine in Rust, shipped as WASM, under each SDK with a "usability layer" above it
- Java was the last SDK moved onto Restate's shared core in 2026-07
- Temporal's `sdk-core` now lives inside `temporalio/sdk-rust` (`crates/sdk-core`, `crates/sdk-core-c-bridge`), and `temporalio/sdk-core` redirects there
- Inngest's Connect (2025-06-20) lets a long-running worker dial out over persistent connections, with no inbound HTTP endpoint
- Encore's self-hosted image triggers no cron job and runs no migration: cron runs on Encore's cloud alone
- Aspire's containers and executables live with the app host's session unless `WithPersistentLifetime()`, and `WithExplicitStart()` defers a resource until started by hand

### [02.2]-[MINING]

| [INDEX] | [PEER]               | [MECHANISM]                                                                                               |
| :-----: | :------------------- | :-------------------------------------------------------------------------------------------------------- |
|  [01]   | Temporal             | Event history replayed through deterministic state machines; workers long-poll task queues                |
|  [02]   | Restate              | Journal per invocation in a partitioned log; I/O-free protocol state machine in each SDK                  |
|  [03]   | Inngest              | Rerun from the top, step results memoized by step id; flow control by CEL keys                            |
|  [04]   | Hatchet              | Engine assigns tasks to workers over gRPC from PostgreSQL queue tables, about 20 time-partitioned ‡       |
|  [05]   | DBOS Transact        | Workflow and step outputs checkpointed in a system database; recovery reruns from the last checkpoint     |
|  [06]   | Trigger.dev          | Runs locked to a deployed version; CRIU checkpoints in its cloud ‡                                        |
|  [07]   | Windmill             | Rust workers pull jobs from a PostgreSQL queue table by tag                                               |
|  [08]   | Absurd               | One SQL file: tasks, runs, checkpoints, events; first emission kept for later waiters ‡                   |
|  [09]   | `pgmq`               | Visibility timeout, fenced by `read_ct` ‡                                                                 |
|  [10]   | River                | `FOR UPDATE SKIP LOCKED` fetch, batched completion every 50 ms, leader-run maintenance ‡                  |
|  [11]   | Graphile Worker      | `add_job` SQL, local batch fetch shared across a worker's slots                                           |
|  [12]   | Oban                 | Jobs table, stager, peer leadership by table, plugins for pruning, cron, rescue                           |
|  [13]   | `pg-boss`            | Jobs table with groups and singleton slots; rebuilds bloated indexes and reports `xmin_horizon` ‡         |
|  [14]   | `duroxide`           | Durable Task Framework replay in plain async Rust over a `Provider` trait                                 |
|  [15]   | Apalis               | Tower services per job, backends as crates                                                                |
|  [16]   | BullMQ               | Every state change one Lua script in Redis, so every SDK shares one atomic core †                         |
|  [17]   | Sidekiq, Faktory     | Reliable fetch by list moves; Faktory one job server for every language †                                 |
|  [18]   | Dapr, Durable Task   | Replay of orchestration history; reminders through a scheduler service                                    |
|  [19]   | Golem, Obelisk       | WASM component state recorded and replayed by the host                                                    |
|  [20]   | Cloudflare Workflows | Step name as cache key; `waitForEvent` with a 24 h default timeout; 10,000 steps, up to 25,000            |
|  [21]   | AWS Step Functions   | Standard: exactly-once state transitions, history for 90 days; Express: at-least-once async, five minutes |
|  [22]   | QStash, SQS, Pub/Sub | Hosted push or pull queues, no database transaction ‡                                                     |
|  [23]   | Encore               | Topics and subscriptions declared in app code; infra config per environment                               |
|  [24]   | Aspire               | App host models projects and executables; DCP runs them for a session                                     |

Substrate of each peer:

| [INDEX] | [PEER]               | [SUBSTRATE]        |
| :-----: | :------------------- | :----------------- |
|  [01]   | Temporal             | No                 |
|  [02]   | Restate              | No                 |
|  [03]   | Inngest              | No                 |
|  [04]   | Hatchet              | No                 |
|  [05]   | DBOS Transact        | No                 |
|  [06]   | Trigger.dev          | No                 |
|  [07]   | Windmill             | No                 |
|  [08]   | Absurd               | No                 |
|  [09]   | `pgmq`               | No                 |
|  [10]   | River                | No                 |
|  [11]   | Graphile Worker      | No                 |
|  [12]   | Oban                 | No                 |
|  [13]   | `pg-boss`            | No                 |
|  [14]   | `duroxide`           | No                 |
|  [15]   | Apalis               | No                 |
|  [16]   | BullMQ               | No                 |
|  [17]   | Sidekiq, Faktory     | No                 |
|  [18]   | Dapr, Durable Task   | No                 |
|  [19]   | Golem, Obelisk       | No                 |
|  [20]   | Cloudflare Workflows | Yes, a vendor form |
|  [21]   | AWS Step Functions   | Yes, a vendor form |
|  [22]   | QStash, SQS, Pub/Sub | Yes, vendor forms  |
|  [23]   | Encore               | No                 |
|  [24]   | Aspire               | No                 |

Design worth mining of each peer:
- [01]: Temporal — Slot suppliers and the resource tuner (`crates/sdk-core/src/worker/{tuner,slot_supplier,slot_provider}.rs`), poll buffering (`pollers/poll_buffer.rs`)
  - Heartbeat throttling (`worker/activities/activity_heartbeat_manager.rs`), command state machines (`worker/workflow/machines/`)
  - Replay harness (`replay/`), C bridge (`crates/sdk-core-c-bridge`)
- [02]: Restate — Shared core state machine and its transitions (`restatedev/sdk-shared-core:src/vm/transitions/{journal,input,async_results}.rs`, `src/retries.rs`), invoker retry and fairness (`restate:crates/invoker-impl/src/{invocation_state_machine,fair_channel}.rs`), pause after retries ‡
- [03]: Inngest — Concurrency, throttle, debounce, singleton, batch per key ‡
  - Connect's outbound worker connection and its heartbeat faults (inngest#3725)
- [04]: Hatchet — Scheduler and concurrency strategies (`pkg/scheduling/v1/{batch_scheduler,concurrency}.go`, `internal/services/scheduler/v1/{scheduler,optimistic}.go`), rate limits and keys (`sql/schema/v1-core.sql`), its retention controller (`internal/services/controllers/retention/`)
- [05]: DBOS Transact — `enqueue_in_transaction` and dedup id (`dbos/_sys_db.py`), queues with partition, worker, and rate limits (`dbos/_queue.py`)
  - Version filter on dequeue and `patch`, recovery (`dbos/_recovery.py`), fork from a step (`dbos/_workflow_commands.py`) ‡
- [06]: Trigger.dev — Webhook sources with verifiers and 6-hour dedup ‡; `wait.forToken`; run versioning
- [07]: Windmill — Queue and worker loop at scale (`backend/windmill-queue/src/`, `backend/windmill-worker/src/`) †
- [08]: Absurd — `sql/absurd.sql` whole, its event and run lock order, its migrations folder `sql/migrations/`
- [09]: `pgmq` — `pgmq-extension/sql/pgmq.sql` as the counter-example: fence, archive, partition upgrades
- [10]: River — Leader election (`internal/leadership/elector.go`), rescuer and cleaner (`internal/maintenance/{job_rescuer,job_cleaner,job_scheduler}.go`), completer (`internal/jobcompleter/job_completer.go`), reindexer, unique jobs
- [11]: Graphile Worker — `sql/000001.sql` onward, local queue (`src/localQueue.ts`) †, job key modes
- [12]: Oban — `lib/oban/engines/basic.ex`, `lib/oban/peer.ex`, `lib/oban/plugins/{cron,pruner,lifeline}.ex`, migrations `lib/oban/migrations/postgres/`, daily `REINDEX CONCURRENTLY` ‡
- [13]: `pg-boss` — Bloat and horizon events, `groupConcurrency`, `singletonSeconds`
- [14]: `duroxide` — Provider conformance suite (`src/provider_validation/`, `src/provider_stress_test/`), combinators for fan-out and fan-in (`src/combinators.rs`), runtime limits (`src/runtime/limits.rs`)
- [15]: Apalis — Layer model for hooks around work (`apalis-core`), workflow crate (`apalis-workflow`) †
- [16]: BullMQ — Scripts as the shared core, flows (parent waits on children), rate limiter per group †
- [17]: Sidekiq, Faktory — Faktory's language-neutral protocol †
- [18]: Dapr, Durable Task — 1.19 scheduler routing to the owning sidecar; `durabletask-go` backend interface †
- [19]: Golem, Obelisk — Determinism by sandbox rather than by rule †
- [20]: Cloudflare Workflows — Per-workflow concurrency limits (2026-11-10)
- [21]: AWS Step Functions — Both execution classes as a contract
- [22]: QStash, SQS, Pub/Sub — None beyond their limits
- [23]: Encore — Declaration in app code; its self-hosted gap on cron
- [24]: Aspire — Session against persistent lifetime, explicit start (`microsoft/aspire` `WithPersistentLifetime`, `WithExplicitStart`)

### [02.3]-[VERDICT]

Strongest peers: DBOS for the same contract on PostgreSQL in-process, Restate and Temporal for one Rust core under many languages, Hatchet for flow control, Absurd for the SQL shape. None is declared the queue category's member.

Best ideas to take:
- Restate: a core that is a pure state machine, with I/O left to its host, so one artifact (WASM) serves every runtime
- Temporal: resource-based slot tuning, poll buffering, heartbeat throttling, a replay harness over recorded histories
- DBOS: dequeue filtered by code version, `patch` for changed workflows, fork of a run from a named step
- Hatchet and Inngest: concurrency and rate limits by key, strategies that cancel the newest or the in-progress run, round-robin by group
- River and Oban: maintenance by one elected leader, rescue of lapsed jobs, batched completion, scheduled `REINDEX CONCURRENTLY`
- `pg-boss`: reporting the held `xmin` horizon as an event, since it names the cause of a slowing queue
- `duroxide`: one conformance suite every store passes, and fan-out and fan-in combinators that replay deterministically
- Absurd: first emission kept for later waiters, and the event and run lock order (already taken)

What every peer lacks or gets wrong:
- No peer takes a send inside the sender's own transaction from four languages through one core:
  - DBOS has it per language with no shared core and a third-party .NET alpha
  - Absurd lacks .NET and Rust SDKs
  - Hatchet closed transactional enqueue as not planned ‡
- No peer moves work between 2 databases with receipts that survive a restore of either side
- Peers that share a core (Temporal, Restate, BullMQ) add a server or a broker beside the app's database
- DBOS keeps suspension during `sleep` and `recv` in its proprietary tier ‡
- `pgmq`'s fence by read count lets a stale completion commit ‡

Built code and phases:
- `crates/worker/src/postgres.sql` (797 lines) holds every relation and function of the work schema, the step, sleep, wait, emit, stream, and mover functions among them
- `crates/worker/src/{task,postgres,memory,decisions,messages}.rs` lease, renew, fail, complete, gather sends, run the mover's take and admit, and sweep
- Steps, waits, and stream reads are not yet called from Rust (phase [W2] open)
- No peer replaces them; phases [W2] and [W3] take the designs of section 02.4

Paths for the deep-mining pass: `temporalio/sdk-rust:crates/sdk-core/src/worker/`, `restatedev/sdk-shared-core:src/vm/`, `restatedev/restate:crates/invoker-impl/src/`, `hatchet-dev/hatchet:pkg/scheduling/v1/`, `dbos-inc/dbos-transact-py:dbos/_{sys_db,queue,recovery,workflow_commands}.py`, `riverqueue/river:internal/{leadership,maintenance,jobcompleter}/`, `oban-bg/oban:lib/oban/{peer,plugins}/`, `microsoft/duroxide:src/{provider_validation,combinators}`, `earendil-works/absurd:sql/absurd.sql`.

### [02.4]-[WORKER_CRATE]

Building the worker core is justified: no peer holds the four properties at once (transactional send from four languages, one core, no server beyond PostgreSQL, transfer by receipt). It is behind its peers on these, each with the design to take:

| [INDEX] | [BEHIND_ON]                         | [PEERS_HOLDING_IT]                                                          |
| :-----: | :---------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | Concurrency and rate limits by key  | Hatchet, Inngest, DBOS, pg-boss groups, Temporal fairness keys              |
|  [02]   | Priority and fairness               | River 1 to 4, Oban 0 to 9, Hatchet, Temporal five levels                    |
|  [03]   | Pause, cancel, redrive of dead work | Temporal pause, Restate pause after retries, DBOS fork from a step, Hatchet |
|  [04]   | Code versions across a deploy       | Temporal Worker Deployments and `patched`, DBOS `app_version` and `patch`   |
|  [05]   | Adaptive slots                      | Temporal's resource tuner                                                   |
|  [06]   | Durable fan-out and fan-in          | Temporal children, duroxide combinators, BullMQ flows, Hatchet DAGs         |
|  [07]   | Index bloat and held horizons       | River and Oban reindexers, pg-boss bloat events                             |
|  [08]   | Replay testing                      | Temporal's replay harness and canned histories                              |
|  [09]   | One suite across stores             | `duroxide` `provider_validation`                                            |
|  [10]   | Core reach without native packages  | Restate's WASM core reaches Go, Deno, edge runtimes                         |

Today in zirbana of each gap:

| [INDEX] | [BEHIND_ON]                         | [TODAY_IN_ZIRBANA]                                                       |
| :-----: | :---------------------------------- | :----------------------------------------------------------------------- |
|  [01]   | Concurrency and rate limits by key  | `concurrency` per worker alone                                           |
|  [02]   | Priority and fairness               | None                                                                     |
|  [03]   | Pause, cancel, redrive of dead work | Owed: open row of the work model                                         |
|  [04]   | Code versions across a deploy       | Changed step order fails the run as `diverged`, with no pin or patch     |
|  [05]   | Adaptive slots                      | Fixed `concurrency`, default 1; a stream's window already follows rate   |
|  [06]   | Durable fan-out and fan-in          | Steps by ordinal, no child run or join                                   |
|  [07]   | Index bloat and held horizons       | Retention sweep and floors, no reindex, no horizon event                 |
|  [08]   | Replay testing                      | None                                                                     |
|  [09]   | One suite across stores             | Unread whether `crates/worker/tests` runs one case list over both stores |
|  [10]   | Core reach without native packages  | Native module per platform, five packages per language                   |

- Row [10] is a shape choice: Zirbana's core does its own I/O (one pool per process, gathered sends), which a WASM core cannot
  - Restate's I/O-free core reaches every runtime but leaves pooling to each language
- Ahead of every peer read:
  - Delivery-token fencing on every call, first-emission events, schedule slots deduplicated in one statement
  - Stream log bounded by derived bytes, and the mover's receipts with reopening after a restore

## [03]-[DAEMONS]

### [03.1]-[INVENTORY]

| [INDEX] | [PEER]                                       | [COVERS]                                                           |
| :-----: | :------------------------------------------- | :----------------------------------------------------------------- |
|  [01]   | `launchd`                                    | `macOS` supervisor: agents and daemons, keep-alive, calendar runs  |
|  [02]   | `systemd`                                    | Linux supervisor: units, timers, notify, limits                    |
|  [03]   | Homebrew `service do`                        | One formula block rendered as a property list or a systemd unit    |
|  [04]   | `home-manager`, nix-darwin                   | `launchd` agents and systemd user units from Nix modules           |
|  [05]   | NixOS service modules                        | `systemd` units from declared services, applied from Git           |
|  [06]   | `service-manager`                            | Install, start, stop under launchd, systemd, OpenRC, rc.d, Windows |
|  [07]   | `kardianos/service`                          | Same, from one Go `Config`                                         |
|  [08]   | `zbus`, `zbus_systemd`                       | D-Bus client; typed systemd manager and unit API                   |
|  [09]   | `systemd`, `libsystemd`, `sd-notify`         | Journal, notify, socket activation from Rust                       |
|  [10]   | `pitchfork`                                  | Project daemons, ready checks, cron, shell-hook start, MCP         |
|  [11]   | `process-compose`                            | Processes with probes, `depends_on` conditions, TUI                |
|  [12]   | `dekit` (was mprocs)                         | Process manager for development and production, TUI                |
|  [13]   | PM2                                          | Node process manager, cluster mode, `startup` for the OS           |
|  [14]   | `supervisord`                                | Process control from an INI file                                   |
|  [15]   | `s6`, s6-overlay                             | Supervision trees, readiness by file descriptor                    |
|  [16]   | `dinit`, Horust, runit, OpenRC               | Service managers and supervisors                                   |
|  [17]   | Foreman, Honcho, Overmind, Hivemind, goreman | Procfile runners                                                   |
|  [18]   | Podman Quadlet                               | Containers declared as systemd units                               |
|  [19]   | `devenv`, Tilt                               | Development processes (devenv on process-compose)                  |
|  [20]   | Nomad `raw_exec`                             | Scheduled processes on a cluster                                   |
|  [21]   | Aspire executables                           | Executables run by DCP for an app-host session or persistently     |
|  [22]   | `pueue`                                      | Queued shell commands under a user daemon                          |
|  [23]   | `tini`, dumb-init, `pid1`                    | PID 1 signal and reaping in a container                            |

Form and license of each peer:

| [INDEX] | [PEER]                                       | [FORM]                      | [LICENSE]                          |
| :-----: | :------------------------------------------- | :-------------------------- | :--------------------------------- |
|  [01]   | `launchd`                                    | System                      | Apple, proprietary                 |
|  [02]   | `systemd`                                    | System                      | GPL-2.0                            |
|  [03]   | Homebrew `service do`                        | Ruby in `brew`              | BSD-2-Clause                       |
|  [04]   | `home-manager`, nix-darwin                   | Nix modules                 | MIT                                |
|  [05]   | NixOS service modules                        | Nix                         | MIT                                |
|  [06]   | `service-manager`                            | Rust crate                  | Apache-2.0                         |
|  [07]   | `kardianos/service`                          | Go library                  | Zlib                               |
|  [08]   | `zbus`, `zbus_systemd`                       | Rust crates                 | MIT; unresolved                    |
|  [09]   | `systemd`, `libsystemd`, `sd-notify`         | Rust crates                 | LGPL-2.1; unresolved; Apache-2.0   |
|  [10]   | `pitchfork`                                  | Rust binary, own supervisor | MIT                                |
|  [11]   | `process-compose`                            | Go binary                   | Apache-2.0                         |
|  [12]   | `dekit` (was mprocs)                         | Rust binary                 | MIT                                |
|  [13]   | PM2                                          | Node binary                 | AGPL-3.0                           |
|  [14]   | `supervisord`                                | Python daemon               | BSD-derived                        |
|  [15]   | `s6`, s6-overlay                             | C binaries                  | ISC                                |
|  [16]   | `dinit`, Horust, runit, OpenRC               | C++; Rust; C; C             | Apache-2.0; MIT; unresolved; BSD-2 |
|  [17]   | Foreman, Honcho, Overmind, Hivemind, goreman | Ruby; Python; Go; Go; Go    | MIT                                |
|  [18]   | Podman Quadlet                               | Podman generator            | Apache-2.0                         |
|  [19]   | `devenv`, Tilt                               | Nix; Go                     | Apache-2.0                         |
|  [20]   | Nomad `raw_exec`                             | Go agent                    | BSL 1.1                            |
|  [21]   | Aspire executables                           | .NET app host               | MIT                                |
|  [22]   | `pueue`                                      | Rust binary                 | Apache-2.0                         |
|  [23]   | `tini`, dumb-init, `pid1`                    | C; C; Rust                  | MIT                                |

Activity of each peer:

| [INDEX] | [PEER]                                       | [ACTIVITY]                                 |
| :-----: | :------------------------------------------- | :----------------------------------------- |
|  [01]   | `launchd`                                    | Maintained                                 |
|  [02]   | `systemd`                                    | Maintained                                 |
|  [03]   | Homebrew `service do`                        | Maintained                                 |
|  [04]   | `home-manager`, nix-darwin                   | Maintained                                 |
|  [05]   | NixOS service modules                        | Maintained                                 |
|  [06]   | `service-manager`                            | Slow                                       |
|  [07]   | `kardianos/service`                          | Maintained                                 |
|  [08]   | `zbus`, `zbus_systemd`                       | Maintained                                 |
|  [09]   | `systemd`, `libsystemd`, `sd-notify`         | Maintained; slow; slow                     |
|  [10]   | `pitchfork`                                  | Maintained                                 |
|  [11]   | `process-compose`                            | Maintained                                 |
|  [12]   | `dekit` (was mprocs)                         | Maintained; `pvolok/mprocs` redirects here |
|  [13]   | PM2                                          | Maintained                                 |
|  [14]   | `supervisord`                                | Slow, last push 2025-12-21                 |
|  [15]   | `s6`, s6-overlay                             | Maintained                                 |
|  [16]   | `dinit`, Horust, runit, OpenRC               | Maintained; runit dormant since 2024       |
|  [17]   | Foreman, Honcho, Overmind, Hivemind, goreman | Slow or dormant                            |
|  [18]   | Podman Quadlet                               | Maintained                                 |
|  [19]   | `devenv`, Tilt                               | Maintained                                 |
|  [20]   | Nomad `raw_exec`                             | Maintained                                 |
|  [21]   | Aspire executables                           | Maintained                                 |
|  [22]   | `pueue`                                      | Maintained                                 |
|  [23]   | `tini`, dumb-init, `pid1`                    | Dormant, finished                          |

Newest release of each peer:
- [01]: `launchd` — Ships with macOS
- [02]: `systemd` — `v263-rc1` 2026-11-27; `v260.7` 2026-11-07
- [03]: Homebrew `service do` — `brew` `7.0.17` 2026-11-27; `homebrew-services` archived, merged into `brew`
- [04]: `home-manager`, nix-darwin — No releases; pushed 2026-11-28 and 2026-11-27
- [05]: NixOS service modules — `26.11-beta` tag 2026-11-24
- [06]: `service-manager` — Tag `v0.11.0` 2026-02-18
- [07]: `kardianos/service` — Tag `v1.3.0` 2026-07-06
- [08]: `zbus`, `zbus_systemd` — `zbus-6.5.0` 2026-11-20; `zbus_systemd` `v0.26201.0` 2026-10-21
- [09]: `systemd`, `libsystemd`, `sd-notify` — `systemd-0.11.1` 2026-10-28; `libsystemd` `v0.7.2` 2025-04-30; `sd-notify` `v0.5.0` 2026-03-09
- [10]: `pitchfork` — `v2.36.0` 2026-11-21
- [11]: `process-compose` — `v1.124.0` 2026-10-26
- [12]: `dekit` (was mprocs) — `v0.10.3` 2026-10-25
- [13]: PM2 — `v7.1.2` 2026-11-03
- [14]: `supervisord` — Tag `4.3.0` 2025-08-23
- [15]: `s6`, s6-overlay — `s6` `v2.15.1.1` 2026-10-19; overlay `v3.2.3.2` 2026-07-16
- [16]: `dinit`, Horust, runit, OpenRC — `dinit` `v0.23.0` 2026-11-07 (pre); Horust `v0.1.14` 2026-08-21; OpenRC `0.64.3` 2026-11-29
- [17]: Foreman, Honcho, Overmind, Hivemind, goreman — Foreman `v0.90.0` 2025-07-27; Honcho `v2.0.0` 2024-10-06; Overmind `v2.5.1` 2024-03-26; goreman `v0.3.19` 2026-07-08
- [18]: Podman Quadlet — `v6.2.1` 2026-11-24; repository now `podman-container-tools/podman`
- [19]: `devenv`, Tilt — `devenv` `v2.4.0` 2026-09-24; Tilt `v0.37.9` 2026-11-14
- [20]: Nomad `raw_exec` — `v2.1.1` 2026-10-29
- [21]: Aspire executables — `v17.0.0` 2026-11-18
- [22]: `pueue` — `v4.0.5` 2026-11-18
- [23]: `tini`, dumb-init, `pid1` — `tini` `v0.19.0` 2020; dumb-init `v1.2.5` 2021; `pid1` `v0.1.6` 2026-04-06

### [03.2]-[MINING]

| [INDEX] | [PEER]                     | [MECHANISM]                                                                              |
| :-----: | :------------------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | `launchd`                  | Property list per job loaded into a domain by `launchctl bootstrap`                      |
|  [02]   | `systemd`                  | Unit files read by the manager; D-Bus API for every action and property                  |
|  [03]   | Homebrew `service do`      | DSL that renders one block to a property list or a unit                                  |
|  [04]   | `home-manager`, nix-darwin | Nix options rendered to agent property lists and user units                              |
|  [05]   | `service-manager`          | One trait over each platform's tool, local host alone                                    |
|  [06]   | `kardianos/service`        | Templates per platform from one config                                                   |
|  [07]   | `zbus_systemd`             | Generated typed proxies of systemd's D-Bus interfaces                                    |
|  [08]   | `pitchfork`                | Own background supervisor; registers itself with the OS for boot through `auto-launcher` |
|  [09]   | `process-compose`          | Own supervisor; `depends_on` with `process_healthy` or `process_completed_successfully`  |
|  [10]   | `s6`                       | Supervision tree; a service writes a line to `notification-fd` when ready †              |
|  [11]   | PM2                        | Own daemon; `pm2 startup` writes the OS unit that starts PM2 †                           |
|  [12]   | Podman Quadlet             | `.container` files turned into units by a systemd generator †                            |
|  [13]   | Aspire                     | DCP keeps executables for a session, `WithPersistentLifetime` past it                    |
|  [14]   | `tini`, dumb-init          | PID 1 forwards signals and reaps                                                         |

Substrate of each peer:

| [INDEX] | [PEER]                     | [SUBSTRATE]                  |
| :-----: | :------------------------- | :--------------------------- |
|  [01]   | `launchd`                  | Yes: the Mac's supervisor    |
|  [02]   | `systemd`                  | Yes: Linux's supervisor      |
|  [03]   | Homebrew `service do`      | No                           |
|  [04]   | `home-manager`, nix-darwin | No                           |
|  [05]   | `service-manager`          | No                           |
|  [06]   | `kardianos/service`        | No                           |
|  [07]   | `zbus_systemd`             | No                           |
|  [08]   | `pitchfork`                | No                           |
|  [09]   | `process-compose`          | No                           |
|  [10]   | `s6`                       | No                           |
|  [11]   | PM2                        | No                           |
|  [12]   | Podman Quadlet             | No                           |
|  [13]   | Aspire                     | No                           |
|  [14]   | `tini`, dumb-init          | Yes where an image needs one |

Design worth mining of each peer:
- [01]: `launchd` — `launchd.plist(5)`, `launchctl(1)`: keys Zirbana refuses (`Sockets`, `StartCalendarInterval` for daemons)
- [02]: `systemd` — `org.freedesktop.systemd1` D-Bus API; `systemd-stdio-bridge`, which `systemctl -H` runs over SSH †
- [03]: Homebrew `service do` — `Homebrew/brew:Library/Homebrew/service.rb` (field mapping: `keep_alive`, `run_type`, `interval`, `cron`, `process_type`, `sockets`), `Library/Homebrew/services/system/systemctl.rb` †
- [04]: `home-manager`, nix-darwin — `modules/launchd/`, `modules/systemd.nix` of home-manager, `modules/launchd/` of nix-darwin †
- [05]: `service-manager` — `src/{launchd,systemd}.rs` as the shape Zirbana refused: local alone, legacy `launchctl load`, no drift
- [06]: `kardianos/service` — Its launchd and systemd templates †
- [07]: `zbus_systemd` — Typed `ShowUnit` properties and job-completion signals in place of `systemctl show` parsing †
- [08]: `pitchfork` — Ready checks by output line, HTTP, TCP, command (`src/supervisor/health.rs`), idle autostop (`src/supervisor/{autostop,idle}.rs`), adoption of running processes (`src/supervisor/adopt.rs`), dependency order (`src/deps.rs`)
- [09]: `process-compose` — Dependency conditions and probes (`src/app/`) †
- [10]: `s6` — Readiness by descriptor, which needs no systemd †
- [11]: PM2 — The two-level shape Zirbana avoids
- [12]: Podman Quadlet — Container as unit, against Zirbana's container under Docker's restart policy
- [13]: Aspire — The session and persistent split, which Zirbana states as ephemeral and stable
- [14]: `tini`, dumb-init — None: Docker's `--init` serves

### [03.3]-[VERDICT]

Strongest peers: Homebrew's `service do` and home-manager, each one declaration rendered into both supervisors, on the substrate of launchd and systemd. Rebuilding a supervisor is absurd: launchd and systemd are the substrate, and pitchfork, process-compose, and PM2 add a second supervisor that the OS must then start.

Best ideas to take:
- Homebrew: its field set as a checklist against `keep` and `daemon` fields, interval and calendar runs among them, which Zirbana places in the worker's schedule
- `pitchfork`: a ready check that waits for a line of output, which neither `{ http }`, `{ tcp }`, nor `{ exec }` states; adoption of a process already running
- `process-compose`: `after` with a condition (started, ready, exited 0), where Zirbana's `after` orders alone
- D-Bus API of systemd through `zbus_systemd`, reached over SSH by `systemd-stdio-bridge`, as a typed reading of status in place of parsed `systemctl show` output; unresolved until a trial

What every peer lacks:
- None applies one value to remote machines over SSH and reads drift by bytes on disk
- None refuses at planning a value one supervisor cannot honor, naming the field and the supervisor
- None gates a start on readiness under both launchd and systemd, or rotates a log per daemon on both
- None sweeps its own leftovers from a timer with no resident agent

Built code and phases: `crates/planner/src/supervisor{,/launchd,/systemd}.rs` (867 lines), `crates/drivers/src/supervisor{,/launchd,/systemd}.rs` (750 lines), and `crates/planner/src/tend.rs` stay; no peer replaces them. Mining adds rows to `keep` and `after`, not a dependency.

Paths for the deep-mining pass: `Homebrew/brew:Library/Homebrew/service.rb`, `Homebrew/brew:Library/Homebrew/services/system/`, `nix-community/home-manager:modules/launchd/`, `jdx/pitchfork:src/supervisor/`, `F1bonacc1/process-compose:src/app/`, `lucab/zbus_systemd` generated proxies, `skarnet/s6` `s6-supervise` notification handling.

## [04]-[LIFETIMES]

### [04.1]-[INVENTORY]

| [INDEX] | [PEER]                                 | [FORM]                   | [LICENSE]                   |
| :-----: | :------------------------------------- | :----------------------- | :-------------------------- |
|  [01]   | Testcontainers                         | Libraries                | Apache-2.0, MIT             |
|  [02]   | Ryuk                                   | Go container             | MIT                         |
|  [03]   | E2B                                    | API; Firecracker runtime | Apache-2.0                  |
|  [04]   | Modal Sandboxes                        | API                      | Client Apache-2.0           |
|  [05]   | Daytona                                | Server                   | Unresolved                  |
|  [06]   | Coder                                  | Go server                | AGPL-3.0                    |
|  [07]   | Incus                                  | Go daemon                | Apache-2.0                  |
|  [08]   | Fly Machines                           | API                      | `flyctl` Apache-2.0         |
|  [09]   | Vercel Sandbox                         | API                      | SDK Apache-2.0              |
|  [10]   | Cloudflare Sandbox, Containers         | API                      | Apache-2.0                  |
|  [11]   | Docker Sandboxes                       | `sbx` binary             | Unresolved                  |
|  [12]   | Kubernetes `agent-sandbox`             | Controller               | Apache-2.0                  |
|  [13]   | `microsandbox`                         | Rust server and SDKs     | Apache-2.0                  |
|  [14]   | Firecracker, gVisor                    | Rust; Go                 | Apache-2.0                  |
|  [15]   | Apple `container`                      | Swift binary             | Apache-2.0                  |
|  [16]   | Neon branches                          | API                      | Engine Apache-2.0           |
|  [17]   | Xata, Supabase branching, Database Lab | API; CLI; Go server      | Apache-2.0; MIT; Apache-2.0 |
|  [18]   | `postgresql_embedded`                  | Rust crate               | Apache-2.0                  |
|  [19]   | `devcontainers`, DevPod, Gitpod        | CLI; Go; Go              | MIT; MPL-2.0; AGPL-3.0      |
|  [20]   | LocalStack                             | Image                    | Unresolved past archive     |
|  [21]   | Okteto, Garden                         | Go; TypeScript           | Apache-2.0; MPL-2.0         |
|  [22]   | Runloop, Morph, Blaxel, CodeSandbox    | APIs                     | Clients MIT or Apache-2.0   |

Activity of each peer:

| [INDEX] | [PEER]                                 | [ACTIVITY]                                                      |
| :-----: | :------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | Testcontainers                         | Maintained                                                      |
|  [02]   | Ryuk                                   | Maintained, last push 2026-10-21                                |
|  [03]   | E2B                                    | Maintained                                                      |
|  [04]   | Modal Sandboxes                        | Maintained                                                      |
|  [05]   | Daytona                                | Archived 2026-07-24: development moved to a private codebase    |
|  [06]   | Coder                                  | Maintained                                                      |
|  [07]   | Incus                                  | Maintained                                                      |
|  [08]   | Fly Machines                           | Maintained                                                      |
|  [09]   | Vercel Sandbox                         | Maintained                                                      |
|  [10]   | Cloudflare Sandbox, Containers         | Maintained                                                      |
|  [11]   | Docker Sandboxes                       | Maintained (posts 2026-01-30 to 2026-11-06)                     |
|  [12]   | Kubernetes `agent-sandbox`             | Maintained                                                      |
|  [13]   | `microsandbox`                         | Maintained                                                      |
|  [14]   | Firecracker, gVisor                    | Maintained                                                      |
|  [15]   | Apple `container`                      | Maintained                                                      |
|  [16]   | Neon branches                          | Service maintained; public engine development slowed after 2025 |
|  [17]   | Xata, Supabase branching, Database Lab | Maintained                                                      |
|  [18]   | `postgresql_embedded`                  | Maintained                                                      |
|  [19]   | `devcontainers`, DevPod, Gitpod        | CLI maintained; DevPod dormant since 2025                       |
|  [20]   | LocalStack                             | Repository archived 2026-03-23, moved to one unified image      |
|  [21]   | Okteto, Garden                         | Maintained; slow                                                |
|  [22]   | Runloop, Morph, Blaxel, CodeSandbox    | Maintained; CodeSandbox SDK slow                                |

Coverage of each peer:
- [01]: Testcontainers — Containers for one test run, a library per language
- [02]: Ryuk — Reaper removing labelled objects after its last connection
- [03]: E2B — Sandboxes, 5-minute default timeout, pause on timeout
- [04]: Modal Sandboxes — Sandboxes, 5 minutes default to 24 hours, `idle_timeout`
- [05]: Daytona — Sandboxes for AI code
- [06]: Coder — Workspaces from templates, autostop, dormancy
- [07]: Incus — Containers and VMs, `--ephemeral` removed at stop
- [08]: Fly Machines — Proxy stops or suspends idle machines and starts them on request
- [09]: Vercel Sandbox — Sessions 5 minutes default, 45 minutes Hobby, 24 hours Pro; persistent by default with snapshots
- [10]: Cloudflare Sandbox, Containers — Container per Durable Object, stops after `sleepAfter` (10 minutes default)
- [11]: Docker Sandboxes — MicroVM per agent session with a private Docker Engine
- [12]: Kubernetes `agent-sandbox` — Sandbox CRDs, warm pools, `shutdownTime`, shutdown policies
- [13]: `microsandbox` — MicroVM sandboxes on libkrun
- [14]: Firecracker, gVisor — MicroVM monitor; user-space kernel
- [15]: Apple `container` — Linux containers as lightweight VMs on a Mac
- [16]: Neon branches — Copy-on-write branches with `expires_at`, up to 30 days ahead
- [17]: Xata, Supabase branching, Database Lab — Database branches; thin clones for tests
- [18]: `postgresql_embedded` — PostgreSQL binaries run for a test with no container
- [19]: `devcontainers`, DevPod, Gitpod — Development containers from a spec
- [20]: LocalStack — AWS emulation
- [21]: Okteto, Garden — Preview environments
- [22]: Runloop, Morph, Blaxel, CodeSandbox — Hosted sandboxes

Newest release of each peer:
- [01]: Testcontainers — Rust `0.28.0` 2026-08-06; Node `v12.2.2` 2026-11-19; .NET `4.17.0` 2026-11-16; Go `v0.45.0` 2026-11-05; Python `4.15.0` 2026-07-24
- [02]: Ryuk — `0.14.0` 2025-09-26
- [03]: E2B — SDK `2.66.0` 2026-11-26; runtime `2026.30` 2026-09-10 (`e2b-dev/infra` redirects to `e2b-dev/runtime`)
- [04]: Modal Sandboxes — Python `v1.7.0.dev0` tag 2026-11-24; JS `v0.11.2` 2026-11-16
- [05]: Daytona — `v0.190.0` 2026-06-23
- [06]: Coder — `v2.37.15` 2026-11-25
- [07]: Incus — `v7.7.0` 2026-11-27
- [08]: Fly Machines — `flyctl` `v0.5.19` 2026-11-26
- [09]: Vercel Sandbox — `@vercel/sandbox@5.0.0` 2026-11-25
- [10]: Cloudflare Sandbox, Containers — `@cloudflare/sandbox@1.0.3` 2026-10-22 (1.0 on 2026-09-30); containers `v0.3.7` 2026-06-04
- [11]: Docker Sandboxes — Unresolved: no public repository found
- [12]: Kubernetes `agent-sandbox` — `v1.0.12` 2026-11-20
- [13]: `microsandbox` — `v0.8.3` 2026-11-26; repository now `superradcompany/microsandbox`
- [14]: Firecracker, gVisor — Firecracker `v1.18.0` 2026-11-09; gVisor `release-20261123.2` 2026-11-28
- [15]: Apple `container` — `1.7.1` 2026-11-06
- [16]: Neon branches — Engine repository's last release 2025-07-29
- [17]: Xata, Supabase branching, Database Lab — Xata pushed 2026-11-27; Supabase CLI `v4.0.0-next.57` 2026-11-29; DLE `v4.2.2` 2026-11-11
- [18]: `postgresql_embedded` — `v0.22.0` 2026-10-21
- [19]: `devcontainers`, DevPod, Gitpod — CLI `v0.91.0` 2026-11-20; DevPod `v0.7.0-alpha.34` 2025-06-23
- [20]: LocalStack — `v4.14.0` 2026-02-26
- [21]: Okteto, Garden — Okteto `3.25.0` 2026-11-05; Garden `0.13.65` 2026-08-24
- [22]: Runloop, Morph, Blaxel, CodeSandbox — Runloop client `v3.0.0` 2026-10-23; Morph `v0.1.116` 2026-10-20; Blaxel `v0.2.81` 2026-11-21; CodeSandbox SDK `v2.4.2` 2025-12-04

### [04.2]-[MINING]

| [INDEX] | [PEER]                              | [WORTH_MINING]                                                                      |
| :-----: | :---------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | Ryuk                                | `testcontainers/moby-ryuk:reaper.go` (already mined into the session process)       |
|  [02]   | Testcontainers                      | Module catalog shape (`testcontainers-rs`, `testcontainers-modules`)                |
|  [03]   | E2B                                 | Pause as a third end beside removal and stop                                        |
|  [04]   | Modal                               | Idle measured by the vendor                                                         |
|  [05]   | Coder                               | Dormancy as a second deadline after the first (Coder's activity rule already taken) |
|  [06]   | Incus                               | Same rule as Zirbana's ephemeral                                                    |
|  [07]   | Fly Machines                        | Wake on traffic through the edge proxy, `suspend` against `stop`                    |
|  [08]   | Vercel Sandbox                      | Persistence as default, `persistent: false` to opt out                              |
|  [09]   | Cloudflare Sandbox                  | Sandbox 1.0's owner-decided stop on `this.ctx.container`                            |
|  [10]   | `agent-sandbox`                     | `kubernetes-sigs/agent-sandbox` expiry reconcile (PR 583) and `SandboxWarmPool`     |
|  [11]   | Docker Sandboxes, microsandbox, E2B | Isolation level as a property of a lifetime's thing                                 |
|  [12]   | Neon branches                       | Expiry the vendor holds, which survives a dead sweeper                              |
|  [13]   | Aspire                              | Same split as Zirbana's                                                             |

Substrate of each peer:

| [INDEX] | [PEER]                              | [SUBSTRATE]                       |
| :-----: | :---------------------------------- | :-------------------------------- |
|  [01]   | Ryuk                                | No                                |
|  [02]   | Testcontainers                      | No                                |
|  [03]   | E2B                                 | Yes, a vendor form                |
|  [04]   | Modal                               | Yes, a vendor form                |
|  [05]   | Coder                               | No                                |
|  [06]   | Incus                               | Yes where a machine runs Incus    |
|  [07]   | Fly Machines                        | Yes, a vendor form                |
|  [08]   | Vercel Sandbox                      | Yes, a vendor form                |
|  [09]   | Cloudflare Sandbox                  | Yes, a vendor form                |
|  [10]   | `agent-sandbox`                     | No                                |
|  [11]   | Docker Sandboxes, microsandbox, E2B | Firecracker, libkrun, gVisor: yes |
|  [12]   | Neon branches                       | Yes, a vendor form                |
|  [13]   | Aspire                              | No                                |

Mechanism of each peer:
- [01]: Ryuk — TCP connection holds a label filter; prune after the last close and a wait
- [02]: Testcontainers — Library starts Ryuk and labels every object
- [03]: E2B — Timeout kills by default; `lifecycle.on_timeout: "pause"` keeps memory and files, `auto_resume` wakes on the next call
- [04]: Modal — `timeout` caps life, `idle_timeout` ends an idle sandbox
- [05]: Coder — Deadline moved by activity; dormancy then deletion of unused workspaces
- [06]: Incus — `--ephemeral` instance deleted at stop †
- [07]: Fly Machines — Proxy stops or suspends a machine past idleness, `auto_start_machines` starts it on a request
- [08]: Vercel Sandbox — Session timeout with `extendTimeout()`; filesystem snapshotted at stop and restored on resume
- [09]: Cloudflare Sandbox — Durable Object owns its container; `sleepAfter` stops it, `keepAlive` holds it
- [10]: `agent-sandbox` — Controller deletes past `shutdownTime`; policies `Delete`, `Retain`, `DeleteForeground`; warm pools
- [11]: Docker Sandboxes, microsandbox, E2B — MicroVM boundary around each sandbox
- [12]: Neon branches — Vendor job deletes a branch past `expires_at` (RFC 3339, up to 30 days)
- [13]: Aspire — Session lifetime by default, persistent by call

### [04.3]-[VERDICT]

Strongest peers: Testcontainers with Ryuk for test lifetimes and Coder for renewal by activity, both already mined into `crates/planner/src/session.rs`, `crates/planner/src/tend.rs`, and `crates/drivers/src/docker/sweep.rs`; Neon's `expires_at` for a lone database.

Best ideas to take:
- E2B and Vercel: pause or snapshot as an end that keeps state, beside removal
- Fly: wake on a request through the proxy, which the environment's Traefik could hold
- `agent-sandbox`: warm pools, and a `Retain` policy that keeps a record after the end
- Neon: writing a sandbox database's end into the vendor as `expires_at`, so expiry holds when no `tend` runs
- Coder: dormancy before deletion

What every peer lacks:
- Each lifetime peer serves one vendor or one use: tests (Testcontainers), workspaces (Coder), its own cloud (E2B, Modal, Fly, Vercel, Cloudflare)
- None applies one lifetime value to a local container, a container on a rented machine, a test fixture, and a vendor database alike
  - Swept by a timer with no resident agent

What Zirbana lacks against them: isolation stronger than a container (E2B, Docker Sandboxes, microsandbox), a pause end, wake on request, and warm pools, which an AI product company of `BRIEF.md` meets.

Paths for the deep-mining pass: `testcontainers/moby-ryuk:reaper.go`, `kubernetes-sigs/agent-sandbox` controllers, `e2b-dev/runtime` lifecycle and `envd`, `superradcompany/microsandbox`, `coder/coder` autostop and dormancy.

## [05]-[INTEGRATIONS]

### [05.1]-[WEBHOOKS]

| [INDEX] | [PEER]                 | [FORM_AND_LICENSE]             | [NEWEST]                                                       |
| :-----: | :--------------------- | :----------------------------- | :------------------------------------------------------------- |
|  [01]   | Standard Webhooks      | Spec Apache-2.0, libraries MIT | `v1.3.0` 2026-11-17                                            |
|  [02]   | Svix server            | Rust server, MIT               | `v2.11.1` 2026-11-23; Bridge `bridge-v1.103.0` 2026-11-24      |
|  [03]   | Svix Ingest            | Hosted                         | Hosted                                                         |
|  [04]   | Hookdeck Event Gateway | Hosted; CLI Apache-2.0         | CLI `v3.2.0` 2026-11-16                                        |
|  [05]   | Hookdeck Outpost       | Go server, Apache-2.0          | `v1.11.1` 2026-11-24                                           |
|  [06]   | Convoy                 | Go server, Elastic License 2.0 | `v26.10.0` 2026-11-19                                          |
|  [07]   | Hook0                  | Rust server, SSPL 1.0          | API `v3.1.0` tag 2026-11-24; output worker `v1.0.7` 2026-08-06 |
|  [08]   | `adnanh/webhook`       | Go binary, MIT                 | `2.8.3` 2026-02-12                                             |

Mechanism of each peer:

| [INDEX] | [PEER]                 | [MECHANISM]                                                                                                |
| :-----: | :--------------------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | Standard Webhooks      | `webhook-id`, `-timestamp`, `-signature`; HMAC `v1`, Ed25519 `v1a`; retries about 75 hours, 410 disables ‡ |
|  [02]   | Svix server            | Message row in PostgreSQL then enqueue; worker retries about 27.6 hours, dead after 3 receives ‡           |
|  [03]   | Svix Ingest            | Receives, verifies supported signatures, filters, transforms, forwards                                     |
|  [04]   | Hookdeck Event Gateway | Source per provider, up to 50 attempts, `Retry-After`, rates per destination, pause and resume             |
|  [05]   | Hookdeck Outpost       | Outbound events to webhooks and to queues as destinations                                                  |
|  [06]   | Convoy                 | Inbound and outbound gateway; free edition one user, one organisation, 2 projects                          |
|  [07]   | Hook0                  | Output worker reads PostgreSQL and delivers                                                                |
|  [08]   | `adnanh/webhook`       | Runs a command per incoming hook                                                                           |

Substrate of each peer:

| [INDEX] | [PEER]                 | [SUBSTRATE]                                         |
| :-----: | :--------------------- | :-------------------------------------------------- |
|  [01]   | Standard Webhooks      | No: a spec                                          |
|  [02]   | Svix server            | Yes today: the catalog's member                     |
|  [03]   | Svix Ingest            | Yes, a vendor form                                  |
|  [04]   | Hookdeck Event Gateway | Yes, a vendor form                                  |
|  [05]   | Hookdeck Outpost       | No                                                  |
|  [06]   | Convoy                 | No: its license forbids a hosted service for others |
|  [07]   | Hook0                  | No                                                  |
|  [08]   | `adnanh/webhook`       | No                                                  |

Design worth mining of each peer:
- [01]: Standard Webhooks — The spec whole, as both the inbound verifier's and the outbound signer's form
- [02]: Svix server — `server/svix-server/src/{worker.rs,core/retry.rs,core/webhook_http_client.rs,core/cryptography.rs}`, its insert-then-enqueue gap ‡
- [03]: Svix Ingest — Thinner than Hookdeck's per comparison pages
- [04]: Hookdeck Event Gateway — Rate per destination and pause
- [05]: Hookdeck Outpost — Destinations beyond HTTP, tenant portal †
- [06]: Convoy — Inbound verification with outbound in one store †
- [07]: Hook0 — `output-worker/src/{pg,paused_release}.rs`
- [08]: `adnanh/webhook` — None

### [05.2]-[MAIL]

| [INDEX] | [PEER]                               | [FORM_AND_LICENSE]                     |
| :-----: | :----------------------------------- | :------------------------------------- |
|  [01]   | Resend                               | Hosted; SDK MIT                        |
|  [02]   | Postmark                             | Hosted                                 |
|  [03]   | Amazon SES, SendGrid, Mailgun, Brevo | Hosted                                 |
|  [04]   | Cloudflare Email Service             | Hosted                                 |
|  [05]   | Mailpit                              | Go server, MIT                         |
|  [06]   | Stalwart                             | Rust server, AGPL-3.0 and enterprise ‡ |
|  [07]   | Maddy, mox, Postal, Haraka           | Go; Go; Ruby; Node                     |
|  [08]   | Plunk                                | TypeScript, AGPL-3.0                   |
|  [09]   | `lettre`                             | Rust crate, MIT                        |

Mechanism of each peer:

| [INDEX] | [PEER]                               | [MECHANISM]                                                                     |
| :-----: | :----------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | Resend                               | `POST /emails` with a 24-hour idempotency key; receiving posts metadata alone ‡ |
|  [02]   | Postmark                             | Sandbox servers and a test token; webhooks carry no HMAC signature              |
|  [03]   | Amazon SES, SendGrid, Mailgun, Brevo | SendGrid's Inbound Parse posts the full body as multipart                       |
|  [04]   | Cloudflare Email Service             | `env.EMAIL.send()` binding or a REST API, beside Email Routing for inbound      |
|  [05]   | Mailpit                              | Captures SMTP and `POST /api/v1/send`; search API ‡                             |
|  [06]   | Stalwart                             | Full mail server: SMTP, IMAP, JMAP                                              |
|  [07]   | Maddy, mox, Postal, Haraka           | Mail servers; Postal a sending platform with webhooks                           |
|  [08]   | Plunk                                | Self-hosted sending platform over SES †                                         |
|  [09]   | `lettre`                             | SMTP client                                                                     |

Design worth mining of each peer:

| [INDEX] | [PEER]                               | [WORTH_MINING]                                                        |
| :-----: | :----------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | Resend                               | None: called as itself                                                |
|  [02]   | Postmark                             | Its unsigned webhooks, which a relay cannot verify by signature       |
|  [03]   | Amazon SES, SendGrid, Mailgun, Brevo | None                                                                  |
|  [04]   | Cloudflare Email Service             | None                                                                  |
|  [05]   | Mailpit                              | None                                                                  |
|  [06]   | Stalwart                             | `mail-send`, `mail-builder`, `mail-parser` crates of the same authors |
|  [07]   | Maddy, mox, Postal, Haraka           | Postal's delivery webhooks and suppression †                          |
|  [08]   | Plunk                                | None                                                                  |
|  [09]   | `lettre`                             | Client crate: a dependency question, not a design                     |

Substrate of each peer:

| [INDEX] | [PEER]                               | [SUBSTRATE]                                    |
| :-----: | :----------------------------------- | :--------------------------------------------- |
|  [01]   | Resend                               | Yes: the hosted form                           |
|  [02]   | Postmark                             | Yes, a candidate form                          |
|  [03]   | Amazon SES, SendGrid, Mailgun, Brevo | Yes, candidate forms                           |
|  [04]   | Cloudflare Email Service             | Yes, a candidate form beside Cloudflare's zone |
|  [05]   | Mailpit                              | Yes: the capture member                        |
|  [06]   | Stalwart                             | Yes: self-hosted delivery                      |
|  [07]   | Maddy, mox, Postal, Haraka           | Yes, candidate members                         |
|  [08]   | Plunk                                | No                                             |
|  [09]   | `lettre`                             | No                                             |

Newest release of each peer:
- [01]: Resend — `resend-node` `v6.41.0` 2026-11-27
- [02]: Postmark — Hosted
- [03]: Amazon SES, SendGrid, Mailgun, Brevo — Hosted
- [04]: Cloudflare Email Service — Sending public beta 2026-04-16; on the Workers Free plan from 2026-11-24
- [05]: Mailpit — `v1.34.0` 2026-11-17
- [06]: Stalwart — `v1.2.1` 2026-11-26
- [07]: Maddy, mox, Postal, Haraka — Maddy `v0.9.8` 2026-11-19; mox `v0.0.17` 2026-08-19; Postal `3.5.0` 2026-11-20; Haraka `v3.4.2` 2026-11-23
- [08]: Plunk — `v0.18.0` 2026-11-01
- [09]: `lettre` — `v0.11.24` 2026-11-17

### [05.3]-[PUSH]

| [INDEX] | [PEER]                           | [FORM_AND_LICENSE]           |
| :-----: | :------------------------------- | :--------------------------- |
|  [01]   | APNs                             | Apple service                |
|  [02]   | FCM                              | Google service               |
|  [03]   | Web Push                         | RFC 8030, RFC 8292           |
|  [04]   | Expo Push Service                | Hosted; SDK MIT              |
|  [05]   | Gorush                           | Go server, MIT               |
|  [06]   | OneSignal, Pusher Beams, Airship | Hosted                       |
|  [07]   | `ntfy`, Gotify, UnifiedPush      | Go servers; spec             |
|  [08]   | `a2`, `web-push`                 | Rust crates, MIT; Apache-2.0 |

Newest release of each peer:

| [INDEX] | [PEER]                           | [NEWEST]                                                                        |
| :-----: | :------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | APNs                             | Service                                                                         |
|  [02]   | FCM                              | Service                                                                         |
|  [03]   | Web Push                         | Standards                                                                       |
|  [04]   | Expo Push Service                | `expo-server-sdk-node` `v8.0.0` 2026-10-22                                      |
|  [05]   | Gorush                           | `v1.22.0` 2026-07-25                                                            |
|  [06]   | OneSignal, Pusher Beams, Airship | OneSignal Node `v5.21.0` 2026-11-20                                             |
|  [07]   | `ntfy`, Gotify, UnifiedPush      | `ntfy` `v2.38.3` 2026-11-27; Gotify `v3.1.1` 2026-09-15                         |
|  [08]   | `a2`, `web-push`                 | `a2` `v0.10.0` 2024-05-05 (now `reown-com/a2`); `web-push` `v0.11.0` 2025-02-22 |

Mechanism of each peer:

| [INDEX] | [PEER]                           | [MECHANISM]                                                                           |
| :-----: | :------------------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | APNs                             | HTTP/2 with a team key per environment; `400 BadDeviceToken`, `410 Unregistered` ‡    |
|  [02]   | FCM                              | `POST` per message, 600,000 a minute per project, `429` with optional `retry-after` ‡ |
|  [03]   | Web Push                         | VAPID-signed messages to each browser's push service ‡                                |
|  [04]   | Expo Push Service                | Relays to APNs and FCM for Expo tokens †                                              |
|  [05]   | Gorush                           | Push micro server over APNs and FCM                                                   |
|  [06]   | OneSignal, Pusher Beams, Airship | Hosted push with segments                                                             |
|  [07]   | `ntfy`, Gotify, UnifiedPush      | Self-hosted push, UnifiedPush for Android with no Google services †                   |
|  [08]   | `a2`, `web-push`                 | APNs and Web Push clients                                                             |

Design worth mining and substrate of each peer:

| [INDEX] | [PEER]                           | [WORTH_MINING]                              | [SUBSTRATE]                         |
| :-----: | :------------------------------- | :------------------------------------------ | :---------------------------------- |
|  [01]   | APNs                             | None                                        | Yes                                 |
|  [02]   | FCM                              | None                                        | Yes                                 |
|  [03]   | Web Push                         | None                                        | Yes                                 |
|  [04]   | Expo Push Service                | Tickets and receipts as two-phase outcome † | Yes, a candidate form for Expo apps |
|  [05]   | Gorush                           | Its queue and retry per platform †          | No                                  |
|  [06]   | OneSignal, Pusher Beams, Airship | None                                        | Yes, candidate forms                |
|  [07]   | `ntfy`, Gotify, UnifiedPush      | UnifiedPush as a third Android route †      | Yes, candidate members              |
|  [08]   | `a2`, `web-push`                 | Client crates: a dependency question        | No                                  |

### [05.4]-[PAYMENTS]

| [INDEX] | [PEER]                                       | [FORM_AND_LICENSE]                                       |
| :-----: | :------------------------------------------- | :------------------------------------------------------- |
|  [01]   | Stripe                                       | Hosted; SDKs MIT                                         |
|  [02]   | Stripe Sync Engine                           | TypeScript, Apache-2.0                                   |
|  [03]   | Polar                                        | Python and TypeScript, Apache-2.0                        |
|  [04]   | Lemon Squeezy                                | Hosted, owned by Stripe                                  |
|  [05]   | Paddle, Chargebee                            | Hosted                                                   |
|  [06]   | Lago, OpenMeter, Kill Bill, Autumn, Flowglad | AGPL-3.0; Apache-2.0; Apache-2.0; unresolved; unresolved |
|  [07]   | Hyperswitch                                  | Rust, Apache-2.0                                         |
|  [08]   | `async-stripe`                               | Rust crate, Apache-2.0                                   |

Design worth mining and substrate of each peer:

| [INDEX] | [PEER]                                       | [WORTH_MINING]                                      | [SUBSTRATE]                    |
| :-----: | :------------------------------------------- | :-------------------------------------------------- | :----------------------------- |
|  [01]   | Stripe                                       | None                                                | Yes                            |
|  [02]   | Stripe Sync Engine                           | Backfill against webhook upsert ordering †          | No                             |
|  [03]   | Polar                                        | None                                                | Yes, a candidate vendor module |
|  [04]   | Lemon Squeezy                                | None                                                | No: ending                     |
|  [05]   | Paddle, Chargebee                            | None                                                | Yes, candidate vendor modules  |
|  [06]   | Lago, OpenMeter, Kill Bill, Autumn, Flowglad | OpenMeter's metering over events, beside a stream † | Yes, candidate members         |
|  [07]   | Hyperswitch                                  | Webhook verification per processor in Rust †        | No                             |
|  [08]   | `async-stripe`                               | Client crate: a dependency question                 | No                             |

Newest release of each peer:
- [01]: Stripe — `stripe-node` `v23.2.0` 2026-11-19
- [02]: Stripe Sync Engine — `v0.48.5` 2026-03-26; work moved to `stripe/sync-engine-fork`
- [03]: Polar — `@polar-sh/cli@3.4.2` 2026-11-27
- [04]: Lemon Squeezy — Closed to new stores 2026-11-16
- [05]: Paddle, Chargebee — Hosted
- [06]: Lago, OpenMeter, Kill Bill, Autumn, Flowglad — Lago `v1.57.0` 2026-11-05; OpenMeter `v1.0.0-beta.241` 2026-11-29; Kill Bill `0.25.7` 2026-11-23
- [07]: Hyperswitch — `v1.131.0` 2026-11-25
- [08]: `async-stripe` — `v1.0.0-rc.10` 2026-10-26

Mechanism of each peer:
- [01]: Stripe — Thin events, event destinations, `GET /v2/core/events` 30 days back ‡
- [02]: Stripe Sync Engine — Syncs a Stripe account into PostgreSQL from webhooks and backfill; README says internal use alone
- [03]: Polar — Merchant of record with webhooks †
- [04]: Lemon Squeezy — Stops processing payments on 2027-03-31, replaced by Stripe Managed Payments
- [05]: Paddle, Chargebee — Merchant of record; subscription billing †
- [06]: Lago, OpenMeter, Kill Bill, Autumn, Flowglad — Usage metering and billing †
- [07]: Hyperswitch — Payment switch across processors †
- [08]: `async-stripe` — Stripe client with a webhook crate

### [05.5]-[MODELS]

| [INDEX] | [PEER]                                               | [FORM_AND_LICENSE]                               |
| :-----: | :--------------------------------------------------- | :----------------------------------------------- |
|  [01]   | LiteLLM                                              | Python proxy; MIT with an enterprise folder      |
|  [02]   | Portkey Gateway                                      | TypeScript; MIT                                  |
|  [03]   | Helicone                                             | TypeScript and Rust; Apache-2.0, gateway GPL-3.0 |
|  [04]   | TensorZero                                           | Rust gateway; Apache-2.0                         |
|  [05]   | `agentgateway`                                       | Rust; Apache-2.0                                 |
|  [06]   | Bifrost                                              | Go; Apache-2.0                                   |
|  [07]   | Envoy AI Gateway                                     | Go on Envoy Gateway; Apache-2.0                  |
|  [08]   | OpenRouter, Cloudflare AI Gateway, Vercel AI Gateway | Hosted                                           |
|  [09]   | `vLLM`, SGLang                                       | Python servers; Apache-2.0                       |
|  [10]   | `llama.cpp`, Ollama, mistral.rs, llama-swap          | C++; Go; Rust; Go; MIT                           |
|  [11]   | NVIDIA Dynamo                                        | Rust and Python; license unresolved              |
|  [12]   | TGI                                                  | Rust and Python; Apache-2.0                      |
|  [13]   | `async-openai`, `genai`, Rig                         | Rust crates; MIT; Apache-2.0; MIT                |

Design worth mining of each peer:

| [INDEX] | [PEER]                                               | [WORTH_MINING]                                                       |
| :-----: | :--------------------------------------------------- | :------------------------------------------------------------------- |
|  [01]   | LiteLLM                                              | Router, fallbacks, budgets per key †                                 |
|  [02]   | Portkey Gateway                                      | Guardrails and fallbacks †                                           |
|  [03]   | Helicone                                             | None                                                                 |
|  [04]   | TensorZero                                           | Its Rust gateway's routing and inference store, as archived source † |
|  [05]   | `agentgateway`                                       | Rust proxy for model and tool traffic †                              |
|  [06]   | Bifrost                                              | None beyond LiteLLM's                                                |
|  [07]   | Envoy AI Gateway                                     | None                                                                 |
|  [08]   | OpenRouter, Cloudflare AI Gateway, Vercel AI Gateway | Health-ordered fallback                                              |
|  [09]   | `vLLM`, SGLang                                       | None: run as images                                                  |
|  [10]   | `llama.cpp`, Ollama, mistral.rs, llama-swap          | None: run as images                                                  |
|  [11]   | NVIDIA Dynamo                                        | Its Rust router and KV-aware routing †                               |
|  [12]   | TGI                                                  | None                                                                 |
|  [13]   | `async-openai`, `genai`, Rig                         | Dependency question                                                  |

Substrate of each peer:

| [INDEX] | [PEER]                                               | [SUBSTRATE]                  |
| :-----: | :--------------------------------------------------- | :--------------------------- |
|  [01]   | LiteLLM                                              | Yes, a candidate member      |
|  [02]   | Portkey Gateway                                      | No: releases stalled         |
|  [03]   | Helicone                                             | No: maintenance              |
|  [04]   | TensorZero                                           | No: archived                 |
|  [05]   | `agentgateway`                                       | Yes, a candidate member      |
|  [06]   | Bifrost                                              | Yes, a candidate member      |
|  [07]   | Envoy AI Gateway                                     | No                           |
|  [08]   | OpenRouter, Cloudflare AI Gateway, Vercel AI Gateway | Yes, vendor forms            |
|  [09]   | `vLLM`, SGLang                                       | Yes: serving on GPU machines |
|  [10]   | `llama.cpp`, Ollama, mistral.rs, llama-swap          | Yes                          |
|  [11]   | NVIDIA Dynamo                                        | Yes at GPU scale             |
|  [12]   | TGI                                                  | No: archived                 |
|  [13]   | `async-openai`, `genai`, Rig                         | No                           |

Newest release of each peer:
- [01]: LiteLLM — `v1.111.1` 2026-11-29
- [02]: Portkey Gateway — `v1.15.2` 2026-01-12
- [03]: Helicone — Gateway `v0.2.0-beta.30` 2025-07-21
- [04]: TensorZero — `2026.6.0` 2026-06-04
- [05]: `agentgateway` — `v1.7.0` 2026-10-27
- [06]: Bifrost — `transports/v2.7.0` 2026-11-27
- [07]: Envoy AI Gateway — `v1.3.0` 2026-11-18
- [08]: OpenRouter, Cloudflare AI Gateway, Vercel AI Gateway — Hosted
- [09]: `vLLM`, SGLang — `vLLM` `v0.34.0` 2026-11-16; SGLang `v0.5.23` 2026-11-02
- [10]: `llama.cpp`, Ollama, mistral.rs, llama-swap — `llama.cpp` `b12855` 2026-11-30; Ollama `v0.40.19` 2026-11-26; mistral.rs `v0.9.5` 2026-10-19; llama-swap `v278` 2026-11-30
- [11]: NVIDIA Dynamo — `v1.7.0` 2026-11-24
- [12]: TGI — `v3.3.7` 2025-12-19
- [13]: `async-openai`, `genai`, Rig — `async-openai` `0.43.0` 2026-11-01; `genai` `v0.7.6` 2026-11-28; Rig `v0.47.1` 2026-11-25

Mechanism of each peer:
- [01]: LiteLLM — OpenAI-shaped proxy over many providers, keys, budgets †
- [02]: Portkey Gateway — Gateway made fully open source 2026-03-24; 2.0 branch idle since March
- [03]: Helicone — Acquired by Mintlify 2026-03-03; maintenance mode; owner changed again by 2026-11-20
- [04]: TensorZero — Archived 2026-06-11; the company wound down
- [05]: `agentgateway` — LLM, MCP, and A2A gateway †
- [06]: Bifrost — Gateway with plugins †
- [07]: Envoy AI Gateway — Repository now `theagentrouter/agent-router`; reason unresolved
- [08]: OpenRouter, Cloudflare AI Gateway, Vercel AI Gateway — Cloudflare caches by exact SHA-256 of the request, off by default
  - Vercel and OpenRouter fail over by provider health
- [09]: `vLLM`, SGLang — GPU inference servers with OpenAI-shaped APIs †
- [10]: `llama.cpp`, Ollama, mistral.rs, llama-swap — CPU and small-GPU serving; llama-swap swaps models behind one port †
- [11]: NVIDIA Dynamo — Distributed serving over vLLM, SGLang, TensorRT-LLM †
- [12]: TGI — Maintenance mode, archived 2026-03-21; points to vLLM and SGLang
- [13]: `async-openai`, `genai`, Rig — Client crates

### [05.6]-[NOTIFICATIONS]

| [INDEX] | [PEER]                   | [FORM_AND_LICENSE]                       | [NEWEST]                                                           |
| :-----: | :----------------------- | :--------------------------------------- | :----------------------------------------------------------------- |
|  [01]   | Novu                     | TypeScript; MIT with enterprise packages | `v3.21.0` 2026-11-23                                               |
|  [02]   | Knock, Courier, SuprSend | Hosted; SDKs Apache-2.0 or MIT           | Knock Node `v1.41.1` 2026-11-10; Courier Node `v10.3.0` 2026-11-24 |
|  [03]   | Apprise                  | Python; BSD-2-Clause                     | `v2.3.0` 2026-11-20                                                |

Mechanism of each peer:

| [INDEX] | [PEER]                   | [MECHANISM]                                                                                                |
| :-----: | :----------------------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | Novu                     | Workflows of channel steps, delays, digests, an in-app inbox; self-hosted on MongoDB and Redis with BullMQ |
|  [02]   | Knock, Courier, SuprSend | Hosted notification workflows                                                                              |
|  [03]   | Apprise                  | One URL scheme per notification service †                                                                  |

Design worth mining and substrate of each peer:

| [INDEX] | [PEER]                   | [WORTH_MINING]                                                | [SUBSTRATE]       |
| :-----: | :----------------------- | :------------------------------------------------------------ | :---------------- |
|  [01]   | Novu                     | Digest and "email only if the in-app message is unread" steps | No                |
|  [02]   | Knock, Courier, SuprSend | Preference and fallback models †                              | Yes, vendor forms |
|  [03]   | Apprise                  | None                                                          | No                |

### [05.7]-[VERDICT]

Strongest peers: Standard Webhooks as the one signing form, Svix's server for outbound delivery, Resend and Stalwart for mail, APNs, FCM, and Web Push as substrate, Stripe for payment events, LiteLLM and agentgateway among model gateways, vLLM and llama.cpp for serving.

Best ideas to take:
- Standard Webhooks: one verifier and one signer for every vendor that adopted it
  - Resend signs with Svix's headers ‡, and Svix's libraries verify the unbranded ones
- Svix: retry schedule, operational events (`failing`, `exhausted`, `disabled`, `recovered`), `eventId` read-back
- Hookdeck: rates per destination, pause and resume of one destination, `Retry-After` honored
- Outpost: queues as destinations, not HTTP alone
- Expo: tickets then receipts, a send's outcome read in a second phase
- Novu: digests and conditional channel fallback, which durable steps and waits already express
- Vercel and OpenRouter: provider fallback ordered by recent health

What every peer lacks:
- No self-hosted open-source peer verifies a vendor's event, deduplicates it, and commits it into the receiving app's own database before answering
  - Convoy comes closest under a license that forbids hosting it for others
  - Svix Bridge verifies Svix's own signature alone ‡
- No peer joins an outbound send to the transaction that caused it, in the sending app's database
- No peer writes the DNS records of its own mail domain or holds its vendor keys away from every app

Built code and phases: no integration code is built; phase [I] slices I1 to I10 hold it. The relay is Zirbana's build. Svix's server is the outbound member run as itself; since the relay already leases each app's send queues and posts over HTTPS, it could hold outbound webhooks too, removing Svix, its Valkey, and its PostgreSQL (about 75 MiB idle ‡), which is an owner ruling (section 07). Models have no request, design section, or built code.

Paths for the deep-mining pass: `standard-webhooks/standard-webhooks:spec/standard-webhooks.md`, `svix/svix-webhooks:server/svix-server/src/{worker.rs,core/retry.rs}`, `svix/svix-webhooks:bridge/svix-bridge/src/webhook_receiver/verification.rs`, `hook0/hook0:output-worker/src/`, `hookdeck/outpost` destinations, `appleboy/gorush` queue, `BerriAI/litellm` router, `agentgateway/agentgateway` LLM routes, `tensorzero/tensorzero` gateway crate.

## [06]-[BRIEF]

Rows of `BRIEF.md` section 06 this inventory finds short or wrong:

| [INDEX] | [ROW]                               | [STATES]                                   |
| :-----: | :---------------------------------- | :----------------------------------------- |
|  [01]   | [20] Temporal                       | One core in Rust under an SDK per language |
|  [02]   | [19] Cloudflare Workers, job queues | One vendor, or one store each              |
|  [03]   | [18] `launchd`, `systemd`           | One system each, own file format           |
|  [04]   | [14] Coder, [15] E2B, Modal         | Sandbox stopped when idle                  |
|  [05]   | [17] Testcontainers                 | Tests alone, a library per language        |
|  [06]   | [04] Encore                         | Own framework and paid cloud               |
|  [07]   | [03] Aspire                         | App and its needs in code                  |
|  [08]   | None                                | Integrations hold no peer row              |
|  [09]   | None                                | Lone databases hold no peer row            |

Fact of each row:
- [01]: [20] Temporal — Go and Java SDKs are written apart from the core
  - Restate, missing from the table, runs one Rust core under every SDK, Java included since 2026-07
- [02]: [19] Cloudflare Workers, job queues — DBOS, Hatchet, Absurd, Restate, Inngest, Trigger.dev, Windmill, duroxide, and Apalis are absent
  - DBOS takes a send in the app's own transaction
- [03]: [18] `launchd`, `systemd` — Homebrew's `service do` and home-manager render one declaration into both, and `service-manager` and `kardianos/service` install under both
- [04]: [14] Coder, [15] E2B, Modal — E2B pauses on timeout and resumes on activity
  - Daytona, absent, went closed-source in 2026-06
  - Vercel, Cloudflare, Docker Sandboxes, `agent-sandbox` absent
- [05]: [17] Testcontainers — Holds; its reaper Ryuk is the mechanism Zirbana took
- [06]: [04] Encore — Its self-hosted image triggers no cron job, so cron is a property of its cloud
- [07]: [03] Aspire — Also session and persistent lifetimes of executables and containers; repository now `microsoft/aspire` at `v17.0.0`
- [08]: None — Svix, Hookdeck, Convoy, Hook0, Standard Webhooks, mail vendors, push services, Stripe, gateways, and notification platforms are absent
- [09]: None — Neon branches expire by `expires_at`, the vendor's own form of an expiring lifetime

## [07]-[OWNER_RULINGS]

- [01]: Does the worker core keep doing its own I/O, or become an I/O-free machine
  - Section 02.4 row [10]: native packages and one pool per process, against Restate's one WASM artifact for every runtime
- [02]: Does the relay absorb outbound webhooks, removing Svix's server
  - Section 05.7: the relay already leases send queues and posts over HTTPS, and Svix adds 2 stores
- [03]: Do sandboxes take an isolation level beyond a container
  - Section 04.3: E2B, Docker Sandboxes, and microsandbox each put a microVM around a sandbox
- [04]: Are models and notifications categories with a request, or vendor modules
  - Section 05.5 and 05.6: `BRIEF.md` names models, and nothing in the design or code holds one
- [05]: Which of section 02.4's rows [01] to [08] enter phase [W2] or [W3]
  - Each is held by 2 or more peers and asked for on their trackers ‡

## [08]-[UNRESOLVED]

- Every mechanism marked `†`, settled by the mining pass reading the paths its row names
- Licenses of `zbus_systemd`, `libsystemd`, `mail-send`, NVIDIA Dynamo, Autumn, Flowglad, and Docker Sandboxes
  - GitHub's API reports each as unasserted, or no public repository was found
- Why `envoyproxy/ai-gateway` now resolves to `theagentrouter/agent-router`
- Whether `crates/worker/tests` runs one case list over both the memory and PostgreSQL stores, settled by reading `tests/memory.rs` and `tests/task.rs`
- `systemd-stdio-bridge` as a D-Bus route over the engine's `russh` channel, settled by one trial against a machine's system manager
- Hosted prices of Svix Ingest, Hookdeck, Knock, Courier, and every model gateway, which no row here depends on

## [09]-[SOURCES]

- [01]: 2026-11-29 — License, newest releases and tags with dates, archive state, last push
  - `https://github.com/<owner>/<repo>` for every repository a row names, by GitHub's GraphQL API
- [02]: 2026-11-29 — README: no longer maintained, development private as of June 2026
  - <https://github.com/daytonaio/daytona>
- [03]: 2026-11-29 — README: maintenance mode
  - <https://github.com/huggingface/text-generation-inference>
- [04]: 2026-11-29 — README: archived, consolidated into one image
  - <https://github.com/localstack/localstack>
- [05]: 2026-11-29 — README: embeddable durable runtime, `Provider` trait, preview
  - <https://github.com/microsoft/duroxide>
- [06]: 2026-11-29 — README and `Cargo.toml`: ready checks, cron, `auto-launcher`
  - <https://github.com/jdx/pitchfork>
- [07]: 2026-11-29 — README: platforms served
  - <https://github.com/chipsenkbeil/service-manager-rs>
- [08]: 2026-11-29 — README: development in the fork, internal use alone
  - <https://github.com/stripe/sync-engine>
- [09]: 2026-11-29 — README: process manager for development and production
  - <https://github.com/pvolok/dekit>
- [10]: 2026-11-29 — README: outbound webhooks and events, self-hosted or managed
  - <https://github.com/hookdeck/outpost>
- [11]: 2026-11-13 — Elastic License 2.0, community edition limits
  - <https://github.com/frain-dev/convoy/blob/main/LICENSE>
  - <https://zeroraised.com/blog/best-webhook-service-for-saas>
- [12]: 2026-09-22, 2026-09-25 — Standalone Activities generally available, on by default
  - <https://www.gobignews.com/technology/temporal-makes-standalone-activities-generally-available>
  - <https://blog.denis256.dev/posts/temporal-v1-32-0-standalone-activities-visibility/>
- [13]: 2026-07-16 — Standalone Activities cannot start from a Schedule
  - <https://jacar.es/en/durable-agent-execution-with-temporal/>
- [14]: 2026-07-08, 2026-07-07 — Restate's shared core in Rust as WASM under every SDK, Java last
  - <https://www.linkedin.com/posts/paveltcholakov_restates-shared-sdk-core-the-core-client-side-activity-7480514497762201600-pvza>
  - <https://www.linkedin.com/posts/stephanewen_almost-all-restate-sdks-share-the-core-durability-activity-7480310462463508480-hUPo>
- [15]: 2025-06-20, 2026-02-20 — Connect and its heartbeat fault
  - <https://www.inngest.com/changelog/2025-06-20-connect>
  - <https://github.com/inngest/inngest/issues/3725>
- [16]: 2026-11-05 — Self-hosted image triggers no cron
  - <https://encore.dev/articles/infrastructure-from-code>
- [17]: 2026-11-14, 2026-06-02 — Aspire session and persistent lifetimes, explicit start
  - <https://www.mertozen.com/en/blog/apphost-ile-orchestration-resource-withreference-waitfor-parameter>
  - <https://github.com/microsoft/aspire/pull/17825>
- [18]: 2026-11-10, 2026-03-03, 2026-10-15 — Workflows limits, steps, waits
  - <https://developers.cloudflare.com/changelog/post/2026-11-10-per-workflow-concurrency-limits/>
  - <https://developers.cloudflare.com/changelog/post/2026-03-03-step-limits-to-25k/>
  - <https://whoooop.co.uk/blog/cloudflare-workflows>
- [19]: 2026-10-22 — Dapr 1.19 scheduler and reminders
  - <https://blog.dapr.io/posts/2026/10/22/dapr-v1.19-is-now-available/>
- [20]: 2026-11-17 — Step Functions Standard and Express contracts
  - <https://www.softwareletters.com/p/sl-169-aws-services-44-120-aws-step-functions-standard-vs-express-and-the-saga-where-failed-means-un>
- [21]: 2025-08-15, 2025-08-13 — Branch expiration, up to 30 days, periodic cleanup job
  - <https://neon.com/docs/changelog/2025-08-15>
  - <https://neon.com/blog/expire-neon-branches-automatically>
- [22]: 2026-10-19 — Public engine development slowed after 2025
  - <https://www.software-lifecycle.com/sites/neon>
- [23]: 2026-11-23, 2026-11-08 — E2B 5-minute default, `on_timeout` pause, `auto_resume`
  - <https://e2b.dev/resources/run-ai-generated-code-safely>
  - <https://www.beam.cloud/blog/e2b-pricing-explained>
- [24]: 2025-09-19, 2026-11-22 — Modal `idle_timeout`, 24-hour cap
  - <https://modal.com/blog/modal-product-update-sep-2025>
  - <https://awesome.tools/apps/modal>
- [25]: 2026-09-30, 2026-08-22 — Sandbox SDK 1.0, 10-minute default sleep
  - <https://developers.cloudflare.com/changelog/post/2026-09-30-sandbox-sdk-1-0/>
  - <https://quidproquo.cc/posts/ai/2026-08-22-cloudflare-sandboxes-en/>
- [26]: 2026-09-13, 2026-11-11 — Vercel Sandbox sessions and persistence
  - <https://istarsoft.com/guides/vercel-sandbox-64gb-storage-default/>
  - <https://cadenya.com/other-content/running-agent-code-in-vercel-sandbox>
- [27]: 2026-09-21 — Fly `auto_stop_machines`, `auto_start_machines`, `min_machines_running`
  - <https://tellmewhendown.com/blog/fly-io-machines-auto-stop>
- [28]: 2025-11-11, 2026-04-13, 2026-03-27 — `agent-sandbox` warm pools, shutdown time, policies
  - <https://opensource.googleblog.com/2025/11/unleashing-autonomous-ai-agents-why-kubernetes-needs-a-new-standard-for-agent-execution.html>
  - <https://github.com/kubernetes-sigs/agent-sandbox/pull/583>
  - <https://github.com/kubernetes-sigs/agent-sandbox/pull/480>
- [29]: 2026-11-06 — Docker Sandboxes: microVM with a private Docker Engine
  - <https://www.docker.com/blog/docker-sandboxes-vs-containers/>
- [30]: 2026-09-02, 2026-08-31 — Svix Ingest and Hookdeck Event Gateway
  - <https://devops-daily.com/comparisons/svix-vs-hookdeck>
  - <https://nango.dev/blog/best-webhook-infrastructure-and-management-tools-for-saas-integrations/>
- [31]: 2026-04-16, 2026-11-24 — Cloudflare Email Service sending
  - <https://developers.cloudflare.com/changelog/post/2026-04-16-email-sending-public-beta/>
  - <https://developers.cloudflare.com/changelog/post/2026-11-24-email-sending-workers-free/>
- [32]: 2026-10-16, 2026-11-12 — Postmark's unsigned webhooks, SendGrid Inbound Parse
  - <https://groundmail.dev/guides/best-transactional-email-apis/>
  - <https://www.send.io/blog/best-transactional-email-services-2026>
- [33]: 2026-11-16 — Lemon Squeezy closes, payments end 2027-03-31
  - <https://www.lemonsqueezy.com/blog/saying-goodbye-to-lemon-squeezy>
- [34]: 2026-03-03, 2026-10-27, 2026-11-20 — Helicone acquired, maintenance, ownership changes
  - <https://www.mintlify.com/blog/mintlify-acquires-helicone>
  - <https://druce.ai/governance/wiki/vendors/helicone>
  - <https://aiolum.com/story/helicone/>
- [35]: 2026-03-24, 2026-10-19 — Portkey open source, 2.0 branch idle
  - [globenewswire.com: Portkey's gateway is now fully open source][portkey-open-source]
  - <https://www.reviewramble.com/github-repos/portkey-gateway>
- [36]: 2026-06-13, 2026-06-14 — TensorZero wound down, repository archived
  - <https://hackerneue.com/item?id=48518120>
  - <https://thecontext.dev/en/news/2026-06-14-tensorzero-archived/>
- [37]: 2026-10-24, 2026-08-09 — Cloudflare AI Gateway cache key, provider failover
  - <https://metarix.io/ai-gateways-compared>
  - <https://www.stackscout.net/articles/cc_20260809_172544.html>
- [38]: 2026-11-05, 2026-10-13 — Novu workflows, self-hosting on MongoDB and Redis
  - <https://www.novu.co/blog/novu-vs-knock-vs-courier/>
  - <https://idealogic.io/blog/knock-vs-novu>
- [39]: 2026-10-11 — Svix's libraries verify unbranded `webhook-*` headers
  - <https://webhookrelay.com/blog/webhooks-as-a-service-comparison/>

[portkey-open-source]: https://www.globenewswire.com/news-release/2026/03/24/3261574/0/en/portkey-s-gateway-is-now-fully-open-source-processing-over-1-trillion-tokens-every-day.html
