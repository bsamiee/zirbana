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

Phase [Q], whose `types`, `providers`, `catalog`, `document`, `resolver`, `store`, `planner`, and `worker` are rebuilt. Each slice rebuilds every file it names once, with the tests of that file's subject, and closes each fault listed for it:

| [INDEX] | [SLICE]               | [REBUILDS]                                                                            | [READS]       |
| :-----: | :-------------------- | :------------------------------------------------------------------------------------ | :------------ |
|  [01]   | `drivers`, `executor` | Each driver file, supervisors and share procedures split by subject, one error type   | `audit.md` 03 |
|  [02]   | Senders of a queue    | `zirbana.send` checking its session role against each queue's resolved senders        | None          |
|  [03]   | `codegen`, `xtask`    | Description reader, each language's builders and app file writer, `write` and `check` | `audit.md` 01 |
|  [04]   | Declaring packages    | Hand-written kernel, runner, engine start, and fixture client of each language        | `audit.md` 02 |
|  [05]   | `cli`                 | Each command, the error type and host access apart from `main`                        | `audit.md` 04 |
|  [06]   | Tests                 | Test files outside `tests/src`, fixture folders by kind, behavior no case holds       | None          |
|  [07]   | Live cases            | One binary of case modules, one fixtures folder, every case run against real systems  | None          |
|  [08]   | Gate                  | Worker's stable clippy, a JavaScript lint, pin bumps, update automation               | None          |
|  [09]   | Second pass           | Each rebuilt crate read again whole, each fault found fixed by one writer per file    | None          |

Before each slice:
- [09] -> A reading of its files by a pair of outside readers with each claim checked against the code, as `audit.md` holds for [01] and [03] to [05]
- [02] -> [01], whose PostgreSQL share procedure installs the work schema
- [05] -> [01], whose contracts each command calls
- [06] -> [03] and [05], whose test files it moves
- [07] -> [01] and [05], whose behavior each case runs

Faults [01] closes in `crates/drivers` and `crates/executor`, beside those `audit.md` section 03 holds:
- `drivers` holds ten error types: `DriverError`, `Unread`, `MachineError`, `ShareError`, `Unbuilt`, `Unsnapped`, `Unmet`, `JobError`, `Unfetched`, `Unready`
  - Fix: one enum in `error.rs`, forwarding variants gone, the exit map of `crates/cli/src/main.rs` shrunk with it
- `supervisor.rs` holds both supervisors in 605 lines; fix: `supervisor/{launchd,systemd}.rs`, as `planner/src/supervisor/` holds
- `{procedure,postgres,valkey,seaweedfs}.rs` hold one share procedure under 3 names for one role
  - Fix: `share.rs` with `share/{postgres,valkey,seaweedfs}.rs`, each with `Observed`, `planned`, and `carried`
- `tend.rs`, named after a command, holds the Docker sweep and the log trim
- `fetch` and `probe` are public in `lib.rs` and `docker.rs` for five cases of `live-tests/tests` alone, and those cases move when both go private
- `docker/deadline.rs` and `docker/removal.rs` each hold code one reader calls
- `written` of `crates/store/src/file.rs` is the one atomic write, and `fetch.rs`, `supervisor.rs`, and `docker/deadline.rs` stage their own
  - `fetch.rs` renames a program and its receipt with no sync, so a crash can leave a receipt matching the pin beside unwritten bytes
  - `supervisor.rs` and `docker/deadline.rs` write with no sync of the file or its folder
- `tend` fails every sweep once a crash leaves a staging file in `deadlines/`, which `held` refuses as `InvalidData`
  - `held` of `docker/deadline.rs` also wraps a decode error as an `io::Error`, so one unreadable deadline file ends the sweep
- `fetched` in `fetch.rs` sets no bound, so a stalled TCP or TLS exchange hangs the fetch
  - Fix: `tokio::time::timeout` around the request and each `body.frame()`
  - `Uri::try_from(location)` refuses a relative `Location`; fix: join it onto the current URL with `url`
  - `fetched` builds a new HTTPS client on each call, 2 per `prepared` of the guest; fix: build one and hand it to each fetch
- `digest` in `docker.rs` reads a tag through the daemon's `/distribution`, a manifest `GET` Docker Hub counts, and `pulled` sends no credential
  - Fix: `registry.rs` beside `fetch.rs`, an anonymous `HEAD` and the token exchange on `fetch`'s client, `http-auth` parsing each challenge
  - It answers the digest and whether the pull is anonymous or signed by its host, and `pulled` hands `create_image` its `DockerCredentials`
  - `http-auth` with no default feature and `oci-spec` join `crates/drivers/Cargo.toml` and the root `Cargo.toml`
- `supervisor.rs` and `docker/access.rs` prepend `sudo` for a root process, so a root machine with no `sudo` fails
- `ssh.rs` stages a machine's file at the fixed `{path}.tmp`, so a crashed write leaves it and concurrent writers race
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
- `postgres.rs` reads no server capacity and no pooler `nofile`, and writes no PgBouncer limits file
  - Fix: `SHOW` of `max_connections` and both reserves, the hard `nofile` read in the server's container
  - It writes `/etc/pgbouncer/limits.ini` and runs `RELOAD` where the file differs
- `us-east-1` is stated in `seaweedfs.rs` and in `outputs` of `crates/planner/src/variables.rs`, a fact of the member
- `docker/solve.rs` and `docker/registry.rs` spell 3 `zirbana.` label names by hand, beside `Label` of `crates/planner/src/docker.rs`
- `snapshot` in `git.rs` serves no Jujutsu workspace and no folder outside a Git repository, which the documents promise
  - It checks no nested submodule for a remote the builder reaches
  - `https` submodules whose host asks a credential pass it and fail the solve, since no session's token reaches a submodule
- No code handles the guest's answer `port is already allocated`: remove the container left created, draw a new port, name the replaced one
- `tend.rs` lacks: a run that finds its folder gone boots out its job, and every command sweeps where no supervisor runs
  - Fix: the sweep's `bootout` of its own job as its last act, since launchd ends it by `SIGTERM` before `launchctl bootout` returns
- `accessed` in `docker/access.rs` reruns Docker's install script when the socket is absent though the `docker.socket` unit is installed
- `ready` in `docker/probe.rs`: a probed container that restarts during its gate reads as exited, where the design probes again
- `crates/drivers/Cargo.toml` describes a driver as one that compares, where comparing is `planner`'s
- Daemons: `apply` waits on a daemon it loads, and nothing promises readiness after launchd or systemd restarts it
  - Fix: a systemd `ExecStartPost=` that runs a hidden `probe` command of the engine's own copy
- Daemons: the engine's `daemons` folder keeps an uploaded copy after its daemon moves from `file(...)` to a present binary
- Daemons: a launchd system job whose file a person deleted after its row moved to user scope shows in no listing
- Daemons: `tend` never rotates a system-scope daemon's log on this computer, since it runs as the user; fix: the system timer rotates it
- Daemons: under SELinux enforcing, as Fedora and AlmaLinux run, systemd refuses a system daemon's program uploaded by `binary: file(...)`
  - Its copy in `daemons/<name>/` under `/var/lib` fails with `Permission denied` at step `EXEC`, while its environment file and log there pass

Faults [02] closes in `crates/worker`, `crates/resolver`, and the PostgreSQL share procedure:
- `zirbana.send` in `postgres.sql` checks no session role, so a send-only role at a receiver's database enqueues into its private queues
  - Fix: `send` checks its session role against the queue's admitted senders, which needs the resolver's senders per queue
  - Install then writes those senders into `zirbana.queue`

Faults [03] closes in `crates/codegen` and `xtask`, beside those `audit.md` section 01 holds:
- `Object<T>` and `Word<T>` of `crates/types/src/tagged.rs` stand at 2 sites of `typescript/resources.rs`, which decodes a tsconfig outside `read`
  - Fix: `Option::<Config>::deserialize(Strict(value))`, then both types leave `types`
- Four maps keyed by `Key` or `Name` keep `#[schemars(with = ...)]` until `schema.rs` reads `patternProperties`
- `cloudflare.zone`'s generated builder names its parameter `name` where the field is `id`; fix: `domain`
- `Property::Retention`'s arm in `crates/codegen/src/lib.rs` types a stream's `retention` in every app file; fix: the arm goes
- `Fixtures.<Key>` of the generated C# file holds the request alone, so a C# fixture cannot build the `ZIRBANA_<KEY>_` names it returns
- `rust.rs` writes `read` over an `impl Fn` and `fixtures::<KEY>` as `&str`, so a Rust test reads a part's record apart from its fixture
  - Fix: `read` over `&dyn Fn(&str) -> Option<String>`, and each `fixtures::<KEY>` a `Fixture<R>` pair of its request and `R::read`
  - `pub type Fixture<R>` names the pair, and `backend/mod.rs` of `tests/fixtures/portfolio` and `tests/fixtures/app` is written again
- `CodegenError` in `refusal.rs` mixes the config reader's variants with the generators'
  - Fix: an error type of the config reader alone, and the file renamed `error.rs`
- `path` in `typescript/resources.rs` reads every `tsconfig*.json` of the app folder and refuses any root outside it
  - App projects beside a tooling project then fail with `CodegenError::Roots`
  - Fix: count only projects whose `include` or `files` hold the app's sources, with a fixture of both checked by `tsc -p`
- `docs` in `python/builders.rs` opens a docstring with a blank line for a builder with arguments and no doc
- Generated TypeScript vendor modules fail `isolatedDeclarations` with TS9016 seven times, and `kernel.ts` with TS9010
- `ruff` skips the generated Python module, whose `import a.b as b` form draws I001, PLR0402, and PYI030
- `Role` in `schema.rs` checks none of the untyped `extend("x-zirbana" = ...)` literals in four crates
  - Fix: `Role` in `types` implementing `schemars::transform::Transform`, the schema unchanged
- `read` in `description/read.rs` matches maps by address (`ptr::eq`), and each generator parses the description again
  - Fix: `xtask` parses `Description` once and hands it to every generator, keyed by `(shape, field)`
- Generated `cache` doc says nothing of pub/sub, which the share's ACL grants under `PREFIX`
- `main` of `crates/cli/src/main.rs` and `execute` of `xtask/src/main.rs` restate one exit form
- `xtask` run with no subcommand, which exits `ExitCode::Usage`, has no case
- One `#[error]` string of `xtask/src/lib.rs` calls a `fmt::from_fn` closure, where `#[error(fmt = <path>)]` calls a function

Faults [04] closes in `packages`, beside those `audit.md` section 02 holds:
- `app` in the generated TypeScript builders attaches process references once the app is built
  - Modules importing each other's app fail with `ReferenceError`
- `Row` in `_kernel.py`, a plain `dict`, drops a process row's call site, so a refusal names no line of a process row in Python
- `definition.py` reads `sys.argv[1]` unguarded, so no file named raises `IndexError`
- `placed` in `definition.ts` takes a frame at line `0`, and `emit` then drops the whole map
- `pytest` builds the maturin binary only to read `metadata.version` in `_kernel.py`
  - Fix: `xtask` writes `_generated/_version.py`, and `cache-keys` on `../../../Cargo.toml` in `pyproject.toml` goes
- `pnpm-workspace.yaml` holds `minimumReleaseAgeExclude` `@types/node@26.6.7`, which goes once `pnpm install` stops adding it back

Faults [05] closes in `crates/cli`, beside those `audit.md` section 04 holds:
- `main.rs` holds the error type and host access; fix: `error.rs` and `host.rs`, so `session` and `tend` read neither `plan` nor `main`
- `commands/plan.rs` holds helpers other commands read, where `commands.rs` holds 7 lines
- No command reads `unlocked` of `crates/store/src/bucket.rs`; fix: `zirbana unlock <unit>`
- `docker` in `commands/plan.rs` appends `--home` and `--path` after the given arguments in its `sg` rerun
  - `exec` takes its command as `last = true`, so on Linux the rerun hands both flags to the user's command
- `commands/plan.rs` reads a tag's digest by `digest` of `drivers`; fix: the registry read
  - Pulls a registry signs with no credential of its host held are `Unresolved`, naming the reference, the host, and `DOCKER_AUTH_CONFIG`
- `commands/exec.rs` builds `Connection::Stream` with a `RETENTION` no program reads; fix: the stream's record holds none
- `emit` runs `await import("zirbana/definition")`, resolved upward from the working folder
  - Under `npx`, `pnpm dlx`, or a folder with no ancestor `node_modules` it fails with `ERR_MODULE_NOT_FOUND`
  - Fix: `process.env.ZIRBANA_RUNNER ?? "zirbana/definition"`, which the npm `bin` launcher sets to its own `dist/definition.js`
- `emit` cuts off with no document a definition that throws from a timer after its module evaluated
- `emit` cuts off a definition that writes megabytes through a handle of its own on descriptor 2, then throws
  - Fix: write the report past libuv, with a drain that sees pending writes on every handle
- `emit` leaves its `zirbana-` folder in the temporary folder when an interrupt ends it, since it holds no signal handler
- `tend` takes no lock, so concurrent sweeps rotate one log at once; fix: `File::try_lock` on `<folder>/tend.lock`
- `commands/tend.rs` returns on any failed renewal before it sweeps, so one bad label stops every removal
- `doppler_token` in `main.rs` is `Option<String>`; fix: `Option<SecretString>`
- `commands/plan.rs` reads the Cloudflare token of the state bucket from the held secrets, where the design keeps it outside the secret store
- `commands/session/fixture.rs` labels a planned network by hand, since `Project.session` never reaches `network`
- `commands/session/fixture.rs` reads a `structure` folder from the working folder, which pytest from the root and `dotnet test` miss
  - Fix: `resources.rs` writes each fixture's folder from the definition root and records that root, and `attach` reads from the nearest recorded root
  - `tend` removes each `roots/` entry whose path no longer exists
- `commands/up.rs` installs neither the engine's own copy nor the `tend` timer, and repeats the implied `web` process
- `Verbosity<WarnLevel>` in `main.rs` still logs errors under `-q`; the design has `-q` print nothing
- `main.rs` holds 2 `#[error]` strings that call `fmt::from_fn` closures, where `#[error(fmt = <path>)]` calls a function with the fields
- `located` of `crates/planner/src/supervisor.rs` names `local` as the host that lacks a program whatever host was searched
- Both session waits are constants, so `crates/cli/tests/session.rs` waits on real time

Faults [06] closes in the tests:
- `crates/codegen/tests/builders.rs`, `xtask/tests/check.rs`, and `mod tests` of `xtask/src/main.rs` sit outside `tests/src`
  - `crates/cli/tests` builds five test binaries: `emit`, `exec`, `plan`, `session`, and `tend`
- `tests/fixtures/{app,portfolio}` name app files in mixed forms: `resources.ts` and `resources.py` beside `Zirbana.g.cs` and `backend/mod.rs`
- `tests/fixtures` mixes case folders with flat `bases-*`, `store-*.json`, and `resources-secret.*` files
  - Fix: `definitions/<case>/`, `bases/`, `resources/<case>/`, and `store/`, with discovery in `crates/cli/tests/emit.rs` and `test_fixtures.py`
- `test_fixtures.py` runs `ty` inside pytest, where TypeScript's check is a gate line; fix: `ty` as a gate line
- `crates/cli/tests/emit.rs` holds about 50 cases of five behaviors in one test, and checks every fixture's document in one test
  - It sets `ZIRBANA_JOBS_URL` to database `/queue`, where a queue's home is its receiving app's database
  - `printed` reads undecodable stdout as `None` by `.ok()`
- `ran` in `tests/src/resources.rs` ignores Node's exit status and prints a throw as output
- `portfolio` in `tests/src/resources.rs` takes each need's properties from `interface(category)`, the code under test
  - `cargo xtask write` leaves the `portfolio` fixture's app files as they were, so a changed writer is copied into them by hand
- `tests/src/{catalog,variables,resources,apps}.rs` and the accessor snapshots of `tests/fixtures` hold a stream's `RETENTION`, which leaves
- `tests/src/{apps,resources}.rs` and `tests/fixtures/portfolio` hold cases and fixtures of a bucket's `cors`, `Origin`, and `versions`, which leave
  - No case holds a named bucket a second app passes, or `lock: true`
- `tests/fixtures/portfolio` app files hold a fixture's `structure` as `./sql`, where the writer gives `apps/portfolio/sql`
  - No session case attaches from a subfolder of a recorded root, from a nested recorded root, or from a folder under none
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
  - Quiet instant passed by 1 ns in `tests/src/session.rs`, an unloaded unit inside the loaded map, an upload whose uid and gid differ
  - Drift compared by length, only the first stray file removed, a held file dropped when also loaded, a signalled job reloaded
  - Reordered unit lines, a missing final newline, a null at `command[2]`, coerced `env` numbers, `limits.cpus` of 0 or a fraction
  - Structure hash with bytes moved across the boundary between one file's contents and the next

Faults [07] closes in `live-tests`:
- `Cargo.toml` holds `autotests = false` and nine `[[test]]` targets beside `live`, each restating helpers
  - Fix: one `tests/live/main.rs` with each case a module, helpers from `support.rs`
- `bases_build_an_app/`, `engine_binary_arrives/`, and `systemd_keeps_a_unit/` fixture trees sit in `live-tests/tests/`
  - Fix: `live-tests/fixtures/<case>/`, with the `CARGO_MANIFEST_DIR` joins, `.gitignore`, and the tombi exclusion changed
- `support.rs` builds the engine with `cargo build` and parses `cargo_metadata::Message` for 3 cases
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
- `store` tests never ran on a Linux host with IPv6 off, and no case holds that `updated` syncs its file, which LazyFS shows by a cleared cache
  - LazyFS writes every name change straight through and syncs no folder, so the folder syncs stand on the rename contract alone

Faults [08] closes in the gate:
- `cargo +stable clippy` of `zirbana-worker` stays blocked while the workspace lints name `deprecated_attributes_without_note`
- `std::fs::rename_noreplace` in the clippy bans lacks `allow-invalid`, so stable warns on it
- `messages.rs` of `crates/worker` holds 2 `expect` attributes answering a lint of the shared library that prescribes a nightly feature on a stable crate
  - Fix: `manual_default_field_values` in its own repository reads the crate's `rust-version` and stays silent on a stable crate
- `noUncheckedIndexedAccess` is set in `tests/fixtures/tsconfig.json` alone, and no JavaScript linter runs
- Clippy's `filetype_is_file` and `rest_pattern_accessible_field` are off in `Cargo.toml`
- Gate holds one serial `run` array, where a `depends` graph runs its steps at once, its speedup unmeasured
- Gate hands no `--locked` to `cargo` or `uv run`
- `.github` and the repository configure no dependency update bot and no Git hook manager
- `xtask` holds no command that bumps a catalog pin from both platforms' digests at each registry the pin names

Faults [09] closes in the rebuilt crates:
- `pooled` in `crates/worker/src/postgres.rs` keeps the pool of an ended tokio runtime for the life of its process
- `renewed` in `crates/worker/src/postgres.rs` records a renewal one round trip before the server's clock set it
- `Id.name` of `crates/types/src/identity.rs` is public, so code can build `environment:local`, which decode refuses
- `Generated` sits in `crates/types/src/identity.rs` and is no identity
- `Program`'s variants in `crates/document/src/local.rs` are public, so a crate can build a program past its rule, though none does
- `Environment` of `crates/document/src/environment.rs` holds no `window`, so every step that pauses writes runs at its apply
  - Fix: `window` of `weekdays` and whole UTC hours `start` and `end`, equal hours refused at its path, unstated meaning derived
  - Its field variant joins `crates/types/src/refusal.rs`, its fixtures under `tests/fixtures` first, and the generated builders take it
- `HttpPath` has no constructor a constant can use, so `seaweedfs.rs` and `environment.rs` each build one under an `expect`
- `Attempts` in `crates/types/src/keep.rs` states the word `unlimited` in its schema attribute and again in its decoder
- `#[error]` strings of `types/src/refusal.rs` and `planner/src/docker.rs` call `fmt::from_fn` closures, where `#[error(fmt = <path>)]` calls a function
- `crates/catalog/src/bases/python.rs` refuses a virtual uv project, one with no `[build-system]`, which `uv init --app` writes
  - Building it takes its folder in the closure's sources, a run-stage copy of that folder, `WORKDIR` there, and a stated process command
- `crates/catalog/src/bases/node.rs` reads `packageManager` alone and stands its own pnpm 12.23.0 in for a root that pins none
  - Fix: pnpm's own switch target, from `devEngines.packageManager` else `packageManager` and the lockfile's `packageManagerDependencies`
- `node.rs` follows `link:` entries alone, so an injected workspace package, a `file:` folder, and a `file:` tarball leave the closure
  - Fix: entries through `packages` resolutions and `snapshots`, tarballs and folder manifests before `pnpm fetch`, folders before the install
- `folder` of `crates/catalog/src/bases.rs` returns `None` for `Base::Dotnet`, so a .NET app's `structure` reads from the definition root; fix: the project file's folder
- `Subfolder` of `crates/planner/src/folder.rs` names no `roots/` folder; fix: `Subfolder::Roots` and `Own::Root { key }` for each root's entry
- `Property::Retention` of `crates/catalog/src/lib.rs` puts `RETENTION` in a stream's record; fix: `Category::Stream` lists `STORE`, `URL`, `NAME`, `APP`, `TLS`
- `Unit` of `crates/catalog/src/lib.rs` states no `nofile`, and the PgBouncer ini of `postgres.rs` includes no limits file
  - Fix: `nofile` on `Unit`, which `crates/planner/src/docker.rs` maps to `HostConfig.Ulimits`, and the ini's last line `%include /etc/pgbouncer/limits.ini`
- `BUILT` of `crates/catalog/src/postgres.rs` names digests neither `ghcr.io/bsamiee/zirbana-postgres:19` nor `docker.io/bsamiee/zirbana-postgres:19` holds
  - Every pull of the member falls to a local build; fix: digests of the image once pushed to both
- `crates/catalog/src/postgres.Dockerfile` builds no pgschema, which the member image holds by design
  - Fix: pgschema from its newest tag with 19 added to `mapToEmbeddedPostgresVersion`, copied into the image
- `env` of `crates/catalog/src/seaweedfs.rs` sets no `WEED_MASTER_VOLUME_GROWTH_COPY_1`, so each bucket's first write claims 7 volume slots; fix: 1
- SeaweedFS under `seaweedfs.rs`'s empty `-s3.allowedOrigins=` panics on a preflight to `/` or a health path carrying `Origin`
  - It closes that connection with no answer and logs a panic stack per request, since its CORS check hands 403 on as an error code
- `crates/catalog/src/valkey.rs` pins Valkey 9.2.0, where 9.2.1 is newest
- `Objects` of `crates/document/src/app.rs` holds `cors` and `versions`, which leave, and holds no `lock` and no name
  - Fix: `lock: bool = false` and `name: Option<Name> = None`, the `bucket` builder's `positional` `["name"]`, and `shared` naming a bucket as a queue
- `Origin` of `crates/types/src/identity.rs`, its validator, its export in `lib.rs`, and `Rule::Origin` of `refusal.rs` leave with every reader
- `pinned` in `crates/document/src/app.rs` checks an image reference by hand; fix: a parse by `oci_spec::distribution::Reference`
  - Plan's registry read takes its host, name, and reference from that parsed value
- `resolved` reads no `forms`, so a document with no environment and 2 forms of one category in the backend's `forms` is refused nowhere
- `shares.rs` writes the literal `"postgres"` in `By::Member`, since `types` cannot name the catalog's `Member`
- Vendor-to-credential map of `crates/resolver/src/secrets.rs` is vendor data, which `providers` can state beside `category`
- `crates/resolver/src/secrets.rs` and `crates/store` want no `DOCKER_AUTH_CONFIG`, so no pull is signed
  - Fix: wanted where the plan signed a pull, decoded once into host, user, and token, under `local` and `sandbox` from the invoking environment
  - Unknown fields and an entry for a host a vendor's credential serves are refused
- `Wanted` of `crates/planner/src/share.rs` admits senders with no work, a state no caller builds
- `share.rs` grants every bucket's share delete and tagging; fix: `s3:GetObject`, `s3:PutObject`, and `s3:ListBucket` alone under `lock`
- `share.rs` gives each role `replicas * 4 + 2` connections, an engine constant
  - Fix: a share of `Server`'s read capacity less the engine's roles, weighted by the replicas reaching each request, and `temp` over the shares
  - `Bound` takes the pool cap and the client cap, and a share under its replicas and one is refused by name
- `Route::Registry` of `crates/planner/src/docker.rs` holds no host whose credential signs it; fix: that host, catalog routes anonymous
- `crates/planner/src/supervisor.rs` accepts a `cwd` under `~/Documents`, `~/Desktop`, or `~/Downloads`
  - TCC refuses such a daemon's reads there with `EPERM` once launchd starts it; fix: refused at `cwd` under `Rule::WorkingDirectory` on a Mac
- `Connection::Stream` of `crates/planner/src/variables.rs` holds a `retention` no program reads; fix: the field goes
- Saturating conversions in `planner/src/docker.rs`, `docker/probe.rs`, and `tend.rs` each hold an `expect` for a lint that refuses `unwrap_or`

### [02.2]-[PARTS]

Phase [06], whose PostgreSQL fixture and TypeScript fixture client landed:

| [INDEX] | [SLICE]            | [BUILDS]                                                                                 | [READS]                  |
| :-----: | :----------------- | :--------------------------------------------------------------------------------------- | :----------------------- |
|  [01]   | S8 bucket options  | Named bucket, `public`, `expire`, `lock` through the proxy, one CORS rule, abort rule    | `bucket-options.md` 08   |
|  [02]   | S10 public address | `PUBLIC_URL` of `https://<bucket>.<zone>` in each language's record of a public bucket   | `bucket-options.md` 08   |
|  [03]   | `kv()` server      | Valkey server per `kv()` request, `maxmemory` drawn from its machine's memory            | `work-model.md` 09       |
|  [04]   | Queue records      | `STORE`, `URL`, `NAME`, `TLS` of a queue or stream, a stream's `APP`, in `up` and `exec` | `work-model.md` 09       |
|  [05]   | Mover under `up`   | Mover as a derived process of `up`                                                       | `work-model.md` 09       |
|  [06]   | S12 other fixtures | Fixtures of every other category, a queue's naming its scope's database copy             | `phase-06-plan.md` 04.12 |
|  [07]   | S12 Python client  | Python client of the session process's fixtures                                          | `accessors-python.md` 08 |
|  [08]   | S12 C# client      | C# client of the session process's fixtures                                              | `accessors-csharp.md` 06 |
|  [09]   | S12 Rust client    | Rust client of the session process's fixtures                                            | `accessors-rust.md` 08   |

Before each slice:
- [01] -> The reverse proxy in front of object storage under `up` and `exec`, its rule setting `If-None-Match: *`, and the `live-tests` case of a locked bucket on SeaweedFS and RustFS
  - Its member publishes no host port and joins a network of its own, and the published port moves to the proxy in `planner` and `drivers`
- [02] -> [01], whose bucket form its record reads
- [03] -> Phase [R] slice [02], whose recorded placement holds the machine's memory
- [05] -> Phase [W2] slice [01], the mover's program it starts
- [06] -> [04], whose record values its queue and stream fixtures answer
- [08] -> Each builder an `uncalled` field takes written by `crates/codegen/src/csharp.rs` as one method, since overloads convert to no `Delegate`
- [09] -> `backend`'s `read` taking `&dyn Fn(&str) -> Option<String>` and `fixtures::<KEY>` as `Fixture<R>` pairs, written by phase [Q] slice [03]

### [02.3]-[RESHAPE]

Phase [R]:

| [INDEX] | [SLICE]             | [BUILDS]                                                                                  | [READS]               |
| :-----: | :------------------ | :---------------------------------------------------------------------------------------- | :-------------------- |
|  [01]   | Resolver slots      | Slots, placement from recorded values, `main` as a derived instance's name, derived moves | `shape-whole.md` 08   |
|  [02]   | Derived placement   | Placement by `memory`, `cpus`, `gpus`, derived disk, and recorded state                   | `growth.md` 03.1      |
|  [03]   | Read-only role      | Role of its own behind `READ_URL`, every transaction read-only                            | `shape-whole.md` 02.7 |
|  [04]   | Self-hosted secrets | Records in the state bucket sealed by age to each operator's key and CI's key             | `shape-whole.md` 03.1 |
|  [05]   | Process reference   | `needs` key naming another app's process: `HOST` and `PORT` of `<process>.<app>.internal` | `growth.md` 03.3      |
|  [06]   | Edge shapes         | `port: { tcp }`, `ca` on `route`, the edge category, and `cloudflare.tunnel()` in `forms` | `growth.md` 03.4      |

Before each slice:
- [02] -> PostgreSQL's commit rate on a store filesystem project against a plain volume, and a `local` PersistentVolume over a project, on Debian 13
- [02] -> `tests/fixtures/environment-production` then plans: 3 of its things have no `place` row over its 2 machines
- [04] -> Until it lands, a definition with machines and no `doppler.project()` holds an empty store and never plans

[02] also builds the store filesystem and `tend`'s limits and replaces `Several`, `Copies`, and `Choice`. [06]'s `port: { tcp }` stands on a process and a container.

### [02.4]-[ONE_MACHINE]

Phase [07]:

| [INDEX] | [SLICE]            | [BUILDS]                                                                               | [READS]                   |
| :-----: | :----------------- | :------------------------------------------------------------------------------------- | :------------------------ |
|  [01]   | S4 Capacity        | Rented machine by `tofu` from Terraform JSON, owned machine by `ssh`, DNS records      | `phase-07-plan.md` 04.4   |
|  [02]   | S5 Units and plan  | Units of a named environment, one plan over `tofu`, Docker, and supervisors            | `phase-07-plan.md` 04.5   |
|  [03]   | Operational values | Each part's limit from its memory budget, replicas reaching each share, and file limit | `connection-bounds.md` 07 |
|  [04]   | S18 Tailnet join   | Machines and their container subnets on the tailnet, its grants and SSH rules          | `phase-07-plan.md` 07     |
|  [05]   | S19 Names          | CoreDNS per machine for `<instance>.part.internal` and `<process>.<app>.internal`      | `phase-07-plan.md` 07     |
|  [06]   | S11 Machine parts  | Each member's machine form, shares through a forwarded channel, memory settings        | `phase-07-plan.md` 04.11  |
|  [07]   | S12 Routes         | Traefik on every machine over every replica, and each edge form of a route's host      | `phase-07-plan.md` 04.12  |
|  [08]   | S14 Structure      | `structure` diffed and applied by pgschema, a change losing data only under `allow`    | `phase-07-plan.md` 04.14  |
|  [09]   | S15 Backups        | Archive and timed base backups by pgBackRest, Valkey and SeaweedFS copies, restore     | `phase-07-plan.md` 04.15  |
|  [10]   | S13 Release        | Processes started, gated, switched, drained, and stopped, `once` tasks, release record | `phase-07-plan.md` 04.13  |
|  [11]   | Image removal      | Old release images removed by `tend` from `keep.json` of the last five releases        | `phase-07-plan.md` 04.10  |
|  [12]   | S16 Acts           | `logs`, `connect`, and `exec` on a machine, a part, an app, or a daemon by name        | `phase-07-plan.md` 04.16  |
|  [13]   | S20 Moves          | PostgreSQL by physical standby, Valkey by failover, buckets by the engine's transfer   | `phase-07-plan.md` 07     |
|  [14]   | Build memory       | Live case of each base's peak build memory on the smallest machine                     | `phase-07-plan.md` 05.1   |

Before each slice:
- [01] -> Phase [R] slice [01], trial [05], and `phase-07-plan.md` rows [new-6] and [new-7] written
  - DigitalOcean and AWS accounts for trials, each with a token in 1Password and Doppler: both sign-ups stopped at a check a person passes
  - `SIZES` of `crates/providers/src/digitalocean.rs` read from `GET /v2/sizes?per_page=200`, with each size's memory, CPUs, and disk and its 14 GPU sizes
- [02] -> [01] and phase [R] slice [01]
  - Its first apply makes the state bucket `<backend>-state`, which no code makes today
- [03] -> Phase [R] slice [02], whose recorded placement gives each instance's memory budget, `local` included
  - It replaces the fixed `maxmemory` of `crates/catalog/src/valkey.rs` and 19.0's `max_connections` of 100 by values from each budget
  - It hands the PgBouncer pooler its limits file of `max_client_conn` and `[users]` rows from that budget's capacity
- [04] -> [01]'s backend unit, trial [19] of `phase-07-plan.md` section 05.1, and that file's row [new-8] written
- [05] -> Phase [R] slices [01] and [05], whose names each answer resolves
- [06] -> [03], [05], phase [R] slices [01] and [02], phase [O] slices [02] and [03], and `phase-07-plan.md` row [new-5] written
- [07] -> [01], [05], phase [R] slices [01] and [02], trial [22], and trials [31] to [34] of section [02.11]
  - `instant-acme` 0.8.5 joins with `time` wrapped by `rcgen` and `yasna` among the bans, and `skip` rows for `untrusted@0.7` and `base64@0.22`
- [08] -> A pgschema release that accepts PostgreSQL 19, and trials [10] and [11]
- [09] -> [06], trial [21] of `phase-07-plan.md` section 05.1, and `delivery.md` row [new-7] written
- [10] -> [06], [07], [08], trial [22], `phase-07-plan.md` row [new-4], and `delivery.md` rows [new-3] and [new-6] written
- [11] -> [10], whose release records it reads
- [12] -> [06] and phase [O] slice [03], whose logs store it reads
  - Each act through the engine renews an expiring container's deadline, which no command does today
- [13] -> [06], [09], trial [20] of `phase-07-plan.md` section 05.1, `growth.md` row [new-13] written, and phase [Q] slice [09]'s `window`
  - Each step runs at the apply until phase [O] slice [04] records writes and phase [I] slice [02]'s relay starts a step at its hour
- [14] -> [01], whose smallest machine it runs on

[03]'s file limit is its runtime's. [07] builds the self-hosted edge with DNS-01 certificates and its edge check, `cloudflare.tunnel()`, each host's fall to the self-hosted edge, and the moves between forms. [10] starts each process with its `entry`, `memory`, and `cpus`, and runs `once` tasks at a release. [13]'s moves run between machines.

### [02.5]-[OBSERVATION]

Phase [O], whose OpenTelemetry variables under `exec`, `json-file` logs, and `exec`'s terminals landed with phase [06]:

| [INDEX] | [SLICE]              | [BUILDS]                                                                                  | [READS]               |
| :-----: | :------------------- | :---------------------------------------------------------------------------------------- | :-------------------- |
|  [01]   | O1 records           | Act records and `exec` output exported as OTLP log records                                | `observation.md` 05.1 |
|  [02]   | O1 Collector         | Built Collector, its configuration per machine and for `local`, endpoints at it           | `observation.md` 05.2 |
|  [03]   | O1 instance          | VictoriaMetrics, VictoriaLogs, VictoriaTraces as one member on a store filesystem project | `observation.md` 05.3 |
|  [04]   | O2 parts             | Each member's own telemetry                                                               | `observation.md` 04.2 |
|  [05]   | O2 rules             | `alerts` in the document and builders, rendered to PromQL, evaluated by vmalert           | `observation.md` 05.5 |
|  [06]   | O2 dashboards        | Grafana with derived dashboards                                                           | `observation.md` 05.5 |
|  [07]   | O2 zero-code         | Zero-code instrumentation layer in each base and under `exec`                             | `observation.md` 08   |
|  [08]   | O3 alerts            | Alertmanager posting to the relay's issues, silences, inhibition, and a Watchdog          | `observation.md` 05.6 |
|  [09]   | O3 probes and errors | Route probes and error tracking from records                                              | `observation.md` 08   |
|  [10]   | O3 reading           | Observation interface, `logs`, and `connect telemetry`                                    | `observation.md` 05.7 |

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
- [12] -> [05], phase [07] slices [06] and [07], phase [I] slices [02], [04], and [06], `delivery.md` row [new-11] and `shape-whole.md` row [new-16] written, and its trial
- [13] -> [02], [03], `shape-whole.md` row [new-18] written, and its trial
- [14] -> Owner's first push of the member image, and trials [01] and [17]
  - Owner's claim of `@zirbana` with `zirbana` on npm, `zirbana` and `zirbana-worker` on PyPI and crates.io, and `Zirbana` and `Zirbana.Worker` on NuGet

[09]'s trial restores a share to a time while its queue goes to another app, [12]'s holds ten copies on one 4 GB machine, and [13]'s measures a runner's idle memory. [14] also runs a musl host, Bun, a build with a runtime identifier, and one prerelease publish to each registry.

### [02.7]-[INTEGRATIONS]

Phase [I], whose `identity` request and identity and mail records landed with phase [R]:

| [INDEX] | [SLICE]             | [BUILDS]                                                                                 | [READS]                |
| :-----: | :------------------ | :--------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | I1 Requests         | `mail`, `webhooks`, `push`, vendor events with `events`, backend `displayName`, fixtures | `integrations.md` 02.2 |
|  [02]   | I2 Relay            | Relay instance, worker of send queues, source of event queues, dead record               | `integrations.md` 03.1 |
|  [03]   | I3 Inbound          | Five signature schemes against each vendor's test vectors, dedup by event id, `deliver`  | `integrations.md` 04.3 |
|  [04]   | I4 Mail capture     | Mailpit as default member, relay's submission through its send API, `sent`               | `integrations.md` 04.2 |
|  [05]   | I5 Stripe           | Destination per account and mode, thin events, replay by list, polling under `local`     | `integrations.md` 04.4 |
|  [06]   | I6 Resend           | Domain, records, scoped key, webhook, outcomes, receiving                                | `integrations.md` 04.2 |
|  [07]   | I7 Zitadel          | Instance, login UI, route, projects, clients, machine users, events reader, `token`      | `integrations.md` 04.1 |
|  [08]   | I8 Svix             | Member with its Valkey, forward, read-back and resend, operational events                | `integrations.md` 04.3 |
|  [09]   | I9 Push             | VAPID pair, APNs host per token, FCM quota, gone tokens                                  | `integrations.md` 04.4 |
|  [10]   | I10 Partner senders | Senders stating `ca` on hosts of their own                                               | `integrations.md` 08   |

Before each slice:
- Every slice -> `integrations.md` rows [new-1] to [new-5] and [new-8] to [new-14] written, as decisions [625] and [626] amend them
- [02] -> Phase [W2] slice [01], and phase [07] slice [06]
- [03] -> [02]
- [04] -> [02]
- [05] -> [03], phase [07] slice [07], and trial [02] of `integrations.md` section 05.3
- [06] -> [03], [04], phase [07] slice [07], and trial [01] of `integrations.md` section 05.3
- [07] -> [02], [04], phase [07] slice [07], and trials [03] and [10] of `integrations.md` section 05.3
  - Login UI's image pinned in `crates/catalog/src/lib.rs`, which pins Zitadel's server alone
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
- [02] -> `stream-outcomes.md` rows [new-1] to [new-5] written, replacing decision [314]'s envelope, with `hand`'s `from` and a window read ahead from its handler's rate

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
|  [07]   | R8 Platforms      | Trials [08] and [09] as live cases, native packages per platform, 2 gnu targets          | `phase-w3-plan.md` 05.2 |

Before each slice:
- [02] -> [01], and phase [W2] slice [02] for `stream`
- [04] -> [01]
- [05] -> [01]
- [06] -> [01] and [03]
- [07] -> [04], [05], and [06]

### [02.10]-[AHEAD]

Phases with no slice cut:
- [09] Acts and MCP — Sandbox, remaining acts, MCP tools over the acts and observation's reading interface
- [10] Breadth — C# and Rust declaring, nginx, hosted forms, vendor moves, jurisdiction, major upgrades, flags, analytical, rotation
  - Hosted edge forms of DigitalOcean, AWS, Google, Azure, Fastly, and bunny.net, each entering once its provider file holds the edge interface
  - Azure machines take the cloud-config as `custom_data` under a stated admin user other than `root`, with `waagent` beside cloud-init
  - Google Cloud machines run its guest agent and no cloud-init, take the access key as `ssh-keys`, and publish host keys as guest attributes
  - Hosted forms state each vendor's served majors in `providers`, so a vendor refuses a `major` it does not serve
  - `clickhouse()` takes `streams` and `structure`, and the structure's diff tool is chosen before stated tables, since Atlas holds ClickHouse on its paid plan alone
  - RustFS gains a container form once its `--console-enable` default is read, since `ports` publishes its 9000 alone
- [11] Cluster — K3s baseline, derived servers, embedded registry over kept archives, Pods under the engine's record, daemons per node
  - `placed` of `crates/resolver/src/placement.rs` refuses a `'cluster'` environment whole, so no test holds the cluster step's refusals
  - Daemon that no `place` row places, an `ephemeral` or `expiring` lifetime, and a machine in 2 environments, each under `'cluster'`
- [12] Regions and cells — One environment over locations, a cell per jurisdiction, a send between environments
- [13] GPUs and models — GPU machines with CDI devices, `gpus` placement, model serving, an inference gateway

### [02.11]-[TRIALS]

Each trial runs before the slice that rests on it, as a case of `live-tests` that stays:

| [INDEX] | [TRIES]                                                                           | [SETTLES]                                          |
| :-----: | :-------------------------------------------------------------------------------- | :------------------------------------------------- |
|  [01]   | DNS record and rented machine created, drifted, corrected from generated JSON     | Engine drives `tofu`, state encrypted by root key  |
|  [02]   | OpenTofu's S3 backend with conditional locks on the store's bucket, run killed    | Unit state persists mid-run, an interrupt resumes  |
|  [03]   | `tofu validate`, `tofu plan -refresh=false` over written state, Incus stand-in    | Vendor modules tried with no account               |
|  [04]   | Cloud-config booted byte for byte on a stand-in, a unit edited, a plan seeing it  | One converge path for a rented machine             |
|  [05]   | CI job joined by Tailscale's workload identity, kernel `tailscaled`, a command    | CI reaches a machine by its Tailscale SSH rule     |
|  [06]   | Queue handler by Node-API, by PyO3 at `abi3t` on both CPython 3.15 builds, by C   | One Rust core binds into Node, Python, and .NET    |
|  [07]   | Handler in each base's image, glibc and musl, amd64 and arm64                     | Each base image loads the worker's native module   |
|  [08]   | Structure diff naming a change that loses data, backup verified and restored      | Structure and backup run on 19 with built tools    |
|  [09]   | Structure folder using syntax only PostgreSQL 19 has, diffed and applied          | Structure diffs of an existing 19 database         |
|  [10]   | App replaced under Traefik's file provider under load, start beside to stop       | Releases replace with no failed request            |
|  [11]   | Peak memory of one build per base on the smallest machine                         | Each base's build fits the smallest machine        |
|  [12]   | Cold and warm `Control.Solve` per base, `type=gha` and `mode=max`, hosted runner  | Builds in CI are fast with the code host's cache   |
|  [13]   | App per base built from its closure's paths alone on a large workspace            | Each base's closure holds on a large workspace     |
|  [14]   | Snapshot built by a laptop's daemon and a CI runner's over one registry cache     | Second build's `COPY` steps are cached             |
|  [15]   | Builds of one tree twice, hashes compared, digests recorded                       | Identical input compares equal                     |
|  [16]   | App stating `build` and `cache` built twice, a change elsewhere in the snapshot   | No release when nothing a build reads changed      |
|  [17]   | `valkey-cli -e ping` under `-LOADING` and `-NOAUTH`, against plain `ping`         | Valkey's probe waits on a loading or locked server |
|  [18]   | SeaweedFS started under the member's flags, no request to its telemetry host      | SeaweedFS starts closed                            |
|  [19]   | Mac restarted, slept, and woken under the Lima guest's launchd agent              | Guest outlives its agent through power events      |
|  [20]   | Job in `user/<uid>` after a restart with no login, a calendar run missed          | Jobs kept as the supervisor driver expects         |
|  [31]   | Tunnel at `fra1` and `nyc3`, a machine and a proxy stopped, 101 MB on a Free zone | Failover, connector before dead proxy, body cap    |
|  [32]   | EMQX by `HostSNI` passthrough, HTTP by `RequireAndVerifyClientCert`, a device CA  | Self-hosted hosts carry certificates end to end    |
|  [33]   | Edge check of 2 Droplets in a datacenter, one stopped, records then reserved IP   | Detection and reassignment time, last record kept  |
|  [34]   | Records to Tunnel and back under 20 requests a second with a WebSocket open       | No request fails, the old path ends after its hour |

Notes:
- Trials [08] and [09] run against the pgschema the member image builds and pgBackRest 2.60.1, and wait on no pgschema release
- Trial [17] keeps the probe half of the Valkey trial: streams moved to a PostgreSQL log, and no store needs `IFEQ`, `DELEX`, or `XNACK`
- Trials [19] and [20] need a person at the Mac, since a restart, sleep, and shutdown are a person's acts
  - [19] -> Mac slept five minutes, then restarted to a console login, the guest's `ha.pid`, uptime, and containers read each time
  - [20] -> Calendar job loaded in `user/<uid>` over SSH, the Mac shut down across its hour, its run read over SSH with no login

Facts no run or source has settled, each read or tried before the slice that rests on it:
- Phase [Q] slice [01] -> A unit that exits 0 and that systemd collects between the listing and the change, failing the `reset-failed` of a reload
- Phase [Q] slice [01] -> What `bootstrap` exits with for an agent a person turned off under Login Items, a toggle only a person makes
  - Person's steps: load a `RunAtLoad` agent from `~/Library/LaunchAgents`, turn its program off under Allow in the Background
  - Then read `launchctl list`, `print-disabled`, and `sfltool dumpbtm`, boot it out, bootstrap it, and read the exit and a PID
- Phase [Q] slice [01] -> Docker Hub's anonymous answer for a private repository, expected to match an absent one's `insufficient_scope`
- Phase [Q] slice [01] -> PgBouncer holding a role's server sessions at a `pool_size` above 20 from the included limits file
  - Run trial T2a of `connection-bounds.md` section 03 with `pool_size=40 max_user_connections=40` there and 300 pooled clients
- Phase [Q] slice [02] -> The floor at the product's own rate on an idle rented machine, at 2,000 and 5,000 sends a second
- Phase [Q] slice [02] -> `pg_column_size` of a pass's rows against its `json` bytes for a 100 KB message of one repeated character
- Phase [Q] slice [04] -> Bun honoring `ref` and `unref` of the fixture client's child stdio in `test.ts`
  - `bun test` of one `await using` fixture against the built package exits within 1 s of its last test and leaves no copy
- Phase [Q] slice [05] -> `attach` walking to the root from `apps/api.Tests/bin/Debug/net11.0`, to a worktree nested in its checkout, and to none
  - Session cases over a temporary tree, one started from a linked path, where `getcwd` and `fs::canonicalize` must agree
- Phase [Q] slice [07] -> Six overrides of `print-disabled gui/<uid>` holding `zirbana`, left by earlier live cases, which no command removes
  - Person's steps: delete those six keys of `disabled.<uid>.plist` by `PlistBuddy`, restart, and read `print-disabled` free of them
- Phase [06] slice [02] -> R2's custom domain attached over a host that already holds a record, and how long its `status.ssl` takes to read `active`
- Phase [06] slice [09] -> `#[tokio::test]` functions of one binary, each taking `fixture(backend::fixtures::DB)`
  - Each passes under `--test-threads=1` and `--test-threads=2`, and `pg_database` holds no copy once the binary exits
- Phase [06] slice [06] -> Rider, Pylance, and C# Dev Kit's project system seeing a rewrite of an app file whose folder's `.gitignore` is `*`
  - Person's steps: in each, open a project whose app folder holds `zirbana/` with that `.gitignore` and a source file reading the app file
  - Then run a `zirbana` command that adds a field and use it in the open file: a resolved field is an event received, a red one an event missed
- Phase [R] slice [02] -> A project limit, its rise and fall, and the store filesystem's online growth on Debian 13's kernel and its cloud flavour
  - Project trial on a Debian 13 Droplet and in the engine's own Lima guest, whose kernels the first run never booted
- Phase [R] slice [02] -> SeaweedFS turning a project's limit into writable volumes and taking a raised limit within one heartbeat
  - `weed server -s3 -volume.max=0` on a 2 GiB project, 3 GiB of `PutObject`, the limit raised to 4 GiB, then one write
- Phase [R] slice [02] -> Valkey's append-only peak against `maxmemory` times 3, sampled through `BGREWRITEAOF` after filling to `-OOM`
- Phase [R] slice [02] -> Docker's `local` volume of `type=none,o=bind` keeping its labels and leaving its folder at `docker volume rm`
- Phase [R] slice [02] -> `xfsprogs` in the engine's guest provisioning on arm64 and amd64, read by `mkfs.xfs -V` after `limactl start`
- Phase [07] slice [01] -> A vendor's answer to a second create of a resource a runner made after `tofu`'s last state snapshot, then died
  - Refusal by name or a duplicate decides whether a reconciling run needs an `import`
- Phase [07] slice [03] -> A key-value server whose `maxmemory` is 75 percent of its budget surviving `BGREWRITEAOF` under writes in a limit of its budget
  - `docker run --memory=1g` with `--maxmemory 805306368 --appendonly yes`, filled to `-OOM`, reading the peak and `OOMKilled`
- Phase [07] slice [06] -> A private package pulled by digest through a machine's daemon over `dial-stdio` with `X-Registry-Auth`
  - Also the signed read of a private Quay repository by a robot account and of a DigitalOcean registry by `DIGITALOCEAN_TOKEN`
- Phase [07] slice [06] -> Whether ECR Public's quotas count per source address or per region, by its pricing page and 3 pulls in one second
- Phase [07] slice [07] -> Traefik's h2c to each replica under `forwardingTimeouts.readIdleTimeout` and `pingTimeout`, finding a dead connection by ping
- Phase [07] slice [07] -> A named tunnel's connector memory with four connections, idle 3 minutes, where one connection's was read
- Phase [07] slice [09] -> Hetzner Object Storage enforcing `If-Match` on `DELETE` and `PUT`, which its documents leave unstated for an unversioned bucket
  - Person's steps: a Hetzner project, a bucket, and S3 credentials stored in 1Password as `HETZNER_S3_ACCESS_KEY_ID` and `HETZNER_S3_SECRET_ACCESS_KEY`
  - Run then sends `If-None-Match: *` twice, and a stale and a right `If-Match` on `PUT` and `DELETE`, on an unversioned and a versioned bucket
- Phase [07] slice [09] -> B2 as the daily pass's target: `Content-MD5` on `UploadPart` into a locked bucket, and B2's composite `ETag`
- Phase [07] slice [13] -> A 3-part copy from SeaweedFS into R2 keeping its `ETag`, presigned by `rusty-s3`, and `Date` correcting each clock
- Phase [07] slice [13] -> RustFS 1.0.6 as source and target: `partNumber` reads, the composite `ETag`, byte-order listing, and `BadDigest`
- Phase [07] slice [13] -> SeaweedFS with `WEED_S3_SSE_KEK` set giving a single-part SSE-S3 object its MD5 as `ETag`
- Phase [07] slice [13] -> Passes over a bucket of 10,000 objects under writes, each converging pass's length and the fenced pass
- Phase [07] slice [13] -> Writes held under PgBouncer `PAUSE` through a restart and through `pg_upgrade --swap --jobs 4`
  - Run of pgbench at 200 transactions a second through PgBouncer 1.26.1, reading the longest latency and the error count
- Phase [O] slice [04] -> Hourly writes of a member instance under the Collector, read by `query_range` at `step=3600` over `postgresql.operations`
- Phase [08] slice [02] -> A release job started by `repository_dispatch` of type `release-<environment>` with the job before it skipped
- Phase [08] slice [12] -> A reviewer self-registered in the preview directory signing in before verifying the address
  - Zitadel with its login UI and the HTTP mail provider, a passkey sign-up, and whether authorization completes before the verify call
- Phase [I] slice [04] -> Mailpit's web interface opening at `search?q=tag:pr-12` through a forward
- Phase [I] slice [06] -> Resend's send call taking a quoted name, RFC 2047 words, a name holding another domain's address, and a `reply_to` list
- Phase [I] slice [06] -> Resend sending from a `+` subaddress of a verified domain, and receiving at one with the subaddress intact
- Phase [I] slice [06] -> `GET /domains` of Resend under a full-access key listing every domain of its team, which the shared-team row reads
- Phase [I] slice [07] -> Zitadel under `ZITADEL_WEBAUTHNNAME` and the OTP issuer, read in a passkey's `rp.name` and a TOTP URI's issuer
- Phase [10] -> R2 taking a lock rule of `Indefinite` and one of `Age` 3653 days, `max_age_seconds` 315619200, each put and read back
- Phase [10] -> R2 aborting an unfinished upload to an absent key under an `Indefinite` rule, and its lifecycle abort rule removing one
- Phase [10] -> A token scoped to one R2 bucket through `cloudflare_account_token` refused `PUT …/lock`
- Phase [10] -> Fastly's free allowance on fastly.com, bunny.net's Load Balancer out of preview, and Google's load balancer client mTLS, each read
- Phase [10] -> A scraped Neon compute still suspending after five idle minutes, read by `current_state` before each scrape
- Phase [10] -> Neon's Free plan taking `settings.maintenance_window` by `PATCH /projects/{id}`, read back by the next `GET`
- Phase [10] -> Aiven's window length, by `avn service update --maintenance-dow` and every maintenance field `avn service get` reads
- Phase [10] -> `lift` at Neon, where `pg_locks` must show a pooled backend's fast-path `ROW EXCLUSIVE`
  - One `lift` pair on a free project while a second session holds a send open, the second `lift` false until it commits
- Phase [10] -> `neon_superuser` setting `CONNECTION LIMIT`, by `CREATE ROLE r LOGIN CONNECTION LIMIT 6` and 10 pooled clients
- Phase [10] -> Stalwart taking the relay's SMTP submission of a name outside ASCII, its raw header read at a receiving Mailpit
- Phase [10] -> Split and park into a derived ClickHouse table: 1,000 entries holding 3 non-object payloads, the mover killed mid-split
  - Expected: 997 rows of distinct positions, 3 parked entries naming their positions, and the same tokens on replay
- Phase [10] -> The derived-to-stated switch over 1,000,000 rows at `max_insert_block_size` 1,000, killed once mid-copy and rerun under its token
- Phase [10] -> ClickHouse Cloud's SharedMergeTree deduplicating under `insert_deduplication_token`, in a table and a `Null`-fed view target
- Phase [10] -> ClickHouse's server-level `non_replicated_deduplication_window` from `config.d`, read in `system.merge_tree_settings`
- Phase [11] -> An ECR token past 12 hours, by a workload from ECR rescheduled 13 hours after its apply
- Phase [11] -> An own job on a K3s node reaching the SeaweedFS StatefulSet's Service by its ClusterIP
- Phase [11] -> Traefik's Gateway provider on K3s taking `TLSRoute` in `Terminate` and frontend validation by `caCertificateRefs`
- Phase [11] -> Traefik's Gateway provider on K3s setting `If-None-Match: *` by `RequestHeaderModifier` on a `PUT` matched by method
  - Beside a longer unlocked prefix rule without it, and K3s's policy controller refusing a pod's own connection to the S3 port
- Phase [11] -> A pod under K3s holding 1048576 for both soft and hard `nofile`
- Phase [11] -> SeaweedFS's growth count over volume servers under `WEED_MASTER_VOLUME_GROWTH_COPY_1=2`
- Phase [W2] slice [01] -> Passes bounded by `work_mem` as Rust in the mover, against counts of 100 and 200,000 over a backlog of 1,000,000 rows
- Phase [W2] slice [02] -> The read window from the handler's rate at 1 ms and 5 ms, its lag, and its single reads after one `SIGKILL`

Order between phases:
- Until the cluster phase, a plan refuses `scheduling: 'cluster'` by name, as it refuses any form a member lacks
- Cluster phase follows single hosts: the model holds `scheduling` and per-form resources from the start, and a late cluster driver is no refactor
