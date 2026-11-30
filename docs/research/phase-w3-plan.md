# [PHASE_W3_PLAN]

Plan of phase [W3] of `STANDARD.md` section 06, "Worker surfaces": the Rust API, the C interface, and the Node, Python, and .NET bindings with `ctx.step`, `ctx.sleep`, `ctx.wait`, and `ctx.key` (decision [565]), read on 2026-11-25 as the PostgreSQL store of phase [W2] landed. It holds each governing line a fact read or run today makes false or stale, each crate the phase first calls at its newest release with its standing under `deny.toml`, the slices in build order with what each reads, adds, and tests, the gaps those tests meet, trials [08] and [09] of `ARCHITECTURE.md` section 09 as run on this Mac, and which slices stand on the memory store alone. Spec lines are `FILE:line` at `HEAD` `10ab262`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`; the worker crate was read at `f891e92`, the commit that landed its `postgres` store, which `10ab262` leaves unchanged. Specs read: `BRIEF.md` sections 01 to 08 with decisions [69] to [72], `ARCHITECTURE.md` sections 04.3, 05, and 06.1 with trials [08] and [09], `SHAPE.md` sections 05.2, 05.3, 07.2, and 09, `DESIGN.md` decisions [95], [96], [119], [129], [305], [306], [442], [504], [535], and [559] to [578], and `STANDARD.md` sections 01 to 03 and 06 with rows [22], [38], and [166]; research files `worker-contract.md`, `packaging-and-workers.md`, `work-model.md`, `versions.md`, and `coverage.md` sections 01 and 05, each confirmed or corrected here and repeated nowhere. Crates were read in source under `~/.cargo/registry/src` at the release named, and tried in an export of `HEAD` in this file's scratch folder with 3 binding crates added as workspace members, checked by cargo-deny 0.22.1 against the repository's `deny.toml`. Runs used Node 26.13.1, Bun 1.4.5, CPython 3.15.2 and its free-threaded build, .NET SDK 11.0.100 with runtime 11.0.0, maturin 1.16.0, and zig 0.17.1 as the Linux linker, with containers on this Mac's Colima guest (Docker 29.5.2, arm64), each named `zirbana-trial-research-plan-w3-...` and removed by that name. It decides nothing: each pick of section 04 is a proposal the directing session accepts or refuses.

## [01]-[CONTRADICTIONS]

### [01.1]-[SPECS]

- Row [01]: STANDARD:183, row [W2]
  - Stale because: `f891e92` landed slices [01] to [06] of `work-model.md` section 09, cases W1 to W8 in `live-tests`:
    - Work schema, leases by token, and the mover's steps
    - Steps, sleeps, waits, events, and the stream log
  - Replacement, its 2 parts joined by a semicolon:
    - "Open: the memory store and the work schema landed, with W1 to W8 in `live-tests/tests/postgres_store_keeps_its_work.rs`"
    - "owed: a stream group's read in Rust, step calls in Rust, and the mover's program"
- Row [02]: ARCH:345, SHAPE:526
  - Stale because:
    - Decision [563] gives each lease a delivery token, and the envelope holds `delivery` (`crates/worker/src/decisions.rs`)
    - Handler's own SQL names it (`work-model.md` 02.1), and decision [95] counts leases not suspended
  - Replacement: "A handler receives a context of id, delivery, and attempt, and attempt counts its job's leases that no sleep or wait ended"
- Row [03]: ARCH:339, table row [03]
  - Stale because: `Postgres::complete` takes `(id, delivery, outcome)` and `Memory::complete` `(id, attempt, outcome)`, so the message names no lease
  - Replacement: "Complete: the work's id and delivery, and completed, retry after a delay, or failed without retry"
- Row [04]: ARCH:337-342
  - Stale because:
    - Decision [565]'s steps, sleeps, waits, emissions, and keys reach the core as calls no row holds
    - Poll that leases work cannot be told apart from one that waits for a cancel (gap 04.1 [02])
  - Replacement: Rows of decisions [639] and [640]
- Row [05]: ARCH:288, trial [08] at ARCH:631
  - Stale because:
    - One wheel built with `abi3t-py315` takes the tag `cp315-abi3.abi3t` and loaded under CPython 3.15.2 and its free-threaded build alike
    - Free-threaded build refuses an `abi3` wheel (section 05.2 [04])
  - Replacement: "The worker wheel is one per platform, built for `abi3t` and tagged `cp315-abi3.abi3t`, which both CPython builds load"
- Row [06]: ARCH:534
  - Stale because: No caller of W3 reads a C header:
    - .NET reads `csbindgen`'s C#, which `csbindgen::Builder` writes from any program
    - Build script that writes outside `OUT_DIR` writes into the source tree
  - Replacement: "`build.rs` exists only for napi-build", with the C# of the C interface written by `cargo xtask write` and compared by `check`
- Row [07]: `Cargo.toml:202`, comment
  - Stale because:
    - `profile-rustflags` is a nightly Cargo feature, and the repository's rule for a lint wrong at one site is `expect` (STANDARD:31)
    - `#![expect(unsafe_code, reason = …)]` at the root of the C crate built and fired
  - Replacement: "Unsafe code and unsafe attributes, the C interface's crate root taking one `expect` with its reason"
- Row [08]: STANDARD:86, row [22]
  - Stale because: Row names 3 crates where the phase calls 6 and 2 programs (section 02.1)
  - Replacement: As section 02.1 rows [01] to [04] read
- Row [09]: `rust-toolchain.toml:5`, `deny.toml:4`
  - Stale because:
    - ARCH:286 publishes `linux-x64-gnu` and `linux-arm64-gnu`, which neither file names
    - Musl module failed to load under Node on Debian, so five packages stay (section 05.2 [05])
  - Replacement: Both files name `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` beside their 3 targets, with the first binding

Contradictions between 2 governing lines:

| [INDEX] | [ONE_SIDE]                                                                                     |
| :-----: | :--------------------------------------------------------------------------------------------- |
|  [01]   | ARCH:344: cancellation and shutdown reach a language through poll                              |
|  [02]   | Decision [97]: a lease is renewed every 15 s while its handler runs                            |
|  [03]   | Decision [565] and SHAPE:568: `ctx.sleep(d)` takes a duration alone                            |
|  [04]   | Decision [565]: `ctx.wait(name, { timeout })`                                                  |
|  [05]   | ARCH:353: each language's `run` listens for `TERM` and `INT`, and the core installs no handler |

Other side of each row:
- Row [01]: `Postgres::poll` leases the next visible job (`crates/worker/src/postgres.rs:158`):
  - Binding whose slots are full cannot poll without taking work it has no slot for, and holds no poll open
- Row [02]: `Postgres::poll` renews only when a binding polls (`postgres.rs:166`), so a handler running past 30 s under a full `concurrency` loses its lease to another replica
- Row [03]: `zirbana.sleep(id, delivery, name, duration)` (`postgres.sql:292`) matches a replay by kind and name, so a sleep needs a name the consumer never writes (gap 04.2 [03])
- Row [04]: None: `zirbana.wait` refuses a null `timeout` with `null_value_not_allowed`, naming the wait and its job, and `zirbana.wait.deadline` is `not null`
- Row [05]: ARCH:322 puts the Rust API's `run` in the core's crate, so the handler sits in module `run` of `worker`, which no binding calls

### [01.2]-[CODE_AGAINST_SPECS]

- `crates/worker/src/memory.rs:134` completes by attempt and issues the attempt's text as `delivery` (`:127`), where `postgres.rs:226` completes by delivery: R2 gives both one call by `(id, delivery)`
- `crates/worker/src/memory.rs` holds no operation, suspension, wait, or event, where SHAPE:556 promises `memory()` every promise of a queue but durability: R2
- `crates/worker/src/postgres.rs` calls no `zirbana.step`, `sleep`, `wait`, `emit`, or `key`, which `postgres.sql:137` to `:366` define, and reads no stream group: R2, and the stream read of section 06.1 [02]
- `Postgres::new` takes a `PgPool` from its caller (`postgres.rs:130`), where decision [306] holds one pool of four per URL per process and a binding sends a URL alone: R1
- `sqlx` names no TLS feature (`Cargo.toml:106`), so a worker cannot reach a hosted PostgreSQL that requires TLS, which `work-model.md` 02.2 grows into at Neon: R1, gap 04.1 [05]
- `Source` holds `Memory` and `Postgres` (`decisions.rs:43`) and no schedule's cron or stream's `from`, where SHAPE:503-504 open both: R2
- `Retry` decodes no `dead` (`decisions.rs:54`), which decision [96] places in W3: R2, gap 04.2 [06]

## [02]-[LEDGER]

### [02.1]-[ROWS]

Each crate the phase first calls, read at its newest release on 2026-11-25 and tried in the export, with bans, licenses, advisories, and sources run over the five targets of section 01.1 [09]:

| [INDEX] | [CRATE]                | [ROW] | [NEWEST]                  | [FEATURES]                                    |
| :-----: | :--------------------- | :---- | :------------------------ | :-------------------------------------------- |
|  [01]   | `napi`, `napi-derive`  | [22]  | 3.16.3, 3.7.2, 2026-11-23 | `napi4`, `async`, `dyn-symbols`; `type-def`   |
|  [02]   | `napi-build`           | [22]  | 2.7.0, 2026-11-23         | None                                          |
|  [03]   | `pyo3`                 | [22]  | 0.30.1, 2026-10-14        | `macros`, `experimental-async`, `abi3t-py315` |
|  [04]   | `csbindgen`            | [22]  | 1.9.8, 2026-05-20         | None                                          |
|  [05]   | `tokio`, `tokio-util`  | [09]  | 1.54.1, 0.7.20            | `rt-multi-thread`, `sync`, `time`, `signal`   |
|  [06]   | `md-5`, `uuid`         | New   | 0.11.0, 1.29.3            | None                                          |
|  [07]   | `sqlx` at `c7f014b897` | [19]  | Patched 0.9.1             | `tls-rustls-aws-lc-rs`                        |

Deny of each row:
- Row [01]: Pass with one `skip` row: `napi-derive` reads `convert_case` 0.12 beside nutype's 0.11 and derive_more's 0.10
- Row [02]: Pass
- Row [03]: Pass
- Row [04]: Pass, as a dependency of `xtask`
- Row [05]: Pass, both in the workspace already
- Row [06]: Pass: `Uuid::from_bytes(Md5::digest(..).into())` gives `zirbana.key`'s uuid
- Row [07]: Not run with the feature; aws-lc-rs is the repository's one provider

- Row [01]'s skip: `{ crate = "convert_case@0.11", reason = "nutype's kinded macros pin it, beside the 0.12 napi-derive's macros read" }`, the 0.10 row's reason naming 0.12 in place of 0.11
- No binding macro tripped `unsafe_code`: `#[napi]` and `#[pymodule]` expansions built under the workspace's lints, and the C crate alone needed its `expect`
- `pyo3-async-runtimes` 0.30.0 does not enter: it builds a runtime of its own, and `experimental-async` awaited the core's channel with none

### [02.2]-[PROGRAMS]

| [INDEX] | [PROGRAM]      | [NEWEST]                 |
| :-----: | :------------- | :----------------------- |
|  [01]   | `@napi-rs/cli` | 3.11.1, 2026-11-24       |
|  [02]   | `maturin`      | 1.16.0, 2026-10-29       |
|  [03]   | `zig`          | 0.17.1, in `mise.toml`   |
|  [04]   | .NET SDK       | 11.0.100, in `mise.toml` |

Use of each row:
- Row [01]: `napi build` and the `.d.ts` of the native class, a development dependency of `@zirbana/worker`
- Row [02]: The worker wheel, `--zig` linking each Linux wheel and turning off musl's `crt-static` itself
- Row [03]: The linker of each Linux module from this Mac, `zig cc -target aarch64-linux-<libc>`
- Row [04]: `Zirbana.Worker` and its tests

## [03]-[SLICES]

Each slice sits where ARCH section 05 places it: the core and the Rust API in `crates/worker`, the C interface in `crates/worker-c`, and each binding crate beside its package (ARCH:329). Every slice runs on the memory store first and on the `postgres` store in `live-tests` after, and none waits on the PostgreSQL store, which landed at `f891e92`.

```mermaid
flowchart LR
    driver["R1 Driver"] --> calls["R2 Calls and memory parity"]
    calls --> rust["R3 Rust API"]
    driver --> c["R4 C interface"]
    c --> dotnet["R7 .NET binding"]
    driver --> node["R5 Node binding"]
    driver --> python["R6 Python binding"]
    calls --> node
    calls --> python
    calls --> dotnet
    node --> bases["R8 Bases and platforms"]
    python --> bases
    dotnet --> bases
```

| [INDEX] | [SLICE]                    | [OWNER]                                                 | [DECISIONS]                      |
| :-----: | :------------------------- | :------------------------------------------------------ | :------------------------------- |
|  [01]   | R1 Driver                  | `crates/worker/src/task.rs`; `tokio`, a pool per URL    | [97], [305], [306], [321], [639] |
|  [02]   | R2 Calls and memory parity | `decisions.rs`, `memory.rs`, `postgres.rs`              | [563], [565], [640], [641]       |
|  [03]   | R3 Rust API                | `crates/worker/src/run.rs` (new)                        | [565], SHAPE 05.2, 07.2          |
|  [04]   | R4 C interface             | `crates/worker-c` (new); `xtask` writing `Native.g.cs`  | [642]                            |
|  [05]   | R5 Node binding            | `packages/javascript/worker` (new)                      | [642], [643]                     |
|  [06]   | R6 Python binding          | `packages/python/worker` (new)                          | [642], [643]                     |
|  [07]   | R7 .NET binding            | `packages/dotnet/Zirbana.Worker` (new), `xtask`         | Open row [38]                    |
|  [08]   | R8 Bases and platforms     | `live-tests/tests/worker_binds_every_language.rs` (new) | ARCH 04.3                        |

What each slice gives:
- Row [01]: One task per opened worker on the runtime current at its open, else the core's own:
  - Renewals on decision [97]'s schedule, timeout cancels, and shutdown into a poll that leases only where asked to
- Row [02]: Step, sleep, wait, emit, and key as messages:
  - `Memory` holding operations, suspensions, waits, and events as `postgres.sql` does
  - `Postgres` calling them, and completion by delivery in both stores
- Row [03]: `queue`, `memory`, `stream`, `schedule`, `worker`, `run` with `TERM` and `INT`, `send`, `emit`, `install`, and a context with `step`, `sleep`, `wait`, and `key`, typed by `serde`
- Row [04]: Functions over JSON by pointer and length, each answer through a callback and its user pointer, an opaque handle, no `bool`, and the C# `csbindgen` writes
- Row [05]: `#[napi]` class over R1's messages, `src-js` holding `queue`, `worker`, `run`, `send`, `emit`, and `ctx`, the `.d.ts` from `napi build`
- Row [06]: `#[pyclass(frozen)]` with `async` methods under `experimental-async`, `python/zirbana_worker` holding the idiomatic layer, one `abi3t` wheel
- Row [07]: `Zirbana.Worker` over `Native.g.cs`: `TaskCompletionSource` per answer through `GCHandle`, `CancellationToken`, `runtimes/{rid}/native`, and `Directory.Build.props` from `VERSION`
- Row [08]: Trials [08] and [09] as cases of `live-tests`, five native packages per language, the 2 gnu targets

| [INDEX] | [SLICE] | [READS]                                      | [WAITS_ON]                |
| :-----: | :------ | :------------------------------------------- | :------------------------ |
|  [01]   | R1      | `Memory`, `Postgres`, `renewals`, `shutdown` | Decision [639]            |
|  [02]   | R1      | `postgres.sql:271-366`, decision [565]       | Decisions [640] and [641] |
|  [03]   | R1, R2  | SHAPE 05.2, 07.2                             | R2                        |
|  [04]   | R1      | R1's messages                                | Decision [642]            |
|  [05]   | R1, R2  | ARCH 04.3, 05                                | Gate row of gap 04.4 [01] |
|  [06]   | R1, R2  | Same                                         | Same                      |
|  [07]   | R4      | Same, open row [38]                          | Same                      |
|  [08]   | R5-R7   | `crates/catalog/src/bases/*.pin`             | R5 to R7                  |

Tests of each slice:
- Row [01]: Rows of `crates/worker/tests` on a paused current-thread runtime:
  - Handler past 30 s keeps its lease under a full `concurrency`
  - Cancel reaches a poll that leases nothing
  - 2 workers on one URL share one pool
- Row [02]: Message fixtures of each call; `crates/worker/tests/memory.rs` rows of W7 and W8's promises on the memory store; `live-tests` running the same rows on both stores
- Row [03]: The sketch of SHAPE:491-507 as a test over `memory()`: four workers, a schedule into a memory queue, a step replayed after a sleep
- Row [04]: `cargo xtask check` comparing `Native.g.cs`; the C# tests of R7
- Row [05]: `node:test` over the built module: one handler, a cancel by timeout, shutdown under grace, `ctx.step` returned on replay
- Row [06]: `pytest` over `maturin develop`: the same rows, and one run on the free-threaded build
- Row [07]: `dotnet test`: the same rows
- Row [08]: One handler per language in each base's run image and in its Alpine image, on arm64 and amd64

Slices that run beside each other with no shared file:
- R1 lands first, since every other slice reads its messages
- R2 and R4 then run beside each other, R2 in `crates/worker` and R4 in `crates/worker-c` and `xtask`
- R5, R6, and R7 run beside each other once R2's message fixtures stand, and R3 beside them in `crates/worker/src/run.rs`
- R8 follows the 3 bindings

Memory store against PostgreSQL store, the question of the dispatch:
- Over `memory()` alone: R1's renewals, cancels, and shutdown, R2's memory half, R3 but `install` and `stream`, R4 to R7 whole, and R8, as trials [08] and [09] ran them
- Over the `postgres` store: R2's Rust calls of `zirbana.step` to `zirbana.emit`, R3's `install`, `send` through `zirbana.send`, pools and TLS, each a case of `live-tests` on the member image
- Waiting on owed work of [W2]: the `stream` source, whose group read `postgres.sql` holds and no Rust calls, and the mover's program, which W3 does not need

## [04]-[GAPS]

Marks: `fact` (a named source or a run settles it), `default` (this product chooses), `owner` (only the owner holds it).

### [04.1]-[R1_DRIVER]

| [INDEX] | [QUESTION]                                         | [MARK]                                 |
| :-----: | :------------------------------------------------- | :------------------------------------- |
|  [01]   | Which runtime the core spawns on                   | `fact`: run 05.2 [01], [03]            |
|  [02]   | How a binding learns of a cancel with no free slot | `default`                              |
|  [03]   | Who renews                                         | `fact`: section 01.1 second table [02] |
|  [04]   | How an idle memory worker wakes                    | `default`                              |
|  [05]   | TLS of a worker's PostgreSQL connection            | `default`, caveat stated               |

Pick of each question:
- Row [01]: `Handle::try_current()` at open, else one multi-thread runtime of the process in a `OnceLock`; the Node binding opens inside napi's runtime through `within_runtime_if_available`
- Row [02]: A poll states `{ "lease": <bool> }`, a binding keeps one poll open always, and the core answers cancels and shutdown to it and work only where `lease` holds
- Row [03]: R1's task per worker, on `renewals`, whether or not a binding polls
- Row [04]: Its `send` arrives on the task's channel of asks, which wakes the task, where a PostgreSQL worker waits decision [305]'s second
- Row [05]: `sqlx` at `tls-rustls-aws-lc-rs`, the URL's `sslmode` deciding; a Rust app then builds aws-lc-sys's C, which a consumer's toolchain needs

### [04.2]-[R2_CALLS]

| [INDEX] | [QUESTION]                                   | [MARK]                         |
| :-----: | :------------------------------------------- | :----------------------------- |
|  [01]   | How `ctx.step(name, fn)` crosses the binding | `fact`: `postgres.sql:271`     |
|  [02]   | How a suspension ends a handler              | `default`                      |
|  [03]   | Name of a sleep                              | `default`                      |
|  [04]   | Wait with no `timeout`                       | `fact`: decisions [565], [640] |
|  [05]   | Where `ctx.key` is computed                  | `default`                      |
|  [06]   | `dead` of decision [96]                      | `owner`                        |
|  [07]   | Opening of a schedule and of a stream        | `default`                      |

Pick of each question:
- Row [01]: As `zirbana.step` reads both forms:
  - `step` without `result` answers the recorded result or none, and the binding runs `fn` where none
  - `step` with `result` records it and answers the first
- Row [02]: `sleep` answering `false` and `wait` answering none mean the core released the lease:
  - Binding's layer abandons the handler and sends no completion
  - Node and .NET leave its promise or task pending, and Python cancels its task
- Row [03]: Every sleep takes the name `sleep`, so a replay matches its kind and ordinal and a changed duration keeps the first deadline
- Row [04]: Required by type in every language, and `zirbana.wait` refuses a null `timeout` with `null_value_not_allowed`
- Row [05]: In the core, `Uuid::from_bytes(Md5::digest("<job>/key:<name>"))`, equal to `zirbana.key` for both stores
- Row [06]: Only `'keep'` is drawn, a field of one value is no field, and SHAPE:544 plans redrive:
  - Either `dead` leaves the message and decision [96], or it names a queue that receives dead work
- Row [07]: `source` keeps the link, and a schedule adds `cron` beside it, a stream `from`, both read by `Source`'s forms

### [04.3]-[R4_TO_R7_BINDINGS]

| [INDEX] | [QUESTION]                          | [MARK]                |
| :-----: | :---------------------------------- | :-------------------- |
|  [01]   | What writes the C#                  | `default`             |
|  [02]   | `bool` across the C interface       | `fact`: run 05.2 [03] |
|  [03]   | Python's async route                | `fact`, caveat stated |
|  [04]   | Package names of the binding crates | `default`             |
|  [05]   | Bun                                 | `fact`: run 05.2 [01] |

Pick of each question:
- Row [01]: `csbindgen::Builder` in `cargo xtask write` into `packages/dotnet/Zirbana.Worker/Native.g.cs`, compared by `check`
- Row [02]: None: csbindgen marshals `bool` by `MarshalAs(U1)`, the one non-blittable form it wrote, so every answer is a status integer or a callback
- Row [03]: `experimental-async`, whose coroutine awaited the core's oneshot under both builds; the guide marks it in active development
- Row [04]: `zirbana-worker-napi` and `zirbana-worker-py`, `publish = false`, the module `_zirbana_worker` under `zirbana_worker`
- Row [05]: Bun 1.4.5 ran the Node trial unchanged

### [04.4]-[GATE]

| [INDEX] | [QUESTION]                        | [MARK]    |
| :-----: | :-------------------------------- | :-------- |
|  [01]   | Which gate rows each binding adds | `default` |
|  [02]   | Linux modules in the gate         | `default` |

Pick of each question:
- Row [01]: `pnpm --filter @zirbana/worker test`, `uv run --directory packages/python/worker pytest`, and `dotnet test packages/dotnet`, each building its debug module once
- Row [02]: None: R8's case in `live-tests` builds them, as `engine_binary_arrives.rs` builds the engine's

## [05]-[TRIALS]

### [05.1]-[OWED]

| [INDEX] | [TRIAL] | [BEFORE] | [LEFT]                                                                         |
| :-----: | :------ | :------- | :----------------------------------------------------------------------------- |
|  [01]   | [08]    | R4 to R7 | Case in `live-tests`, on the `postgres` store                                  |
|  [02]   | [09]    | R8       | `amd64`, the case in `live-tests`, a self-contained .NET app on `runtime-deps` |

What each trial ran for this file:
- Row [01]: One queue handler over `memory()` through Node-API, PyO3 under `abi3` and `abi3t`, and the C interface from .NET, each sent, polled, completed, and shut down
- Row [02]: Same handler on Debian trixie (glibc) and Alpine (musl) images of Node 26.13.1, Python 3.15.2, and .NET runtime 11.0, arm64

### [05.2]-[RUNS]

| [INDEX] | [RUN]                                                                                    |
| :-----: | :--------------------------------------------------------------------------------------- |
|  [01]   | `#[napi] async fn poll` over a core that spawns on `Handle::try_current()`, Node and Bun |
|  [02]   | `#[pyclass(frozen)]` `async fn poll` awaiting a tokio oneshot, CPython 3.15.2            |
|  [03]   | `csbindgen` 1.9.8 C#, `delegate* unmanaged[Cdecl]` to an `[UnmanagedCallersOnly]` method |
|  [04]   | One wheel at `abi3t-py315` installed on CPython 3.15.2 and 3.15.2 free-threaded          |
|  [05]   | `cargo build` of a `cdylib` for `aarch64-unknown-linux-musl`                             |
|  [06]   | `cargo deny check -D warnings` with the 3 crates, 5 targets, and one `skip` row          |
|  [07]   | `aws-lc-sys` built `--locked` by stable 1.100.0 in `rust:1.100.0-slim-trixie`            |

Result of each run:
- Row [01]: Poll ran on napi's runtime and the core built none; send `1`, work `n=21` doubled, completed, then `"shutdown"`
- Row [02]: The core built its own runtime, and the same sequence passed
- Row [03]: `TaskCompletionSource` per answer through `GCHandle` passed:
  - .NET 11 compiler refused an `await` inside an `unsafe` block as a preview feature
  - So each pointer call sits in an `unsafe` member
- Row [04]: Both ran it, `gil=False` on the free-threaded build; uv refused the `abi3` wheel there as needing a GIL-enabled interpreter
- Row [05]: Refused, "does not support these crate types", until `-C target-feature=-crt-static`:
  - Musl module then loaded on Alpine and failed on Debian
  - Maturin turned the feature off itself
- Row [06]: Advisories, bans, licenses, and sources pass, but for the trial's own path rows
- Row [07]: Built with the image's gcc and no CMake, so a C compiler alone is needed

## [06]-[OTHER_PHASES]

### [06.1]-[WHAT_W3_NEEDS]

| [INDEX] | [FROM]         | [SLICE]   |
| :-----: | :------------- | :-------- |
|  [01]   | [W2], landed   | R1, R2    |
|  [02]   | [W2], owed     | R3        |
|  [03]   | Phase [06] S10 | R3, R5-R7 |
|  [04]   | Open row [177] | R8        |

What each source must give:
- Row [01]: `Postgres` with leases by token and `postgres.sql`'s step functions
- Row [02]: A stream group's lease and read in Rust over `postgres.sql`'s group functions
- Row [03]: Each language's typed record of a queue's link `{ store, url, name }`, which `queue(r.uploads)` reads (decision [564])
- Row [04]: The npm scope `@zirbana` and the names on PyPI, crates.io, and NuGet, before any package publishes

### [06.2]-[WHAT_OTHER_PHASES_NEED]

- Phase [06]'s `up` and phase [07]'s S13 start a worker process as any process
- Mover of decision [562] is a program of the core, which R1's driver serves
- Phase [08] publishes the five native packages per language that R8 builds

Suites that can be written ahead now, every input settled by a decision or a run:
- R2's message fixtures of `step`, `sleep`, `wait`, `emit`, and `key`, from `postgres.sql:137` to `:366` and decision [565], under decisions [640] and [641]
- R2's memory rows of W7 and W8, from `work-model.md` section 05.2
- R8's case, from section 05.2 rows [01] to [05]

## [07]-[UNVERIFIED]

- Unverified: whether `napi build` turns off `crt-static` for a musl target, settled by `napi build --target aarch64-unknown-linux-musl` on the R5 crate
- Unverified: amd64 under either libc, settled by R8's case with `--platform linux/amd64`
- Unverified: a self-contained .NET app on the `runtime-deps` base of `crates/catalog/src/bases/dotnet.pin`, settled by `dotnet publish --self-contained` and a run on that image
- Unverified: PyO3's `experimental-async` cancelling a pending poll when its asyncio task is cancelled, settled by a cancel test of R6
- Unverified: whether a gnu module loads on Alpine by promise:
  - It loaded once in `node:26.13.1-alpine`, which resolved `libc.so.6` to musl's loader
  - R8 publishes musl packages regardless
- Unverified: Rasm's `manual_default_field_values` gating on `cx.tcx.features()`, which open row [166] leaves to Rasm; R3's option types each take its `expect` until then

## [08]-[DRAFTED_DECISIONS]

Rows [new-1] to [new-5] became decisions [639] to [643] of `DESIGN.md` section 16 on 2026-11-25.
