# [WORKER]

Worker library code builds background work of any program, a self-hosted backend's or one with no backend, and knows nothing of infrastructure.

## [01]-[SCOPE]

What a worker is:
- Worker processes are a process type of an app, as twelve-factor gives background tasks to a worker process and HTTP requests to a web one
- Workers are app code written against the worker library, and no app requests one as a part
- Running a worker as a vendor's function (Cloudflare Workers) is outside the scope
- Sources are `queue`, `stream`, and `schedule`, and `memory()` returns a queue with no store
- No source listens for HTTP, since no worker library has an HTTP listener as a source, and a vendor's events reach a queue through the relay
- Nothing of a worker's sources reaches a deploy: a worker process is long-running, its sources run inside it, and its store keeps it correct
- Payloads are JSON on the wire, typed where each language wraps a queue, with no schema across languages, since no peer publishes one
- Links to a backend are plain data, the record an app's accessor returns or that value stated by hand

What each source rests on:

| [INDEX] | [SOURCE]   | [MECHANISM]                                                                            |
| :-----: | :--------- | :------------------------------------------------------------------------------------- |
|  [01]   | `queue`    | Delivery token and deadline per lease in the work schema, leases as attempts           |
|  [02]   | `stream`   | Group `<app>/<name>` holding its cursor by a lease, a delivery token per entry attempt |
|  [03]   | `schedule` | One slot row per occurrence in its queue's home, so each occurrence enqueues once      |
|  [04]   | `memory()` | Core's own task, holding every promise of a queue but durability                       |

No peer holds the core's four properties at once: a send inside the sender's own transaction from four languages, one core under every language, no server beyond PostgreSQL, and transfer between databases by receipt. DBOS takes a transactional send per language with no shared core, Absurd lacks .NET and Rust, Hatchet refused transactional enqueue, and Temporal, Restate, and BullMQ add a server or a broker beside the app's database.

## [02]-[LAYERS]

### [02.1]-[CORE]

One core in Rust serves every language, as Temporal binds one core under each SDK:
- Crate `worker`, published as `zirbana-worker`, holds the core and its Rust API as modules
- Stores are modules of the core: `postgres`, the work schema behind a Cargo feature, and `memory` with none
- Engine crates use `worker` one way, for its installer and the mover, and `worker` uses no engine crate
- One tokio runtime serves a process: the core runs on the runtime current at a worker's open, else on one multi-thread runtime it builds once
- Each language's `run` listens for `TERM` and `INT` through its own runtime and asks the core to shut down
- Cores install no signal handler, since a core listening through tokio keeps `SIGINT` from its host for the life of the process
- Each language's layer fills a send's `headers` with `traceparent` from its current span, and a consumer states none
- Handlers whose envelope holds no `traceparent` open a root span, and the core exports no span

Decisions are one machine with no I/O, clock, or runtime, as Restate's shared core is a pure state machine:
- Events in: `Tick` with the monotonic and the wall instant, `Asked` with a poll's free slots, `Completed`, `Called`, `Answered` with a store call's result, and `ShutdownAsked`
- Commands out: `Lease` with a count, `Renew` with its leases, `Settle` with each lease's next state, and `Fire` with an occurrence
- Commands also hold `Journal` with a handler's call, `Answer` to a binding, and `Wait` until the next instant the machine needs
- `now` is always a value the machine receives, so tests run retry, backoff, lease schedule, dead work, cron, and shutdown order with no clock
- Each worker's task is the driver: it runs each command against its store and feeds the answer back as an event
- One lease identity `{ id, delivery, attempt }` names each delivery in every event, command, and message

### [02.2]-[BINDINGS]

- Node's binding takes napi with `napi4` and `async` and runs the core on napi's runtime, settling each promise from a task on it
- Python's binding awaits the core, on the runtime the core builds, through PyO3's `experimental-async` and no `pyo3-async-runtimes`
- `experimental-async` awaited the core's channel with no second runtime, and PyO3's guide marks it in active development
- .NET's binding reaches the core through the C interface of crate `worker-c`, on the runtime the core builds
- Bindings suspend and cancel a handler through their language's structured cancellation: an aborted signal, a cancelled task, a cancelled token
- Cancelled handlers unwind and release what they hold, and none is left pending

C interface of `worker-c`:
- Each message passes as UTF-8 by pointer and length, and each answer through a callback with the caller's pointer, over an opaque handle
- No `bool` crosses it, since csbindgen marshals `bool` alone by `MarshalAs(U1)`
- Its C# is csbindgen's, written by `cargo xtask write` into `packages/dotnet/Zirbana.Worker/Native.g.cs` and compared by `check`
- No C header is written until a caller reads one
- Crate root of `worker-c` takes one `#![expect(unsafe_code, reason = ...)]`, and no other crate needs one
- .NET handlers hold one `TaskCompletionSource` per answer through `GCHandle`

Native packages:
- Each Linux module builds for gnu and for musl with `crt-static` off, since Cargo refuses a musl `cdylib` under `crt-static`
- Musl modules fail under Node on Debian, and each module runs on Debian and Alpine images of its runtime
- Each language takes five native packages: `darwin-arm64`, `linux-x64-gnu`, `linux-arm64-gnu`, `linux-x64-musl`, `linux-arm64-musl`
- `rust-toolchain.toml` and `deny.toml` name `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` beside their other targets
- Worker wheels are one per platform, built at `abi3t-py315` and tagged `cp315-abi3.abi3t`
- One `abi3t` wheel loads under CPython 3.15 and its free-threaded build, where uv refuses an `abi3` wheel on the free-threaded one
- Core does its own I/O, one pool per process and gathered sends, which a WASM core as Restate ships could not, so each platform takes a native module

## [03]-[MESSAGES]

Each message between the core and a binding is one JSON value, tagged as serde tags an enum's variants, with a payload inside as JSON the core never reads:
- Messages derive `serde`, payloads as `Box<RawValue>` and headers through `MapPreventDuplicates`, so no header is read twice
- Every record refuses a field it does not name, so one strict decode boundary reads every message
- Messages derive `JsonSchema` behind the optional dependency's own `schemars` feature, which `xtask` turns on for `codegen`
- `codegen` writes every language's message types from that description, and only a binding this product generates writes a message

| [INDEX] | [MESSAGE] | [FORM]                                                                                                             |
| :-----: | :-------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | Open      | `source`, `timeout` as stated text, `retry` as `{ attempts, cap }`, `version` of the handler's code                |
|  [02]   | Poll      | `{ "slots": <count> }`, the handler slots its binding holds free                                                   |
|  [03]   | Work      | `{ "work": <envelope> }`, answered only to a poll holding a free slot                                              |
|  [04]   | Cancel    | `{ "cancel": { id, delivery, attempt, reason } }`, `reason` being `timeout`, `shutdown`, or `lost`                 |
|  [05]   | Shutdown  | `"shutdown"`, the last answer a poll returns                                                                       |
|  [06]   | Complete  | `{ id, delivery, outcome }`, `outcome` being `"completed"`, `{ "retry": { delay? } }`, `"failed"`, or `"diverged"` |
|  [07]   | Send      | `payload`, `key`, `delay`, and `headers` as text by name                                                           |
|  [08]   | Stop      | `{ "grace": <text> }`, asking for shutdown                                                                         |
|  [09]   | Step      | `{ "step": { id, delivery, name, result? } }`                                                                      |
|  [10]   | Sleep     | `{ "sleep": { id, delivery, duration } }`                                                                          |
|  [11]   | Wait      | `{ "wait": { id, delivery, name, timeout } }`                                                                      |
|  [12]   | Emit      | `{ "emit": { queue, name, payload } }`                                                                             |
|  [13]   | Key       | `{ "key": { id, name } }`                                                                                          |

Opening:
- `source` is one key naming its kind: `{ "queue": <link> }`, `{ "stream": <link> }`, or `{ "schedule": { "cron", "into": <link> } }`
- Queue links are `{ "store": "memory", "retention"? }` or `{ "store": "postgres", "url", "name" }`, and a schedule's `into` is a queue link
- Stream links are `{ "store": "postgres", "url", "name", "app", "worker", "from"? }`, their group `<app>/<worker>`
- `cron` is a field of a schedule's form and `from` of a stream's, so no opening holds a cron on a queue or a `from` on a schedule
- Cron text reads through `Cron`'s parse, and a refused expression is named at `source.schedule.cron`
- Absent `retry` fields take 5 attempts and a `cap` of 5 minutes, an absent `from` takes `start`, an absent `retention` 7 days, and an absent `grace` 8 seconds
- `retry` refuses `dead` and `backoff`, and a bare worker is valid
- `attempts` of `retry` runs from 1 to 2,147,483,646
- `version` names the code a durable run binds to, and a run journaled under one version and leased under another fails as `diverged`
- `Worker::open` takes the decoded opening by value, each store the fields of its own link, and `shutdown` takes a decoded message in place of a duration

Times:
- Every time in a message (`timeout`, `cap`, `grace`, `delay`, `duration`, `retention`) is the text its writer stated
- Cores read each time with the document's grammar for a time, so no binding parses one and every language shares one grammar
- Times above zero are a type that decodes itself, refusing a time not above zero, with no fixed length, or holding a part of a microsecond

Envelope:
- Envelopes hold their lease (`id` as text the store issued, `delivery`, `attempt`), their enqueued time, their headers, and their payload
- Enqueued time is kept to the microsecond in every store, as PostgreSQL's `timestamptz` holds it
- Headers are text by name, and the payload is the JSON its sender wrote
- Ids are text, since a `bigint` can pass the largest whole number a JavaScript number holds exactly

## [04]-[CORE_TASK]

### [04.1]-[POLLS]

Each opened worker takes one task of the core, which renews each running lease, cancels a handler at its `timeout`, and orders shutdown whether or not a binding polls:
- Each binding keeps one poll open at all times, stating the handler slots it holds free
- Cores answer a cancel or a shutdown to any poll, one at zero slots among them, and work only to one holding a free slot
- Polls reserve capacity before leasing: a lease asks for the free slots less the deliveries already buffered
- Slots return when their handler settles
- Leased work no poll took stays buffered under its renewed lease, and shutdown releases it at once
- Dropped polls close their receiver, then take any answer already sent, so no work is lost between an answer and a drop
- Stream workers hold one delivery at a time, since one holder hands entries in order

### [04.2]-[LEASES_AND_TIMEOUTS]

- Queue leases last 30 seconds and are renewed at each half of their length while their handler runs
- No renewal falls at or after the handler's `timeout`, so a crashed process returns its work within one lease
- Work is cancelled at the instant its `timeout` ends, and is visible at the instant its delay or its lease ends
- Workers that state no `timeout` have none, and their lease is renewed while their handler runs
- Workers that state no `concurrency` run one piece at a time, since a count of processors differs between a laptop and a machine
- Store-authoritative expiry covers running and buffered deliveries alike, and a deadline the core passes with no renewal loses that lease
- Lost leases cancel their running handler with reason `lost`, refuse every later context call and completion of that delivery, and drop a buffered one

### [04.3]-[STORE_CALLS]

Each task holds one store call in flight and picks the next in a fixed order:
1. Renewals of every lease within half a lease of its deadline, one batch, so a near deadline waits on no other call
2. Settlements of every completion owed, one batch
3. Newest occurrence of the schedule not yet fired
4. Lease for the free slots

- Batches return `applied`, `busy`, or `lost` per lease: `busy` renews again after one second and settles again at once, and `lost` loses the lease
- Every batched statement bounds its lock wait, so one call ends within its bound and the next renewal is never queued behind a held lock
- After a read that returned work the task reads again at once, and after one that returned none it waits one second
- No worker listens, since `LISTEN` adds a trigger per queue and a held connection per worker

Connections:
- Each tokio runtime of a process holds one pool of at most four connections per store URL, shared by every worker and `Sender` on that URL
- Sends on one URL share one gathering task, which its first send starts, admitting sends by their whole cost up to `work_mem`
- Each new connection of a pool reads the highest applied migration and refuses a database outside the core's versions by `Version`
- Every call is one short statement and a poll holds no connection, where a connection per piece of work multiplies against `max_connections`
- Cores open each pool from the URL a binding sends, over TLS through sqlx's `tls-rustls-aws-lc-rs` where the URL's `sslmode` asks
- Rust apps build aws-lc-sys's C, which needs a C compiler and no CMake on a stable toolchain

Store failures:
- After a transient store error the core rests one second before it calls again, and a failed renewal is retried then
- Polls return nothing meanwhile, running handlers continue, and a renewal failing past its lease loses that lease
- Transient failures of a settlement keep it owed, and a refusal answers each of its completions with the store's error
- Crashed stores return their work as a crashed process does, where ending `run` would turn a store restart into a process restart
- No call is dropped for a due instant or a shutdown, since a dropped lease call hides its work for one lease and spends an attempt

### [04.4]-[SHUTDOWN]

1. Cores hand out no new work from the moment shutdown is asked, and release at once each leased piece no poll took
2. Each running lease is renewed through the grace period, 8 seconds unless `run` states another
3. Each handler still running is cancelled, reason `shutdown`, and its lease released, so another reader takes that work at once
4. Polls answer `"shutdown"`, their last result

Docker sends `KILL` 10 seconds after `TERM` by default, and the cancel and release after the grace fit inside it.

`run(...)` resolves with nothing once every worker it holds shut down after `TERM` or `INT`. It rejects with the first refusal a worker cannot recover from (a missing queue, a refused privilege), naming that worker, after shutting the others down. Processes with a broken worker exit and their keeper restarts them, where running on would hide a dead worker behind a live process.

## [05]-[RETRY_AND_DEAD]

Outcomes of a handler:

| [INDEX] | [OUTCOME]   | [NEXT]                                                                       |
| :-----: | :---------- | :--------------------------------------------------------------------------- |
|  [01]   | `completed` | Job done, kept for its queue's `retention`                                   |
|  [02]   | `retry`     | Visible again after its delay, or dead with cause `attempts` past `attempts` |
|  [03]   | `failed`    | Dead with cause `failed`                                                     |
|  [04]   | `diverged`  | Dead with cause `diverged`, sent where a replay raised `ZW004`               |

- Retries that state no delay wait one second after a first failure, doubling with each attempt and stopping at `cap`, with no jitter
- Retries that state their delay wait that delay, above `cap` included
- `concurrency` caps the retries that reach a failing dependency at once, and Temporal and backon use the same schedule
- `attempts` counts every lease that no sleep or wait ended, a requested retry among them
- Workers that state no `retry` take 5 attempts and a `cap` of 5 minutes, and a worker writes `retry: { attempts, cap }`
- Reads whose attempt passes `attempts` hand the work to no handler and move it to its dead place in the same step, cause `attempts`
- Lapsed leases return no outcome, so the lease that counts one moves its work
- Dead work holds its cause in header `dead`, and stays readable for its queue's `retention` in every store

## [06]-[SCHEDULES]

`schedule(cron, { into })` enqueues into its worker's own queue, so it is correct under replicas with no knowledge of replicas:
- Cron expressions have five fields and no seconds, read in UTC, through croner's parser with seconds and years disallowed
- Nicknames croner expands read as their five fields: `@yearly` and `@annually`, `@monthly`, `@weekly`, `@daily`, and `@hourly`, in any case
- Any other `@` word (`@midnight`, `@reboot`, `@every`) is refused naming the expression, since croner reads it as no five fields
- Lists with an empty element, as `0,,5`, are refused naming the expression, since croner skips the empty element in silence
- `cron` and `into` are a schedule source's fields, and `into` takes a queue, `queue(link)` or `memory()`, never a stream or a schedule
- Schedule workers lease `into` as a queue worker does
- Schedules enqueue only their newest occurrence at or before now, with no catch-up of missed occurrences
- Occurrences are keyed by the schedule's expression and their UTC instant
- Occurrences are found on wall time sampled at each tick, and waits between them on monotonic time
- Stores deduplicate each occurrence by its row in the queue's home
- Schedules over a `memory()` queue fire inside one process alone

Croner 5.0.1 with those settings accepted the six nicknames and `0,,5 * * * *`, and refused `@midnight`, `@reboot`, `@every 5m`, and six fields. Nicknames are cron's own words for five-field expressions, so accepting the parser's set adds no second grammar, and refusing them would take a check of the worker's own beside croner's.

## [07]-[DURABLE_STEPS]

Steps, sleeps, and waits of a handler belong to its job, and each reaches the core as one message:
- Each operation's identity is recorded at its first call, waits included, as a `pending` or `completed` row of `zirbana.op` by ordinal, kind, and name
- `zirbana.step` keeps a step's first result inside the transaction app code opens, and returns it to every replay
- Step messages without `result` answer the recorded result, and ones with `result` record it and answer the first
- `ctx.sleep(d)` records its deadline at its first call, and answers whether it passed
- Every sleep is named `sleep`, so a replay matches its kind and ordinal, and a changed duration keeps the first deadline
- `ctx.wait(name, { timeout })` takes its `timeout` by type in every language, since a wait with no deadline never ends its run
- Waits answer `{ event }`, `{ timeout }`, or none, the outcome being the event emitted at or before the deadline, else `timeout`, recorded once
- Waits and `emit(queue, name, payload)` take one advisory lock per queue and name, so no emission falls between lookup and registration
- First emissions per queue and name are kept for the queue's `retention`
- `ctx.key(name)` is `md5(<job>/key:<name>)` as a uuid, computed in the core for every store
- Handler contexts hold the job's id, delivery, and attempt

Replays:
- Replays meeting a step name other than their next recorded one raise `ZW004`, and the core records that run dead as `diverged`
- Renamed payment steps raise `ZW004`, where replaying one would make a second payment
- Runs bind to the code version of their first recorded operation, and a lease under another version meeting a recorded one raises `ZW004`
- Completion consumes the whole journal: a run completing before it replayed every recorded operation raises `ZW004`, or settles as `diverged`
- New steps after the recorded ones run, which is Temporal's non-determinism rule in this form's terms

Sleeps that did not pass, and waits answering none, release the lease. Bindings end such a handler through their language's structured cancellation and send no completion, and the run resumes at its deadline or its event.

## [08]-[MEMORY_STORE]

`memory()` is the test mode and the form for a program with no backend, as Apalis, Oban, and River each offer one for tests:
- `memory()` holds the same deliveries, deadlines, and fences as the work schema, and operations, suspensions, waits, and events, with no durability
- `complete` names its work by id and delivery in every store, and in `memory()` a lapsed delivery's completion leaves the work waiting
- Cores' tasks own their memory queue, and a send is an ask on that task's channel
- Idle `memory()` workers wake on their send and at the instant their next work grows visible
- Opening a memory worker returns its `MemoryQueue` beside it, which sends and reads dead work, and a PostgreSQL worker holds no send, its database's `Sender` sending

One case list, written apart from either store as duroxide's `provider_validation` is, runs over `memory()` and PostgreSQL alike, and PostgreSQL alone adds the cases of transactions, recovery, and migration:
- Handlers holding their row in an open `zirbana.step` longer than a lease let 50 other leases renew, and their own reads `busy`
- One lapsed delivery among 50 completions settles 49 and loses one
- Changed step order between runs fails the run naming the first operation that differs
- Workers of one version run while the next version's migration applies, and a worker below the minimum refuses
- Repeated suspension, cancellation, and shutdown through each binding release every resource

## [09]-[PEER_FORMS]

Forms the worker takes from peers that hold what its first form lacks:

| [INDEX] | [CAPABILITY]                       | [PEER_FORM]                                                                    |
| :-----: | :--------------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Concurrency and rate limits by key | Hatchet's and Inngest's limits by key, DBOS's partition and rate limits        |
|  [02]   | Priority and fairness              | River's and Oban's priority column read by the lease, Temporal's fairness keys |
|  [03]   | Pause, cancel, redrive             | Temporal's pause, Restate's pause after retries, DBOS's fork from a step       |
|  [04]   | Code versions across a deploy      | DBOS's dequeue by `app_version` and `patch`, Temporal's `patched`              |
|  [05]   | Adaptive slots                     | Temporal's resource-based slot tuner and poll buffer                           |
|  [06]   | Durable fan-out and fan-in         | Combinators of duroxide, Temporal's child runs                                 |
|  [07]   | Index bloat and held horizons      | River's and Oban's scheduled `REINDEX CONCURRENTLY`, pg-boss's `xmin` event    |
|  [08]   | Replay testing                     | Temporal's replay harness over recorded histories                              |

- Each form attaches where the core holds its fact: keys and priority at the lease, versions at the journal, slots at the poll, horizons at the lift
- Ahead of every peer read: delivery-token fencing on every call, first emissions kept for later waiters, one-statement occurrences
- Also ahead: a stream log bounded by derived bytes, and receipts reopened after a restore
