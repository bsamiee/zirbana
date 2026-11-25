# [PHASE_W3_PLAN]

Plan of phase [W3] of `STANDARD.md` section 06, "Worker surfaces": the Rust API, the C interface, and the Node, Python, and .NET bindings with `ctx.step`, `ctx.sleep`, `ctx.wait`, and `ctx.key` (decision [565]), read on 2026-11-25 as the PostgreSQL store of phase [W2] landed. It holds each governing line a fact read or run today makes false or stale, each crate the phase first calls at its newest release with its standing under `deny.toml`, the slices in build order with what each reads, adds, and tests, the gaps those tests meet, trials [08] and [09] of `ARCHITECTURE.md` section 09 as run on this Mac, and which slices stand on the memory store alone. Spec lines are `FILE:line` at `HEAD` `10ab262`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`; the worker crate was read at `f891e92`, the commit that landed its `postgres` store, which `10ab262` leaves unchanged. Specs read: `BRIEF.md` sections 01 to 08 with decisions [69] to [72], `ARCHITECTURE.md` sections 04.3, 05, and 06.1 with trials [08] and [09], `SHAPE.md` sections 05.2, 05.3, 07.2, and 09, `DESIGN.md` decisions [95], [96], [119], [129], [305], [306], [442], [504], [535], and [559] to [578], and `STANDARD.md` sections 01 to 03 and 06 with rows [22], [38], and [166]; research files `worker-contract.md`, `packaging-and-workers.md`, `work-model.md`, `versions.md`, and `coverage.md` sections 01 and 05, each confirmed or corrected here and repeated nowhere. Crates were read in source under `~/.cargo/registry/src` at the release named, and tried in an export of `HEAD` in this file's scratch folder with three binding crates added as workspace members, checked by cargo-deny 0.22.1 against the repository's `deny.toml`. Runs used Node 26.13.1, Bun 1.4.5, CPython 3.15.2 and its free-threaded build, .NET SDK 11.0.100 with runtime 11.0.0, maturin 1.16.0, and zig 0.17.1 as the Linux linker, with containers on this Mac's Colima guest (Docker 29.5.2, arm64), each named `zirbana-trial-research-plan-w3-...` and removed by that name. It decides nothing: each pick of section 04 is a proposal the directing session accepts or refuses.

## [01]-[CONTRADICTIONS]

### [01.1]-[SPECS]

| [INDEX] | [LINE]                                 | [STALE_BECAUSE]                                                                                                                                                                                                        | [REPLACEMENT]                                                                                                                                                                                               |
| :-----: | :------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | STANDARD:183, row [W2]                 | `f891e92` landed slices [01] to [06] of `work-model.md` section 09: the work schema, leases by token, the mover's steps, steps, sleeps, waits, events, and the stream log, cases W1 to W8 in `live-tests`              | "Open: the memory store and the work schema landed, with W1 to W8 in `live-tests/tests/postgres_store_keeps_its_work.rs`; owed: a stream group's read in Rust, step calls in Rust, and the mover's program" |
|  [02]   | ARCH:345, SHAPE:526                    | Decision [563] gives each lease a delivery token, the envelope holds `delivery` (`crates/worker/src/decisions.rs`), a handler's own SQL names it (`work-model.md` 02.1), and decision [95] counts leases not suspended | "A handler receives a context of id, delivery, and attempt, and attempt counts its job's leases that no sleep or wait ended"                                                                                |
|  [03]   | ARCH:339, table row [03]               | `Postgres::complete` takes `(id, delivery, outcome)` and `Memory::complete` `(id, attempt, outcome)`, so the message names no lease                                                                                    | "Complete: the work's id and delivery, and completed, retry after a delay, or failed without retry"                                                                                                         |
|  [04]   | ARCH:337-342                           | Decision [565]'s steps, sleeps, waits, emissions, and keys reach the core as calls no row holds, and a poll that leases work cannot be told apart from one that waits for a cancel (gap 04.1 [02])                     | Rows of drafted decisions [new-1] and [new-2]                                                                                                                                                               |
|  [05]   | ARCH:288, trial [08] at ARCH:631       | One wheel built with `abi3t-py315` takes the tag `cp315-abi3.abi3t` and loaded under CPython 3.15.2 and its free-threaded build alike, where an `abi3` wheel is refused by the free-threaded build (section 05.2 [04]) | "The worker wheel is one per platform, built for `abi3t` and tagged `cp315-abi3.abi3t`, which both CPython builds load"                                                                                     |
|  [06]   | ARCH:534                               | No caller of W3 reads a C header: .NET reads `csbindgen`'s C#, which `csbindgen::Builder` writes from any program, and a build script that writes outside `OUT_DIR` writes into the source tree                        | "`build.rs` exists only for napi-build", with the C# of the C interface written by `cargo xtask write` and compared by `check`                                                                              |
|  [07]   | `Cargo.toml:202`, comment              | `profile-rustflags` is a nightly Cargo feature, and the repository's rule for a lint wrong at one site is `expect` (STANDARD:31): `#![expect(unsafe_code, reason = …)]` at the root of the C crate built and fired     | "Unsafe code and unsafe attributes, the C interface's crate root taking one `expect` with its reason"                                                                                                       |
|  [08]   | STANDARD:86, row [22]                  | Row names three crates where the phase calls six and two programs (section 02.1)                                                                                                                                       | As section 02.1 rows [01] to [04] read                                                                                                                                                                      |
|  [09]   | `rust-toolchain.toml:5`, `deny.toml:4` | ARCH:286 publishes `linux-x64-gnu` and `linux-arm64-gnu`, which neither file names; a musl module failed to load under Node on Debian, so five packages stay (section 05.2 [05])                                       | Both files name `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` beside their three targets, with the first binding                                                                               |

Contradictions between two governing lines:

| [INDEX] | [ONE_SIDE]                                                                                     | [OTHER_SIDE]                                                                                                                                                                                                  |
| :-----: | :--------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | ARCH:344: cancellation and shutdown reach a language through poll                              | `Postgres::poll` leases the next visible job (`crates/worker/src/postgres.rs:158`), so a binding whose slots are full cannot poll without taking work it has no slot for, and holds no poll open              |
|  [02]   | Decision [97]: a lease is renewed every 15 s while its handler runs                            | `Postgres::poll` renews only when a binding polls (`postgres.rs:166`), so a handler running past 30 s under a full `concurrency` loses its lease to another replica                                           |
|  [03]   | Decision [565] and SHAPE:568: `ctx.sleep(d)` takes a duration alone                            | `zirbana.sleep(id, delivery, name, duration)` (`postgres.sql:292`) matches a replay by kind and name, so a sleep needs a name the consumer never writes (gap 04.2 [03])                                       |
|  [04]   | Decision [565]: `ctx.wait(name, { timeout })`                                                  | `zirbana.wait` with a null `timeout` records a null deadline, compares every emission against it as null, and suspends the job with no `visible_at` on each lease, so the run never ends (`postgres.sql:311`) |
|  [05]   | ARCH:353: each language's `run` listens for `TERM` and `INT`, and the core installs no handler | ARCH:322 puts the Rust API's `run` in the core's crate, so the handler sits in module `run` of `worker`, which no binding calls                                                                               |

### [01.2]-[CODE_AGAINST_SPECS]

- `crates/worker/src/memory.rs:134` completes by attempt and issues the attempt's text as `delivery` (`:127`), where `postgres.rs:226` completes by delivery: R2 gives both one call by `(id, delivery)`
- `crates/worker/src/memory.rs` holds no operation, suspension, wait, or event, where SHAPE:556 promises `memory()` every promise of a queue but durability: R2
- `crates/worker/src/postgres.rs` calls no `zirbana.step`, `sleep`, `wait`, `emit`, or `key`, which `postgres.sql:137` to `:366` define, and reads no stream group: R2, and the stream read of section 06.1 [02]
- `Postgres::new` takes a `PgPool` from its caller (`postgres.rs:130`), where decision [306] holds one pool of four per URL per process and a binding sends a URL alone: R1
- `sqlx` names no TLS feature (`Cargo.toml:106`), so a worker cannot reach a hosted PostgreSQL that requires TLS, which `work-model.md` 02.2 grows into at Neon: R1, gap 04.1 [05]
- `Source` holds `Memory` and `Postgres` (`decisions.rs:43`) and no schedule's cron or stream's `from`, where SHAPE:503-504 open both: R2
- `Retry` decodes no `dead` (`decisions.rs:54`), which decision [96] places in W3: R2, gap 04.2 [06]

### [01.3]-[RESEARCH_FILES]

| [INDEX] | [LINE]                                  | [STALE_BECAUSE]                                                                                                                                           | [REPLACEMENT]                                                                                               |
| :-----: | :-------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------- |
|  [01]   | `worker-contract.md` 17 [11]            | `deny.toml` at `HEAD` holds no `tokio` row of wrappers, so napi's `tokio_rt` and the binding crates fail no ban (section 02.1)                            | The row leaves                                                                                              |
|  [02]   | `worker-contract.md` 17 [10], 15 [02]   | A `#[napi] async fn` ran on napi's runtime and the core spawned there with no second runtime, and PyO3 awaited a channel the core's own runtime filled    | "napi's runtime serves the core in Node, and in Python and .NET the core builds the one runtime" (run 05.2) |
|  [03]   | `worker-contract.md` 15, "cannot do"    | `experimental-async` ran under both CPython 3.15 builds through `abi3t`, and csbindgen's function pointers carried a C# `[UnmanagedCallersOnly]` callback | Both facts join section 15                                                                                  |
|  [04]   | `worker-contract.md` 01 [37], [43]-[45] | Decisions [560] and [572] replace pgmq and Valkey streams with the work schema                                                                            | Rows read decision [560] and [572]                                                                          |

## [02]-[LEDGER]

### [02.1]-[ROWS]

Each crate the phase first calls, read at its newest release on 2026-11-25 and tried in the export, with bans, licenses, advisories, and sources run over the five targets of section 01.1 [09]:

| [INDEX] | [ROW] | [CRATE]                | [NEWEST]                  | [FEATURES]                                    | [DENY]                                                                                                        |
| :-----: | :---: | :--------------------- | :------------------------ | :-------------------------------------------- | :------------------------------------------------------------------------------------------------------------ |
|  [01]   | [22]  | `napi`, `napi-derive`  | 3.16.3, 3.7.2, 2026-11-23 | `napi4`, `async`, `dyn-symbols`; `type-def`   | Pass with one `skip` row: `napi-derive` reads `convert_case` 0.12 beside nutype's 0.11 and derive_more's 0.10 |
|  [02]   | [22]  | `napi-build`           | 2.7.0, 2026-11-23         | None                                          | Pass                                                                                                          |
|  [03]   | [22]  | `pyo3`                 | 0.30.1, 2026-10-14        | `macros`, `experimental-async`, `abi3t-py315` | Pass                                                                                                          |
|  [04]   | [22]  | `csbindgen`            | 1.9.8, 2026-05-20         | None                                          | Pass, as a dependency of `xtask`                                                                              |
|  [05]   | [09]  | `tokio`, `tokio-util`  | 1.54.1, 0.7.20            | `rt-multi-thread`, `sync`, `time`, `signal`   | Pass, both in the workspace already                                                                           |
|  [06]   |  New  | `md-5`, `uuid`         | 0.11.0, 1.29.3            | None                                          | Pass: `Uuid::from_bytes(Md5::digest(..).into())` gives `zirbana.key`'s uuid                                   |
|  [07]   | [19]  | `sqlx` at `c7f014b897` | Patched 0.9.1             | `tls-rustls-aws-lc-rs`                        | Not run with the feature; aws-lc-rs is the repository's one provider                                          |

- Row [01]'s skip: `{ crate = "convert_case@0.11", reason = "nutype's kinded macros pin it, beside the 0.12 napi-derive's macros read" }`, the 0.10 row's reason naming 0.12 in place of 0.11
- No binding macro tripped `unsafe_code`: `#[napi]` and `#[pymodule]` expansions built under the workspace's lints, and the C crate alone needed its `expect`
- `pyo3-async-runtimes` 0.30.0 does not enter: it builds a runtime of its own, and `experimental-async` awaited the core's channel with none

### [02.2]-[PROGRAMS]

| [INDEX] | [PROGRAM]      | [NEWEST]                 | [USE]                                                                                           |
| :-----: | :------------- | :----------------------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | `@napi-rs/cli` | 3.11.1, 2026-11-24       | `napi build` and the `.d.ts` of the native class, a development dependency of `@zirbana/worker` |
|  [02]   | maturin        | 1.16.0, 2026-10-29       | The worker wheel, `--zig` linking each Linux wheel and turning off musl's `crt-static` itself   |
|  [03]   | zig            | 0.17.1, in `mise.toml`   | The linker of each Linux module from this Mac, `zig cc -target aarch64-linux-<libc>`            |
|  [04]   | .NET SDK       | 11.0.100, in `mise.toml` | `Zirbana.Worker` and its tests                                                                  |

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

| [INDEX] | [SLICE]                    | [GIVES]                                                                                                                                                                                             | [OWNER]                                                      | [DECISIONS]                        |
| :-----: | :------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------- | :--------------------------------- |
|  [01]   | R1 Driver                  | One task per opened worker on the runtime current at its open, else the core's own: renewals on decision [97]'s schedule, timeout cancels, and shutdown into a poll that leases only where asked to | `crates/worker/src/driver.rs` (new); `tokio`, a pool per URL | [97], [305], [306], [321], [new-1] |
|  [02]   | R2 Calls and memory parity | Step, sleep, wait, emit, and key as messages; `Memory` holding operations, suspensions, waits, and events as `postgres.sql` does; `Postgres` calling them; completion by delivery in both stores    | `decisions.rs`, `memory.rs`, `postgres.rs`                   | [563], [565], [new-2], [new-3]     |
|  [03]   | R3 Rust API                | `queue`, `memory`, `stream`, `schedule`, `worker`, `run` with `TERM` and `INT`, `send`, `emit`, `install`, and a context with `step`, `sleep`, `wait`, and `key`, typed by `serde`                  | `crates/worker/src/run.rs` (new)                             | [565], SHAPE 05.2, 07.2            |
|  [04]   | R4 C interface             | Functions over JSON by pointer and length, each answer through a callback and its user pointer, an opaque handle, no `bool`, and the C# `csbindgen` writes                                          | `crates/worker-c` (new); `xtask` writing `Native.g.cs`       | [new-4]                            |
|  [05]   | R5 Node binding            | `#[napi]` class over R1's messages, `src-js` holding `queue`, `worker`, `run`, `send`, `emit`, and `ctx`, the `.d.ts` from `napi build`                                                             | `packages/javascript/worker` (new)                           | [new-4], [new-5]                   |
|  [06]   | R6 Python binding          | `#[pyclass(frozen)]` with `async` methods under `experimental-async`, `python/zirbana_worker` holding the idiomatic layer, one `abi3t` wheel                                                        | `packages/python/worker` (new)                               | [new-4], [new-5]                   |
|  [07]   | R7 .NET binding            | `Zirbana.Worker` over `Native.g.cs`: `TaskCompletionSource` per answer through `GCHandle`, `CancellationToken`, `runtimes/{rid}/native`, and `Directory.Build.props` from `VERSION`                 | `packages/dotnet/Zirbana.Worker` (new), `xtask`              | Open row [38]                      |
|  [08]   | R8 Bases and platforms     | Trials [08] and [09] as cases of `live-tests`, five native packages per language, the two gnu targets                                                                                               | `live-tests/tests/worker_binds_every_language.rs` (new)      | ARCH 04.3                          |

| [INDEX] | [SLICE] | [READS]                                      | [TESTS]                                                                                                                                                                                                              | [WAITS_ON]                 |
| :-----: | :------ | :------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------- |
|  [01]   | R1      | `Memory`, `Postgres`, `renewals`, `shutdown` | Rows of `crates/worker/tests` on a paused current-thread runtime: a handler past 30 s keeps its lease under a full `concurrency`, a cancel reaches a poll that leases nothing, two workers on one URL share one pool | Decision [new-1]           |
|  [02]   | R1      | `postgres.sql:271-366`, decision [565]       | Golden messages of each call; `crates/worker/tests/memory.rs` rows of W7 and W8's promises on the memory store; `live-tests` running the same rows on both stores                                                    | Decisions [new-2], [new-3] |
|  [03]   | R1, R2  | SHAPE 05.2, 07.2                             | The sketch of SHAPE:491-507 as a test over `memory()`: four workers, a schedule into a memory queue, a step replayed after a sleep                                                                                   | R2                         |
|  [04]   | R1      | R1's messages                                | `cargo xtask check` comparing `Native.g.cs`; the C# tests of R7                                                                                                                                                      | Decision [new-4]           |
|  [05]   | R1, R2  | ARCH 04.3, 05                                | `node:test` over the built module: one handler, a cancel by timeout, shutdown under grace, `ctx.step` returned on replay                                                                                             | Gate row of gap 04.4 [01]  |
|  [06]   | R1, R2  | Same                                         | `pytest` over `maturin develop`: the same rows, and one run on the free-threaded build                                                                                                                               | Same                       |
|  [07]   | R4      | Same, open row [38]                          | `dotnet test`: the same rows                                                                                                                                                                                         | Same                       |
|  [08]   | R5-R7   | `crates/catalog/src/bases/*.pin`             | One handler per language in each base's run image and in its Alpine image, on arm64 and amd64                                                                                                                        | R5 to R7                   |

Slices that run beside each other with no shared file:
- R1 lands first, since every other slice reads its messages
- R2 and R4 then run beside each other, R2 in `crates/worker` and R4 in `crates/worker-c` and `xtask`
- R5, R6, and R7 run beside each other once R2's messages are golden, and R3 beside them in `crates/worker/src/run.rs`
- R8 follows the three bindings

Memory store against PostgreSQL store, the question of the dispatch:
- Over `memory()` alone: R1's renewals, cancels, and shutdown, R2's memory half, R3 but `install` and `stream`, R4 to R7 whole, and R8, as trials [08] and [09] ran them
- Over the `postgres` store: R2's Rust calls of `zirbana.step` to `zirbana.emit`, R3's `install`, `send` through `zirbana.send`, pools and TLS, each a case of `live-tests` on the member image
- Waiting on owed work of [W2]: the `stream` source, whose group read `postgres.sql` holds and no Rust calls, and the mover's program, which W3 does not need

## [04]-[GAPS]

Marks: `fact` (a named source or a run settles it), `default` (this product chooses), `owner` (only the owner holds it).

### [04.1]-[R1_DRIVER]

| [INDEX] | [QUESTION]                                         | [PICK]                                                                                                                                                                            | [MARK]                                 |
| :-----: | :------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------- |
|  [01]   | Which runtime the core spawns on                   | `Handle::try_current()` at open, else one multi-thread runtime of the process in a `OnceLock`; the Node binding opens inside napi's runtime through `within_runtime_if_available` | `fact`: run 05.2 [01], [03]            |
|  [02]   | How a binding learns of a cancel with no free slot | A poll states `{ "lease": <bool> }`, a binding keeps one poll open always, and the core answers cancels and shutdown to it and work only where `lease` holds                      | `default`                              |
|  [03]   | Who renews                                         | R1's task per worker, on `renewals`, whether or not a binding polls                                                                                                               | `fact`: section 01.1 second table [02] |
|  [04]   | How an idle memory worker wakes                    | A `tokio::sync::Notify` its `send` signals, where a PostgreSQL worker waits decision [305]'s second                                                                               | `default`                              |
|  [05]   | TLS of a worker's PostgreSQL connection            | `sqlx` at `tls-rustls-aws-lc-rs`, the URL's `sslmode` deciding; a Rust app then builds aws-lc-sys's C, which a consumer's toolchain needs                                         | `default`, caveat stated               |

### [04.2]-[R2_CALLS]

| [INDEX] | [QUESTION]                                   | [PICK]                                                                                                                                                                                                                            | [MARK]                     |
| :-----: | :------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------- |
|  [01]   | How `ctx.step(name, fn)` crosses the binding | A `step` without `result` answers the recorded result or none, the binding runs `fn` where none, and a `step` with `result` records it and answers the first, as `zirbana.step` reads both forms                                  | `fact`: `postgres.sql:271` |
|  [02]   | How a suspension ends a handler              | `sleep` answering `false` and `wait` answering none mean the core released the lease; the binding's layer abandons the handler (Node and .NET leave its promise or task pending, Python cancels its task) and sends no completion | `default`                  |
|  [03]   | The name of a sleep                          | Every sleep takes the name `sleep`, so a replay matches its kind and ordinal and a changed duration keeps the first deadline                                                                                                      | `default`                  |
|  [04]   | A wait with no `timeout`                     | Refused by type in every language, since `zirbana.wait` never ends such a run (section 01.1 second table [04]); else `postgres.sql` reads a null deadline as no deadline                                                          | `owner`: required, or none |
|  [05]   | Where `ctx.key` is computed                  | In the core, `Uuid::from_bytes(Md5::digest("<job>/key:<name>"))`, equal to `zirbana.key` for both stores                                                                                                                          | `default`                  |
|  [06]   | `dead` of decision [96]                      | Only `'keep'` is drawn, a field of one value is no field, and SHAPE:544 plans redrive; either `dead` leaves the message and decision [96], or it names a queue that receives dead work                                            | `owner`                    |
|  [07]   | A schedule's and a stream's opening          | `source` keeps the link, and a schedule adds `cron` beside it, a stream `from`, both read by `Source`'s forms                                                                                                                     | `default`                  |

### [04.3]-[R4_TO_R7_BINDINGS]

| [INDEX] | [QUESTION]                          | [PICK]                                                                                                                                     | [MARK]                |
| :-----: | :---------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------- | :-------------------- |
|  [01]   | What writes the C#                  | `csbindgen::Builder` in `cargo xtask write` into `packages/dotnet/Zirbana.Worker/Native.g.cs`, compared by `check`                         | `default`             |
|  [02]   | `bool` across the C interface       | None: csbindgen marshals `bool` by `MarshalAs(U1)`, the one non-blittable form it wrote, so every answer is a status integer or a callback | `fact`: run 05.2 [03] |
|  [03]   | Python's async route                | `experimental-async`, whose coroutine awaited the core's oneshot under both builds; the guide marks it in active development               | `fact`, caveat stated |
|  [04]   | Package names of the binding crates | `zirbana-worker-napi` and `zirbana-worker-py`, `publish = false`, the module `_zirbana_worker` under `zirbana_worker`                      | `default`             |
|  [05]   | Bun                                 | Bun 1.4.5 ran the Node trial unchanged                                                                                                     | `fact`: run 05.2 [01] |

### [04.4]-[GATE]

| [INDEX] | [QUESTION]                        | [PICK]                                                                                                                                                           | [MARK]    |
| :-----: | :-------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------- |
|  [01]   | Which gate rows each binding adds | `pnpm --filter @zirbana/worker test`, `uv run --directory packages/python/worker pytest`, and `dotnet test packages/dotnet`, each building its debug module once | `default` |
|  [02]   | Linux modules in the gate         | None: R8's case in `live-tests` builds them, as `engine_binary_arrives.rs` builds the engine's                                                                   | `default` |

## [05]-[TRIALS]

### [05.1]-[OWED]

| [INDEX] | [TRIAL] | [BEFORE] | [RAN_FOR_THIS_FILE]                                                                                                                                           | [LEFT]                                                                       |
| :-----: | :-----: | :------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------ | :--------------------------------------------------------------------------- |
|  [01]   |  [08]   | R4 to R7 | One queue handler over `memory()` through Node-API, PyO3 under `abi3` and `abi3t`, and the C interface from .NET, each sent, polled, completed, and shut down | The case in `live-tests`, on the `postgres` store                            |
|  [02]   |  [09]   | R8       | The same handler on Debian trixie (glibc) and Alpine (musl) images of Node 26.13.1, Python 3.15.2, and .NET runtime 11.0, arm64                               | amd64, the case in `live-tests`, a self-contained .NET app on `runtime-deps` |

### [05.2]-[RUNS]

| [INDEX] | [RUN]                                                                                    | [RESULT]                                                                                                                                                                                            |
| :-----: | :--------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `#[napi] async fn poll` over a core that spawns on `Handle::try_current()`, Node and Bun | Poll ran on napi's runtime and the core built none; send `1`, work `n=21` doubled, completed, then `"shutdown"`                                                                                     |
|  [02]   | `#[pyclass(frozen)]` `async fn poll` awaiting a tokio oneshot, CPython 3.15.2            | The core built its own runtime, and the same sequence passed                                                                                                                                        |
|  [03]   | `csbindgen` 1.9.8 C#, `delegate* unmanaged[Cdecl]` to an `[UnmanagedCallersOnly]` method | `TaskCompletionSource` per answer through `GCHandle` passed; the .NET 11 compiler refused an `await` inside an `unsafe` block as a preview feature, so each pointer call sits in an `unsafe` member |
|  [04]   | One wheel at `abi3t-py315` installed on CPython 3.15.2 and 3.15.2 free-threaded          | Both ran it, `gil=False` on the free-threaded build; uv refused the `abi3` wheel there as needing a GIL-enabled interpreter                                                                         |
|  [05]   | `cargo build` of a `cdylib` for `aarch64-unknown-linux-musl`                             | Refused, "does not support these crate types", until `-C target-feature=-crt-static`; the musl module then loaded on Alpine and failed on Debian; maturin turned the feature off itself             |
|  [06]   | `cargo deny check -D warnings` with the three crates, five targets, and one `skip` row   | Advisories, bans, licenses, and sources pass, but for the trial's own path rows                                                                                                                     |

## [06]-[OTHER_PHASES]

### [06.1]-[WHAT_W3_NEEDS]

| [INDEX] | [FROM]         | [NEEDS]                                                                                                                | [SLICE]   |
| :-----: | :------------- | :--------------------------------------------------------------------------------------------------------------------- | :-------- |
|  [01]   | [W2], landed   | `Postgres` with leases by token and `postgres.sql`'s step functions                                                    | R1, R2    |
|  [02]   | [W2], owed     | A stream group's lease and read in Rust over `postgres.sql`'s group functions                                          | R3        |
|  [03]   | Phase [06] S10 | Each language's typed record of a queue's link `{ store, url, name }`, which `queue(r.uploads)` reads (decision [564]) | R3, R5-R7 |
|  [04]   | Open row [177] | The npm scope `@zirbana` and the names on PyPI, crates.io, and NuGet, before any package publishes                     | R8        |

### [06.2]-[WHAT_OTHER_PHASES_NEED]

- Phase [06]'s `up` and phase [07]'s S13 start a worker process as any process, and the mover of decision [562] is a program of the core, which R1's driver serves
- Phase [08] publishes the five native packages per language that R8 builds

Suites that can be written ahead now, every input settled by a decision or a run:
- R2's golden messages of `step`, `sleep`, `wait`, `emit`, and `key`, from `postgres.sql:137` to `:366` and decision [565], once drafted decisions [new-2] and [new-3] are accepted
- R2's memory rows of W7 and W8, from `work-model.md` section 05.2
- R8's case, from section 05.2 rows [01] to [05]

## [07]-[UNVERIFIED]

- Unverified: whether `napi build` turns off `crt-static` for a musl target, settled by `napi build --target aarch64-unknown-linux-musl` on the R5 crate
- Unverified: amd64 under either libc, settled by R8's case with `--platform linux/amd64`
- Unverified: a self-contained .NET app on the `runtime-deps` base of `crates/catalog/src/bases/dotnet.pin`, settled by `dotnet publish --self-contained` and a run on that image
- Unverified: aws-lc-sys built by a consumer's stable toolchain with no CMake, settled by `cargo +stable build -p zirbana-worker --features postgres` with the TLS feature in a `rust:1.100.0-slim-trixie` container
- Unverified: PyO3's `experimental-async` cancelling a pending poll when its asyncio task is cancelled, settled by a cancel test of R6
- Unverified: whether a gnu module loads on Alpine by promise, where it loaded once in `node:26.13.1-alpine`, which resolved `libc.so.6` to musl's loader; R8 publishes musl packages regardless
- Unverified: Rasm's `manual_default_field_values` gating on `cx.tcx.features()`, which open row [166] leaves to Rasm; R3's option types each take its `expect` until then

## [08]-[DRAFTED_DECISIONS]

Rows in the form of `DESIGN.md` section 16:

> | [new-1] | The core runs one task per opened worker on the tokio runtime current at its open, else on one runtime the core builds for its process, which renews each running lease on decision [97]'s schedule, cancels at its `timeout`, and orders shutdown whether or not a binding polls; a poll states `{ "lease": <bool> }`, a binding keeps one open always, and work is answered only to a poll that leases; amends decisions [97] and [305] and ARCH:344 | A renewal made only inside a poll lapses a lease under a full `concurrency` (`crates/worker/src/postgres.rs:166`), and a poll that always leases takes work no slot holds; napi's runtime served the core in Node, and the core's own served PyO3 and the C interface (`research/phase-w3-plan.md` section 05.2, 2026-11-25) |

> | [new-2] | A binding reaches decision [565]'s calls by five messages: `{ "step": { id, delivery, name, result? } }` answering the recorded or first result, `{ "sleep": { id, delivery, duration } }` answering whether it passed, under the name `sleep`, `{ "wait": { id, delivery, name, timeout } }` answering `{ event }`, `{ timeout }`, or none, `{ "emit": { queue, name, payload } }`, and `{ "key": { id, name } }`; a sleep that did not pass or a wait answering none released the lease, and the binding abandons that handler and sends no completion; amends decision [565] and ARCH section 05 | `zirbana.step`, `sleep`, and `wait` take these fields and answer these forms (`crates/worker/src/postgres.sql:271-366`), a sleep's replay matches its name, which no consumer writes, and a suspension leaves no lease to complete (`research/phase-w3-plan.md` gaps 04.2 [01] to [03], 2026-11-25) |

> | [new-3] | `complete` names its work by id and delivery in every store, and `memory()` holds operations, suspensions, waits, and events as the work schema does, with no durability; amends decisions [129] and [563] | The memory store completes by attempt and holds no step (`crates/worker/src/memory.rs:134`), where SHAPE:556 promises it every queue's promise but durability (`research/phase-w3-plan.md` section 01.2, 2026-11-25) |

> | [new-4] | The C interface passes each message as UTF-8 by pointer and length and each answer through a callback with the caller's pointer, over an opaque handle, with no `bool`; its C# is `csbindgen`'s, written by `cargo xtask write` and compared by `check`, and no C header is written until a caller reads one; the worker wheel is one per platform at `abi3t-py315`; replaces the C header of ARCH:534 and amends ARCH:288 | A .NET handler ran over that interface with one `TaskCompletionSource` per answer, csbindgen marshalled `bool` alone, one `abi3t` wheel loaded under both CPython 3.15 builds while uv refused the `abi3` wheel on the free-threaded one (`research/phase-w3-plan.md` section 05.2, 2026-11-25) |

> | [new-5] | Node's binding runs the core on napi's runtime, Python's awaits it through PyO3's `experimental-async`, and .NET's through the C interface, with no `pyo3-async-runtimes`; each Linux module is built for gnu and for musl with `crt-static` off, five native packages per language as ARCH:286 lists; `rust-toolchain.toml` and `deny.toml` name both gnu targets; amends ledger row [22] | Cargo refuses a musl `cdylib` under `crt-static`, a musl module failed under Node on Debian, and each module ran on Debian and Alpine images of its runtime (`research/phase-w3-plan.md` section 05.2 rows [01] to [05], 2026-11-25) |
