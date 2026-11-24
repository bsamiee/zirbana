# [WORKER_CONTRACT]

Facts behind the worker track: every behavior the specs promise for the worker library, every value they leave to code, and what each external crate named for the worker provides at its newest release. The specs were read at commit `217e29a`, and the crates were read from their published source on 2026-11-24, each at its newest release on crates.io, a prerelease included, with the pgmq extension's SQL read at tag `v1.13.2`. A spec row cites `file:line` under `docs/`, and a crate row cites `file:line` from that crate's root. The file records facts and decides nothing: no row fills a gap, and no row picks a crate.

## [01]-[PROMISES]

Each behavior the specs promise, as precondition, action, and postcondition:

| [INDEX] | [SUBJECT]          | [PRECONDITION]                                              | [ACTION]                                                       | [POSTCONDITION]                                                                                     | [SOURCE]                                                         |
| :-----: | :----------------- | :---------------------------------------------------------- | :------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Queue lease        | A `queue` worker runs, and a message is visible             | The core reads the message                                     | The message is held for this reader by a visibility timeout, per message                            | `DESIGN.md:916`, `SHAPE.md:481`, `SHAPE.md:493`                  |
|  [02]   | Lease renewal      | A handler runs on a held message                            | The core renews the lease                                      | The message stays held while the handler runs                                                       | `SHAPE.md:481`, `DESIGN.md:916`, `SHAPE.md:508`                  |
|  [03]   | Timeout            | A handler's `timeout` passes                                | The core stops renewal, and the language's own cancellation reaches the handler | The lease lapses, and the old handler may still be running                         | `SHAPE.md:459`, `SHAPE.md:471`, `DESIGN.md:929`, `DESIGN.md:930`, `ARCHITECTURE.md:324`, `ARCHITECTURE.md:325` |
|  [04]   | Crash              | A process dies while it holds work                          | None                                                           | The work returns to the queue                                                                       | `SHAPE.md:508`                                                   |
|  [05]   | Success            | A handler completes its work                                | The core acknowledges it                                       | The work is removed                                                                                 | `SHAPE.md:508`, `SHAPE.md:472`                                   |
|  [06]   | Delivery           | Any queue                                                   | Any read                                                       | At least once, no ordering, and a handler can see one message twice                                 | `SHAPE.md:481`, `SHAPE.md:508`, `DESIGN.md:916`                  |
|  [07]   | Attempts           | A message is handed to a handler                            | The core builds the handler's context                          | The context holds the id and the attempt, and the attempt is the envelope's read count              | `SHAPE.md:457`, `ARCHITECTURE.md:323`, `DESIGN.md:916`           |
|  [08]   | Retry fields       | A worker states `retry`                                     | The core reads `attempts`, `backoff`, `cap`, and `dead`        | `cap` bounds a delay, and `dead` names the place work goes after its attempts                       | `SHAPE.md:460`, `SHAPE.md:433`, `SHAPE.md:509`                   |
|  [09]   | Retry after delay  | A handler asks for a retry after a delay                    | The language sends Complete with retry and a delay             | The work becomes visible again after that delay                                                     | `SHAPE.md:472`, `ARCHITECTURE.md:318`                            |
|  [10]   | Fail without retry | A handler fails its work without retry                      | The language sends Complete with fail                          | No further attempt is made                                                                          | `SHAPE.md:472`, `ARCHITECTURE.md:318`                            |
|  [11]   | Last attempt       | Work has used its `attempts`                                | The core decides the next step                                 | The work goes to the `dead` place                                                                   | `SHAPE.md:460`, `SHAPE.md:481`, `SHAPE.md:509`, `DESIGN.md:916`  |
|  [12]   | Send               | A process holds a queue value                               | `send(queue, payload, { key, delay })`                         | The payload is enqueued with a dedup key and a delay, through the core                              | `SHAPE.md:449`, `SHAPE.md:469`, `ARCHITECTURE.md:319`, `ARCHITECTURE.md:328` |
|  [13]   | Send without library | The store is the default store                            | A process calls `pgmq.send` in its own transaction             | The message is enqueued with no worker library                                                      | `SHAPE.md:470`, `DESIGN.md:413`, `DESIGN.md:942`, `DESIGN.md:943` |
|  [14]   | Retention          | A queue states `retention`                                  | The store keeps finished and dead work                         | Finished and dead work is kept for that long                                                        | `SHAPE.md:428`, `SHAPE.md:469`                                   |
|  [15]   | Payload            | A language wraps a queue with a payload type                | Send and receive                                               | JSON on the wire, typed per language, no schema across languages                                    | `SHAPE.md:468`, `DESIGN.md:944`                                  |
|  [16]   | Install            | A program has no backend                                    | The library's `install` call runs                              | The queue's SQL is installed, where in a backend the engine installs it                             | `SHAPE.md:467`, `DESIGN.md:361`, `ARCHITECTURE.md:329`           |
|  [17]   | Link               | A program holds `{ store, url, name }`                      | `queue(value)` or `stream(value)`                              | The worker reaches the member that `store` names, from an accessor or a value written by hand       | `SHAPE.md:465`, `SHAPE.md:466`, `DESIGN.md:360`, `DESIGN.md:941` |
|  [18]   | Endpoint           | A queue lives on PostgreSQL                                 | The worker connects                                            | It uses the direct endpoint, never the pooled one                                                   | `DESIGN.md:356`, `DESIGN.md:408`                                 |
|  [19]   | Schedule           | `schedule(cron, { into })` runs in any number of copies     | Each copy reaches a time slot                                  | The slot is enqueued once into `into`, deduplicated per slot by the store                           | `SHAPE.md:483`, `SHAPE.md:487`, `DESIGN.md:918`, `DESIGN.md:923` |
|  [20]   | Cron time          | A cron expression                                           | The core reads it                                              | It is read in UTC                                                                                   | `SHAPE.md:488`, `DESIGN.md:924`                                  |
|  [21]   | Schedule queue     | A schedule names `into`                                     | None                                                           | That queue belongs to the schedule's worker alone                                                   | `SHAPE.md:487`, `DESIGN.md:924`                                  |
|  [22]   | Memory schedule    | A schedule's `into` is a `memory()` queue                   | Slots fire                                                     | They fire inside one process alone, and the promise says so                                         | `SHAPE.md:489`, `DESIGN.md:925`                                  |
|  [23]   | Consumer group     | A `stream` worker runs                                      | The core reads the stream                                      | The worker's name is its consumer group, and its position is kept in the store under that name      | `SHAPE.md:490`, `DESIGN.md:917`                                  |
|  [24]   | Stream reader      | Several replicas run one stream worker                      | Each tries the lease key                                       | One reads, and the others idle on the lease                                                         | `SHAPE.md:490`, `SHAPE.md:493`, `DESIGN.md:928`                  |
|  [25]   | Stream batches     | A stream holds records past the kept position               | The core reads                                                 | Records arrive in batches, in order for the one reader, and replay from a position is possible      | `SHAPE.md:482`, `DESIGN.md:917`, `DESIGN.md:927`                 |
|  [26]   | Stream start       | A worker name is new to the stream                          | The core creates its position                                  | Reading begins at `from`: `'start'` or `'end'`                                                      | `SHAPE.md:491`, `SHAPE.md:434`, `DESIGN.md:927`                  |
|  [27]   | Concurrency        | A worker states `concurrency`                               | Work arrives                                                   | At most that many pieces run at once, limited by the language's own primitives                      | `SHAPE.md:458`, `SHAPE.md:511`, `ARCHITECTURE.md:299`, `ARCHITECTURE.md:325` |
|  [28]   | Memory queue       | `memory()` is called                                        | A worker reads it                                              | Same fields and promises as a queue, with no durability, for tests and programs with no backend     | `SHAPE.md:485`, `DESIGN.md:920`, `DESIGN.md:921`, `BRIEF.md:258` |
|  [29]   | Shutdown           | A process is told to stop                                   | Shutdown runs in two phases                                    | Work in progress finishes within a grace period that sits between the phases                        | `SHAPE.md:510`, `ARCHITECTURE.md:320`, `DESIGN.md:661`           |
|  [30]   | Poll               | A language calls poll                                       | The core answers                                               | Work, or a cancel or a shutdown with its reason                                                     | `ARCHITECTURE.md:317`, `ARCHITECTURE.md:322`, `DESIGN.md:931`    |
|  [31]   | Complete           | A handler ends                                              | The language calls complete                                    | Ok, retry after a delay, or fail without retry                                                      | `ARCHITECTURE.md:318`                                            |
|  [32]   | Envelope           | The core hands work to a language                           | It serializes an envelope                                      | The store's own row (id, read count, enqueued time, headers) and payload bytes                      | `ARCHITECTURE.md:316`                                            |
|  [33]   | Trace context      | A message is sent and later handled                         | Its headers carry `traceparent`                                | Each language opens the handler's span through its own OpenTelemetry API, and the core exports none | `SHAPE.md:512`, `ARCHITECTURE.md:326`, `ARCHITECTURE.md:327`     |
|  [34]   | Serialized interface | A binding talks to the core                               | Through serialized messages alone                              | Every binding uses one interface, defined once                                                      | `ARCHITECTURE.md:302`, `ARCHITECTURE.md:312`                     |
|  [35]   | Runtime            | A process loads the core                                    | The core does its own I/O                                      | One tokio runtime serves one process                                                                | `ARCHITECTURE.md:303`, `ARCHITECTURE.md:330`                     |
|  [36]   | Decisions          | Retry, backoff, lease schedule, dead-lettering, cron arithmetic, shutdown order | Code computes them                         | One module with no I/O, no clock, and no async runtime, tested alone                                | `ARCHITECTURE.md:304`, `STANDARD.md:143`                         |
|  [37]   | Store modules      | The crate is built                                          | Cargo features select stores                                   | `postgres` and `valkey` behind features, `memory` with none                                         | `ARCHITECTURE.md:305`                                            |
|  [38]   | Hooks              | A worker states hooks                                       | Work runs                                                      | Functions are called around each piece of work                                                      | `SHAPE.md:461`                                                   |
|  [39]   | Replicas           | A worker runs in several replicas                           | None                                                           | It is correct with no knowledge of replicas, on a machine and in a cluster alike                    | `SHAPE.md:493`, `SHAPE.md:494`, `DESIGN.md:923`                  |
|  [40]   | Rust               | A Rust program uses workers                                 | It calls crate `worker`                                        | No binding sits between the program and the core                                                    | `SHAPE.md:634`, `ARCHITECTURE.md:296`                            |
|  [41]   | Independence       | A program has no backend                                    | It uses workers                                                | The library depends on nothing else of this product                                                 | `SHAPE.md:464`, `ARCHITECTURE.md:309`                            |
|  [42]   | Process            | `run(...)` is called                                        | Sources run inside that process                                | A worker process is long-running, and nothing of its sources reaches a deploy                       | `SHAPE.md:438`, `SHAPE.md:517`, `DESIGN.md:939`                  |
|  [43]   | Store choice       | A source names its store                                    | The core picks the store module                                | PostgreSQL, Valkey, or a vendor's service each answer one value, and Redis is no requirement        | `SHAPE.md:513`, `DESIGN.md:946`                                  |
|  [44]   | Stream store       | A stream's default store                                    | None                                                           | Valkey streams, an instance of its own with no eviction and an append-only file                     | `DESIGN.md:357`, `DESIGN.md:358`                                 |
|  [45]   | Queue store        | A queue's default store                                     | None                                                           | pgmq on PostgreSQL: `read` with a visibility timeout, `set_vt` to renew, `read_ct` as attempts, `archive`, `headers` | `DESIGN.md:355`, `DESIGN.md:412`, `research/builder-review.md:132` |

## [02]-[REFUSALS]

Each refusal the specs name. `STANDARD.md:36` states that a refusal is one variant naming its subject, built where its rule is tested:

| [INDEX] | [REFUSED]                                              | [NAMED_BY]                | [SOURCE]                         |
| :-----: | :----------------------------------------------------- | :------------------------ | :------------------------------- |
|  [01]   | A second worker on one queue in one program            | The worker's name         | `SHAPE.md:486`, `DESIGN.md:926`  |
|  [02]   | `concurrency` above one on a `stream` source           | Not stated                | `SHAPE.md:492`, `DESIGN.md:928`  |
|  [03]   | An option a member cannot honor                        | The option's name         | `SHAPE.md:495`, `DESIGN.md:932`  |

- No spec line names a refusal for an invalid cron expression, an invalid duration string, a payload that fails to decode, or a queue name the store rejects
- pgmq itself refuses a queue name over 47 characters and one holding `$`, `;`, `--`, or `'`: `pgmq.sql:1204`, `pgmq.sql:364`

## [03]-[GAPS]

Each value the specs leave unstated that code must fix. No row proposes a value:

| [INDEX] | [VALUE]                                                       | [LINES_THAT_TOUCH_IT]                                                       | [WHAT_THE_LINES_SAY]                                                                         |
| :-----: | :------------------------------------------------------------ | :-------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | First delay of an exponential backoff, and its factor         | `SHAPE.md:433`, `SHAPE.md:460`                                              | `backoff: 'exponential'` and `cap: '5m'`, no first delay and no factor                       |
|  [02]   | Jitter                                                        | `SHAPE.md:460`, `SHAPE.md:509`                                              | Nothing; `research/packaging-and-workers.md:141` records Trigger.dev's `randomize` as a peer's |
|  [03]   | Words of `backoff` beyond `'exponential'`                     | `SHAPE.md:433`                                                              | One word appears                                                                             |
|  [04]   | Default `attempts`, `cap`, and `backoff` when `retry` is partial or absent | `SHAPE.md:613`, `SHAPE.md:628`, `SHAPE.md:432`, `SHAPE.md:434`  | Python and C# state `attempts: 5` alone, and three workers state no `retry`                  |
|  [05]   | Words of `dead` beyond `'keep'`, and what `'keep'` does to a message | `SHAPE.md:433`, `SHAPE.md:460`, `SHAPE.md:481`                       | "the place work goes after its attempts"; no place is named                                  |
|  [06]   | Default `dead`                                                | `SHAPE.md:460`                                                              | Nothing                                                                                      |
|  [07]   | Where work goes after Complete with fail                      | `SHAPE.md:472`, `ARCHITECTURE.md:318`                                       | "fails it without retry"; dead place or removal is not said                                  |
|  [08]   | Whether a requested retry uses an attempt                     | `ARCHITECTURE.md:318`, `ARCHITECTURE.md:323`                                | Attempt is the read count, and every read counts                                             |
|  [09]   | How a thrown error or rejected promise maps to an outcome     | `SHAPE.md:472`                                                              | Three outcomes, and no mapping from an exception                                             |
|  [10]   | Lease length                                                  | `SHAPE.md:481`, `DESIGN.md:916`                                             | "a visibility timeout per message"; peers use 30 s (BullMQ) and 15 min (pg-boss) by `research/builder-review.md:117`, `research/builder-review.md:121` |
|  [11]   | Renewal interval                                              | `SHAPE.md:481`, `ARCHITECTURE.md:324`                                       | Renewal exists; BullMQ renews at half by `research/builder-review.md:117`                    |
|  [12]   | Poll interval, and whether an idle reader waits by sleep or by `LISTEN` | `SHAPE.md:508`, `DESIGN.md:408`                                   | Polling exists; `LISTEN` breaks under transaction pooling, and the queue uses the direct endpoint |
|  [13]   | Messages read per queue poll                                  | `SHAPE.md:481`                                                              | Nothing                                                                                      |
|  [14]   | Batch size of a stream read, and its blocking wait            | `SHAPE.md:482`, `DESIGN.md:927`                                             | "in batches"                                                                                 |
|  [15]   | Stream lease key: name, length, renewal, and release          | `SHAPE.md:490`, `DESIGN.md:917`                                             | "a lease key in the store allows one reader"                                                 |
|  [16]   | When a stream position advances, and what a failed record does | `SHAPE.md:482`, `SHAPE.md:460`                                             | Retry fields are stated for workers, and nothing says how they act on a stream               |
|  [17]   | What `attempt` holds on a stream                              | `ARCHITECTURE.md:323`                                                       | Attempt is a read count, which a stream entry holds only as a pending delivery count         |
|  [18]   | Default `from`                                                | `SHAPE.md:491`                                                              | Two words, no default                                                                        |
|  [19]   | Stream trimming                                               | `DESIGN.md:357`, `SHAPE.md:469`                                             | `retention` is stated for a queue alone                                                      |
|  [20]   | Grace period default                                          | `SHAPE.md:510`, `ARCHITECTURE.md:320`, `DESIGN.md:661`                      | "a grace period"; a worker process's `keep` passes a stop time limit                         |
|  [21]   | What each phase of shutdown does, and what happens to work still running after the grace period | `SHAPE.md:510`, `ARCHITECTURE.md:320`        | Two phases with a grace period between them                                                  |
|  [22]   | Which signals start shutdown, and whether the core or the language catches them | `SHAPE.md:510`                                      | "when a process is told to stop"                                                             |
|  [23]   | Format of the serialized messages between the core and a binding | `ARCHITECTURE.md:312`, `STANDARD.md:166`                                 | Five messages; the format is open question [02], settled at phase [W1]                       |
|  [24]   | Words of the reasons carried by cancel and shutdown           | `ARCHITECTURE.md:317`                                                       | "with its reason"; Temporal's are `TIMED_OUT` and `WORKER_SHUTDOWN` by `research/builder-review.md:127` |
|  [25]   | Layout of the envelope's headers and of the payload bytes     | `ARCHITECTURE.md:316`, `SHAPE.md:468`                                       | "headers" and "payload bytes", JSON on the wire                                              |
|  [26]   | Dedup key: scope, lifetime, and the answer to a duplicate send | `SHAPE.md:449`, `SHAPE.md:469`, `ARCHITECTURE.md:319`                      | "a dedup key (`key`)"                                                                        |
|  [27]   | Delay and lease granularity                                   | `SHAPE.md:449`, `SHAPE.md:432`                                              | `'10s'`, `'2m'`                                                                              |
|  [28]   | Grammar of a duration string                                  | `SHAPE.md:428`, `SHAPE.md:432`, `SHAPE.md:449`                              | `'7d'`, `'2m'`, `'5m'`, `'10s'`                                                              |
|  [29]   | Default `retention`, and whether success archives or deletes  | `SHAPE.md:469`, `SHAPE.md:508`                                              | "how long finished and dead work is kept"; "success removes it"                              |
|  [30]   | Default `timeout`                                             | `SHAPE.md:459`                                                              | Three of four example workers state none                                                     |
|  [31]   | Default `concurrency`                                         | `SHAPE.md:458`                                                              | Nothing                                                                                      |
|  [32]   | Cron grammar: five fields, a seconds field, names, `L`, `#`   | `SHAPE.md:435`, `SHAPE.md:488`                                              | One five-field example                                                                       |
|  [33]   | Slot identity, the dedup key of a schedule's message          | `SHAPE.md:487`, `DESIGN.md:918`                                             | "deduplicated per time slot by the store"                                                    |
|  [34]   | What a schedule's message holds, and when ahead of its slot it is enqueued | `SHAPE.md:483`                                                 | "Times, each one a message of the queue it names"                                            |
|  [35]   | Missed slots after downtime                                   | `SHAPE.md:473`                                                              | Catch-up is "planned and undrawn"                                                            |
|  [36]   | Header key of trace context, who writes it on send, and what a missing one does | `SHAPE.md:512`, `ARCHITECTURE.md:326`                      | `traceparent` in the headers                                                                 |
|  [37]   | Names, order, and signatures of hooks                         | `SHAPE.md:461`                                                              | "Functions called around each piece of work"                                                 |
|  [38]   | Version of the queue SQL that `install` writes, and whether it creates the queue | `SHAPE.md:467`, `DESIGN.md:361`                         | `install` exists                                                                             |
|  [39]   | Bound of a `memory()` queue, and its answer to a full queue   | `SHAPE.md:485`, `STANDARD.md:42`                                            | No durability; every concurrent call takes a `NonZero` bound from its caller                 |
|  [40]   | Reconnection to a store after an error, and its backoff       | `SHAPE.md:507`, `SHAPE.md:508`                                              | Nothing                                                                                      |
|  [41]   | Connection count to PostgreSQL per worker process             | `DESIGN.md:356`, `ARCHITECTURE.md:330`                                      | Direct endpoint, one runtime per process                                                     |
|  [42]   | What `run(...)` returns, and how a language learns that a worker stopped | `SHAPE.md:438`, `SHAPE.md:617`                                  | `await run(...)`                                                                             |

## [04]-[RELEASES]

Newest release of each crate on crates.io on 2026-11-24, with the registry's publish date:

| [INDEX] | [CRATE]          | [READ]           | [PUBLISHED] | [PRERELEASE]                  | [NEWEST_STABLE]        | [LICENSE]              | [RUST_VERSION] | [DEFAULT_FEATURES]                                                    |
| :-----: | :--------------- | :--------------- | :---------- | :---------------------------- | :--------------------- | :--------------------- | :------------- | :-------------------------------------------------------------------- |
|  [01]   | `pgmq`           | 0.34.0-alpha.7   | 2026-09-14  | Yes                           | 0.33.7, 2026-05-20     | PostgreSQL             | 1.94.0         | `sqlx` (`Cargo.toml:47`)                                              |
|  [02]   | `sqlx`           | 0.9.1            | 2026-11-18  | No                            | Same                   | MIT OR Apache-2.0      | 1.94.0         | `any`, `macros`, `migrate`, `json` (`Cargo.toml:97`)                  |
|  [03]   | `tokio-postgres` | 0.7.18           | 2026-06-12  | No                            | Same                   | MIT OR Apache-2.0      | 1.85           | `runtime` (`Cargo.toml:43`)                                           |
|  [04]   | `fred`           | 10.1.0           | 2025-02-27  | No                            | Same                   | MIT                    | 1.75           | `transactions`, `i-std` (`Cargo.toml.orig:49`)                        |
|  [05]   | `redis`          | 2.0.0-rc.4       | 2026-11-23  | Yes                           | 1.8.3, 2026-11-23      | BSD-3-Clause           | 1.96           | `acl`, `streams`, `geospatial`, `script`, `num-bigint`, `bloom` (`Cargo.toml.orig:123`) |
|  [06]   | `backon`         | 1.6.0            | 2025-10-18  | No                            | Same                   | Apache-2.0             | 1.85           | `std`, `std-blocking-sleep`, `tokio-sleep`, `gloo-timers-sleep` (`Cargo.toml:40`) |
|  [07]   | `croner`         | 5.0.0            | 2026-11-21  | No                            | Same                   | MIT                    | 1.85           | `std`, `chrono` (`Cargo.toml:51`)                                     |
|  [08]   | `jiff`           | 1.0.2            | 2026-11-21  | No                            | Same                   | Unlicense OR MIT       | 1.85           | `std`, `tz-system`, `tz-fat`, three `tzdb-*`, `perf-inline` (`Cargo.toml:81`) |
|  [09]   | `tokio`          | 1.54.1           | 2026-10-21  | No; 1.54.0 is yanked          | Same                   | MIT                    | 1.85           | None (`Cargo.toml:70`)                                                |
|  [10]   | `tokio-util`     | 0.7.20           | 2026-10-09  | No                            | Same                   | MIT                    | 1.85           | None (`Cargo.toml:55`)                                                |
|  [11]   | `bytes`          | 1.12.2           | 2026-11-17  | No                            | Same                   | MIT                    | 1.57           | `std` (`Cargo.toml:58`)                                               |
|  [12]   | `napi`           | 3.16.3           | 2026-11-23  | No                            | Same                   | MIT                    | 1.88           | `napi4`, `dyn-symbols` (`Cargo.toml:57`)                              |
|  [13]   | `pyo3`           | 0.30.1           | 2026-10-14  | No; 0.30.0 never reached crates.io | Same              | MIT OR Apache-2.0      | 1.85           | `macros` (`Cargo.toml:110`)                                           |
|  [14]   | `csbindgen`      | 1.9.8            | 2026-05-20  | No                            | Same                   | MIT                    | None stated    | No feature table                                                      |

- `sqlx` is a facade, and its code sits in `sqlx-core` 0.9.1 and `sqlx-postgres` 0.9.1, read beside it; its changelog dates 0.9.1 to 2026-11-17 (`sqlx-0.9.1/CHANGELOG.md:8`)
- croner's changelog dates 5.0.0 to 2026-11-22 (`CHANGELOG.md:3`), a day after the registry
- `pgmq`'s last stable line is 0.33, and its seven 0.34 alphas run from 2026-07 to 2026-09
- `tokio-util` stays at 0.x, and `jiff` states "indefinite commitment to 1.x.y" (`jiff-1.0.2/CHANGELOG.md:25`)
- The pgmq extension's newest release is `v1.13.2` of 2026-11-18, after `v1.13.1` of 2026-10-20, by `gh release list -R pgmq/pgmq`
- The first tokio archive extracted short, so tokio rows cite a second extraction whose `Cargo.toml` is byte-identical
- `fred` and `csbindgen` carry no dated changelog, so their dates are the registry's alone; `fred`'s 10.1.0 is 21 months older than this reading, and `csbindgen`'s 1.9.8 came six months after 1.9.7
- `redis` 2.0.0 runs four release candidates from 2026-10-24 to 2026-11-23, beside a stable 1.8 line (`redis-2.0.0-rc.4/CHANGELOG.md:1`, `:17`, `:39`, `:64`, `:124`)
- Read beside the binding crates: `napi-derive` 3.7.2, `napi-derive-backend` 8.0.0, and `pyo3-async-runtimes` 0.30.0 of 2026-10-15

## [05]-[PGMQ_SQL]

Functions of `pgmq-extension/sql/pgmq.sql` at tag `v1.13.2` (head commit `51468f6`, 2026-11-17) that a worker would call. Every queue function runs as `SECURITY INVOKER` with `search_path` pinned (`pgmq.sql:139`):

| [INDEX] | [FUNCTION]                                                                                  | [RETURNS]                    | [DOES]                                                                                                                         | [SOURCE]          |
| :-----: | :------------------------------------------------------------------------------------------ | :--------------------------- | :----------------------------------------------------------------------------------------------------------------------------- | :---------------- |
|  [01]   | `create(queue_name text)`                                                                   | `void`                       | Calls `create_non_partitioned`                                                                                                 | `pgmq.sql:1643`   |
|  [02]   | `create_non_partitioned(queue_name text)`                                                   | `void`                       | Takes an advisory lock, creates `q_<name>` and `a_<name>`, a `vt` index, an `archived_at` index, and a `meta` row, idempotently | `pgmq.sql:1234`   |
|  [03]   | `create_unlogged(queue_name text)`                                                          | `void`                       | The same with an unlogged queue table                                                                                          | `pgmq.sql:1322`   |
|  [04]   | `create_partitioned(queue_name text, partition_interval text = '10000', retention_interval text = '100000', premake int = 4)` | `void` | Requires `pg_partman`; sets `retention` on both the queue table and the archive table                       | `pgmq.sql:1626`, `pgmq.sql:1440`, `pgmq.sql:1527`, `pgmq.sql:1596` |
|  [05]   | `send(queue_name text, msg jsonb, headers jsonb, delay timestamptz)`                        | `setof bigint`               | Inserts one row with `vt = delay`, returns `msg_id`                                                                            | `pgmq.sql:725`    |
|  [06]   | `send(queue_name, msg)`, `send(…, headers)`, `send(…, delay int)`, `send(…, delay timestamptz)`, `send(…, headers, delay int)` | `setof bigint` | Overloads; an integer delay is whole seconds through `make_interval(secs => delay)`                   | `pgmq.sql:748`, `pgmq.sql:756`, `pgmq.sql:765`, `pgmq.sql:774`, `pgmq.sql:783` |
|  [07]   | `send_batch(queue_name text, msgs jsonb[], headers jsonb[], delay timestamptz)` and four overloads | `setof bigint`         | Refuses an empty `msgs` and a `headers` array of another length                                                                | `pgmq.sql:836`, `pgmq.sql:799`, `pgmq.sql:805` |
|  [08]   | `read(queue_name text, vt int, qty int, conditional jsonb = '{}')`                          | `setof pgmq.message_record`  | Selects visible rows by `msg_id` order with `FOR UPDATE SKIP LOCKED`, sets `vt = clock_timestamp() + vt seconds`, increments `read_ct`, sets `last_read_at` | `pgmq.sql:375`, `pgmq.sql:392`, `pgmq.sql:398`, `pgmq.sql:403` |
|  [09]   | `read_with_poll(queue_name text, vt int, qty int, max_poll_seconds int = 5, poll_interval_ms int = 100, conditional jsonb = '{}')` | `setof pgmq.message_record` | Repeats `read` inside the server, sleeping `pg_sleep` between tries, until a row or the poll time ends | `pgmq.sql:551`, `pgmq.sql:566`, `pgmq.sql:606` |
|  [10]   | `set_vt(queue_name text, msg_id bigint, vt timestamptz)`                                    | `setof pgmq.message_record`  | `UPDATE … SET vt = $1 WHERE msg_id = $2`, with no check of who holds the message                                               | `pgmq.sql:1047`, `pgmq.sql:1056` |
|  [11]   | `set_vt(queue_name, msg_id, vt int)`, and the same two over `msg_ids bigint[]`              | `setof pgmq.message_record`  | The integer form adds whole seconds to `clock_timestamp()`                                                                     | `pgmq.sql:1068`, `pgmq.sql:1074`, `pgmq.sql:1098` |
|  [12]   | `delete(queue_name text, msg_id bigint)`                                                    | `boolean`                    | Deletes by `msg_id` alone                                                                                                      | `pgmq.sql:678`    |
|  [13]   | `delete(queue_name text, msg_ids bigint[])`                                                 | `setof bigint`               | The same for an array                                                                                                          | `pgmq.sql:703`    |
|  [14]   | `archive(queue_name text, msg_id bigint)`                                                   | `boolean`                    | Moves the row to `a_<name>` in one statement, by `msg_id` alone                                                                | `pgmq.sql:615`    |
|  [15]   | `archive(queue_name text, msg_ids bigint[])`                                                | `setof bigint`               | The same for an array                                                                                                          | `pgmq.sql:648`    |
|  [16]   | `pop(queue_name text, qty int = 1)`                                                         | `setof pgmq.message_record`  | Reads and deletes in one statement, with no lease                                                                              | `pgmq.sql:1018`   |
|  [17]   | `purge_queue(queue_name text)`                                                              | `bigint`                     | Counts, then `TRUNCATE`s the queue table                                                                                       | `pgmq.sql:990`    |
|  [18]   | `drop_queue(queue_name text)`                                                               | `boolean`                    | Drops the queue                                                                                                                | `pgmq.sql:1133`   |
|  [19]   | `metrics(queue_name text)`, `metrics_all()`                                                 | `pgmq.metrics_result`        | Length, visible length, newest and oldest age in seconds, total sent, scrape time                                              | `pgmq.sql:908`, `pgmq.sql:968`, `pgmq.sql:896` |
|  [20]   | `list_queues()`                                                                             | `setof pgmq.queue_record`    | Rows of `pgmq.meta`                                                                                                            | `pgmq.sql:982`    |
|  [21]   | `enable_notify_insert(queue_name text, throttle_interval_ms int = 250)`                     | `void`                       | Adds a deferrable trigger that sends `NOTIFY pgmq.q_<name>.INSERT`, throttled                                                  | `pgmq.sql:1838`, `pgmq.sql:1831` |
|  [22]   | `disable_notify_insert(queue_name text)`                                                    | `void`                       | Removes it                                                                                                                     | `pgmq.sql:1875`   |
|  [23]   | `acquire_queue_lock(queue_name text)`                                                       | `void`                       | `pg_advisory_xact_lock(hashtext('pgmq.queue_' || name))`                                                                       | `pgmq.sql:154`    |
|  [24]   | `read_grouped`, `read_grouped_head`, `read_grouped_rr`, each with a `_with_poll` form        | `setof pgmq.message_record`  | FIFO per group by header `x-pgmq-group`                                                                                        | `pgmq.sql:418`, `pgmq.sql:282`, `pgmq.sql:163`, `pgmq.sql:178` |

Shapes:
- `pgmq.message_record` is `msg_id bigint, read_ct int, enqueued_at timestamptz, last_read_at timestamptz, vt timestamptz, message jsonb, headers jsonb` (`pgmq.sql:116`)
- A queue table holds those columns with `msg_id` as an identity primary key (`pgmq.sql:1246`), and an archive table adds `archived_at` (`pgmq.sql:1266`)
- No table holds a unique column besides `msg_id`, and no function takes a dedup key (`pgmq.sql:725`, `pgmq.sql:1246`)
- `message` and `headers` are `jsonb`, which stores parsed JSON, so the bytes a sender wrote are not the bytes a reader gets back
- A queue name becomes `lower(prefix || '_' || name)` (`pgmq.sql:369`)

## [06]-[PGMQ_CRATE]

`pgmq` 0.34.0-alpha.7, from `pgmq-rs` at commit `80817f4` (`.cargo_vcs_info.json`):

| [INDEX] | [JOB]                   | [MEMBER]                                                                                                     | [SOURCE]                                                    |
| :-----: | :---------------------- | :----------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | Client                  | `PGMQueueExt { url, connection: Pool<Postgres> }`, `new(url, max_connections)`, `new_with_pool(pool)`        | `src/pg_ext/mod.rs:26`, `src/pg_ext/mod.rs:47`, `src/pg_ext/mod.rs:56` |
|  [02]   | Own pool                | `PgPoolOptions` with `acquire_timeout(10 s)` and the caller's `max_connections`                              | `src/util.rs:34`                                            |
|  [03]   | Read with lease         | `read`, `read_batch(queue, vt, qty)`, each with a `_with_cxn` form taking any `sqlx::Executor`              | `src/pg_ext/mod.rs:607`, `src/pg_ext/mod.rs:637`, `src/pg_ext/mod.rs:615` |
|  [04]   | Poll                    | `read_with_poll`, `read_batch_with_poll`, defaulting to 5 s and 250 ms, where the SQL defaults to 100 ms     | `src/pg_ext/mod.rs:20`, `src/pg_ext/mod.rs:665`, `pgmq.sql:556` |
|  [05]   | Renew                   | `set_vt(queue, msg_id, vt)`                                                                                  | `src/pg_ext/mod.rs:409`                                     |
|  [06]   | Acknowledge             | `delete`, `delete_batch`, `archive`, `archive_batch`                                                         | `src/pg_ext/mod.rs:1054`, `src/pg_ext/mod.rs:993`, `src/pg_ext/mod.rs:1010` |
|  [07]   | Send                    | `send`, `send_delay`, `send_delay_with_headers`, `send_batch_with_delay_with_headers`                        | `src/pg_ext/mod.rs:429`, `src/pg_ext/mod.rs:459`, `src/pg_ext/mod.rs:489`, `src/pg_ext/mod.rs:574` |
|  [08]   | Send in a transaction   | Every `_with_cxn` form takes an executor, a `Transaction` among them                                         | `src/pg_ext/mod.rs:419`, `src/queue/sqlx/mod.rs:31`         |
|  [09]   | Create                  | `create`, `create_unlogged`, `create_partitioned`, `purge_queue`, `drop_queue`                               | `src/pg_ext/mod.rs:233`, `src/pg_ext/mod.rs:246`, `src/pg_ext/mod.rs:291`, `src/pg_ext/mod.rs:366`, `src/pg_ext/mod.rs:351` |
|  [10]   | Install                 | `install_sql_from_embedded`, `install_sql_from_github`, `installed_version`, under `install-sql*` features    | `src/pg_ext/mod.rs:149`, `src/pg_ext/mod.rs:133`, `src/pg_ext/mod.rs:117` |
|  [11]   | Envelope                | `Message<T, H> { msg_id: i64, read_ct: i32, enqueued_at, last_read_at, vt: DateTime<Utc>, message: T, headers: Option<H> }` | `src/types/mod.rs:83`                        |
|  [12]   | Durations               | `VisibilityTimeoutOffset` is `Duration<Seconds>`, an `i32` capped at its bounds, from integers, `std` or `chrono` durations | `src/types/mod.rs:12`, `src/types/duration.rs:113`, `src/types/duration.rs:225` |
|  [13]   | Errors                  | `PgmqError`: JSON, URL, database, queue name, install                                                        | `src/errors.rs:8`                                           |
|  [14]   | Other clients           | Trait `Queue` over `&PgPool`, `&mut PgConnection`, `&tokio_postgres::Client`, and diesel, under `queue-experimental`, "considered unstable" | `src/queue/mod.rs:1`, `src/queue/mod.rs:37`, `src/queue/sqlx/mod.rs:35`, `src/queue/rust_postgres/tokio_postgres.rs:6` |

What it cannot do that the contract needs:
- No dedup key on send, no guarded renewal or completion, no retention for a queue that is not partitioned, and no schedule
- Its SQL strings use the integer forms of `send` and `set_vt` alone, so a lease and a delay are whole seconds (`src/queue/sql.rs:19`, `src/queue/sql.rs:39`)
- Its embedded SQL is version 1.13.0 (`src/install/embedded/pgmq.control:2`), behind the extension's 1.13.2
- It states PostgreSQL 14 to 18 (`src/lib.rs:22`)

Features and dependencies:
- Default is `sqlx` (`Cargo.toml:47`), whose dependency line turns on `sqlx` features `runtime-tokio`, `postgres`, `chrono`, `json` (`Cargo.toml:223`)
- Non-optional: `async-trait`, `chrono` with `serde` (`Cargo.toml:143`), `log`, `serde`, `serde_derive`, `serde_json` with `raw_value`, `thiserror`, `tokio` with `macros` and `time` (`Cargo.toml:236`), and `url`
- TLS comes from no feature of `pgmq`: a caller who builds its own pool chooses sqlx's TLS feature
- `install-sql-github` adds `reqwest` (`Cargo.toml:68`, `Cargo.toml:209`)

## [07]-[SQLX]

`sqlx` 0.9.1, with `sqlx-core` and `sqlx-postgres` at the same version:

| [INDEX] | [JOB]                       | [MEMBER]                                                                                         | [SOURCE]                                                   |
| :-----: | :-------------------------- | :----------------------------------------------------------------------------------------------- | :--------------------------------------------------------- |
|  [01]   | Pool                        | `Pool<DB>`, `PgPool`, `PgPoolOptions` with `max_connections`, `acquire_timeout`, `idle_timeout`   | `sqlx-core/src/pool/mod.rs:260`, `sqlx-postgres/src/lib.rs:69`, `sqlx-core/src/pool/options.rs:173`, `sqlx-core/src/pool/options.rs:261`, `sqlx-core/src/pool/options.rs:300` |
|  [02]   | Transaction                 | `Pool::begin`                                                                                    | `sqlx-core/src/pool/mod.rs:371`                            |
|  [03]   | Wake on insert              | `PgListener::connect`, `connect_with(pool)`, `listen`, `recv`, `try_recv`                        | `sqlx-postgres/src/listener.rs:42`, `sqlx-postgres/src/listener.rs:59`, `sqlx-postgres/src/listener.rs:116`, `sqlx-postgres/src/listener.rs:225`, `sqlx-postgres/src/listener.rs:259` |
|  [04]   | Lock                        | `PgAdvisoryLock::new`, `acquire`, documented cancel safe                                         | `sqlx-postgres/src/advisory_lock.rs:111`, `sqlx-postgres/src/advisory_lock.rs:207` |
|  [05]   | JSON                        | `Json<T>`, `JsonRawValue` (serde_json's `RawValue`) under feature `json`                         | `sqlx-core/src/types/json.rs:4`                            |
|  [06]   | Timestamps                  | `chrono` and `time` modules alone, each behind its feature                                       | `sqlx-postgres/src/types/mod.rs:256`, `sqlx-postgres/src/types/mod.rs:259` |
|  [07]   | Statement cache             | 100 statements per connection by default                                                         | `sqlx-postgres/src/options/mod.rs:109`                     |

What it cannot do that the contract needs:
- It has no `jiff` feature, so a `timestamptz` decodes into `jiff` only through the separate crate `jiff-sqlx` 1.0.0 (which depends on `jiff` ^1.0.0 and `sqlx` ^0.9.0 by crates.io metadata), through a hand-written `Decode`, or through a cast in SQL
- It knows nothing of queues

Features and dependencies:
- Runtime is a feature: `runtime-tokio` turns on `sqlx-core/_rt-tokio` (`sqlx-0.9.1/Cargo.toml:170`), which adds `tokio` with `time`, `net`, `sync`, `fs`, `io-util`, `rt` (`sqlx-core/Cargo.toml:291`) and `tokio-stream`
- TLS is a feature: `tls-rustls` means `tls-rustls-ring-webpki` (`sqlx-0.9.1/Cargo.toml:221`), beside `tls-rustls-aws-lc-rs`, two `-native-roots` forms, `tls-native-tls`, and `tls-none`
- The worker would need `default-features = false`, `runtime-tokio`, `postgres`, one `tls-rustls-*`, and `json`
- `sqlx-core` names 47 dependency rows and `sqlx-postgres` 36, optional ones included (`Cargo.toml` of each)

## [08]-[TOKIO_POSTGRES]

`tokio-postgres` 0.7.18:

| [INDEX] | [JOB]                | [MEMBER]                                                                                | [SOURCE]                                     |
| :-----: | :------------------- | :-------------------------------------------------------------------------------------- | :------------------------------------------- |
|  [01]   | Connect              | `connect(config, tls)`, `Config::connect`, returning a `Client` and a `Connection` the caller spawns | `src/connect.rs:15`, `src/config.rs:729`     |
|  [02]   | Query                | `Client::query`, `query_typed`, `simple_query`, `batch_execute`                         | `src/client.rs:251`, `src/client.rs:663`, `src/client.rs:694` |
|  [03]   | Transaction          | `Client::transaction`                                                                   | `src/client.rs:707`                          |
|  [04]   | Wake on insert       | `Connection::poll_message`, yielding `AsyncMessage::Notification`                      | `src/connection.rs:327`, `src/connection.rs:122` |
|  [05]   | Cancel a query       | `Client::cancel_token`, `CancelToken::cancel_query`                                     | `src/client.rs:721`, `src/cancel_token.rs:34` |
|  [06]   | TLS                  | Trait `MakeTlsConnect`, and `NoTls` alone in the crate                                  | `src/tls.rs:39`, `src/tls.rs:81`             |
|  [07]   | Keepalive, timeouts  | `connect_timeout`, `tcp_user_timeout`, `keepalives`, `keepalives_idle`                 | `src/config.rs:437`, `src/config.rs:453`, `src/config.rs:467`, `src/config.rs:481` |

What it cannot do that the contract needs:
- No pool and no TLS connector in the crate: a pool and a rustls connector come from other crates
- Time types are `with-jiff-0_1` and `with-jiff-0_2` alone (`Cargo.toml:63`, `Cargo.toml:64`), and `postgres-types` 0.2.14, its newest, has no `jiff` 1 feature by crates.io metadata
- It knows nothing of queues

Features and dependencies:
- Default is `runtime`, which turns on `tokio/net` and `tokio/time` (`Cargo.toml:43`, `Cargo.toml:48`)
- Non-optional dependencies are 17 rows, among them `tokio` with `io-util`, `tokio-util` with `codec`, `rand` 0.10, `whoami`, `parking_lot`, `postgres-protocol`, and `postgres-types` (`Cargo.toml:86` to `Cargo.toml:140`)
- Its changelog dates 0.7.18 to 2026-06-12 and 0.7.17 to 2026-03-30 (`CHANGELOG.md:3`, `CHANGELOG.md:9`)

## [09]-[POSTGRES_CLIENTS_SIDE_BY_SIDE]

Three ways to call pgmq, and what each leaves the worker to write:

| [INDEX] | [CONCERN]                         | [PGMQ_OVER_SQLX]                                                                  | [PLAIN_SQLX_ON_PGMQ_SQL]                                              | [TOKIO_POSTGRES_ON_PGMQ_SQL]                                                 |
| :-----: | :-------------------------------- | :-------------------------------------------------------------------------------- | :-------------------------------------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | Calls to pgmq functions           | Typed methods for each (section 06)                                               | One SQL string per call; pgmq's own module of them is 125 lines (`pgmq/src/queue/sql.rs`) | The same strings                                                 |
|  [02]   | Row type                          | `Message<T, H>` with `chrono` times                                               | The worker's own `FromRow`                                            | The worker's own conversion from `Row`                                       |
|  [03]   | Times as `jiff`                   | Not offered: `chrono` is a non-optional dependency (`pgmq/Cargo.toml:143`)        | `jiff-sqlx`, a hand-written `Decode`, or a cast in SQL                | A hand-written `FromSql`, or a cast in SQL                                   |
|  [04]   | Pool                              | sqlx's                                                                            | sqlx's                                                                | None in the crate                                                            |
|  [05]   | TLS                               | sqlx's features                                                                   | sqlx's features                                                       | None in the crate                                                            |
|  [06]   | Sub-second lease and delay        | Not offered: integer seconds                                                      | Through the `timestamptz` overloads of `set_vt` and `send`            | The same                                                                     |
|  [07]   | Guarded renewal and completion    | Not offered                                                                       | The worker's own SQL over the queue table                             | The same                                                                     |
|  [08]   | Dedup key, schedule slot dedup    | Not offered                                                                       | The worker's own table or index, and its SQL                          | The same                                                                     |
|  [09]   | Install                           | Embedded SQL at 1.13.0, under `install-sql-embedded`                              | The worker embeds `pgmq.sql` itself (2354 lines at 1.13.2)            | The same                                                                     |
|  [10]   | Gate of this repository           | `chrono` is refused (`deny.toml:35`), and license `PostgreSQL` is not in the allowed list (`deny.toml:45`) | Allowed licenses                                  | Allowed licenses                                                             |
|  [11]   | Standing                          | Alpha; its multi-client trait is "unstable"                                       | Stable 0.9                                                            | Stable 0.7                                                                   |

## [10]-[FRED]

`fred` 10.1.0, which states "An async client for Redis and Valkey" (`Cargo.toml.orig:4`). Its changelog headings carry no dates (`CHANGELOG.md:1`):

| [INDEX] | [JOB]                          | [MEMBER]                                                                                                                         | [SOURCE]                                                                     |
| :-----: | :----------------------------- | :------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | Group at start or end          | `xgroup_create(key, group, id, mkstream: bool)`; `XID::Max` sends `$`, `XID::Manual("0")` sends `0`                             | `src/commands/interfaces/streams.rs:418`, `src/types/streams.rs:287`         |
|  [02]   | Group exists already           | No error kind: `BUSYGROUP` arrives as `ErrorKind::Unknown`, matched on `details()` text                                          | `src/protocol/utils.rs:96`, `src/error.rs:369`                               |
|  [03]   | Read a batch                   | `xreadgroup(group, consumer, count, block, noack, keys, ids)`, `xreadgroup_map`; `XID::NewInGroup` sends `>`, and `0` reads own pending entries | `src/commands/interfaces/streams.rs:571`, `src/commands/interfaces/streams.rs:534`, `src/types/streams.rs:291` |
|  [04]   | Acknowledge, pending counts    | `xack`; `xpending(key, group, XPendingArgs)` with `idle`, range, count, consumer; the reply type is the caller's                | `src/commands/interfaces/streams.rs:599`, `src/commands/interfaces/streams.rs:767`, `src/types/streams.rs:354` |
|  [05]   | Take back stale entries        | `xclaim(…, min_idle_time, …)`, `xautoclaim<R>`; `xautoclaim_values` carries a note that it "wont work for Redis v7"              | `src/commands/interfaces/streams.rs:661`, `src/commands/interfaces/streams.rs:739`, `src/commands/interfaces/streams.rs:705` |
|  [06]   | Lease key                      | `set(key, value, Some(Expiration::PX(ms)), Some(SetOptions::NX), get)`; no `IFEQ` and no `DELIFEQ`                               | `src/commands/interfaces/keys.rs:129`, `src/types/common.rs:188`, `src/types/common.rs:229` |
|  [07]   | Guarded renew and release      | `eval`, `evalsha`, `fcall`, `Script::evalsha_with_reload` (feature `sha-1`, on a `&Client`), or `custom(cmd!("DELIFEQ"), args)` | `src/commands/interfaces/lua.rs:107`, `src/commands/interfaces/lua.rs:127`, `src/types/scripts.rs:136`, `src/macros.rs:112` |
|  [08]   | Send with headers, trim        | `xadd(key, nomkstream, cap, id, fields)` with ordered field pairs; `XCap` of `MaxLen` or `MinID`, exact or approximate; `xtrim`  | `src/commands/interfaces/streams.rs:80`, `src/commands/interfaces/streams.rs:109`, `src/types/streams.rs:183`, `src/types/streams.rs:239` |
|  [09]   | Blocking read                  | A blocking `XREADGROUP` is not pipelined and blocks its connection; `Blocking::Block` (default), `Error`, or `Interrupt` (`CLIENT UNBLOCK`) decides what later commands do | `src/commands/impls/streams.rs:324`, `src/protocol/command.rs:1809`, `src/types/config.rs:287` |
|  [10]   | Own connection                 | `Client::clone_new`, `Pool`, `ExclusivePool`                                                                                     | `src/clients/client.rs:157`, `src/clients/pool.rs:46`, `src/clients/pool.rs:463` |
|  [11]   | Timeouts                       | `default_command_timeout` is 0, no timeout                                                                                       | `src/types/config.rs:514`, `src/types/config.rs:538`                         |
|  [12]   | Reconnect                      | None unless set: `ReconnectPolicy` `Constant`, `Linear`, `Exponential`, with `max_attempts` and 100 ms jitter; in-flight commands are sent again, up to `max_command_attempts` 3 | `src/types/builder.rs:75`, `src/types/config.rs:95`, `src/types/config.rs:481`, `src/router/mod.rs:374` |
|  [13]   | Pipeline, transaction, cluster | `pipeline()`, `multi()` (feature `transactions`), `ServerConfig::Clustered`; RESP2 by default, RESP3 by choice                   | `src/clients/client.rs:317`, `src/commands/interfaces/transactions.rs:12`, `src/types/config.rs:1028`, `src/types/config.rs:620` |

Features and dependencies:
- `i-std` holds `i-streams` and `i-keys` but not `i-scripts` (`Cargo.toml.orig:144`); a worker would add `i-scripts`, `sha-1`, and one TLS feature
- TLS: `enable-rustls` pulls `tokio-rustls` with `aws_lc_rs`, `enable-rustls-ring` with `ring`, and `enable-native-tls` with `vendored-openssl` as an option (`Cargo.toml.orig:80`, `:91`, `:102`, `:105`)
- `tokio` is required, with `net`, `sync`, `rt`, `rt-multi-thread`, and `macros` (`Cargo.toml.orig:201`); `glommio` and `monoio` are experimental, and `smol` is an empty placeholder (`Cargo.toml.orig:71`, `:73`, `:77`)
- 41 dependency rows, 18 of them non-optional

## [11]-[REDIS]

`redis` 2.0.0-rc.4, whose command methods sit in one macro-built module (`src/commands/macros.rs:338`):

| [INDEX] | [JOB]                          | [MEMBER]                                                                                                                         | [SOURCE]                                                                     |
| :-----: | :----------------------------- | :------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | Group at start or end          | `xgroup_create_mkstream(key, group, id)`, `xgroup_create`                                                                        | `src/commands/mod.rs:2382`, `src/commands/mod.rs:2345`                       |
|  [02]   | Group exists already           | No `ServerErrorKind` for `BUSYGROUP`; matched on `err.code()`                                                                    | `src/errors/redis_error.rs:273`                                              |
|  [03]   | Read a batch                   | `xread_options(keys, ids, &StreamReadOptions)` with `.group()`, `.count()`, `.block()`, `.noack()`, `.claim(min_idle)`; `StreamId` carries `delivered_count` | `src/commands/mod.rs:2714`, `src/commands/streams.rs:651`, `src/commands/streams.rs:664`, `src/commands/streams.rs:1007` |
|  [04]   | Acknowledge, pending counts    | `xack`, `xpending`, `xpending_count`, `xpending_consumer_count`; `StreamPendingId.times_delivered`; no `IDLE` filter             | `src/commands/mod.rs:2038`, `src/commands/mod.rs:2532`, `src/commands/mod.rs:2554`, `src/commands/streams.rs:982` |
|  [05]   | Take back stale entries        | `xautoclaim_options` returning `StreamAutoClaimReply { next_stream_id, claimed, deleted_ids }`; `xclaim`, `xclaim_options`; `xnack` sends `XNACK` | `src/commands/mod.rs:2212`, `src/commands/streams.rs:715`, `src/commands/mod.rs:2241`, `src/commands/mod.rs:2072` |
|  [06]   | Lease key                      | `set_options(key, value, SetOptions)` with `ExistenceCheck::NX`, `SetExpiry::PX(ms)`, and `ValueComparison::ifeq(v)`            | `src/commands/mod.rs:301`, `src/types.rs:67`, `src/types.rs:131`, `src/types.rs:299` |
|  [07]   | Guarded release                | `del_ex(key, ValueComparison::ifeq(v))` sends `DELEX key IFEQ v`, not Valkey's `DELIFEQ`; `Script::invoke_async` reloads on `NOSCRIPT`; no typed `FCALL` | `src/commands/mod.rs:374`, `src/script.rs:217`                       |
|  [08]   | Send with headers, trim        | `xadd`, `xadd_map`, `xadd_options` with `StreamTrimStrategy::maxlen` or `minid` and `.limit(n)`; fields read back as a `HashMap` | `src/commands/mod.rs:2090`, `src/commands/mod.rs:2142`, `src/commands/streams.rs:377`, `src/commands/streams.rs:1005` |
|  [09]   | Blocking read                  | Async connections are `MultiplexedConnection` and `ConnectionManager` alone, so a blocking reader takes a second connection     | `src/client.rs:476`, `src/client.rs:527`                                     |
|  [10]   | Timeouts                       | A response timeout of 500 ms by default, which ends any longer `BLOCK`; `set_response_timeout` changes it                       | `src/client.rs:178`, `src/client.rs:248`, `src/client.rs:282`, `src/lib.rs:612` |
|  [11]   | Cancellation                   | `MultiplexedConnection` is documented as cancel safe, and the server still runs a dropped request                                | `src/aio/multiplexed_connection.rs:702`                                      |
|  [12]   | Reconnect                      | `ConnectionManager` reconnects with backon's `ExponentialBuilder`: 6 retries, factor 2.0, 100 ms minimum; a failed command returns its error and is not sent again | `src/aio/connection_manager.rs:67`, `src/aio/connection_manager.rs:125`, `src/aio/connection_manager.rs:321` |
|  [13]   | Pipeline, transaction, cluster | `pipe()`, `.atomic()`; `cluster-async` and `ClusterClient`; RESP2 by default, RESP3 through `?protocol=`                         | `src/cmd.rs:1030`, `src/pipeline.rs:119`, `src/cluster_handling/client.rs:983`, `src/types.rs:2916` |
|  [14]   | Valkey                         | `valkey://`, `valkeys://`, `valkey+unix` schemes, and handling of one Valkey 8 error                                             | `src/connection.rs:150`, `src/connection.rs:1816`                            |

Features and dependencies:
- A worker would add `tokio-comp`, `connection-manager`, `cluster-async` where a cluster is reached, and one TLS route: `tokio-rustls-comp` with `tls-rustls-native-roots` or `tls-rustls-webpki-roots`, or `tokio-native-tls-comp` (`Cargo.toml.orig:149`, `:152`, `:157`, `:151`, `:136`, `:150`)
- `rustls` and `tokio-rustls` come with default features off, so the crate enables neither `aws-lc-rs` nor `ring`, and its config calls `rustls::ClientConfig::builder()`, which needs a provider the program installs (`Cargo.toml.orig:77`, `:80`; `src/connection.rs:1241`)
- `aio` always pulls `tokio` with `sync`; `smol-comp` is the other runtime (`Cargo.toml.orig:47`, `:146`)
- 42 dependency rows, 7 of them non-optional, and 5 more by target, `azure_identity` and `azure_core` among them (`Cargo.toml.orig:109`)
- Edition 2024 and rust-version 1.96, raised in rc.3 (`CHANGELOG.md:29`)

## [12]-[VALKEY_CLIENTS_SIDE_BY_SIDE]

What each client gives for a stream worker, and what the worker writes itself:

| [INDEX] | [CONCERN]                      | [FRED_10.1.0]                                                                  | [REDIS_2.0.0-RC.4]                                                               |
| :-----: | :----------------------------- | :----------------------------------------------------------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | Typed stream commands          | 26 in `StreamsInterface`                                                       | Those, plus `xnack`, `xack_del`, `xdel_ex`, `xcfgset`, and `XREADGROUP … CLAIM`  |
|  [02]   | `BUSYGROUP`                    | Match on text                                                                  | Match on code                                                                    |
|  [03]   | Pending and claim replies      | Types the worker declares                                                      | Typed replies, no `IDLE` filter on `XPENDING`                                    |
|  [04]   | Lease acquire                  | Typed `SET NX PX`                                                              | Typed `SET NX PX`                                                                |
|  [05]   | Lease renew and release        | Lua, a function, or a raw command                                              | Typed `IFEQ` on `SET`; release by `DELEX` typed, by `DELIFEQ` raw, or by Lua      |
|  [06]   | Blocking reader                | A cloned client on its own connection, or a `Blocking` policy on a shared one  | A second multiplexed connection with its 500 ms response timeout lifted          |
|  [07]   | Reconnect                      | Off until a policy is set; in-flight commands sent again                       | `ConnectionManager` with backon; errors returned, never sent again               |
|  [08]   | TLS                            | rustls with `aws-lc-rs` or `ring` chosen by feature, or native TLS             | rustls with a provider the program installs, or native TLS                       |
|  [09]   | Runtime                        | `tokio` required                                                               | `tokio` or `smol` by feature                                                     |
|  [10]   | Dependency rows                | 41, 18 required                                                                | 42, 7 required, plus 5 by target                                                 |
|  [11]   | Standing                       | Stable, last published 2025-02-27                                              | Release candidate, published 2026-11-23, beside stable 1.8.3                     |
|  [12]   | Rust                           | 1.75, edition 2021                                                             | 1.96, edition 2024                                                               |

Code the worker writes with either: a check for `BUSYGROUP`, guarded renewal and release of the lease key, a separate connection for the blocking read, and the decision of when to acknowledge and when to claim back.

## [13]-[TIME_AND_RETRY]

`backon` 1.6.0, `croner` 5.0.0, and `jiff` 1.0.2:

| [INDEX] | [JOB]                           | [MEMBER]                                                                                                                            | [SOURCE]                                                            |
| :-----: | :------------------------------ | :---------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------ |
|  [01]   | Exponential delays              | `ExponentialBuilder`: factor 2.0, `min_delay` 1 s, `max_delay` 60 s, `max_times` 3, jitter off, by default                         | `backon-1.6.0/src/backoff/exponential.rs:56`                        |
|  [02]   | Builder                         | `with_jitter`, `with_jitter_seed`, `with_factor(f32)`, `with_min_delay`, `with_max_delay`, `with_max_times`, `with_total_delay`    | `backon-1.6.0/src/backoff/exponential.rs:72`                        |
|  [03]   | Delay sequence                  | `ExponentialBackoff` is an `Iterator<Item = Duration>`; first item is `min_delay`, then `× factor` capped, `None` after `max_times` | `backon-1.6.0/src/backoff/exponential.rs:204`, `backon-1.6.0/src/backoff/api.rs:7` |
|  [04]   | Jitter                          | Adds `cur × rng.f32()` with `fastrand`, seeded or not                                                                               | `backon-1.6.0/src/backoff/exponential.rs:150`, `backon-1.6.0/src/backoff/exponential.rs:233` |
|  [05]   | Cron parse                      | `CronParser::builder().seconds(Seconds::Disallowed).build().parse(&str) -> Result<Cron, CronError>`, strict five fields             | `croner-5.0.0/src/parser.rs:130`, `croner-5.0.0/src/parser.rs:187`  |
|  [06]   | Default cron parse              | `Cron::from_str` accepts five to seven fields, prepending seconds `0` to five                                                       | `croner-5.0.0/src/lib.rs:209`, `croner-5.0.0/src/parser.rs:185`, `croner-5.0.0/src/parser.rs:219` |
|  [07]   | Next slot, slot at or before    | `find_next_occurrence(&T, inclusive)`, `find_previous_occurrence(&T, inclusive)`, `iter_after`, `iter_before`                      | `croner-5.0.0/src/lib.rs:337`, `croner-5.0.0/src/lib.rs:346`, `croner-5.0.0/src/lib.rs:694`, `croner-5.0.0/src/lib.rs:707` |
|  [08]   | Cron error                      | `CronError`: `EmptyPattern`, `InvalidDate`, `InvalidTime`, `TimeSearchLimitExceeded`, `InvalidPattern`, `IllegalCharacters`, `ComponentError` | `croner-5.0.0/src/errors.rs:7`                              |
|  [09]   | Cron time types                 | Generic `CronDateTime`, implemented for `jiff::ZonedDateTime` and `jiff::civil::DateTime` under feature `jiff`, which depends on `jiff` 1.0.1 | `croner-5.0.0/src/time/mod.rs:480`, `croner-5.0.0/src/time/jiff_impl.rs:57`, `croner-5.0.0/src/time/jiff_impl.rs:103`, `croner-5.0.0/Cargo.toml:130` |
|  [10]   | Duration strings                | `SignedDuration: FromStr`, friendly format (`s`, `m`, `h`) or ISO 8601                                                              | `jiff-1.0.2/src/signed_duration.rs:2595`, `jiff-1.0.2/src/fmt/friendly/parser_label.rs:137` |
|  [11]   | Days in a duration              | `"7d"` into `SignedDuration` fails with `NotAllowedCalendarUnit`; `Span` parses it, and `to_duration(SpanRelativeTo::days_are_24_hours())` fixes a day at 24 h | `jiff-1.0.2/src/fmt/util.rs:385`, `jiff-1.0.2/src/span.rs:2390`, `jiff-1.0.2/src/span.rs:5692` |
|  [12]   | Duration arithmetic             | `from_secs`, `from_millis`, `checked_mul(i32)`, `checked_div(i32)`, `mul_f64`                                                       | `jiff-1.0.2/src/signed_duration.rs:495`, `jiff-1.0.2/src/signed_duration.rs:1194`, `jiff-1.0.2/src/signed_duration.rs:1266`, `jiff-1.0.2/src/signed_duration.rs:1564` |
|  [13]   | Instants                        | `Timestamp::from_microsecond`, `as_microsecond`, `from_millisecond`, `checked_add`, `Timestamp - Timestamp -> SignedDuration`     | `jiff-1.0.2/src/timestamp.rs:729`, `jiff-1.0.2/src/timestamp.rs:990`, `jiff-1.0.2/src/timestamp.rs:656`, `jiff-1.0.2/src/timestamp.rs:1445`, `jiff-1.0.2/src/timestamp.rs:2460` |
|  [14]   | UTC                             | `Timestamp::to_zoned_datetime(TimeZone::UTC)`                                                                                       | `jiff-1.0.2/src/timestamp.rs:1323`, `jiff-1.0.2/src/tz/timezone.rs:268` |

Purity, against `ARCHITECTURE.md:304`:
- backon's backoff reads no clock, and jitter without a seed calls `fastrand::Rng::new()` under `std` (`backon-1.6.0/src/backoff/exponential.rs:153`); the crate is `no_std` (`src/lib.rs:212`)
- croner reads no clock in `src`
- jiff reads the system clock only in `Timestamp::now()` and `ZonedDateTime::now()` (`jiff-1.0.2/src/timestamp.rs:390`, `jiff-1.0.2/src/zoned.rs:456`)

What they cannot do that the contract needs:
- backon gives no delay for attempt n as a pure function: the n-th delay costs n steps of an iterator, its factor is `f32`, and `max_times` counts delays, one fewer than `attempts`
- croner implements `CronDateTime` for no `jiff::Timestamp`, and names no slot
- jiff has no PostgreSQL code (`jiff-1.0.2/CHANGELOG.md:1009`)
- No crate here schedules a lease

Features and dependencies:
- backon: non-optional `fastrand` alone (`Cargo.toml:61`); `tokio` is optional (`Cargo.toml:78`), so a worker would state `default-features = false`
- croner: no non-optional dependency (`Cargo.toml:125`); `std` and `jiff` keep `chrono` out of the graph, where the default pulls it
- jiff: non-optional `jiff-core` alone (`Cargo.toml:151`); `default-features = false, features = ["std"]` serves UTC alone
- None has a runtime or TLS dependency

## [14]-[RUNTIME]

`tokio` 1.54.1, `tokio-util` 0.7.20, and `bytes` 1.12.2. Paths under `src/` unless stated:

| [INDEX] | [JOB]                        | [MEMBER]                                                                                                                       | [FEATURE]        | [SOURCE]                                                                                       |
| :-----: | :--------------------------- | :----------------------------------------------------------------------------------------------------------------------------- | :--------------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | Concurrency limit            | `Semaphore::new`, `acquire_owned`, `try_acquire_owned`, `close`, `OwnedSemaphorePermit`                                         | `sync`           | `tokio/src/sync/semaphore.rs:485`, `:884`, `:999`, `:1161`, `:455`                             |
|  [02]   | Cancellation tree            | `CancellationToken::new`, `child_token`, `cancel`, `cancelled`, `run_until_cancelled`, `drop_guard`                             | None             | `tokio-util/src/sync/cancellation_token.rs:159`, `:204`, `:220`, `:243`, `:300`, `:275`        |
|  [03]   | Work in progress             | `TaskTracker::new`, `spawn`, `close`, `wait`                                                                                   | `rt`             | `tokio-util/src/task/task_tracker.rs:293`, `:381`, `:337`, `:318`                              |
|  [04]   | Tasks with results           | `JoinSet::spawn`, `join_next`, `shutdown`, `abort_all`                                                                         | `rt`             | `tokio/src/task/join_set.rs:142`, `:296`, `:381`, `:463`                                       |
|  [05]   | Grace deadline               | `timeout`, `timeout_at`                                                                                                        | `time`           | `tokio/src/time/timeout.rs:86`, `:165`                                                         |
|  [06]   | Renewal timer                | `interval`, `interval_at`, `MissedTickBehavior` (`Burst` by default, `Delay`, `Skip`), `sleep_until`                            | `time`           | `tokio/src/time/interval.rs:73`, `:108`, `:176`, `:360`; `tokio/src/time/sleep.rs:62`          |
|  [07]   | Paused time in tests         | `time::pause`, `advance`, `Builder::start_paused`, current-thread runtime alone                                                | `test-util`      | `tokio/src/time/clock.rs:161`, `:270`; `tokio/src/runtime/builder.rs:2001`, `:1988`            |
|  [08]   | Hand-off to poll             | `mpsc::channel`, `recv`, `blocking_recv`, `send`; `oneshot::channel`, `blocking_recv`                                          | `sync`           | `tokio/src/sync/mpsc/bounded.rs:159`, `:243`, `:424`, `:816`; `tokio/src/sync/oneshot.rs:497`, `:1240` |
|  [09]   | Signals                      | `signal::unix::signal(SignalKind::terminate())`, `ctrl_c`                                                                      | `signal`         | `tokio/src/signal/unix.rs:398`, `:197`; `tokio/src/signal/ctrl_c.rs:59`                        |
|  [10]   | Runtime in a library         | `Builder::new_multi_thread`, `new_current_thread`, `enable_all`, `worker_threads`; `Handle::try_current`; `Runtime::shutdown_timeout` | `rt-multi-thread`, `rt` | `tokio/src/runtime/builder.rs:293`, `:278`, `:398`, `:586`; `tokio/src/runtime/handle.rs:155`; `tokio/src/runtime/runtime.rs:457` |
|  [11]   | Delayed retries in memory    | `DelayQueue::insert`, `insert_at`, `poll_expired`, `remove`, `reset_at`                                                        | `time`           | `tokio-util/src/time/delay_queue.rs:652`, `:538`, `:582`, `:752`, `:852`                       |
|  [12]   | Payload bytes                | `From<Vec<u8>> for Bytes` takes the buffer with no copy; `from_owner`; `BytesMut::freeze`; serde impls                         | `serde` for serde | `bytes/src/bytes.rs:952`, `:254`; `bytes/src/bytes_mut.rs:259`; `bytes/src/serde.rs:9`        |

Cancel safety, as each doc states it:
- `Semaphore::acquire_owned` loses its place in the queue when cancelled (`tokio/src/sync/semaphore.rs:849`)
- `mpsc::Receiver::recv` is cancel safe, and a cancelled `Sender::send` drops its message (`tokio/src/sync/mpsc/bounded.rs:199`, `:776`)
- `CancellationToken::cancelled` and `TaskTracker::wait` are cancel safe (`tokio-util/src/sync/cancellation_token.rs:240`, `tokio-util/src/task/task_tracker.rs:309`)
- `run_until_cancelled` is cancel safe only when its future is (`tokio-util/src/sync/cancellation_token.rs:297`)

What they cannot do that the contract needs:
- tokio's `ctrl_c` keeps capturing `SIGINT` after its future is dropped and never restores the default (`tokio/src/signal/ctrl_c.rs:29`), so a core inside Node, Python, or .NET that listens for a signal takes it from its host
- Paused time needs the current-thread runtime, and any other runtime built with it panics (`tokio/src/runtime/builder.rs:1988`)
- A runtime dropped inside async context panics (`tokio/src/runtime/blocking/shutdown.rs:51`), and `shutdown_timeout` consumes the runtime (`tokio/src/runtime/runtime.rs:457`)
- `blocking_recv` panics inside an async context (`tokio/src/sync/mpsc/bounded.rs:391`), and no `mpsc` receive with a timeout exists for a blocking caller
- `Semaphore::close` revokes no permit already held (`tokio/src/sync/semaphore.rs:1134`), and dropping a `TaskTracker` aborts nothing (`tokio-util/src/task/task_tracker.rs:56`)
- `DelayQueue` panics on a deadline too far ahead (`tokio-util/src/time/delay_queue.rs:510`), and neither crate has a priority queue

Features and dependencies:
- tokio: `default = []` (`Cargo.toml:70`); the worker would need `rt-multi-thread`, `sync`, `time`, and `signal` if the core catches signals; the one non-optional dependency is `pin-project-lite` (`Cargo.toml:905`)
- tokio-util: `default = []` (`Cargo.toml:55`); `rt` for `TaskTracker`, `time` for `DelayQueue`, none for `CancellationToken`; non-optional `bytes`, `futures-core`, `futures-sink`, `pin-project-lite`, and `tokio` with `sync` (`Cargo.toml:210` to `Cargo.toml:241`)
- bytes: `default = ["std"]`, no non-optional dependency, `serde` optional (`Cargo.toml:58`, `Cargo.toml:124`)
- No TLS dependency in any of the three
- Recent releases: tokio 1.54.1 on 2026-10-21 and 1.53.3 on 2026-10-13; tokio-util 0.7.20 on 2026-10-09 and 0.7.19 on 2026-07-21; bytes 1.12.2 on 2026-11-17 and 1.12.1 on 2026-07-08 (each crate's `CHANGELOG.md:1` onward)

## [15]-[BINDINGS]

`napi` 3.16.3 with `napi-derive` 3.7.2 and `napi-derive-backend` 8.0.0, `pyo3` 0.30.1 with `pyo3-async-runtimes` 0.30.0, and `csbindgen` 1.9.8:

| [INDEX] | [JOB]                         | [NODE: NAPI]                                                                                                       | [PYTHON: PYO3]                                                                                                    | [.NET: CSBINDGEN]                                                                                   |
| :-----: | :---------------------------- | :----------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------- |
|  [01]   | An async poll                 | `#[napi] async fn` runs through `execute_tokio_future_with_finalize_callback` (`napi-derive-backend/src/codegen/fn.rs:287`, `napi/src/tokio_runtime.rs:2418`); `Env::spawn_future` (`napi/src/env.rs:1316`) | `async fn` in `#[pymethods]` under `experimental-async`, as `Coroutine` over a `Send + 'static` future, woken through asyncio's `call_soon_threadsafe` with no Rust runtime (`pyo3/src/coroutine.rs:31`, `:35`; `pyo3/src/coroutine/waker.rs:63`) | No async: csbindgen collects only `extern` functions with `#[no_mangle]` or `#[export_name]` (`csbindgen/src/parser.rs:60`, `:197`) |
|  [02]   | Its runtime                   | A lazy global multi-thread runtime `RT` (`napi/src/tokio_runtime.rs:1349`, `:1324`); `create_custom_tokio_runtime(rt)` takes ownership of a given one (`:1403`); `async-runtime` without `tokio_rt` links no tokio and takes `register_async_runtime` (`:1253`, `napi/src/lib.rs:44`) | None in `pyo3`; `pyo3-async-runtimes` builds its own unless `init_with_runtime(&'static Runtime)` (`pyo3-async-runtimes/src/tokio.rs:185`, `:192`) | None                                                                                                |
|  [03]   | Callbacks                     | `ThreadsafeFunction`, `call`, `call_async`, under `napi4` (`napi/src/threadsafe_function.rs:188`, `:564`, `:601`) | `Python::detach`, formerly `allow_threads` (`pyo3/src/marker.rs:562`)                                              | An `extern "C" fn` parameter becomes `delegate* unmanaged[Cdecl]`, or a delegate type when function pointers are off (`csbindgen/src/type_meta.rs:321`, `csbindgen/src/builder.rs:198`) |
|  [04]   | Bytes in                      | `Buffer` holds a reference to the JS buffer with no copy (`napi/src/bindgen_runtime/js_values/buffer.rs:574`)    | `PyBackedBytes` keeps the `bytes` object with no copy, and is `Send + Sync` (`pyo3/src/pybacked.rs:190`, `:234`); a `bytearray` is copied (`:276`) | A pointer and a length (`csbindgen/src/type_meta.rs:67`)                                            |
|  [05]   | Bytes out                     | `From<Vec<u8>> for Buffer` keeps the allocation as an external buffer, or copies where the host forbids external buffers (`napi/src/bindgen_runtime/js_values/buffer.rs:486`, `:650`) | `PyBytes::new` copies, and no route hands a `Vec` to Python as `bytes` without a copy (`pyo3/src/types/bytes.rs:83`) | A pointer, with a free function written by hand (`csbindgen/README.md:847`)                         |
|  [06]   | Cancel from the host          | `AbortSignal` with `on_abort` (`napi/src/bindgen_runtime/js_values/task.rs:59`, `:66`), which is `!Send` and cancels only `AsyncTask` work not yet started (`:236`) | `#[pyo3(cancel_handle)]` and `CancelHandle::cancelled` (`pyo3/src/coroutine/cancel.rs:18`, `:47`); without it, `throw` drops the future (`pyo3/src/coroutine.rs:75`) | None                                                                                                |
|  [07]   | A long-lived handle           | `#[napi]` class, `ClassInstance`, `Reference` (`napi/src/bindgen_runtime/js_values/class.rs:61`, `napi/src/bindgen_runtime/js_values/value_ref.rs:70`) | `#[pyclass]` must be `Send + Sync` unless `unsendable`; `frozen` for `Py::get` (`pyo3/src/impl_/pyclass/assertions.rs:4`, `pyo3/src/instance.rs:1105`); an async method holds its `&self` borrow until done | A pointer to a struct with no `repr`, emitted as an empty struct (`csbindgen/src/parser.rs:324`)    |
|  [08]   | Errors                        | `Error { status, reason }`, `from_reason` (`napi/src/error.rs:30`, `:1367`)                                       | `PyErr`, `create_exception!` (`pyo3/src/err/mod.rs:44`, `pyo3/src/exceptions.rs:167`)                             | Primitive return values alone (`csbindgen/src/emitter.rs:174`)                                      |
|  [09]   | ABI                           | Features `napi1` to `napi10` in a chain; `tokio_rt` forces `napi4` (`napi/Cargo.toml:74`, `:129`)                | `abi3`, `abi3-py39` to `abi3-py315`, `abi3t`, `abi3t-py315` (`pyo3/Cargo.toml:62`, `:91`); free-threaded CPython loads `abi3t` and not `abi3` (`pyo3/guide/src/building-and-distribution.md:104`) | `[DllImport(…, CallingConvention, ExactSpelling = true)] static extern`, never `LibraryImport` (`csbindgen/src/emitter.rs:188`) |
|  [10]   | Where it runs                 | Binding crate                                                                                                      | Binding crate                                                                                                     | `build.rs`, as a build dependency (`csbindgen/README.md:24`)                                        |

What they cannot do that the contract needs:
- napi's default runtime is a second process-wide runtime beside the core's unless the core's is handed over or `AsyncRuntime` is implemented, and cancelling a running `async fn` takes a token the binding trips from `on_abort`
- pyo3's async support is marked "in active development" (`pyo3/guide/src/async-await.md:3`), supports asyncio alone (`:29`), and polls with the interpreter attached (`:50`)
- csbindgen expresses no async, no task, no cancellation, no `SafeHandle`, and no error marshalling, and it skips a type it cannot parse without a word (`csbindgen/src/parser.rs:721`)

Features and dependencies:
- napi: the worker would need `napi4` and `tokio_rt`, or `async-runtime` alone; `tokio` is optional with `rt`, `rt-multi-thread`, `sync` (`napi/Cargo.toml:218`); no TLS
- pyo3: the worker would need `experimental-async`, one `abi3-py3XX`, and `abi3t-py315`; non-optional `libc`, `once_cell`, `pyo3-ffi` (`pyo3/Cargo.toml:427`, `:450`, `:462`); no tokio and no TLS; `pyo3-async-runtimes` pulls `tokio` with `rt`, `rt-multi-thread`, `time`
- csbindgen: `regex` and `syn` at build time alone (`csbindgen/Cargo.toml:46`)
- napi 3.16.3's changelog lists two security merges (`napi/CHANGELOG.md:25`)

## [16]-[JOBS_TO_MEMBERS]

Each job of the contract, and which crate member does it or that none does:

| [INDEX] | [JOB]                                 | [PROMISE]      | [MEMBER]                                                                                             | [LEFT_TO_THE_WORKER]                                                    |
| :-----: | :------------------------------------ | :------------- | :--------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | Read with lease, attempts             | [01], [07]     | `pgmq.read` with `read_ct` (section 05 [08])                                                         | None for the read itself                                                |
|  [02]   | Renew while running                   | [02]           | `pgmq.set_vt` (section 05 [10]); `tokio::time::interval` (section 14 [06])                           | A renewal that only the current holder may make                         |
|  [03]   | Stop renewal at `timeout`             | [03]           | `CancellationToken::child_token` (section 14 [02])                                                   | The schedule of renewals, in the decisions module                       |
|  [04]   | Acknowledge, archive                  | [05], [11]     | `pgmq.delete`, `pgmq.archive` (section 05 [12], [14])                                                | A completion that only the current holder may make                      |
|  [05]   | Retry after a delay                   | [09]           | `pgmq.set_vt` with a time                                                                            | Nothing beyond the call                                                 |
|  [06]   | Backoff delay for attempt n           | [08]           | `backon::ExponentialBuilder` as an iterator (section 13 [01])                                        | A pure function of n, if the iterator's state and `f32` are refused     |
|  [07]   | Send with delay and headers           | [12], [13]     | `pgmq.send` (section 05 [05])                                                                        | None                                                                    |
|  [08]   | Send with a dedup key                 | [12]           | None                                                                                                 | A unique key and its lifetime, outside pgmq's tables                    |
|  [09]   | Retention                             | [14]           | `create_partitioned` with `pg_partman` (section 05 [04])                                             | Removal by age for a queue that is not partitioned                      |
|  [10]   | Cron next slot in UTC                 | [19], [20]     | `croner` with `jiff` (section 13 [07], [09])                                                         | Turning a `Timestamp` into `civil::DateTime` in UTC, and a slot's name  |
|  [11]   | One enqueue per slot                  | [19]           | None in pgmq                                                                                         | Store-side dedup per slot                                               |
|  [12]   | Durations from strings                | [03], [12]     | `jiff::Span` and `SignedDuration` parsing (section 13 [10], [11])                                    | Which units are allowed                                                 |
|  [13]   | Concurrency                           | [27]           | `tokio::sync::Semaphore` in Rust; each language's own primitive elsewhere (section 14 [01])          | Nothing beyond the call                                                 |
|  [14]   | Shutdown with grace                   | [29]           | `TaskTracker::close` and `wait` under `tokio::time::timeout` (section 14 [03], [05])                 | Phase order, in the decisions module                                    |
|  [15]   | Memory queue                          | [28]           | `tokio::sync::mpsc`, `tokio_util::time::DelayQueue` (section 14 [08], [11])                          | Leases, read counts, and dead place in memory                           |
|  [16]   | Payload bytes                         | [32]           | `bytes::Bytes` (section 14 [12])                                                                     | Keeping the JSON a sender wrote, since `jsonb` re-renders it            |
|  [17]   | Consumer group with `from`            | [23], [26]     | `XGROUP CREATE … MKSTREAM` with `0` or `$` (section 10 [01], section 11 [01])                        | Treating `BUSYGROUP` as success                                         |
|  [18]   | Batch from kept position              | [25]           | `XREADGROUP` with `COUNT` and `BLOCK` (section 10 [03], section 11 [03])                             | A connection of its own for the blocking read                           |
|  [19]   | One reader per stream worker          | [24]           | `SET NX PX` (section 10 [06], section 11 [06])                                                       | Renewal and release that only the holder may make                       |
|  [20]   | Records a dead reader left            | [25]           | `XAUTOCLAIM`, `XCLAIM` (section 10 [05], section 11 [05])                                            | When to claim, and from whom                                            |
|  [21]   | Poll from Node                        | [30]           | `#[napi] async fn` (section 15 [01])                                                                 | One runtime shared with the core, and cancel through a token            |
|  [22]   | Poll from Python                      | [30]           | `experimental-async` `Coroutine` (section 15 [01])                                                   | Waking from the core's channel                                          |
|  [23]   | Poll from .NET                        | [30]           | None: a C function and a callback pointer (section 15 [01], [03])                                    | Task, cancellation, handle, and freeing on the C# side                  |

## [17]-[CONTRADICTIONS]

Where a crate's or the extension's real behavior differs from a spec line:

| [INDEX] | [SPEC_SAYS]                                                                                         | [SOURCE_SHOWS]                                                                                                                                  | [SPEC_LINE]                                     | [SOURCE_LINE]                                                  |
| :-----: | :-------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------- | :------------------------------------------------------------- |
|  [01]   | `send` takes a dedup key, and with the default store sending is one SQL function, `pgmq.send`       | No `pgmq.send` overload takes a key, and no queue table holds a unique column besides `msg_id`                                                  | `SHAPE.md:469`, `SHAPE.md:470`, `DESIGN.md:413` | `pgmq.sql:725` to `pgmq.sql:790`, `pgmq.sql:1246`             |
|  [02]   | A schedule slot is "deduplicated per time slot by the store"                                         | pgmq has no dedup of any kind                                                                                                                   | `SHAPE.md:487`, `DESIGN.md:918`                 | `pgmq.sql:725`, `pgmq.sql:1246`                               |
|  [03]   | `retention` states how long finished and dead work is kept                                           | `delete` removes a finished message, an archive table has no expiry, and only a partitioned queue has `retention`, which drops whole partitions of the queue table as well as the archive and needs `pg_partman` | `SHAPE.md:469`                   | `pgmq.sql:678`, `pgmq.sql:1266`, `pgmq.sql:1527`, `pgmq.sql:1596`, `pgmq.sql:1440` |
|  [04]   | The old handler may still be running after its lease stops                                          | `set_vt`, `delete`, and `archive` match `msg_id` alone, so a handler whose lease lapsed and whose message was read again can renew or remove the new reader's message | `SHAPE.md:471`, `ARCHITECTURE.md:324` | `pgmq.sql:1056`, `pgmq.sql:690`, `pgmq.sql:630`             |
|  [05]   | The envelope carries payload bytes                                                                  | `message` is `jsonb`, so the bytes a reader gets are PostgreSQL's rendering of the JSON, not the sender's bytes                                 | `ARCHITECTURE.md:316`                           | `pgmq.sql:116`                                                 |
|  [06]   | pgmq is `v1.13.1`                                                                                    | Newest is `v1.13.2` of 2026-11-18, and the crate embeds 1.13.0                                                                                  | `DESIGN.md:412`, `research/builder-review.md:132`, `research/postgres-19.md:47` | `pgmq-0.34.0-alpha.7/src/install/embedded/pgmq.control:2` |
|  [07]   | The ledger names `pgmq` over `sqlx` for the PostgreSQL queue store                                   | `pgmq` depends on `chrono` without a feature to remove it, and its license `PostgreSQL` is outside the allowed list; `deny.toml` refuses both  | `STANDARD.md:70`                                | `pgmq-0.34.0-alpha.7/Cargo.toml:143`, `pgmq-0.34.0-alpha.7/Cargo.toml:33`, `deny.toml:35`, `deny.toml:45` |
|  [08]   | The ledger names `jiff` for time                                                                     | Neither `sqlx` nor `tokio-postgres` decodes `timestamptz` into `jiff` 1 by itself                                                              | `STANDARD.md:61`                                | `sqlx-postgres-0.9.1/src/types/mod.rs:256`, `tokio-postgres-0.7.18/Cargo.toml:64` |
|  [09]   | A lease and a delay are stated as `'2m'` and `'10s'`                                                 | Not a contradiction for those values, but pgmq's integer forms and the crate's `VisibilityTimeoutOffset` hold whole seconds alone                | `SHAPE.md:432`, `SHAPE.md:449`                  | `pgmq.sql:409`, `pgmq-0.34.0-alpha.7/src/types/mod.rs:12`     |
|  [10]   | One tokio runtime serves one process                                                                 | napi's `tokio_rt` builds its own global runtime, and `pyo3-async-runtimes` builds its own, unless each is handed the core's                    | `ARCHITECTURE.md:330`                           | `napi-3.16.3/src/tokio_runtime.rs:1349`, `pyo3-async-runtimes-0.30.0/src/tokio.rs:192` |
|  [11]   | Only the listed crates may depend on `tokio`                                                         | `tokio`'s wrappers omit `zirbana-worker-napi` and `zirbana-worker-py`, so napi with `tokio_rt` or `pyo3-async-runtimes` there is refused; napi's `async-runtime` alone links no tokio | `deny.toml:32`                 | `napi-3.16.3/Cargo.toml:218`, `napi-3.16.3/src/lib.rs:44`      |
|  [12]   | Valkey has no `XNACK`                                                                                | `redis` 2.0.0-rc.4 types `xnack`, which a Valkey server would refuse; this is a fact of the server, not checked here                            | `research/packaging-and-workers.md:205`, `research/builder-review.md:134` | `redis-2.0.0-rc.4/src/commands/mod.rs:2072`     |
|  [13]   | The core stops work when a process is told to stop                                                   | A core that listens through `tokio::signal::ctrl_c` keeps `SIGINT` from its host for the life of the process                                    | `SHAPE.md:510`                                  | `tokio-1.54.1/src/signal/ctrl_c.rs:29`                         |

## [18]-[UNVERIFIED]

- Unverified: any behavior by running code; no crate was built, and no SQL was run against PostgreSQL 19
- Unverified: `jiff-sqlx` 1.0.0 and `postgres-types` 0.2.14, read from crates.io metadata alone, not from source
- Unverified: how `fastrand::Rng::new()` seeds itself, since `fastrand` was not read
- Unverified: backon's release date beyond the registry's, since the package carries no changelog
- Unverified: whether `read_with_poll`'s server-side sleep holds its connection for the whole poll under every pool, beyond the loop in `pgmq.sql:567`
- Unverified: whether Valkey accepts `SET … IFEQ`, `DELEX`, `XNACK`, `XREADGROUP … CLAIM`, `XACKDEL`, and `XDELEX` as `redis` sends them, which is server behavior
- Unverified: what `fred` does with a dropped `xreadgroup` future when its connection closes before the reply, beyond `src/router/mod.rs:374`
- Unverified: whether a `redis` multiplexed connection stays usable after a response timeout on a blocking read; its changelog mentions "skipped replies after a read timeout" (`CHANGELOG.md:48`)
- Unverified: which runtime a `#[napi] async fn` uses when both runtime features are on, beyond the doc comment at `napi-3.16.3/src/lib.rs:47`
- Unverified: whether a `pyo3` `async fn` takes `cancel_handle` and `&self` together, and how `pyo3-ffi` handles `Py_GIL_DISABLED` with `abi3t`
- Unverified: `napi-sys` 3.4.1's gating of symbols per Node-API version beyond `napi4`
- Unverified: release dates of `fred` and `csbindgen` beyond the registry's, and `csbindgen`'s rust-version, which neither crate states
