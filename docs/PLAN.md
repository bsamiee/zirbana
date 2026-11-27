# [PLAN]

Zirbana's phases, what each built, and the slices each open phase still owes. One phase is current, and work starts at its first owed slice.

## [01]-[PHASES]

Phases in build order, each Landed, Current, Open with slices owed behind the current phase, or Ahead with no slice cut:

| [INDEX] | [PHASE]                   | [BUILDS]                                                                                   | [STANDING] |
| :-----: | :------------------------ | :----------------------------------------------------------------------------------------- | :--------: |
|  [01]   | [00] Tooling              | Toolchain, lints, bans, gate, metrics test                                                 |   Landed   |
|  [02]   | [01] Envelope             | Document envelope, names, refusal, decode refusing each field at its path                  |   Landed   |
|  [03]   | [02] Description          | Entry point, `emit`, `zirbana.schema.json`, TypeScript and Python builders                 |   Landed   |
|  [04]   | [03] Shapes               | Container, daemon, app, environment, and vendor shapes with ids and references             |   Landed   |
|  [05]   | [04] Catalog and resolver | Member interface, four members as data, form choice, placement, refusals                   |   Landed   |
|  [06]   | [05] This computer        | Docker driver, Lima guest, labels and hash, lifetimes, supervisor, session process, `tend` |   Landed   |
|  [07]   | [Q] Rebuild               | Every built file rebuilt once with the tests of its subject, each known fault closed       |  Current   |
|  [08]   | [06] Parts                | PostgreSQL, Valkey, SeaweedFS, shares, `up`, `exec`, fixtures, each language's app file    |    Open    |
|  [09]   | [R] Reshape               | Backend `network` and `forms`, `place`, `label`, process fields, new requests, placement   |    Open    |
|  [10]   | [07] One machine          | Store bucket, SSH, baseline, images, registry, vendors, parts, proxy, releases, backups    |    Open    |
|  [11]   | [O] Observation           | Act records, Collector, telemetry stores, rules, dashboards, alerts, probes, reading       |    Open    |
|  [12]   | [08] Delivery             | Workflow file, releases, rollback, restore, previews, drift, cost, runner, own publish     |    Open    |
|  [13]   | [I] Integrations          | Relay, identity, mail, vendor events, outbound webhooks, push                              |    Open    |
|  [14]   | [09] Acts and MCP         | Sandbox, remaining acts, MCP tools                                                         |   Ahead    |
|  [15]   | [10] Breadth              | C# and Rust declaring, second members, hosted forms, major upgrades                        |   Ahead    |
|  [16]   | [11] Cluster              | K3s baseline, cluster driver, cluster form of each member                                  |   Ahead    |
|  [17]   | [12] Regions and cells    | One environment over locations, a cell per jurisdiction, sends between environments        |   Ahead    |
|  [18]   | [13] GPUs and models      | GPU machines, `gpus` placement, model serving, inference gateway                           |   Ahead    |
|  [19]   | [W1] Worker decisions     | Retry, lease schedule, dead-lettering, cron, shutdown order, message format                |   Landed   |
|  [20]   | [W2] Worker core          | Memory and PostgreSQL stores: work schema, leases, fences, steps, stream log, retention    |    Open    |
|  [21]   | [W3] Worker surfaces      | Rust API, C interface, Node, Python, and .NET bindings                                     |    Open    |

## [02]-[OWED]

Each open phase's owed slices in build order. A `[READS]` cell names a file of `docs/research` and its section. Research files and the lists below name decisions, drafted rows, and trials by the numbers of `docs/DESIGN.md` section 16 and `docs/ARCHITECTURE.md` section 09 as Git tag `design-log` holds them, and section [02.11] states each trial still owed.

### [02.1]-[REBUILD]

Phase [Q], whose `types`, `providers`, `catalog`, `document`, `resolver`, `store`, and `planner` are rebuilt. Each slice rebuilds every file it names once, with the tests of that file's subject, and closes each fault listed for it:

| [INDEX] | [SLICE]               | [REBUILDS]                                                                            | [READS]       |
| :-----: | :-------------------- | :------------------------------------------------------------------------------------ | :------------ |
|  [01]   | `drivers`, `executor` | Each driver file, supervisors and share procedures split by subject, one error type   | None          |
|  [02]   | `worker`              | Core task, both stores, work schema, decisions, messages                              | `audit.md` 01 |
|  [03]   | `codegen`, `xtask`    | Description reader, each language's builders and app file writer, `write` and `check` | `audit.md` 02 |
|  [04]   | Declaring packages    | Hand-written kernel, runner, engine start, and fixture client of each language        | `audit.md` 03 |
|  [05]   | `cli`                 | Each command, the error type and host access apart from `main`                        | None          |
|  [06]   | Tests                 | Test files outside `tests/src`, fixture folders by kind, behavior no case holds       | None          |
|  [07]   | Live cases            | One binary of case modules, one fixtures folder, every case run against real systems  | None          |
|  [08]   | Gate                  | The stable check of the worker, a JavaScript lint, pin bumps, update automation       | None          |
|  [09]   | Second pass           | Each rebuilt crate read again whole, each fault found fixed by one writer per file    | None          |

Before each slice:
- [01], [05], [09] -> A reading of its files by two outside readers with each claim checked against the code, as `audit.md` holds for [02] to [04]
- [05] -> [01], whose contracts each command calls
- [06] -> [03] and [05], whose test files it moves
- [07] -> [01] and [05], whose behavior each case runs

Faults [01] closes in `crates/drivers` and `crates/executor`:
- `drivers` holds ten error types: `DriverError`, `Unread`, `MachineError`, `ShareError`, `Unbuilt`, `Unsnapped`, `Unmet`, `JobError`, `Unfetched`, `Unready`
  - Fix: one enum in `error.rs`, forwarding variants gone, the exit map of `crates/cli/src/main.rs` shrunk with it
- `supervisor.rs` holds both supervisors in 605 lines; fix: `supervisor/{launchd,systemd}.rs`, as `planner/src/supervisor/` holds
- `{procedure,postgres,valkey,seaweedfs}.rs` hold one share procedure under three names for one role
  - Fix: `share.rs` with `share/{postgres,valkey,seaweedfs}.rs`, each with `Observed`, `planned`, and `carried`
- `tend.rs`, named after a command, holds the Docker sweep and the log trim
- `fetch` and `probe` are public in `lib.rs` and `docker.rs`, with no reader outside the crate
- `docker/deadline.rs` and `docker/removal.rs` each hold code one reader calls
- `written` of `crates/store/src/file.rs` is the one atomic write, and three files still stage their own
  - `fetch.rs` renames a program and its receipt with no sync, so a crash can leave a receipt matching the pin beside unwritten bytes
  - `supervisor.rs` and `docker/deadline.rs` write with no sync of the file or its folder
- `tend` fails every sweep once a crash leaves a staging file in `deadlines/`, which `held` refuses as `InvalidData`
  - `held` of `docker/deadline.rs` also wraps a decode error as an `io::Error`, so one unreadable deadline file ends the sweep
- `fetched` in `fetch.rs` sets no bound, so a stalled TCP or TLS exchange hangs the fetch
  - Fix: `tokio::time::timeout` around the request and each `body.frame()`
  - `Uri::try_from(location)` refuses a relative `Location`; fix: join it onto the current URL with `url`
  - `fetched` builds a new HTTPS client on each call, two per `prepared` of the guest; fix: build one and hand it to each fetch
- `supervisor.rs` and `docker/access.rs` prepend `sudo` for a root process, so a root machine with no `sudo` fails
- `ssh.rs` stages a machine's file at the fixed `{path}.tmp`, so a crashed write leaves it and two writers race
- `carried` in `docker/guest.rs` writes the guest's file to stdin with `?` before `child.wait()`, losing Lima's exit status on a broken pipe
- `downloaded` in `secrets.rs` maps a `DOPPLER_TOKEN` no header holds through `hyper::http::Error`, exiting 70
  - Fix: a variant naming the variable with `project` and `config`, mapped to exit `Config`, and every other variant holding both
  - `Query` goes once the query is built by `form_urlencoded`'s infallible `Serializer::finish`
- `observed` in `docker.rs` inspects each labelled container in sequence; fix: `buffer_unordered` under a bound its caller hands in
- `supervisor.rs` spawns `plutil -extract ExitTimeOut` at each macOS reload or removal, where the planner's reader gives the key
- `spoken` in `supervisor.rs` joins unquoted `display()` text; `shlex::bytes::try_join` writes it
- `supervisor.rs` reads loaded units from `list-units --plain` split on whitespace; fix: `--output=json` decoded by field
- No driver reads the hard open-files limit of a user's systemd manager, so `supervisor::planned` takes `None` and refuses no `limits.files`
- No driver keeps a closure's reading at `<engine folder>/readings/<key>`, so `closure` reads a base's closure on every build
- `PgConnectOptions` in `postgres.rs` sets no `application_name`
- `us-east-1` is stated in `seaweedfs.rs` and in `outputs` of `crates/planner/src/variables.rs`, a fact of the member
- `docker/solve.rs` and `docker/registry.rs` spell three `zirbana.` label names by hand, beside `Label` of `crates/planner/src/docker.rs`
- `snapshot` in `git.rs` serves no Jujutsu workspace and no folder outside a Git repository, which the documents promise
  - It checks no nested submodule for a remote the builder reaches
- No code handles the guest's answer `port is already allocated`: remove the container left created, draw a new port, name the replaced one
- `tend.rs` lacks: a run that finds its folder gone boots out its job, and every command sweeps where no supervisor runs
- `accessed` in `docker/access.rs` reruns Docker's install script when the socket is absent though the `docker.socket` unit is installed
- `ready` in `docker/probe.rs`: a probed container that restarts during its gate reads as exited, where the design probes again
- `crates/drivers/Cargo.toml` describes a driver as one that compares, where comparing is `planner`'s
- Daemons: `apply` waits on a daemon it loads, and nothing promises readiness after launchd or systemd restarts it
  - Fix: a systemd `ExecStartPost=` that runs a hidden `probe` command of the engine's own copy
- Daemons: the engine's `daemons` folder keeps an uploaded copy after its daemon moves from `file(...)` to a present binary
- Daemons: a launchd system job whose file a person deleted after its row moved to user scope shows in no listing
- Daemons: `tend` never rotates a system-scope daemon's log on this computer, since it runs as the user; fix: the system timer rotates it

Faults [02] closes in `crates/worker`, beside those `audit.md` section 01 holds:
- `Outcome::Retry` takes a zero delay from a Rust caller and refuses a binding's `"0s"`; fix: a nonzero delay type, refusing zero everywhere
- `pool` in `postgres.rs` keeps in `POOLS` a pool made on the runtime current at its first open, which a later runtime then holds
- `task.rs` answers a store failure it holds even after the store recovers
- `task.rs` loses work a reply dropped mid-send hands back, and no test interleaves that race
- `Open`, `Source`, `Message`, `Envelope`, `Poll`, and `Reason` sit in `decisions.rs`; fix: `messages.rs`
- `postgres.sql`, `zirbana.send` and `zirbana.emit`: the outbox digest covers message, key, and headers; the design digests the message alone
- `memory.rs` keeps dead work in a list with no retention, and `enqueued` in nanoseconds where every store keeps microseconds
- `Cron::from_str` in `decisions.rs` reads `0,,5` as `0,5` where the design refuses it
- Two `expect` attributes in `decisions.rs` answer lints of the shared library that prescribe nightly features on a stable crate

Faults [03] closes in `crates/codegen` and `xtask`, beside those `audit.md` section 02 holds:
- `Object<T>` and `Word<T>` of `crates/types/src/tagged.rs` stand at two sites of `typescript/resources.rs`, which decodes a tsconfig outside `read`
  - Fix: `Option::<Config>::deserialize(Strict(value))`, then both types leave `types`
- Four maps keyed by `Key` or `Name` keep `#[schemars(with = ...)]` until `schema.rs` reads `patternProperties`
- `cloudflare.zone`'s generated builder names its parameter `name` where the field is `id`; fix: `domain`
- `Fixtures.<Key>` of the generated C# file holds the request alone, so a C# fixture cannot build the `ZIRBANA_<KEY>_` names it returns
- `CodegenError` in `refusal.rs` mixes the config reader's variants with the generators'
  - Fix: an error type of the config reader alone, and the file renamed `error.rs`
- `path` in `typescript/resources.rs` reads every `tsconfig*.json` of the app folder and refuses any root outside it
  - An app project beside a tooling project then fails with `CodegenError::Roots`
  - Fix: count only projects whose `include` or `files` hold the app's sources, with a fixture of both checked by `tsc -p`
- `docs` in `python/builders.rs` opens a docstring with a blank line for a builder with arguments and no doc
- Generated TypeScript vendor modules fail `isolatedDeclarations` with TS9016 seven times, and `kernel.ts` with TS9010
- `ruff` skips the generated Python module, whose `import a.b as b` form draws I001, PLR0402, and PYI030
- `Role` in `schema.rs` checks none of the untyped `extend("x-zirbana" = ...)` literals in four crates
  - Fix: `Role` in `types` implementing `schemars::transform::Transform`, the schema unchanged
- `read` in `description/read.rs` matches maps by address (`ptr::eq`), and each generator parses the description again
  - Fix: `xtask` parses `Description` once and hands it to every generator, keyed by `(shape, field)`
- The generated `cache` doc says nothing of pub/sub, which the share's ACL grants under `PREFIX`
- `main` of `crates/cli/src/main.rs` and `execute` of `xtask/src/main.rs` restate one exit form
- `xtask` run with no subcommand, which exits `ExitCode::Usage`, has no case
- One `#[error]` string of `xtask/src/lib.rs` calls a `fmt::from_fn` closure, where `#[error(fmt = <path>)]` calls a function

Faults [04] closes in `packages`, beside those `audit.md` section 03 holds:
- `app` in the generated TypeScript builders attaches process references once the app is built
  - Two modules importing each other's app fail with `ReferenceError`
- `Row` in `_kernel.py`, a plain `dict`, drops a process row's call site, so a refusal names no line of a process row in Python
- `definition.py` reads `sys.argv[1]` unguarded, so no file named raises `IndexError`
- `placed` in `definition.ts` takes a frame at line `0`, and `emit` then drops the whole map
- `pytest` builds the maturin binary only to read `metadata.version` in `_kernel.py`
  - Fix: `xtask` writes `_generated/_version.py`, and `cache-keys` on `../../../Cargo.toml` in `pyproject.toml` goes
- `fixture` in `test.ts` returns `AsyncDisposable` alone, and nothing decides a helper for Vitest's `test.extend` with a scope
- `pnpm-workspace.yaml` holds `minimumReleaseAgeExclude` `@types/node@26.6.7`, which goes once `pnpm install` stops adding it back

Faults [05] closes in `crates/cli`:
- `main.rs` holds the error type and host access; fix: `error.rs` and `host.rs`, so `session` and `tend` read neither `plan` nor `main`
- `commands/plan.rs` holds helpers other commands read, where `commands.rs` holds 7 lines
- No command reads `unlocked` of `crates/store/src/bucket.rs`; fix: `zirbana unlock <unit>`
- `docker` in `commands/plan.rs` appends `--home` and `--path` after the given arguments in its `sg` rerun
  - `exec` takes its command as `last = true`, so on Linux the rerun hands both flags to the user's command
- `emit` runs `await import("zirbana/definition")`, resolved upward from the working folder
  - Under `npx`, `pnpm dlx`, or a folder with no ancestor `node_modules` it fails with `ERR_MODULE_NOT_FOUND`
  - Fix: `process.env.ZIRBANA_RUNNER ?? "zirbana/definition"`, which the npm `bin` launcher sets to its own `dist/definition.js`
- `emit` cuts off with no document a definition that throws from a timer after its module evaluated
- `emit` cuts off a definition that writes megabytes through a handle of its own on descriptor 2, then throws
  - Fix: write the report past libuv, with a drain that sees pending writes on every handle
- `emit` leaves its `zirbana-` folder in the temporary folder when an interrupt ends it, since it holds no signal handler
- `tend` takes no lock, so two sweeps rotate one log at once; fix: `File::try_lock` on `<folder>/tend.lock`
- `commands/tend.rs` returns on any failed renewal before it sweeps, so one bad label stops every removal
- `doppler_token` in `main.rs` is `Option<String>`; fix: `Option<SecretString>`
- `commands/plan.rs` reads the Cloudflare token of the state bucket from the held secrets, where the design keeps it outside the secret store
- `commands/session/fixture.rs` labels a planned network by hand, since `Project.session` never reaches `network`
- `commands/up.rs` installs neither the engine's own copy nor the `tend` timer, and repeats the implied `web` process
- `Verbosity<WarnLevel>` in `main.rs` still logs errors under `-q`; the design has `-q` print nothing
- Two `#[error]` strings of `main.rs` call `fmt::from_fn` closures, where `#[error(fmt = <path>)]` calls a function with the fields
- `located` of `crates/planner/src/supervisor.rs` names `local` as the host that lacks a program whatever host was searched
- The session's two waits are constants, so `crates/cli/tests/session.rs` waits on real time

Faults [06] closes in the tests:
- `crates/codegen/tests/builders.rs`, `xtask/tests/check.rs`, and `mod tests` of `xtask/src/main.rs` sit outside `tests/src`
  - `crates/cli/tests` builds five test binaries: `emit`, `exec`, `plan`, `session`, and `tend`
- `tests/fixtures/{app,portfolio}` name app files two ways: `resources.ts` and `resources.py` beside `Zirbana.g.cs` and `backend/mod.rs`
- `tests/fixtures` mixes case folders with flat `bases-*`, `store-*.json`, and `resources-secret.*` files
  - Fix: `definitions/<case>/`, `bases/`, `resources/<case>/`, and `store/`, with discovery in `crates/cli/tests/emit.rs` and `test_fixtures.py`
- `test_fixtures.py` runs `ty` inside pytest, where TypeScript's check is a gate line; fix: `ty` as a gate line
- `crates/cli/tests/emit.rs` holds about 50 cases of five behaviors in one test, and checks every fixture's document in one test
  - It sets `ZIRBANA_JOBS_URL` to database `/queue`, where a queue's home is its receiving app's database
  - `printed` reads undecodable stdout as `None` by `.ok()`
- `ran` in `tests/src/resources.rs` ignores Node's exit status and prints a throw as output
- `portfolio` in `tests/src/resources.rs` takes each need's properties from `interface(category)`, the code under test
  - `cargo xtask write` leaves the `portfolio` fixture's app files as they were, so a changed writer is copied into them by hand
- `xtask/tests/check.rs` compares the schema file to `schema_for!` of the code under test, and checks builders by `.contains`
- `tests/src/metrics.rs` tests its own helpers, runs its direction rule on the live graph alone, and leaves `flate2`, `rusty-s3`, and `tracing` off its I/O list
  - `MetricsError::Parse` has no case, and `counted` none for a last line with no newline
- `proptest!` blocks hold functions the census counts nowhere; fix: `"attr-macro"` in `proptest`'s features and `#[proptest]` functions
- `tests/src` and `crates/*/tests` hold cases of a dependency's behavior: JCS UTF-16 rows, croner's cron property, `quick-xml` escapes, clap's `mistyped_command`
- `tests/src` and `live-tests/tests` repeat helpers: `holding`, `PASSWORD`, and the busybox pin 14 files spell
- `tests/src/lib.rs` enables no `adt_const_params`, so the `id` helper of `tests/src/environments.rs` parses identity text
- `seaweedfs_reaches_docker` of `tests/src/parts.rs` holds a config hash copied from the code's output
- No test holds that each schema `pattern` of `Name`, `Domain`, `Id`, and `ZoneId` accepts exactly what its validator accepts
- No test holds `zirbana_types::Folder`'s own rule, which relative paths it keeps and refuses
- `tests/fixtures` holds no tagged kind inside a union, which once failed `tsc` with TS2571 and printed a whole record in Python
- `request_is_identified_by_its_owner` in `tests/src/catalog.rs` calls no catalog or resolver code, and the file filters inputs by `.prop_filter`
- `docker` in `tests/src/guest.rs` maps `Some(0)` to `None` by `NonZero::new`, where the helper takes `Option<NonZero<_>>`
- Behavior with no case: a deadline label past by 1 ns, a listing with no `created`, `RENEW="none"`, repeated `[X-Zirbana]` sections
  - A quiet instant passed by 1 ns in `tests/src/session.rs`, an unloaded unit inside the loaded map, an upload whose uid and gid differ
  - Drift compared by length, only the first stray file removed, a held file dropped when also loaded, a signalled job reloaded
  - Reordered unit lines, a missing final newline, a null at `command[2]`, coerced `env` numbers, `limits.cpus` of 0 or a fraction
  - A structure hash whose bytes move across the boundary between two files' contents

Faults [07] closes in `live-tests`:
- `Cargo.toml` holds `autotests = false` and nine `[[test]]` targets beside `live`, each restating helpers
  - Fix: one `tests/live/main.rs` with each case a module, helpers from `support.rs`
- `bases_build_an_app/`, `engine_binary_arrives/`, and `systemd_keeps_a_unit/` fixture trees sit in `live-tests/tests/`
  - Fix: `live-tests/fixtures/<case>/`, with the `CARGO_MANIFEST_DIR` joins, `.gitignore`, and the tombi exclusion changed
- `support.rs` builds the engine with `cargo build` and parses `cargo_metadata::Message` for three cases
  - Cargo's nightly `bindeps` gives `CARGO_BIN_FILE_ZIRBANA_CLI_zirbana`; `cargo shear` and `cargo dylint` have not run under it
- `apply_brings_docker_to_local.rs`, `plan_sees_a_hand_change.rs`, and `traffic_renews_a_deadline.rs` compose the CLI's plan by hand
- About twenty cases changed with the rebuilt contracts of `document` and `planner` and have not run since
- `plan_reads_the_secret_store.rs` fails: it stores a made-up Cloudflare token, and `plan` checks the store with any held token
  - Fix: a real token and a reachable `<backend>-state` bucket, and one run of `plan production --json` with every secret held
- `local_runs_unchanged.rs` is ignored: its `apply` loads a job in the user's own launchd domain, and its plans predate the daemons rows
- `lima_alone_runs_docker.rs`: `two_starts_at_once_…` and `an_agent_of_plain_starts_…` fail now and then, cause unknown
- `engine_binary_arrives.rs`: a break renaming `os` and `cpu` in the per-platform manifests leaves the pnpm half green
- `systemd_keeps_a_unit.rs` builds for this Mac's architecture alone, and its trial user holds `NOPASSWD: ALL`
- No case runs the daemons side on a Linux host without systemd
- SeaweedFS's listing has not been read through `rusty-s3`'s parser against a real server; R2's has
- `store` tests never ran on a Linux host with IPv6 off, and no case holds that `updated` syncs its file, folder, and new parents

Faults [08] closes in the gate:
- `zirbana-worker` states no `rust-version`, and the gate runs `cargo +stable check` of it in place of `nextest run`
  - `cargo +stable clippy` stays blocked while the workspace lints name `deprecated_attributes_without_note`
  - `std::fs::rename_noreplace` in the clippy bans lacks `allow-invalid`, so stable warns on it
- `noUncheckedIndexedAccess` is set in `tests/fixtures/tsconfig.json` alone, and no JavaScript linter runs
- Clippy's `filetype_is_file` and `rest_pattern_accessible_field` are off in `Cargo.toml`
- The gate is one serial `run` array, where a `depends` graph runs its steps at once, its speedup unmeasured
- The gate hands no `--locked` to `cargo` or `uv run`
- `.github` and the repository configure no dependency update bot and no Git hook manager
- `xtask` holds no command that bumps a catalog pin from both platforms' digests at each registry the pin names

Faults [09] closes in the rebuilt crates:
- `Id.name` of `crates/types/src/identity.rs` is public, so code can build `environment:local`, which decode refuses
- `Generated` sits in `crates/types/src/identity.rs` and is no identity
- `HttpPath` has no constructor a constant can use, so `seaweedfs.rs` and `environment.rs` each build one under an `expect`
- `Attempts` in `crates/types/src/keep.rs` states the word `unlimited` in its schema attribute and again in its decoder
- `#[error]` strings of `types/src/refusal.rs` and `planner/src/docker.rs` call `fmt::from_fn` closures, where `#[error(fmt = <path>)]` calls a function
- `crates/catalog/src/bases/python.rs` refuses a virtual uv project, one with no `[build-system]`, which `uv init --app` writes
  - Building it takes its folder in the closure's sources, a run-stage copy of that folder, `WORKDIR` there, and a stated process command
- `pinned` in `crates/document/src/app.rs` checks an image reference by hand, where no crate of the ledger parses one
- `resolved` reads no `forms`, so a document with no environment and two forms of one category in the backend's `forms` is refused nowhere
- `shares.rs` writes the literal `"postgres"` in `By::Member`, since `types` cannot name the catalog's `Member`
- The vendor-to-credential map of `crates/resolver/src/secrets.rs` is vendor data, which `providers` could state beside `category`
- `Wanted` of `crates/planner/src/share.rs` admits senders with no work, a state no caller builds
- `Duration` prints a stream's unstated `RETENTION` as `168h` where the design gives `7d`
- Three saturating conversions hold an `expect`, in `planner/src/docker.rs`, `docker/probe.rs`, and `tend.rs`, for a lint that refuses `unwrap_or`

### [02.2]-[PARTS]

Phase [06], whose PostgreSQL fixture and TypeScript fixture client landed:

| [INDEX] | [SLICE]            | [BUILDS]                                                                           | [READS]                  |
| :-----: | :----------------- | :--------------------------------------------------------------------------------- | :----------------------- |
|  [01]   | S8 bucket options  | Named bucket, `public`, `expire`, `lock`, one CORS rule, abort and lifecycle rules | `bucket-options.md` 08   |
|  [02]   | S10 public address | `PUBLIC_URL` in each language's record of a public bucket                          | `bucket-options.md` 08   |
|  [03]   | `kv()` server      | Valkey server per `kv()` request, `maxmemory` drawn from its machine's memory      | `work-model.md` 09       |
|  [04]   | Queue records      | `STORE`, `URL`, `NAME`, `RETENTION` of each queue and stream under `up` and `exec` | `work-model.md` 09       |
|  [05]   | Mover under `up`   | Mover as a derived process of `up`                                                 | `work-model.md` 09       |
|  [06]   | S12 other fixtures | Fixtures of every other category, a queue's naming its scope's database copy       | `phase-06-plan.md` 04.12 |
|  [07]   | S12 Python client  | Python client of the session process's fixtures                                    | `accessors-python.md` 08 |
|  [08]   | S12 C# client      | C# client of the session process's fixtures                                        | `accessors-csharp.md` 06 |
|  [09]   | S12 Rust client    | Rust client of the session process's fixtures                                      | `accessors-rust.md` 08   |

Before each slice:
- [01] -> The bucket's options decided: the owner prefers `bucket(name, { public, expire, lock })`, checked by vendor documents and a trial of `lock` on each form, torn down after
- [02] -> [01], whose bucket form its record reads
- [03] -> Phase [R] slice [02], whose recorded placement holds the machine's memory
- [04] -> A decision of how a sender holding several PostgreSQL requests names the one its sends commit in, since a database the engine picks loses the sender's transaction
- [05] -> Phase [W2] slice [01], the mover's program it starts
- [06] -> [04], whose record values its queue and stream fixtures answer
- [08] -> A decision of how a fixture finds its structure folder under `dotnet test`, which runs in its build output
  - The working directory holds for Node and pytest alone, a folder the client sends makes each client know its app's root, and a path in the app's file is copied by every build

### [02.3]-[RESHAPE]

Phase [R]:

| [INDEX] | [SLICE]             | [BUILDS]                                                                                                        | [READS]               |
| :-----: | :------------------ | :-------------------------------------------------------------------------------------------------------------- | :-------------------- |
|  [01]   | Resolver slots      | Slots, placement from recorded values, `main` as a derived instance's name, derived moves                       | `shape-whole.md` 08   |
|  [02]   | Derived placement   | Placement by each process's `memory` and `cpus` and recorded state, replacing `Several`, `Copies`, and `Choice` | `growth.md` 03.1      |
|  [03]   | Read-only role      | Role of its own behind `READ_URL`, every transaction read-only                                                  | `shape-whole.md` 02.7 |
|  [04]   | Self-hosted secrets | Records in the state bucket sealed by age to each operator's key and CI's key                                   | `shape-whole.md` 03.1 |
|  [05]   | Process reference   | `needs` key naming another app's process, giving `HOST` and `PORT` of `<process>.<app>.internal`                | `growth.md` 03.3      |

Before each slice:
- [02] -> A decision of whether placement counts disk and volume capacity, which puts a storage field on every stateful thing
- [02] -> `tests/fixtures/environment-production` then plans: three of its things have no `place` row over its two machines
- [04] -> Until it lands, a definition with machines and no `doppler.project()` holds an empty store and never plans

### [02.4]-[ONE_MACHINE]

Phase [07]:

| [INDEX] | [SLICE]            | [BUILDS]                                                                                                                                          | [READS]                   |
| :-----: | :----------------- | :------------------------------------------------------------------------------------------------------------------------------------------------ | :------------------------ |
|  [01]   | S4 Capacity        | Rented machine by `tofu` from Terraform JSON, owned machine by `ssh`, DNS records                                                                 | `phase-07-plan.md` 04.4   |
|  [02]   | S5 Units and plan  | Units of a named environment, one plan over `tofu`, Docker, and supervisors                                                                       | `phase-07-plan.md` 04.5   |
|  [03]   | Operational values | Each part's operating limit as a stated field or a value the engine derives                                                                       | `connection-bounds.md` 07 |
|  [04]   | S18 Tailnet join   | Machines and their container subnets on the tailnet, its grants and SSH rules                                                                     | `phase-07-plan.md` 07     |
|  [05]   | S19 Names          | CoreDNS per machine for `<instance>.part.internal` and `<process>.<app>.internal`                                                                 | `phase-07-plan.md` 07     |
|  [06]   | S11 Machine parts  | Each member's machine form, shares through a forwarded channel, memory settings                                                                   | `phase-07-plan.md` 04.11  |
|  [07]   | S12 Routes         | Traefik on every machine over every replica, DNS-01 certificates, records per machine                                                             | `phase-07-plan.md` 04.12  |
|  [08]   | S14 Structure      | `structure` diffed and applied by pgschema, a change losing data only under `allow`                                                               | `phase-07-plan.md` 04.14  |
|  [09]   | S15 Backups        | pgBackRest archive and timed base backups, Valkey and SeaweedFS copies, restore                                                                   | `phase-07-plan.md` 04.15  |
|  [10]   | S13 Release        | Each process started with its `entry`, `memory`, and `cpus`, gated, switched, drained, and stopped, `once` tasks run at a release, release record | `phase-07-plan.md` 04.13  |
|  [11]   | Image removal      | Old release images removed by `tend` from `keep.json` of the last five releases                                                                   | `phase-07-plan.md` 04.10  |
|  [12]   | S16 Acts           | `logs`, `connect`, and `exec` on a machine, a part, an app, or a daemon by name                                                                   | `phase-07-plan.md` 04.16  |
|  [13]   | S20 Moves          | Moves between machines: PostgreSQL by physical standby, Valkey by failover                                                                        | `phase-07-plan.md` 07     |
|  [14]   | Build memory       | Live case of each base's peak build memory on the smallest machine                                                                                | `phase-07-plan.md` 05.1   |

Before each slice:
- [01] -> Phase [R] slice [01], trial [05], and `phase-07-plan.md` rows [new-6] and [new-7] written
  - A DigitalOcean account and an AWS account for trials, each with a token in 1Password and Doppler: both sign-ups stopped at a check a person passes
  - `SIZES` of `crates/providers/src/digitalocean.rs` read from `GET /v2/sizes?per_page=200`, with each size's memory, CPUs, and disk and its 14 GPU sizes
- [02] -> [01] and phase [R] slice [01]
  - Its first apply makes the state bucket `<backend>-state`, which no code makes today
- [03] -> `connection-bounds.md` section 07 written, and a decision for each other limit the owner refused as an engine constant
  - It replaces the fixed `replicas * 4 + 2` connection limit of `crates/planner/src/share.rs` and the fixed `--maxmemory 1gb` of Valkey
  - It hands the PgBouncer ini of `crates/catalog/src/postgres.rs` its `[users]` rows and `max_client_conn`
- [04] -> [01]'s backend unit, trial [19] of `phase-07-plan.md` section 05.1, and that file's row [new-8] written
- [05] -> Phase [R] slices [01] and [05], whose names each answer resolves
- [06] -> [03], [05], phase [R] slices [01] and [02], phase [O] slices [02] and [03], and `phase-07-plan.md` row [new-5] written
  - A decision of whether image pulls send a registry credential: anonymous pulls of Docker Hub count 100 an hour against each machine's address
- [07] -> [01], [05], phase [R] slices [01] and [02], and trial [22]
- [08] -> A pgschema release that accepts PostgreSQL 19, and trials [10] and [11]
- [09] -> [06], trial [21] of `phase-07-plan.md` section 05.1, and `delivery.md` row [new-7] written
- [10] -> [06], [07], [08], trial [22], `phase-07-plan.md` row [new-4], and `delivery.md` rows [new-3] and [new-6] written
- [11] -> [10], whose release records it reads
- [12] -> [06] and phase [O] slice [03], whose logs store it reads
  - Each act through the engine renews an expiring container's deadline, which no command does today
- [13] -> [06], [09], trial [20] of `phase-07-plan.md` section 05.1, and `growth.md` row [new-13] written
  - A decision of whether an environment states a `window` for every step that pauses writes: a move's cutover, a `major` upgrade, a restart
  - A decision between `rclone` and one transfer loop over `rusty-s3` for a bucket move: `rclone --update` misses a same-size change and every delete
- [14] -> [01], whose smallest machine it runs on

### [02.5]-[OBSERVATION]

Phase [O], whose OpenTelemetry variables under `exec`, `json-file` logs, and `exec`'s terminals landed with phase [06]:

| [INDEX] | [SLICE]              | [BUILDS]                                                                             | [READS]               |
| :-----: | :------------------- | :----------------------------------------------------------------------------------- | :-------------------- |
|  [01]   | O1 records           | Act records and `exec` output exported as OTLP log records                           | `observation.md` 05.1 |
|  [02]   | O1 Collector         | Built Collector, its configuration per machine and for `local`, endpoints at it      | `observation.md` 05.2 |
|  [03]   | O1 instance          | VictoriaMetrics, VictoriaLogs, and VictoriaTraces as one member on a loop filesystem | `observation.md` 05.3 |
|  [04]   | O2 parts             | Each member's own telemetry                                                          | `observation.md` 04.2 |
|  [05]   | O2 rules             | `alerts` in the document and builders, rendered to PromQL, evaluated by vmalert      | `observation.md` 05.5 |
|  [06]   | O2 dashboards        | Grafana with derived dashboards                                                      | `observation.md` 05.5 |
|  [07]   | O2 zero-code         | Zero-code instrumentation layer in each base and under `exec`                        | `observation.md` 08   |
|  [08]   | O3 alerts            | Alertmanager posting to the relay's issues, silences, inhibition, and a Watchdog     | `observation.md` 05.6 |
|  [09]   | O3 probes and errors | Route probes and error tracking from records                                         | `observation.md` 08   |
|  [10]   | O3 reading           | Observation interface, `logs`, and `connect telemetry`                               | `observation.md` 05.7 |

Before each slice:
- [02] -> Trial [U17] of `observation.md` section 05.10
  - It sets `OTEL_EXPORTER_OTLP_ENDPOINT`, `service.version`, and `zirbana.process` for each process `up` and `exec` start, which hold `local` values alone today
- [04] -> Trial [U8] of `observation.md` section 05.10
- [05] -> [03], and trials [U15] and [U21] of `observation.md` section 05.10
- [06] -> [03]
- [07] -> Trials [U9] and [U19] of `observation.md` section 05.10
- [08] -> [05], phase [I] slice [02], `shape-whole.md` row [new-11] written, and trial [U20] of `observation.md` section 05.10
  - `oncall` of an environment takes its type here, which `Environment` of `crates/document/src/environment.rs` lacks
- [09] -> [08], phase [07] slice [07], and trial [U7] of `observation.md` section 05.10
- [10] -> [03] and phase [07] slice [12]

### [02.6]-[DELIVERY]

Phase [08]:

| [INDEX] | [SLICE]            | [BUILDS]                                                                                | [READS]                  |
| :-----: | :----------------- | :-------------------------------------------------------------------------------------- | :----------------------- |
|  [01]   | D1 `zirbana ci`    | Event and job from GitHub's variables, one plan comment per pull request, stale check   | `phase-08-plan.md` 04.1  |
|  [02]   | D2 Workflow        | Generated workflow file, each action pinned by commit                                   | `phase-08-plan.md` 04.2  |
|  [03]   | D3 Repository unit | Repository secrets, CI's credential per environment, settings through GitHub's provider | `phase-08-plan.md` 04.3  |
|  [04]   | D4 Artifacts       | Artifacts record per tree, each image's OCI archive in its environment's backup bucket  | `phase-08-plan.md` 04.4  |
|  [05]   | D5 Operations      | Release manifests, operation records, ancestor check, resume, lock takeover             | `phase-08-plan.md` 04.5  |
|  [06]   | D6 Tasks and watch | `once` tasks with receipts, each batch watched through vmalert's alerts                 | `phase-08-plan.md` 04.6  |
|  [07]   | D7 Rollback        | `zirbana rollback`, its pin, and its `workflow_dispatch` job                            | `delivery.md` 05.3       |
|  [08]   | D8 Tests and cache | `test` of a source in its build stage's container, build cache at the code host         | `phase-08-plan.md` 04.7  |
|  [09]   | D9 Restore         | Both restore acts, a staged restore with its cutover, recovery lines and age metrics    | `phase-08-plan.md` 04.8  |
|  [10]   | D10 Maintenance    | Drift issue, tried restores, expiry                                                     | `delivery.md` 05.7       |
|  [11]   | D11 Cost           | Committed and modeled cost from vendor sizes and dated data                             | `phase-08-plan.md` 04.9  |
|  [12]   | D12 Previews       | `each` copies with instances and buckets of their own, wildcard certificate             | `delivery.md` 05.6       |
|  [13]   | D13 Runner daemon  | `github.runner()` registered and kept as a daemon                                       | `phase-08-plan.md` 04.10 |
|  [14]   | D14 Own publish    | One version, platform builds, npm, PyPI, NuGet, and crates.io, member image signed      | `phase-08-plan.md` 04.11 |

Before each slice:
- [01] -> Phase [07] slice [02], and trial [07]
- [02] -> [01], [03], and trial [03] of `delivery.md` section 05.9
- [03] -> Phase [07] slice [01]
  - `access` of an environment takes its type here, which `Environment` of `crates/document/src/environment.rs` lacks
- [04] -> Phase [07] slice [10]
- [05] -> [04], `delivery.md` row [new-3] written, and trial [02] of `delivery.md` section 05.9
- [06] -> [05], phase [O] slice [05], and trial [22]
- [07] -> [04], [05], and `delivery.md` row [new-5] written
- [08] -> [01], and trials [25] and [30]
- [09] -> Phase [07] slice [09], phase [W2] slice [01], `delivery.md` rows [new-7] and [new-8] written, and its trial
- [10] -> [09], and `delivery.md` rows [new-10] and [new-12] and `growth.md` row [new-14] written
- [11] -> Phase [07] slice [01], and `delivery.md` row [new-13] written
- [12] -> [05], phase [07] slices [06] and [07], `delivery.md` row [new-11] and `shape-whole.md` row [new-16] written, and its trial
  - A decision of which address a copy of an `each: 'pull-request'` environment sends mail from: its environment's domain, or one per copy
- [13] -> [02], [03], `shape-whole.md` row [new-18] written, and its trial
- [14] -> Owner's first push of the member image, and trials [01] and [17]
  - The owner's claim of `@zirbana` with `zirbana` on npm, `zirbana` and `zirbana-worker` on PyPI and crates.io, and `Zirbana` and `Zirbana.Worker` on NuGet

[09]'s trial restores a share to a time while its queue goes to another app, [12]'s holds ten copies on one 4 GB machine, and [13]'s measures a runner's idle memory. [14] also runs a musl host, Bun, a build with a runtime identifier, and one prerelease publish to each registry.

### [02.7]-[INTEGRATIONS]

Phase [I], whose `identity` request and identity and mail records landed with phase [R]:

| [INDEX] | [SLICE]             | [BUILDS]                                                                                | [READS]                |
| :-----: | :------------------ | :-------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | I1 Requests         | `mail`, `webhooks`, `push`, and vendor events requests with `events`, fixtures          | `integrations.md` 02.2 |
|  [02]   | I2 Relay            | Relay instance, worker of send queues, source of event queues, dead record              | `integrations.md` 03.1 |
|  [03]   | I3 Inbound          | Five signature schemes against each vendor's test vectors, dedup by event id, `deliver` | `integrations.md` 04.3 |
|  [04]   | I4 Mail capture     | Mailpit as default member, relay's submission through its send API, `sent`              | `integrations.md` 04.2 |
|  [05]   | I5 Stripe           | Destination per account and mode, thin events, replay by list, polling under `local`    | `integrations.md` 04.4 |
|  [06]   | I6 Resend           | Domain, records, scoped key, webhook, outcomes, receiving                               | `integrations.md` 04.2 |
|  [07]   | I7 Zitadel          | Instance, login UI, route, projects, clients, machine users, events reader, `token`     | `integrations.md` 04.1 |
|  [08]   | I8 Svix             | Member with its Valkey, forward, read-back and resend, operational events               | `integrations.md` 04.3 |
|  [09]   | I9 Push             | VAPID pair, APNs host per token, FCM quota, gone tokens                                 | `integrations.md` 04.4 |
|  [10]   | I10 Partner senders | Senders stating `ca` on hosts of their own                                              | `integrations.md` 08   |

Before each slice:
- Every slice -> `integrations.md` rows [new-1] to [new-5] and [new-8] to [new-14] written, as decisions [625] and [626] amend them
- [01] -> A default From display name and Reply-To of `mail()`, which states neither
- [02] -> Phase [W2] slice [01], and phase [07] slice [06]
- [03] -> [02]
- [04] -> [02]
- [05] -> [03], phase [07] slice [07], and trial [02] of `integrations.md` section 05.3
- [06] -> [03], [04], phase [07] slice [07], and trial [01] of `integrations.md` section 05.3
- [07] -> [02], [04], phase [07] slice [07], and trials [03] and [10] of `integrations.md` section 05.3
  - A pin of the login UI's image in `crates/catalog/src/lib.rs`, which pins Zitadel's server alone
- [08] -> [02], and trials [04] and [09] of `integrations.md` section 05.3
- [09] -> [02], and trial [05] of `integrations.md` section 05.3
- [10] -> [03] and phase [07] slice [07]

### [02.8]-[WORKER_CORE]

Phase [W2]:

| [INDEX] | [SLICE]      | [BUILDS]                                                                              | [READS]                 |
| :-----: | :----------- | :------------------------------------------------------------------------------------ | :---------------------- |
|  [01]   | Mover's loop | Program moving each outbox to its homes, then acknowledging, retiring, and sweeping   | `work-model.md` 05.2    |
|  [02]   | Stream poll  | Rust poll of a stream source: windows, per-entry counts, retry holding position, park | `stream-outcomes.md` 04 |

Before each slice:
- [01] -> A decision replacing its window of 200,000 rows with a stated or derived value
  - A decision of whether `Lease` of `crates/worker/src/postgres.sql` reads `zirbana.job` past a floor kept in a sequence
  - Under a 140 s held snapshot a read by `visible_at` fell to 35 batches a second, where a read from a floor at the first live id held 279 to 294
- [02] -> `stream-outcomes.md` rows [new-1] to [new-5] written, replacing decision [314]'s envelope, and a decision on its read window of 500

### [02.9]-[WORKER_SURFACES]

Phase [W3]:

| [INDEX] | [SLICE]           | [BUILDS]                                                                                 | [READS]                 |
| :-----: | :---------------- | :--------------------------------------------------------------------------------------- | :---------------------- |
|  [01]   | R2 Calls          | Step, sleep, wait, emit, and key as messages, each store holding them                    | `phase-w3-plan.md` 04.2 |
|  [02]   | R3 Rust API       | `queue`, `stream`, `schedule`, `worker`, `run`, `send`, `emit`, `install`, typed context | `phase-w3-plan.md` 03   |
|  [03]   | R4 C interface    | `worker-c` functions over JSON with callbacks, and the C# file `csbindgen` writes        | `phase-w3-plan.md` 04.3 |
|  [04]   | R5 Node binding   | Node-API class over the worker's messages, its idiomatic layer, `.d.ts`                  | `phase-w3-plan.md` 04.3 |
|  [05]   | R6 Python binding | PyO3 class with async methods, its idiomatic layer, one `abi3t` wheel                    | `phase-w3-plan.md` 04.3 |
|  [06]   | R7 .NET binding   | `Zirbana.Worker` over the C interface, `Directory.Build.props` written from `VERSION`    | `phase-w3-plan.md` 04.3 |
|  [07]   | R8 Platforms      | Trials [08] and [09] as live cases, native packages per platform, two gnu targets        | `phase-w3-plan.md` 05.2 |

Before each slice:
- [02] -> [01], a decision placing a schedule's `cron` and a stream's `from` beside `source`, and phase [W2] slice [02] for `stream`
- [04] -> [01]
- [05] -> [01]
- [06] -> [01] and [03]
- [07] -> [04], [05], and [06]

### [02.10]-[AHEAD]

Phases with no slice cut:
- [09] Acts and MCP — Sandbox, remaining acts, MCP tools over the acts and observation's reading interface
- [10] Breadth — C# and Rust declaring, nginx, hosted forms, vendor moves, Tunnel edge, jurisdiction, major upgrades, flags, analytical, rotation
  - Hosted forms state each vendor's served majors in `providers`, so a vendor refuses a `major` it does not serve
  - `clickhouse()` decides where a consumer names the analytical table a stream is moved into: on the app's request, or on the stream's
  - RustFS gains a container form once its `--console-enable` default is read, since `ports` publishes its 9000 alone
- [11] Cluster — K3s baseline, derived servers, embedded registry over kept archives, Pods under the engine's record, daemons per node
  - `placed` of `crates/resolver/src/placement.rs` refuses a `'cluster'` environment whole, so no test holds the cluster step's refusals
  - A daemon no `place` row places, an `ephemeral` or `expiring` lifetime, and a machine in two environments, each under `'cluster'`
- [12] Regions and cells — One environment over locations, a cell per jurisdiction, a send between environments
  - `zone` decides its edge default where an environment spans regions: A and AAAA per machine, or `cloudflare.zone(name, { proxy: true })`
- [13] GPUs and models — GPU machines with CDI devices, `gpus` placement, model serving, an inference gateway

### [02.11]-[TRIALS]

Each trial runs before the slice that rests on it, as a case of `live-tests` that stays:

| [INDEX] | [TRIES]                                                                          | [SETTLES]                                          |
| :-----: | :------------------------------------------------------------------------------- | :------------------------------------------------- |
|  [01]   | DNS record and rented machine created, drifted, corrected from generated JSON    | Engine drives `tofu`, state encrypted by root key  |
|  [02]   | OpenTofu's S3 backend with conditional locks on the store's bucket, run killed   | Unit state persists mid-run, an interrupt resumes  |
|  [03]   | `tofu validate`, `tofu plan -refresh=false` over written state, Incus stand-in   | Vendor modules tried with no account               |
|  [04]   | Cloud-config booted byte for byte on a stand-in, a unit edited, a plan seeing it | One converge path for a rented machine             |
|  [05]   | CI job joined by Tailscale's workload identity, kernel `tailscaled`, a command   | CI reaches a machine by its Tailscale SSH rule     |
|  [06]   | Queue handler by Node-API, by PyO3 at `abi3t` on both CPython 3.15 builds, by C  | One Rust core binds into Node, Python, and .NET    |
|  [07]   | Handler in each base's image, glibc and musl, amd64 and arm64                    | Each base image loads the worker's native module   |
|  [08]   | Structure diff naming a change that loses data, backup verified and restored     | Structure and backup run on 19 with built tools    |
|  [09]   | Structure folder using syntax only PostgreSQL 19 has, diffed and applied         | Structure diffs of an existing 19 database         |
|  [10]   | App replaced under Traefik's file provider under load, start beside to stop      | Releases replace with no failed request            |
|  [11]   | Peak memory of one build per base on the smallest machine                        | Each base's build fits the smallest machine        |
|  [12]   | Cold and warm `Control.Solve` per base, `type=gha` and `mode=max`, hosted runner | Builds in CI are fast with the code host's cache   |
|  [13]   | App per base built from its closure's paths alone on a large workspace           | Each base's closure holds on a large workspace     |
|  [14]   | Snapshot built by a laptop's daemon and a CI runner's over one registry cache    | Second build's `COPY` steps are cached             |
|  [15]   | Builds of one tree twice, hashes compared, digests recorded                      | Identical input compares equal                     |
|  [16]   | App stating `build` and `cache` built twice, a change elsewhere in the snapshot  | No release when nothing a build reads changed      |
|  [17]   | `valkey-cli -e ping` under `-LOADING` and `-NOAUTH`, against plain `ping`        | Valkey's probe waits on a loading or locked server |
|  [18]   | SeaweedFS started under the member's flags, no request to its telemetry host     | SeaweedFS starts closed                            |
|  [19]   | Mac restarted, slept, and woken under the Lima guest's launchd agent             | Guest outlives its agent through power events      |
|  [20]   | Job in `user/<uid>` after a restart with no login, a calendar run missed         | Jobs kept as the supervisor driver expects         |

Notes:
- Trials [08] and [09] run against the pgschema the member image builds and pgBackRest 2.60.1, and wait on no pgschema release
- Trial [17] keeps the probe half of the Valkey trial: streams moved to a PostgreSQL log, and no store needs `IFEQ`, `DELEX`, or `XNACK`
- Trials [19] and [20] are manual steps no gate can run

Facts no run or source has settled, each read or tried before the slice that rests on it:
- Phase [Q] slice [01] -> What the unit and list writers of `crates/planner/src/supervisor` assume of systemd and launchd
  - Whether `EnvironmentFile=` reads `\n` and `\r` inside double quotes
  - Whether `%` or a space in `WorkingDirectory=`, `EnvironmentFile=`, or `StandardOutput=append:` expands
  - What `systemctl disable --now` exits on a unit never started, and whether `bootstrap` with no `enable` loads a manual job after `bootout`
  - Whether a non-interactive SSH command gets `/run/user/<uid>/systemd/private` on each of the six distributions
  - Whether a launchd job whose `cwd` or log sits under a TCC folder (`~/Documents`) fails to start
  - Whether Background Task Management records a job bootstrapped from outside `~/Library/LaunchAgents`
  - What `bootstrap` exits with for an agent a person turned off under Login Items
  - Whether `reset-failed` exits 0 on an `Exited` unit nothing references, and whether `serve`'s waits count time asleep
  - Whether a launchd job can boot itself out, which the timer's folder-gone rule needs
  - Whether Linux gives a wait status the `CLD_*` values the reader assumes, and the form of `systemctl show`'s output
  - Whether a second run under launchd behaves for a daemon as it does for the engine's copy
- Phase [Q] slice [01] -> Lima listing a guest `Broken` from a stale host agent, a fact read from Lima's source alone
  - Rewrite a trial guest's `ha.pid`, run `limactl list --json`, then check `limactl start` recovers it
- Phase [Q] slice [01] -> Lima's port forward of an ended part holding its port on the Mac until its next 3 s poll, on the engine's own guest
- Phase [Q] slice [01] -> A create warning of Docker, which `warned` of `docker/probe.rs` and `context.rs` reads from code alone
- Phase [Q] slice [01] -> A submodule fetched over `https` with no session, which no case of `snapshot` runs
- Phase [Q] slice [07] -> `updated` of `crates/store/src/file.rs` losing no sync, in a Linux guest under LazyFS
  - First read LazyFS's README on whether it shows a lost folder sync as it shows a lost file sync
- Phase [Q] slice [09] -> pnpm 12 reading `devEngines.packageManager`, for which a root stating only that gets the pinned pnpm
- Phase [Q] slice [09] -> Injected workspace dependencies of pnpm, recorded as `file:`, which a closure may miss; one pnpm run settles it
- Phase [06] slice [02] -> R2 serving a public bucket on a custom domain the engine attaches by API alone, with no dashboard step
- Phase [06] slice [02] -> SeaweedFS's answer to `OPTIONS /` with an empty `-s3.allowedOrigins=`, a preflight to the service with no bucket
- Phase [06] slice [06] -> An editor sending a file event for an app's file folder whose `.gitignore` is `*`
  - VS Code, C# Dev Kit, Rider, and VS Code with Pylance or ty; each server rereads a rewrite only after `workspace/didChangeWatchedFiles`
- Phase [06] slice [08] -> A method group converting to a generated builder parameter of type `Delegate`, as `Route(Identity, ...)` needs
  - Compile one file-based program on .NET 11 that hands `Identity` uncalled to such a parameter
- Phase [R] slice [04] -> A Doppler service token scoped to one config reading through `project` and `config` as the CLI token does
- Phase [07] slice [01] -> `tofu` interrupted between a vendor resource's create and its state upload, then reconciled from another runner
- Phase [07] slice [05] -> A CoreDNS plugin answering from Docker's health with no process watching
- Phase [07] slice [05] -> `Socket.ConnectAsync(string, int)` of .NET taking the path that tries several addresses
- Phase [07] slice [07] -> `cargo deny check` with `instant-acme` 0.8.5 under `aws-lc-rs` and its deny rows
  - Rows to try: `time` wrapped by `rcgen` and `yasna`, a `skip` for `untrusted@0.7`, and `base64` 0.22 beside 0.23 through `pem` 4
- Phase [07] slice [07] -> Traefik's per-service proxy settings, which still failed 5 of 400 requests when a machine was lost, cause unknown
- Phase [07] slice [08] -> pgschema's handling of `COMMENT ON DATABASE`, which holds a database's structure hash
- Phase [07] slice [09] -> An object's earlier version restored from the backup bucket alone after its source deleted or replaced it
- Phase [07] slice [09] -> `s3.lifecycle.run-shard`'s exit status on a failed run, which the engine's lifecycle runs must detect
  - Run `printf 's3.lifecycle.run-shard -shards 0-15\n' | docker exec -i <container> weed shell; echo $?` on a failing bucket
- Phase [07] slice [09] -> Hetzner Object Storage enforcing `If-Match` on `DELETE` and `PUT`
- Phase [07] slice [10] -> A BuildKit `Control.Session` with `Auth` or a build secret over the Docker socket's h2c, for a registry cache and a push
- Phase [07] slice [13] -> `filer.sync` resolving two writes to one path under active-active; a two-filer run decides it
- Phase [10] -> `pg_upgrade --swap --jobs` with the old major mounted by `image-subpath`, where only `--link` has run
- Phase [10] -> PostgreSQL 18 subscribing to a 19 publisher, on which moves take sequences by `setval`
- Phase [10] -> The machine mechanisms of Azure and Google Cloud, whose Debian 13 images run Google's guest environment, not cloud-init
- Phase [11] -> How a move from a machine into a K3s cluster imports into CloudNativePG at its newest tag

Order between phases:
- Until the cluster phase, a plan refuses `scheduling: 'cluster'` by name, as it refuses any form a member lacks
- Cluster phase follows single hosts: the model holds `scheduling` and per-form resources from the start, and a late cluster driver is no refactor
