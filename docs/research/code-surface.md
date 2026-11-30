# [CODE_SURFACE]

Inventory of the engine's command line, `crates/cli`, and the hand-written parts of the declaring packages, `packages/javascript/zirbana` and `packages/python/zirbana`, with their manifests. Every line of each file was read at commit `02cb5cc` with the working tree as it stood on 2026-11-29. Generated builders were read only for the kernel calls they make. Crate facts were read in `~/.cargo/registry/src` at the locked version. A row cites `path:line` from the repository root, and a fact the code does not show by itself is marked inferred. The DESIGN sections this scope serves are 03.4 (definition run), 19.6 (tend), 20 (local development), 21 (tests and fixtures), and 26 (commands).

## [01]-[FILES]

| [INDEX] | [PATH]                                                 | [LINES] | [DESIGN]         | [VERDICT] |
| :-----: | :----------------------------------------------------- | ------: | :--------------- | :-------- |
|  [01]   | `crates/cli/Cargo.toml`                                |      55 | ARCH 06.2        | Rebuild   |
|  [02]   | `crates/cli/src/main.rs`                               |     147 | 26.1, 26.4, 26.5 | Keep      |
|  [03]   | `crates/cli/src/commands.rs`                           |      11 | ARCH 06.5        | Keep      |
|  [04]   | `crates/cli/src/error.rs`                              |     466 | 26.5             | Rebuild   |
|  [05]   | `crates/cli/src/host.rs`                               |      88 | 26.3, 19.1       | Rebuild   |
|  [06]   | `crates/cli/src/local.rs`                              |     149 | 26.2, 17, 19.6   | Rebuild   |
|  [07]   | `crates/cli/src/resources.rs`                          |     112 | 05.4             | Rebuild   |
|  [08]   | `crates/cli/src/resources/cargo.rs`                    |      76 | 05.4             | Keep      |
|  [09]   | `crates/cli/src/commands/apply.rs`                     |      85 | 26.3             | Rebuild   |
|  [10]   | `crates/cli/src/commands/emit.rs`                      |     209 | 03.4             | Rebuild   |
|  [11]   | `crates/cli/src/commands/exec.rs`                      |     168 | 20.2             | Rebuild   |
|  [12]   | `crates/cli/src/commands/plan.rs`                      |     142 | 26.2             | Rebuild   |
|  [13]   | `crates/cli/src/commands/probe.rs`                     |      11 | 18.4             | Keep      |
|  [14]   | `crates/cli/src/commands/session.rs`                   |     400 | 20.5, 21.5       | Rebuild   |
|  [15]   | `crates/cli/src/commands/session/fixture.rs`           |     194 | 21.1, 21.3       | Rebuild   |
|  [16]   | `crates/cli/src/commands/tend.rs`                      |     116 | 19.6             | Rebuild   |
|  [17]   | `crates/cli/src/commands/unlock.rs`                    |      25 | 22.4             | Keep      |
|  [18]   | `crates/cli/src/commands/up.rs`                        |     242 | 20.1, 20.3       | Rebuild   |
|  [19]   | `packages/javascript/zirbana/package.json`             |      37 | ARCH 04.3        | Keep      |
|  [20]   | `packages/javascript/zirbana/tsconfig.json`            |      19 | ARCH 07          | Keep      |
|  [21]   | `packages/javascript/zirbana/src/engine.ts`            |      13 | 03.4, ARCH 04.3  | Keep      |
|  [22]   | `packages/javascript/zirbana/src/kernel.ts`            |     113 | 03.3             | Keep      |
|  [23]   | `packages/javascript/zirbana/src/definition.ts`        |      98 | 03.4             | Keep      |
|  [24]   | `packages/javascript/zirbana/src/test.ts`              |     125 | 21.1, 21.2       | Rebuild   |
|  [25]   | `packages/python/zirbana/pyproject.toml`               |      30 | ARCH 04.3        | Keep      |
|  [26]   | `packages/python/zirbana/python/zirbana/__init__.py`   |       9 | 03.3             | Keep      |
|  [27]   | `packages/python/zirbana/python/zirbana/definition.py` |      44 | 03.4             | Keep      |
|  [28]   | `packages/python/zirbana/python/zirbana/_kernel.py`    |     185 | 03.3, 03.4       | Keep      |
|  [29]   | `packages/python/zirbana/python/zirbana/py.typed`      |       0 | ARCH 04.3        | Keep      |
|  [30]   | `packages/python/zirbana/tests/check_refused.py`       |      17 | STANDARD 01 [19] | Keep      |
|  [31]   | `packages/python/zirbana/tests/test_fixtures.py`       |     205 | 03.4             | Rebuild   |

Work of each file:

| [INDEX] | [FILE]             | [DOES]                                                                             |
| :-----: | :----------------- | :--------------------------------------------------------------------------------- |
|  [01]   | `Cargo.toml`       | Manifest of `zirbana-cli`, binary `zirbana`                                        |
|  [02]   | `main.rs`          | Arguments, logging setup, dispatch, exit status                                    |
|  [03]   | `commands.rs`      | Module list of the commands                                                        |
|  [04]   | `error.rs`         | `EngineError`, 34 variants, and a 200-line map of every foreign error to an exit   |
|  [05]   | `host.rs`          | Clap argument groups read from the environment, runtime, processor count, printing |
|  [06]   | `local.rs`         | Helpers of `local`'s plan: guest, Docker reach, steps, pulls, install, daemons     |
|  [07]   | `resources.rs`     | Writes each app's file and its `.gitignore`, records the definition root           |
|  [08]   | `cargo.rs`         | Finds where a Rust app's `backend` module goes through `cargo metadata`            |
|  [09]   | `apply.rs`         | `apply` of `local`, the `Drivers` impl over `drivers`                              |
|  [10]   | `emit.rs`          | Runs the definition, reads both files, decodes, maps refusals to source lines      |
|  [11]   | `exec.rs`          | `exec`: 2 raw pseudo-terminals, signal forwarding, status                          |
|  [12]   | `plan.rs`          | `plan` of `local` and of a named environment                                       |
|  [13]   | `probe.rs`         | Hidden `probe` a unit's `ExecStartPost=` runs                                      |
|  [14]   | `session.rs`       | `session serve` and `session attach`, JSON-RPC over a Unix socket and stdio        |
|  [15]   | `fixture.rs`       | PostgreSQL fixture: find or make the run's server, template, copy, release         |
|  [16]   | `tend.rs`          | `tend`, and the sweep a command runs where no timer runs                           |
|  [17]   | `unlock.rs`        | `unlock` of a unit's lock in the state bucket                                      |
|  [18]   | `up.rs`            | `up`: install, start parts, draw ports, make shares, hold the session label        |
|  [19]   | `package.json`     | Manifest for npm: `bin`, four export paths                                         |
|  [20]   | `tsconfig.json`    | Compiler options of the package                                                    |
|  [21]   | `engine.ts`        | `bin` launcher: `execve` of the platform engine with `ZIRBANA_RUNNER`              |
|  [22]   | `kernel.ts`        | Value and reference model: `written`, `named`, `attach`, `keyed`, `refer`          |
|  [23]   | `definition.ts`    | Runner: imports the definition, writes `document.json` and `written.json`          |
|  [24]   | `test.ts`          | Fixture client: spawns `session attach`, JSON-RPC by hand                          |
|  [25]   | `pyproject.toml`   | `maturin` `bin` package, dev tools, ruff settings                                  |
|  [26]   | `__init__.py`      | Re-exports the generated builders                                                  |
|  [27]   | `definition.py`    | Runner: runs the file as a module of its stem, finds its one backend               |
|  [28]   | `_kernel.py`       | Value and reference model, sites, `stated`                                         |
|  [29]   | `py.typed`         | PEP 561 marker                                                                     |
|  [30]   | `check_refused.py` | Lines `ty` must refuse, each naming its rule                                       |
|  [31]   | `test_fixtures.py` | Runner cases: document, sites, refusals, throws against `python backend.py`        |

Reason for each verdict:

| [INDEX] | [FILE]             | [REASON]                                                                                   |
| :-----: | :----------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | `Cargo.toml`       | 2 dependencies with no reader, `hyper` named for one status type that `http` owns          |
|  [02]   | `main.rs`          | Follows clap, clap-verbosity-flag, sysexits; `Probe` takes its name as bare text           |
|  [03]   | `commands.rs`      | Module lines alone                                                                         |
|  [04]   | `error.rs`         | Exit category of each driver, planner, and store error is decided in the binary            |
|  [05]   | `host.rs`          | One field per vendor token; a name (`unread`) saying the opposite of what it does          |
|  [06]   | `local.rs`         | Grab bag of seven helpers; `changes` drops every error after a first refusal               |
|  [07]   | `resources.rs`     | 3 nested functions and a loop past depth 3; `tsconfig` walk is I/O of a resolver           |
|  [08]   | `cargo.rs`         | `cargo_metadata` does the work; one string normalization                                   |
|  [09]   | `apply.rs`         | Guest lock and environment refusal duplicated with `plan.rs`; named environments a stub    |
|  [10]   | `emit.rs`          | Document's record paths rebuilt by field-name text; only the first refusal gets a site     |
|  [11]   | `exec.rs`          | Behavior sound; nesting 5 deep, a dead branch, OTLP export of lines absent                 |
|  [12]   | `plan.rs`          | One function plans and acts under a `Mode` flag; vendor branches; text compared to decide  |
|  [13]   | `probe.rs`         | One call                                                                                   |
|  [14]   | `session.rs`       | Closest to its DESIGN; nesting 4 deep; every engine failure sent as one opaque `-32603`    |
|  [15]   | `fixture.rs`       | Judges Docker's answers in the binary; duplicates `up`'s server making; PostgreSQL alone   |
|  [16]   | `tend.rs`          | Its lock duplicates `drivers::tried`                                                       |
|  [17]   | `unlock.rs`        | Small; its vendor checks follow `host.rs`                                                  |
|  [18]   | `up.rs`            | Parallel vectors zipped by index; closures 4 deep; share making duplicated in `fixture.rs` |
|  [19]   | `package.json`     | Matches the package table                                                                  |
|  [20]   | `tsconfig.json`    | Erasable syntax, isolated declarations                                                     |
|  [21]   | `engine.ts`        | One call of the host's own `process.execve`                                                |
|  [22]   | `kernel.ts`        | Each step the description names, nothing more                                              |
|  [23]   | `definition.ts`    | Meets every runner rule; one check reads a Node-internal name                              |
|  [24]   | `test.ts`          | Wire types written by hand; every answer read as a relational database                     |
|  [25]   | `pyproject.toml`   | One lint suppression the runner's form needs                                               |
|  [26]   | `__init__.py`      | Export list alone                                                                          |
|  [27]   | `definition.py`    | Meets every runner rule                                                                    |
|  [28]   | `_kernel.py`       | Same steps as the TypeScript kernel in Python's own forms                                  |
|  [29]   | `py.typed`         | Required by type checkers                                                                  |
|  [30]   | `check_refused.py` | Each line fails `ty` if the builders loosen                                                |
|  [31]   | `test_fixtures.py` | Real oracles; its name says fixtures, the product's word for a test part, of runner cases  |

Counts: 16 keep, 15 rebuild, 0 delete. No litter is tracked: `dist/`, `*.tsbuildinfo`, `__pycache__`, `.pytest_cache`, and `.ruff_cache` sit untracked under ignore rules.

## [02]-[FINDINGS]

### [02.1]-[MANIFEST_AND_ENTRY]

- `crates/cli/Cargo.toml:23` `bollard-stubs` and `:35` `nutype` have no reader in `crates/cli/src` (each searched by crate path):
  - Binary reads bollard models by field and calls `Label::try_new`, which `nutype` generated in `planner`, so neither names the crate
  - `cargo shear --deny-warnings` should refuse both, so the gate has not passed on this tree
  - Gate state inferred from commit `3525f2a`, "committed whole before the gate runs"
- `crates/cli/Cargo.toml:30` `hyper` is named for `StatusCode` alone (`crates/cli/src/error.rs:8`), which ledger row [37] gives `http` (`Cargo.toml:130`); `hyper` re-exports it
- `crates/cli/src/main.rs:102` `Probe { name: String }` takes a supervisor's job name as bare text where every other name of the binary is a checked `Name`
- `crates/cli/src/main.rs:118` to `:121` map `VerbosityFilter::Error` to `OFF` so `-q` silences every event, as DESIGN 26.4 asks, through clap-verbosity-flag's own `From<VerbosityFilter> for LevelFilter` (`clap-verbosity-flag-3.0.4/src/tracing.rs:8`): sound
- `crates/cli/src/main.rs:140` to `:146` give each clap error its own exit (`use_stderr` → `USAGE`, help → 0) and a failed print its I/O kind: sound

### [02.2]-[ERROR]

- `crates/cli/src/error.rs:214` to `:418` decide the exit status of every variant of `PlanError`, `DriverError`, `StoreError`, and `Unrooted` in one `From<EngineError> for ExitCode`:
  - Each new variant of 3 other crates edits the binary
  - Category (usage, data, unavailable, permission, protocol, temporary) is a fact each error's owner knows when it builds the variant
- `crates/cli/src/error.rs:241` to `:244`, `:296`, and `:377` to `:379` judge HTTP status codes (401 and 403 → `NOPERM`, 404 → `DATAERR`, others → `UNAVAILABLE`) twice over, once for `DriverError::Answered` and once for `StoreError::Answered` and `Cloudflare`
- `crates/cli/src/error.rs:122` to `:192` hold 34 variants, 19 of them built at one named site:
  - `Unbucketed` (`:30`), `Found` (`:36`), `Printed` (`:42`), `Exchange` (`:56`), `Program` (`:66`), `Operation` (`:76`), and `Fact` (`:112`) exist to spell messages
  - One `Operation` with a subject would hold every message of the seven types
- `crates/cli/src/error.rs:126` `File(#[from] io::Error)` is the catch-all every bare `?` on an I/O call lands in:
  - Most I/O failures carry no operation, where `Io { operation }` (`:124`) exists for that purpose
  - `fs-err` gives the path alone
- `crates/cli/src/error.rs:144` `Unplaced` is a refusal of a capability the engine lacks ("this engine does not hold yet"), raised for every named environment at `crates/cli/src/commands/apply.rs:73`
- `crates/cli/src/error.rs:174` to `:177`, `:423` to `:433`: `Bucket`, `Secretless` and `Unbucketed` name Cloudflare and Doppler by their constants
  - Second state-bucket or secret-store vendor edits the binary, against ARCHITECTURE 06.5 rule [03]
- Coined participle or adjective names, where the field names the condition: `Unbucketed`, `Tokenless`, `Filed`, `Unplaced`, `Unfixed`, `Unshared`, `Formless`, `Undrawn`, `Unexposed`, `Secretless`, `Stranger` (an app the definition lacks), `Unheld`, `Unserved`, `Shaped`, `Unmapped`; `Unrooted`, `Rootless`, `Binless` (`crates/cli/src/resources/cargo.rs:23` to `:33`)

### [02.3]-[HOST_AND_LOCAL]

- `crates/cli/src/host.rs:43` to `:48` hold `doppler_token` and `cloudflare_token` as one field per vendor:
  - Variable each provider reads (`doppler::TOKEN`, `cloudflare::TOKEN`) is stated in `providers`
  - One map of the provider variables a plan needs, derived from `providers`, replaces both fields and their readers
  - Readers sit at `crates/cli/src/commands/plan.rs:104` to `:120` and `crates/cli/src/commands/unlock.rs:13` to `:14`
- `crates/cli/src/host.rs:79` `unread` turns a broken pipe into success: the name says "not read", the act is "the reader left"
- `crates/cli/src/host.rs:17` to `:20` select the OS once by `cfg_select!` into a constant, then branch on it at run time:
  - Branches sit in `crates/cli/src/local.rs:36`, `:45`, `:134`, `crates/cli/src/commands/apply.rs:58`, and `crates/cli/src/commands/plan.rs:63`, `:78`
  - Each build compiles the other platform's arms; CLAUDE.md asks for the tool's own switch per platform
- `crates/cli/src/local.rs` holds seven helpers of 3 commands (`needed`, `docker`, `steps`, `pulls`, `install`, `changes`, `agent`) with no concept of their own, the grab-bag form ARCHITECTURE 06.5 rule [06] refuses
- `crates/cli/src/local.rs:125` to `:130` keep only the refusals when the first planning error is `PlanError::Refused` and drop every other error of the `NEVec`, where independent failures accumulate (CLAUDE.md)
- `crates/cli/src/local.rs:99` and `crates/cli/src/commands/session.rs:64` each declare `VERSION` from `CARGO_PKG_VERSION`

### [02.4]-[EMIT_AND_RESOURCES]

- `crates/cli/src/commands/emit.rs:69` to `:95` rebuild the path of each record in the document by spelling its fields as text:
  - Fields spelled: `"environments"`, `"machines"`, `"instances"`, `"containers"`, `"daemons"`, `"routes"`, `"zone"`, `"apps"`
  - Renamed field in `document` breaks site lookup silently; CLAUDE.md asks for compiler-checked members
  - Paths are a fact of the document's own decode, whose `serde_path_to_error` pass in `zirbana_document::decoded` already walks every one
- `crates/cli/src/commands/emit.rs:96` to `:118` map each `Subject` to its holder's record: a judgment over the document's model in the binary, where `document` (pure, tested in `tests`) owns that model
- `crates/cli/src/commands/emit.rs:122` locate a site for `refusals.first()` alone, so a run of many refusals names one source line for all of them
- `crates/cli/src/commands/emit.rs:54` to `:59` `Step` restates `serde_path_to_error::Segment` (`:196` to `:200` convert one to the other), and `written.json` is a list of positional triples (`[[path], file, line]`) whose shape no Rust type states for the runners
- `crates/cli/src/commands/emit.rs:160` to `:172` sweep the whole system temporary folder at every command for `zirbana-<pid>-` folders of dead engines
  - Sweep removes the engine's own leftovers, which `tend` already does for every other leftover (DESIGN 19.6)
- `crates/cli/src/commands/emit.rs:155` to `:158` and `crates/cli/src/commands/emit.rs:22` to `:42` hold TypeScript and Python alone:
  - Folder holding `backend.cs` reads as "no definition" (`crates/cli/src/error.rs:439`)
  - No path takes the document a C# program hands the engine (DESIGN 03.4 row [03])
- `crates/cli/src/resources.rs:27` to `:108` nest `placed` inside `kept`, `tsconfig` inside `placed`, `followed` inside `tsconfig`, and a `while` loop at depth 4 (`:43`)
  - `extends` walk (`:29` to `:54`) is the I/O half of a tsconfig resolver whose other half sits in `zirbana_codegen::typescript::tsconfig`
  - `oxc_resolver`'s tsconfig resolution states that capability (inferred: not in `Cargo.lock`, its member unread)
- `crates/cli/src/resources.rs:22`, `:60`, `crates/cli/src/resources/cargo.rs:43`, `:68` repeat one match of `NotFound | NotADirectory` as absence four times
- `crates/cli/src/resources/cargo.rs:49` compares `name.replace('-', "_") == MODULE`, Cargo's own normalization of a crate name to its library name, written by hand
- `crates/cli/src/resources/cargo.rs:53` lists six `TargetKind`s where a library is any target with a library kind

### [02.5]-[PLAN_AND_APPLY]

- `crates/cli/src/commands/plan.rs:53` to `:98` `local` both plans and acts:
  - Under `Mode::Apply` it sweeps (`:60`), takes the guest lock (`:64`), prints the first half of the plan (`:74`), and starts the guest (`:75`)
  - `crates/cli/src/commands/apply.rs:81` then prints the second half
  - ARCHITECTURE 02.1 keeps planning apart from execution, and both halves are plan phases a planner type should state
- `crates/cli/src/commands/plan.rs:78` to `:86` decide reach from a 3-field tuple of OS, mode, and guest, read again at `:82`; the mode exists for this one function
- `crates/cli/src/commands/plan.rs:46` to `:47` compare text to decide behavior (`word == name.as_ref()`), which STANDARD 01 refuses; the `Name` of `local` is already a typed literal (`:54`)
- `crates/cli/src/commands/plan.rs:63` to `:64` and `crates/cli/src/commands/apply.rs:58` to `:59` take the Mac guest lock by the same 2 lines
- `crates/cli/src/commands/plan.rs:137` and `crates/cli/src/commands/apply.rs:74` build the same `Absent` refusal
- `crates/cli/src/commands/plan.rs:101` to `:130` read Doppler and check R2 by vendor name inside the plan of a named environment
- `crates/cli/src/commands/apply.rs:26` `Here` names the `Drivers` implementation over this computer by an adverb

### [02.6]-[UP_EXEC_TEND]

- `crates/cli/src/commands/up.rs:98` to `:129` build `asks` and `wanting` as 2 vectors over one list of instances, then zip them by position at `:115` and `:178`; `Asked` (`:43`) and `Wanting` (`:51`) are one record per instance split in 2
- `crates/cli/src/commands/up.rs:146` to `:176` and `crates/cli/src/commands/session/fixture.rs:145` to `:154` run the same sequence through `redrawn`:
  - Sequence: draw, port, form, `parts`, and plan
  - `up.rs:192` to `:193` and `fixture.rs:175` run the same `planned` then `carried` of shares
  - `up.rs` and `fixture.rs` differ only in where the record lives (store file or memory)
- `crates/cli/src/commands/up.rs:151` to `:161` nest a closure in `updated`'s closure in `redrawn`'s closure: depth 4
- `crates/cli/src/commands/up.rs:95` to `:96` render a `Project` to text to build a session `Label`, with an `expect` on a production path
- `crates/cli/src/commands/exec.rs:41` to `:70` and `:117` to `:160` nest `select!` in `loop` in `async` in `block_on`: depth 5
- `crates/cli/src/commands/exec.rs:72` refuses an empty command that `crates/cli/src/main.rs:76` (`required = true`) already refuses at parse: a check of the program's own structure
- `crates/cli/src/commands/exec.rs:41` to `:70` relay bytes alone; DESIGN 20.2 has each line exported as an OTLP log record with ANSI escapes removed, and none is
- `crates/cli/src/commands/exec.rs:84` to `:97` open each pseudo-terminal through `rustix::pty`'s five calls and a raw `termios`, ledger row [27]'s crate: sound
- `crates/cli/src/commands/tend.rs:67` to `:83` open and `try_lock` the sweep's lock by hand, which `zirbana_drivers::tried` (`crates/drivers/src/lib.rs:20` to `:32`) already does, inside a `spawn_blocking` a non-blocking lock does not need
- `tend` is a coined command name: Docker says `prune`, Testcontainers' Ryuk reaps, `systemd-tmpfiles` cleans
  - DESIGN names it throughout, so the rename is an owner's call (naming finding)

### [02.7]-[SESSION_AND_FIXTURE]

- `crates/cli/src/commands/session.rs` matches DESIGN 20.5 line by line:
  - Version-keyed socket and locks (`:151`, `:231`, `:307`), `setsid` first (`:150`), open-file limit raised (`:159` to `:161`)
  - One start line (`:176`), shared then exclusive socket lock (`:308` to `:317`), 5-second start wait (`:300`)
  - `-32007` and `-32700` refusals (`:122` to `:128`), and one wake instant from `Counts::next` (`:234`)
- `crates/cli/src/commands/session.rs:147` sends every engine failure as `-32603` with its report as message
  - Client cannot tell an unfixed category from a stopped Docker; the JSON-RPC error's `data` can carry the failure's exit category
- `crates/cli/src/commands/session.rs:196` to `:230` and `:233` to `:272` nest a `match` arm block in `while` in a closure, and an arm in `select!` in `loop`: depth 4
- `crates/cli/src/commands/session.rs:202`, `:383` rebuild the `Framed` after a codec error, since tokio-util's `FramedImpl` answers `None` once after a decoder error (`tokio-util-0.7.20/src/codec/framed_impl.rs:164` to `:169`): sound
- `crates/cli/src/commands/session.rs:48` to `:60` derive `FromStr` on `ServeMethod` and `AttachMethod` to read the wire's method name, the boundary decode of a closed set: sound
- `crates/cli/src/commands/session.rs:93` to `:111` hold the protocol's records (`Hold`, `Release`, `Fixed`) and `crates/cli/src/commands/session/fixture.rs:47` to `:55` its `Asked`, none of which reaches the description or any generated client
- `crates/cli/src/commands/session/fixture.rs:125` to `:142` judge Docker's inspect answers in the binary:
  - Password read by `strip_prefix` of `KEY=` from a container's environment (`:131` to `:133`)
  - Ports read by `strip_suffix("/tcp")` of each binding key (`:134` to `:140`)
  - Second parser of what `zirbana_planner::docker::published` (`crates/planner/src/docker.rs:549`) reads
  - ARCHITECTURE 02.1 puts every judgment of a driver's read in `planner`
- `crates/cli/src/commands/session/fixture.rs:82` to `:91` refuse every category but PostgreSQL, where DESIGN 21.4 promises cache, bucket, queue, and stream fixtures
- `crates/cli/src/commands/session/fixture.rs:95` to `:113` walk the ancestors for a recorded root once per process, as DESIGN 21.5 asks: sound

### [02.8]-[PACKAGES]

- `packages/javascript/zirbana/src/test.ts:12` to `:23` and `:90` to `:109` write the attach protocol's answers and type guards by hand
  - Every other shape a language sees is generated from Rust types (ARCHITECTURE 04.1)
- `packages/javascript/zirbana/src/test.ts:10` and `:120` type every fixture as a relational database and read every answer through `relationalDatabase`, so the client grows a hand edit per category
- `packages/javascript/zirbana/src/test.ts:31` builds each error's message from `reason._tag.toLowerCase()`
- `packages/javascript/zirbana/src/definition.ts:78` decides whether a write is pending by the text `'SimpleWriteWrap'` in `process.getActiveResourcesInfo()`
  - `'SimpleWriteWrap'` is a Node-internal resource name no API documents
  - Inferred: no public member reports a pending write on a handle the definition opened itself
- `packages/javascript/zirbana/src/kernel.ts:53` to `:54` resolve `@zirbana/cli-<platform>-<arch>` as esbuild and Biome resolve theirs: sound
- `packages/javascript/zirbana/src/kernel.ts` and `packages/python/zirbana/python/zirbana/_kernel.py` hold the same six operations in each language, which ARCHITECTURE 04.1 states as the kernel's cost per language: sound
- `packages/python/zirbana/python/zirbana/definition.py:22` runs the file by `exec(compile(...))` under the `S102` and `BLE001` suppressions of `packages/python/zirbana/pyproject.toml:30`
  - `importlib.util.spec_from_file_location` with `exec_module` runs a file as a module of its stem with no `exec` (inferred, untried)
  - Its cost: import-machinery frames the report must drop to read as `python backend.py` does
- `packages/python/zirbana/python/zirbana/_kernel.py:95` to `:100` write an English disjunction by hand, which TypeScript takes from `Intl.ListFormat` (`kernel.ts:28`); Python's standard library holds none: sound
- `packages/python/zirbana/python/zirbana/_kernel.py:36` to `:37` walk the whole stack at each builder call; cost unmeasured
- `packages/python/zirbana/tests/test_fixtures.py` tests the definition runner (document, sites, refusals, throws)
  - Each case runs against an exact document or `python backend.py`'s own output: real oracles under a name that reads as test fixtures
- Python package holds no fixture client and no act calls (DESIGN 21.2 row [02]; ARCHITECTURE 04.2 "Act calls from a declaring package")

## [03]-[PEERS]

| [INDEX] | [PEER]               | [SOURCE]                                                                                      |
| :-----: | :------------------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | Aspire pipelines     | `peers-engine.md` 04.3                                                                        |
|  [02]   | Aspire backchannel   | `peers-engine.md` 05.2 [01], 05.3                                                             |
|  [03]   | Aspire `agent mcp`   | `peers-engine.md` 05.3                                                                        |
|  [04]   | Aspire lifetimes     | `peers-work.md` 04.2 [13]                                                                     |
|  [05]   | Pulumi language host | `peers-engine.md` 01.2 [02], 01.3                                                             |
|  [06]   | Pulumi Node runner   | `peers-engine.md` 01.3 (`sdk/nodejs/runtime`)                                                 |
|  [07]   | Pulumi Automation    | `peers-engine.md` 06 [04]                                                                     |
|  [08]   | Dagger sessions      | `peers-engine.md` 01.2 [03], 01.3                                                             |
|  [09]   | Dagger provisioning  | `dagger/dagger` `cmd/dagger/session.go`, `sdk/typescript/src/provisioning` (inferred, unread) |
|  [10]   | Testcontainers, Ryuk | `peers-work.md` 04.2 [01], [02], 04.3                                                         |
|  [11]   | `agent-sandbox`      | `peers-work.md` 04.3                                                                          |
|  [12]   | Encore daemon        | `peers-engine.md` 04.2 [02], 05.2 [06]                                                        |

Take of each peer:
- Aspire pipelines: Deployment as a graph of named steps one command runs alone
  - Guest phase and container phase of `local` as planner steps, not a `Mode` flag
- Aspire backchannel: Running `up` answers its parts' state and logs over a socket, so `logs`, `connect`, and MCP read the running local parts
- Aspire `agent mcp`: Same binary serves MCP over stdio and writes each agent's config, through `rmcp` over the line codec `session.rs` already speaks
- Aspire lifetimes: Session lifetime by default and persistent by call, which `up`'s ephemeral container over a kept volume already is
- Pulumi language host: Stated contract per runtime (Pulumi's `LanguageRuntime` in `proto/pulumi`)
  - Runner's files and statuses as Rust types the description publishes
- Pulumi Node runner: First user frame as a record's site (taken)
  - How its run wrapper drains output before exit, read against `'SimpleWriteWrap'`
- Pulumi Automation: Program drives the engine as a library: the act calls the packages owe
- Dagger sessions: Generated client from the engine's own schema
  - Attach protocol's records join the description and each kernel's client is generated
- Dagger provisioning: SDK spawns a version-matched engine child that answers one line, then holds the session
  - Session held until its input closes, as `session attach` does
- Testcontainers, Ryuk: Label filter, prune after the last close and a wait (taken)
  - Typed port map read from inspect once, in place of 2 hand parsers
- `agent-sandbox`: Warm pools: a run's fixture server started before its first request
- Encore daemon: Local parts per app and namespace from production's declarations, and MCP over them from the CLI's daemon

Files each peer's take changes:

| [INDEX] | [PEER]               | [CHANGES]                                   |
| :-----: | :------------------- | :------------------------------------------ |
|  [01]   | Aspire pipelines     | `plan.rs`, `apply.rs`, `local.rs`           |
|  [02]   | Aspire backchannel   | `up.rs`, `session.rs`                       |
|  [03]   | Aspire `agent mcp`   | `main.rs`, a command file per act           |
|  [04]   | Aspire lifetimes     | `up.rs`, kept                               |
|  [05]   | Pulumi language host | `emit.rs`, `definition.ts`, `definition.py` |
|  [06]   | Pulumi Node runner   | `definition.ts`                             |
|  [07]   | Pulumi Automation    | `test.ts`, a Python client                  |
|  [08]   | Dagger sessions      | `session.rs`, `fixture.rs`, `test.ts`       |
|  [09]   | Dagger provisioning  | `test.ts`, kept form                        |
|  [10]   | Testcontainers, Ryuk | `fixture.rs`, `planner/src/docker.rs`       |
|  [11]   | `agent-sandbox`      | `fixture.rs`                                |
|  [12]   | Encore daemon        | `up.rs`, `exec.rs`                          |

## [04]-[GAPS]

What DESIGN promises that this scope lacks:

| [INDEX] | [PROMISE]                                                                                   |
| :-----: | :------------------------------------------------------------------------------------------ |
|  [01]   | `generate`, `connect`, `logs`, `sandbox`, `delete`, `rollback`, `restore`, `ci`             |
|  [02]   | `apply` of a named environment                                                              |
|  [03]   | Operations served as MCP tools                                                              |
|  [04]   | C# definition, `dotnet backend.cs <command>` handing the engine its document                |
|  [05]   | Each `exec` line exported as one OTLP log record                                            |
|  [06]   | `exec` on a machine, an instance, or a container                                            |
|  [07]   | Fixtures of cache, bucket, queue, and stream, and a queue fixture naming its test's copy    |
|  [08]   | Python fixture client, `with fixture(...)` yielding the app's record class                  |
|  [09]   | Act calls from each declaring package, the engine started with arguments and JSON read back |
|  [10]   | Sites of every refusal of one run                                                           |

Standing of each promise:

| [INDEX] | [DESIGN]      | [STANDING]                                                    |
| :-----: | :------------ | :------------------------------------------------------------ |
|  [01]   | 26.1          | Absent: 8 of 16 commands                                      |
|  [02]   | 26.3          | Refused as `Unplaced` (`crates/cli/src/commands/apply.rs:73`) |
|  [03]   | ARCH 04.2, 07 | Absent, `rmcp` not in `Cargo.lock`                            |
|  [04]   | 03.4 row [03] | No language, no input path                                    |
|  [05]   | 20.2          | Raw relay alone                                               |
|  [06]   | 20.2          | This computer alone                                           |
|  [07]   | 21.4          | Refused as `Unfixed`                                          |
|  [08]   | 21.2 row [02] | Absent                                                        |
|  [09]   | ARCH 04.2     | Absent in both packages                                       |
|  [10]   | 03.4          | First refusal alone                                           |

DESIGN itself disagrees on one point: 19.6 says `emit` reads no engine folder, and 05.4 has every command that starts from a definition, `emit` among them, write `roots/<digest>` into it (`crates/cli/src/resources.rs:103` to `:106`).

## [05]-[JUDGMENT]

Rebuild in place, not a rewrite. The behavior is the strongest part: the session process, the attach relay, `exec`'s terminals and signals, the runners in both languages, and the exit statuses each follow their DESIGN section closely, and `tests/src/commands` and `live-tests` hold them from outside the binary, so a rebuild keeps a specification that already runs. The faults are of placement and shape, each fixable file by file:
- Judgments sit in the binary that belong to their owners: exit categories in `error.rs`, the document's record paths in `emit.rs`, Docker answers in `fixture.rs`
- One orchestration is written twice (`up.rs` and `fixture.rs`), one plan is split by a mode flag across `plan.rs` and `apply.rs`, and `local.rs` is a helper bag
- Vendor names reach `host.rs`, `error.rs`, `plan.rs`, and `unlock.rs`
- Closures and loops nest 4 or 5 deep in `up.rs`, `exec.rs`, `session.rs`, and `resources.rs`
- Attach protocol is the one language surface written by hand in each client, where every other is generated

Half of DESIGN 26.1's commands, MCP, named-environment apply, C# definitions, and 3 of 4 fixture categories do not exist yet, so the rebuild also sets the shape they join: a planner-stated step graph for `plan` and `apply`, error categories owned by each error, and the session protocol in the description.
