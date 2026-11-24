# [STANDARD]

How Rust is written in this repository, and how work on it is ordered. `ARCHITECTURE.md` states the crates and what each holds, and this file states what code inside them must be, which check holds each rule, which external crate owns each concern, and in which lanes work moves. The `rust:coding` skill is the rule of each line of Rust, the `code:refactor` skill the rule of each rebuild, and the `code:test` skill the rule of each test: this file repeats none of them and adds what is particular to this repository.

## [01]-[GATE]

One command runs every check, and a change lands only when it passes: `mise run gate`.

| [INDEX] | [CHECK]                                             | [HOLDS]                                                                                             | [STATED_IN]                               |
| :-----: | :-------------------------------------------------- | :-------------------------------------------------------------------------------------------------- | :---------------------------------------- |
|  [01]   | `cargo fmt --all --check`                           | One layout: width 200, style edition 2027, imports grouped by module                                | `rustfmt.toml`                            |
|  [02]   | `cargo clippy --workspace --all-features`           | `warnings`, `all`, `pedantic`, `nursery`, and `cargo` at deny, with the restriction lints named     | `Cargo.toml`, `[workspace.lints]`         |
|  [03]   | The same run                                        | Calls and types this repository refuses by name, each with the member that replaces it              | `clippy.toml`                             |
|  [04]   | `cargo dylint --all`                                | Duplicate bodies and types, discarded and stringified errors, detached tasks, blocking calls        | Rasm `tools/dylint`, read by Git          |
|  [05]   | `cargo doc --workspace --all-features`              | Every crate documents itself, with no broken link and no undocumented crate root                    | `Cargo.toml`, `[workspace.lints.rustdoc]` |
|  [06]   | `cargo deny check`                                  | Which crate may name which dependency, crates refused outright, licenses, and sources               | `deny.toml`                               |
|  [07]   | `cargo xtask check`                                 | `zirbana.schema.json`, generated builders, and the version of each manifest match the Rust types    | `xtask`                                   |
|  [08]   | `pnpm exec tsc --build tests/fixtures`              | Every definition of a golden document type-checks against the built declaring package               | `tests/fixtures/tsconfig.json`            |
|  [09]   | `uv run --directory packages/python/zirbana pytest` | Every Python definition prints its golden document, and `ty` passes the package and each definition | `packages/python/zirbana/tests`           |
|  [10]   | `cargo nextest run --workspace`                     | Every test, with a leak and a slow limit                                                            | `.config/nextest.toml`                    |
|  [11]   | The census, a test of that same run                 | What each crate holds: files, lines, types, variants, functions, `pub` markers, dependencies        | `tests/fixtures/census.snap`              |

- The toolchain is one dated nightly in `rust-toolchain.toml`, the date Rasm's lint library builds on, and an update lands in Rasm first
- A crate enables each feature gate it uses at its root, and a gate enters with the code that reads it
- No `allow` attribute exists: a lint that is wrong for one site takes `expect` with its reason, and one wrong for the repository leaves `Cargo.toml` with its reason
- A rule with no check is no rule: a new rule arrives as a lint level, a `clippy.toml` row, a `deny.toml` row, or a test
- The census is a snapshot under `insta`: a change that adds a type, a variant, or a `pub` marker changes that file, and a review reads the change as a number
- A census change is written by running the census test under `INSTA_UPDATE=always` in the commit that causes it, never apart from it, and no pending snapshot is left on disk
- A second version of one crate fails `cargo deny`, and an older release a dependency's macros pin is one `skip` row with its reason

## [02]-[CODE]

Rules particular to this repository. Each follows from `BRIEF.md` or `ARCHITECTURE.md`, and the skills hold everything else.

| [INDEX] | [RULE]                                                                                                                                                                                         | [KEEPS_OUT]                                            |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | A type enters with the consumer that reads it, in the commit that adds that consumer                                                                                                           | Types written ahead of use                             |
|  [02]   | A shape a consumer states is one type in `types`, `catalog`, `providers`, or `document`, and no second type restates it, and a stage's output is a type of its own where its guarantees differ | A wire type beside a domain type beside a builder type |
|  [03]   | A function that only forwards to a member of an external crate is removed, and its callers call that member                                                                                    | Wrappers                                               |
|  [04]   | A refusal is one variant naming its subject (part, option, form, field, supervisor), built where the rule is tested                                                                            | Refusals as text, and a second error per stage         |
|  [05]   | Values that follow a rule are computed, and a table holds only what no rule derives                                                                                                            | Branches per member, per supervisor, per language      |
|  [06]   | What differs per member, per form, per supervisor, or per language is data one function reads                                                                                                  | One function per case                                  |
|  [07]   | `types`, `document`, `resolver`, `planner`, `catalog`, `providers`, and `codegen` read no clock, file, socket, or variable                                                                     | Rules that need a machine to test                      |
|  [08]   | The planner takes observed state as a value, and a driver is the one thing that observes                                                                                                       | A planner with a driver inside                         |
|  [09]   | A byte stream is passed as a stream: an archive, a log, a layer, a query result                                                                                                                | Whole content held in memory                           |
|  [10]   | Every concurrent call takes its bound from its caller as `NonZero`                                                                                                                             | Unbounded fan-out against a machine or a vendor        |
|  [11]   | Hashed bytes come from the RFC 8785 canonicalizer, and order that reaches a plan or a hash comes from an ordered map                                                                           | A hash that differs between two builds of the engine   |
|  [12]   | A catalog member is one file until its second form, and a file is split by what it holds past about 400 lines                                                                                  | Folders of one-line files                              |
|  [13]   | A function past about 60 lines or a line past 150 columns is growth a pass must justify, of the rank of a new type                                                                             | Reduction by compression                               |

## [03]-[LEDGER]

One external crate owns each concern. A row is in use once a manifest names it, and a named row is read at its pinned release, its source included, before the phase that first uses it writes code.

| [INDEX] | [CONCERN]                                                      | [OWNER]                                                           | [STANDING]                                                                                     |
| :-----: | :------------------------------------------------------------- | :---------------------------------------------------------------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | Errors                                                         | `thiserror`                                                       | In use                                                                                         |
|  [02]   | Wire encode and decode, with field paths                       | `serde`, `serde_json`, `serde_path_to_error`                      | In use                                                                                         |
|  [03]   | Snapshots, and cases as rows                                   | `insta`, `rstest`                                                 | In use                                                                                         |
|  [04]   | Rust source as a syntax tree                                   | `syn`                                                             | In use, in tests                                                                               |
|  [05]   | Workspace members as Cargo resolves                            | `cargo_metadata`                                                  | In use, in tests                                                                               |
|  [06]   | File calls, and walks under ignore files                       | `fs-err`, `ignore`                                                | In use, in tests                                                                               |
|  [07]   | Words of a fieldless enum                                      | `derive_more`                                                     | In use                                                                                         |
|  [08]   | Checked names and identifiers                                  | `nutype`                                                          | In use, and an identity is `Id<KIND>` of `types`: `newtype-uuid` wraps a UUID alone            |
|  [09]   | Time, durations, cron, sizes                                   | `jiff`, `croner`, `bytesize`                                      | In use                                                                                         |
|  [10]   | Schema of the interface description                            | `schemars`                                                        | In use                                                                                         |
|  [11]   | Arguments and exit status                                      | `clap`, `sysexits`                                                | In use                                                                                         |
|  [12]   | Variable names from keys                                       | `heck`                                                            | In use                                                                                         |
|  [13]   | Generated cases                                                | `proptest`                                                        | In use                                                                                         |
|  [14]   | Docker Engine API                                              | `bollard`                                                         | Named, phase 5: 0.21.1 sends no API version, fixed on its unreleased main branch               |
|  [15]   | Hashed bytes of a Docker object                                | `serde_jcs`                                                       | Named, phase 5, with trial [02]: `serde_json_canonicalizer` casts every integer to `f64`       |
|  [16]   | Property lists of launchd                                      | `quick-xml`'s writer                                              | Named, phase 5: `plist` requires `time`, which the bans refuse                                 |
|  [17]   | Session process on a Unix socket                               | `jsonrpsee-types` over a `tokio-util` codec                       | Named, phase 5: `jsonrpsee` has no Unix socket transport                                       |
|  [18]   | Async runtime, tasks, streams                                  | `tokio`, `tokio-util`, `futures`                                  | Named, phase 5                                                                                 |
|  [19]   | PostgreSQL queue store, and PostgreSQL shares of the engine    | pgmq as an extension, and SQL of the worker's own, through `sqlx` | Named, worker track and phase 6: the `pgmq` crate needs `chrono` and a license the bans refuse |
|  [20]   | Valkey stream store, and Valkey shares of the engine           | `redis` at its release candidate                                  | Named, worker track and phase 6: `fred` was last released 2025-02-27 and types no `IFEQ`       |
|  [21]   | Retry schedules                                                | None: a closed form in `worker`                                   | In use: `backon` steps an iterator through an `f32` factor                                     |
|  [22]   | Node, Python, and C# bindings                                  | `napi`, `pyo3`, `csbindgen`                                       | Named, worker track                                                                            |
|  [23]   | SSH and SFTP                                                   | `russh`, `russh-sftp`                                             | Named, phase 7                                                                                 |
|  [24]   | Bucket, and the lock of a unit                                 | `object_store`, `PutMode::Create`                                 | Named, phase 7, with trial [04]                                                                |
|  [25]   | Stored state under the root key                                | `age`                                                             | Named, phase 7, not yet read                                                                   |
|  [26]   | Git snapshot                                                   | `gix`, with the `git` program behind it                           | Named, phase 7: research lists "tree from index" as not done                                   |
|  [27]   | MCP                                                            | `rmcp`                                                            | Named, phase 9, the stateless revision not yet confirmed                                       |
|  [28]   | Kubernetes                                                     | `kube`                                                            | Named, phase 11                                                                                |
|  [29]   | Terraform JSON                                                 | None found: `serde` records of what `providers` writes            | Named, phase 7                                                                                 |
|  [30]   | Source text of each generated language                         | `genco`                                                           | In use                                                                                         |
|  [31]   | Lists of at least one item, and every refusal of a pass joined | `nonempty-collections`                                            | In use                                                                                         |
|  [32]   | Field conversions, and maps that refuse a repeated key         | `serde_with`                                                      | In use                                                                                         |
|  [33]   | Temporary folders, and running the built binary in tests       | `tempfile`, `assert_cmd`                                          | Named                                                                                          |
|  [34]   | Digest of hashed bytes                                         | `sha2`                                                            | Named, phase 5                                                                                 |
|  [35]   | HTTP/1 of the Docker transport and of a daemon's probe         | `hyper`, `hyper-util`                                             | Named, phase 5: both sit in `bollard`'s tree                                                   |
|  [36]   | Processes and memory of this computer                          | `sysinfo`                                                         | Named, phase 5: a process's start time and the host's memory                                   |
|  [37]   | Hex text of a digest                                           | `hex`                                                             | Named, phase 5: in `bollard`'s tree                                                            |
|  [38]   | Sessions, process groups, and file locks of the host           | `rustix`                                                          | Named, phase 5: in the lockfile through `tempfile`                                             |

- Every row of `[workspace.dependencies]` states `default-features = false` and each feature every member reads, and a member states on its own row a feature it alone reads
- One crate per concern: a second HTTP client, TLS stack, time crate, or JSON crate is refused in `deny.toml` when its first owner enters
- Code that restates a member of a ledger crate is a defect of the same rank as a failing test
- A concern with no row is raised before code is written, and its owner is read first

## [04]-[PERFORMANCE]

- Two profiles exist: `release` for the bindings a consumer's process loads, which unwind, and `dist` for the engine binary, which aborts
- Both build with one codegen unit, full link-time optimization, and stripped symbols
- npm, PyPI, and NuGet packages include the engine binary, and its size is a cost of every consumer: no dependency enters for one call a ledger crate already makes
- Static musl builds take an allocator of their own, chosen with the first measurement of the engine under load
- A measurement decides each choice above a default: `cargo build --timings`, `cargo bloat`, `cargo llvm-lines`, and `-Zprint-type-sizes`
- Binary size and build time join the census once the engine has a first command, where a count is stable across computers

## [05]-[LANES]

Work moves in three lanes, each one phase behind the next, and code is rebuilt while it is small and never while it is being written:

```mermaid
flowchart LR
    front["Front: build phase N"] -->|phase N lands| rebuild["Rebuild: phase N-1"]
    rebuild -->|rebuild lands| deepen["Deepen: phase N-2"]
    front -.->|one owner per file| rebuild
    rebuild -.->|one owner per file| deepen
```

| [INDEX] | [LANE]  | [DOES]                                                                                                                             | [ENDS_WITH]                                               |
| :-----: | :------ | :--------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------- |
|  [01]   | Front   | Derive: read the ledger crate at its pinned release, then a failing test, then the smallest code that passes it                    | A green gate, and a census that grew                      |
|  [02]   | Rebuild | Rewrites one landed phase against `rust:coding` and `code:refactor`: remove, merge, turn cases into data, replace code by a member | A green gate, and a census that fell                      |
|  [03]   | Deepen  | Takes one stated weakness of one rebuilt phase: a naive algorithm, a shallow shape, an allocation, a missing refusal               | A green gate, a new test or measurement, a census at rest |

- A phase is front work once, rebuild work once, and deepen work as often as a weakness is named
- A lane owns a file while it works: rebuild opens no file the front lane has open, and waits for the phase to land
- The rebuild is done by a reader that did not write the phase, given the code and the two skills and never the author's reasons
- Agents work in three groups in one checkout, each owning named files: one per slice that can run, five Opus agents and five `agy` runs behind them, and two or three researchers
- The session that directs them runs the gate and commits each lane
- Each kind of task has one brief under `.claude/briefs`, sent unchanged with its target appended, as `CLAUDE.md` section 03 lists
- Tests of a slice are written ahead of its code, from the specs and unwired, while the slice before it is built
- After its rebuild a file takes review and landing passes while a pass still lands a fault or a reduction, and a file a pass leaves unchanged waits until it changes
- When a phase's front lane lands, one agent corrects the prose of every document under `writing:prose`, adding nothing
- A rebuild that leaves the census where it was states why in its commit
- Each lane of each phase is one commit when its gate is green, named for its phase and lane (`Phase 01 front: ...`), and loose work beside it is committed with it
- Committing waits on nothing but a green gate: no approval, no batch, and a commit is never held for a later one
- Two rebuilds are whole: rebuild 1 across `types`, `catalog`, and `resolver` after phase 4, and rebuild 2 across `drivers` and catalog forms after phase 6
- Every phase is test-first: a golden document or a live test fails, then passes
- A trial is a case of `live-tests` over the thinnest real module of the crate that will own it, run before the step that needs it

## [06]-[PHASES]

A cell names the lane's standing for that phase: open, landed, or blank, and `git log` holds each lane's commit under its phase and lane.

| [INDEX] | [PHASE]              | [BUILDS]                                                                                                                  | [FRONT]                                                               | [REBUILD]                                 | [DEEPEN] |
| :-----: | :------------------- | :------------------------------------------------------------------------------------------------------------------------ | :-------------------------------------------------------------------- | :---------------------------------------- | :------- |
|  [00]   | Wall                 | Toolchain, lints, bans, the gate, the census, one worker crate, members as one file                                       | Landed                                                                | Landed                                    |          |
|  [01]   | Kernel               | The document envelope, names, the refusal, and decode with each failure at its field                                      | Landed                                                                | Landed                                    |          |
|  [02]   | Description          | The entry point, emit, `zirbana.schema.json`, the TypeScript kernel and builders, Python builders on the same goldens     | Landed                                                                | Landed                                    | 2        |
|  [03]   | Shapes               | Four slices, sketch to types to golden document, with ids and references: container and daemon, app, environment, vendors | Open: container and daemon, app shapes, and crate `document` landed   | Types landed, generator of slice 1 landed | 1        |
|  [04]   | Catalog and resolver | Member interface, four members as data, form choice, placement, refusals                                                  | Open: resolver over `local`, first members, and derived shares landed | Landed for what is built                  |          |
|  [05]   | This computer        | Docker driver, Colima, labels and hash, lifetimes, supervisor, session, `tend`                                            |                                                                       |                                           |          |
|  [06]   | Parts                | PostgreSQL, Valkey, SeaweedFS, shares, `up`, `exec`, fixtures, accessors                                                  |                                                                       |                                           |          |
|  [07]   | One machine          | Step [04] of `ARCHITECTURE.md` section 08                                                                                 |                                                                       |                                           |          |
|  [08]   | Delivery             | Step [05]                                                                                                                 |                                                                       |                                           |          |
|  [09]   | Acts and MCP         | Step [06]                                                                                                                 |                                                                       |                                           |          |
|  [10]   | Breadth              | Step [07]                                                                                                                 |                                                                       |                                           |          |
|  [11]   | Cluster              | Step [08]                                                                                                                 |                                                                       |                                           |          |
|  [W1]   | Worker decisions     | Retry, lease schedule, dead-lettering, cron arithmetic, shutdown order, and the message format                            | Landed                                                                | Slice 1 landed                            | 3        |
|  [W2]   | Worker core          | Poll and complete over the memory store, then PostgreSQL, then Valkey                                                     | Open: the memory store landed                                         |                                           |          |
|  [W3]   | Worker surfaces      | The Rust API, the C interface, and the Node, Python, and .NET bindings                                                    |                                                                       |                                           |          |

- Phases [01] to [04] are step [01] of `ARCHITECTURE.md` section 08, cut narrow because every later phase stands on them
- Phases run in order where one reads another's types, and beside each other everywhere else:
  - The Python builders of phase [02] run beside phase [03], since they read the interface description alone
  - In phase [03] the container and daemon slice lands first and fixes the form of an identity, a tagged shape, and a rule across fields. The app slice and the vendors slice then run beside each other, and the environment slice lands last, since it refers to all of them
  - A slice's builders are generated once its types land, and the next slice's tests are written while it is built
  - In phase [04] the member interface lands first, and members and resolver rules then run beside each other
- No phase of the worker track reads an engine crate: [W1] and the memory store of [W2] run beside phase [03], and its other stores wait for phase [05], since they are tested against real Docker
- A [DEEPEN] cell counts the review and landing passes a phase has taken since its rebuild

## [07]-[RESUME]

`CLAUDE.md` section 01 states what a session reads and runs at its start and after its context is compacted, and section 03 states the team. At each landed lane the session compares what landed with this file and the specs, and corrects a file only where the two differ.

## [08]-[OPEN]

| [INDEX] | [QUESTION]                                                                                                                                                                                                   | [SETTLED_AT]                            |
| :-----: | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------- |
|  [01]   | A license, since crates.io refuses `zirbana-worker` without one, and decision [36] holds none                                                                                                                | Before a first release                  |
|  [03]   | Whether `gix` writes the snapshot, or the `git` program does                                                                                                                                                 | Trial [26], before phase [07]           |
|  [04]   | pgschema refuses a PostgreSQL 19 server at its version check, and no released pgBackRest supports 19.0                                                                                                       | Trials [10] and [11], before phase [07] |
|  [06]   | A snapshot commit's id differs per computer, so a laptop and CI can miss each other's build cache                                                                                                            | Phase [07], with trial [30]             |
|  [21]   | The config hash takes Compose's model and cannot take its bytes, which are Go's `json.Marshal` and not RFC 8785                                                                                              | Trial [02], before phase [05]           |
|  [38]   | `Directory.Build.props` holds the version for .NET and no check reads it, since no ledger crate reads XML                                                                                                    | Phase [W3], with the .NET binding       |
|  [39]   | `after` of a daemon is a list, so a daemon named twice is kept, where a set would refuse the repeat                                                                                                          | Next landing over `local`               |
|  [40]   | Decision [254] of `DESIGN.md` keeps a part's loopback port as a label of its volume, and Docker fixes a volume's labels before a container takes a port                                                      | Phase [06]                              |
|  [41]   | `scope` of `DESIGN.md` section 08.3 still reads `user/<uid>` over SSH, where decision [231] decides the domain by who owns the console                                                                       | Phase [05], with the supervisor driver  |
|  [42]   | Proposals P35 and P38 of the phase 06 draft label an `up` and a fixture's session otherwise than decision [246] of `DESIGN.md` does, and neither is written                                                  | Phase [06]                              |
|  [43]   | `DESIGN.md` section 06.6 lists pg_cron as confirmed for 19 in PGDG, and decision [323] keeps it out of every image                                                                                           | Phase [06]                              |
|  [44]   | A database a consumer names `queue` would collide with the database that holds queues, since a named database's spelling holds no `_`                                                                        | Phase [06]                              |
|  [45]   | Ledger row [25] names `age` for phase 7, and the store's file form now enters at phase 06                                                                                                                    | Phase [06]                              |
|  [46]   | Decision [159] (one form or member builder twice in one list is refused) has no test in either ahead suite, since it needs a refusal the environment slice also uses                                         | Phase [03]                              |
|  [47]   | Whether a domain of one label is a zone, under decision [142]                                                                                                                                                | Phase [03]                              |
|  [48]   | A zone repeated in `zones` has no refusal, since `Refusal::Repeated` takes a kind and no zone kind exists                                                                                                    | Phase [03]                              |
|  [49]   | The values `visibility` and `merge` of `github.repository` take where a writer states none                                                                                                                   | Phase [07]                              |
|  [50]   | The grammar of a bucket's name for B2 and R2, and of a Doppler project's name                                                                                                                                | Phase [07]                              |
|  [51]   | Hetzner's plan and location names and its rule for a server's name                                                                                                                                           | Phase [07]                              |
|  [52]   | `drivers` may name `types` and `store` alone (ARCHITECTURE 06.3), and the wanted create body takes a container of `document` and the resolver's system, so that edge is added or the function sits elsewhere | Phase [05]                              |
|  [53]   | Whether a container's `command` becomes Docker's `Cmd` or its `Entrypoint`                                                                                                                                   | Phase [05]                              |
|  [54]   | How a stop signal is spelled to Docker, and whether the default `TERM` is written                                                                                                                            | Phase [05]                              |
|  [55]   | Whether an empty variable map is absent or an empty list in the create body, which changes every bare container's hash                                                                                       | Phase [05]                              |
|  [56]   | Whether the network alias sits in the create body, and so in the hash, or is set by a later connect                                                                                                          | Phase [05]                              |
|  [57]   | Whether a stable container holds a lifetime label, the name label of a network, and whether a network is wanted where no container is                                                                        | Phase [05]                              |
|  [58]   | What `{ tcp }`, `{ http }`, or no `ready` writes for a health check: nothing, or the image's own check disabled                                                                                              | Phase [05]                              |
|  [59]   | Whether Docker's reported zero for a resource differs from an unset wanted value in the comparison for an update in place                                                                                    | Phase [05]                              |
|  [60]   | `restart: 'never'` with a count of attempts passes the resolver, and Docker refuses a retry count outside `on-failure`                                                                                       | Phase [05]                              |
|  [61]   | What a refusal of `serde_jcs` for an integer above 2^53 becomes                                                                                                                                              | Phase [05]                              |
|  [62]   | A held container with the project label and no config-hash label                                                                                                                                             | Phase [05]                              |
|  [63]   | `tests/src/shapes.rs` expects a shape refusal at `local.containers[0].on`, where decision [154] makes it a refusal at check                                                                                  | Phase [03]                              |
|  [64]   | A machine in two environments: one refusal under [141] or a second under [158]                                                                                                                               | Phase [03]                              |
|  [65]   | `instance(queue, ...)`, where a queue has no server of its own ([109], [121])                                                                                                                                | Phase [03]                              |
|  [66]   | A named request in `serves` that no app declares, and a set row for an app `apps` leaves out ([160])                                                                                                         | Phase [03]                              |
|  [67]   | A route to an undeclared process or to an app `apps` leaves out, and the scope of two equal routes across environments ([161])                                                                               | Phase [03]                              |
|  [68]   | Whether the implied `web` process of an app with no `processes` counts as declared for a place or a route                                                                                                    | Phase [03]                              |
|  [69]   | What `servers: []`, `serves: []`, and a set row of no value mean                                                                                                                                             | Phase [03]                              |
|  [70]   | The upper bound of `major`                                                                                                                                                                                   | Phase [03]                              |
|  [71]   | The field a zone value holds its domain under (`id` in both ahead suites), and the field of `doppler.project`                                                                                                | Phase [03]                              |
|  [72]   | The .NET configuration binds `A__B` as a section, and a variable of this product holds one underscore, so no section binds                                                                                   | Phase [06]                              |
|  [73]   | A test in another language than its definition takes a fixture by a key of `needs`, which needs the document where no accessor file holds the part value                                                     | Phase [06]                              |
|  [74]   | `fixture` is promised in every language, and nothing publishes one for Rust                                                                                                                                  | Phase [06]                              |
|  [75]   | `exec` and a running `up` share parts, which needs one session label both hold, where decision [246] labels an `up` by its own process                                                                       | Phase [06]                              |
|  [76]   | The order of keys in a property list, which the byte comparison of decision [235] needs fixed: the goldens use sorted keys, as `plutil` writes                                                               | Phase [05]                              |
|  [77]   | The form of a value in a unit: bare seconds, bytes, `SIGTERM`, and `.service` names in `After=`, as the goldens chose                                                                                        | Phase [05]                              |
|  [78]   | `RestartSec=` and the path of `EnvironmentFile=`, which no line states                                                                                                                                       | Phase [05]                              |
|  [79]   | What `start: 'manual'` writes for `RunAtLoad` and for `[Install]`, and `'login'` under system scope                                                                                                          | Phase [05]                              |
|  [80]   | The name of an uploaded `binary` inside its daemon's folder, and which stage makes a command absolute                                                                                                        | Phase [05]                              |
|  [81]   | Quoting of `ExecStart` arguments and of environment values, and a `PATH` a writer states in `env`                                                                                                            | Phase [05]                              |
|  [82]   | A `stop.within` below one second or in days, a renewal that moves a deadline by exactly 5%, and an expiring time in months                                                                                   | Phase [05]                              |
|  [83]   | An exit status of `launchctl list` other than 0 and 113, and output with neither key                                                                                                                         | Phase [05]                              |
|  [84]   | The engine's folder for system scope on a Mac                                                                                                                                                                | Phase [05]                              |
|  [85]   | A daemon's folder is named `zirbana.<backend>.<environment>.<name>` in section 08.4 and `<identity>` elsewhere, where an identity is `<kind>:<name>` and two backends would collide                          | Phase [05]                              |
|  [86]   | `secrets` of a daemon is a field of section 08.3 that the daemon type does not hold                                                                                                                          | Phase [05]                              |
|  [87]   | The resolver returns `Container` and `Daemon` of `document` with each option filled, where rule [02] of section 02 asks for a type of its own                                                                | Next rebuild of `resolver`              |
|  [88]   | The census counts no function's length and no line's width, so rule [13] of section 02 has no check, and 105 source lines pass 150 columns                                                                   | Next landing over the census            |
|  [89]   | No case of `live-tests` exists, and trials [01], [16], and [17] of `ARCHITECTURE.md` section 09 belong to step [01], which is called landed                                                                  | Before phase [05] code                  |
|  [90]   | `Poll` of `worker` is generic over its id, where `Envelope` holds its id as text                                                                                                                             | Next rebuild of `worker`                |
|  [91]   | Decision [195] gives a build's `env` a role that names a sibling `settings`, and `env` sits inside `source`, which is no sibling of `settings`                                                               | Phase [03]                              |
|  [92]   | Decision [150] prints a process reference, and no role states which builder attaches it or how it rides outside the printed value in each language                                                           | Phase [03]                              |
|  [93]   | The name of the build crate a Rust app's `build.rs` depends on, which decision [55] of `BRIEF.md` and `ARCHITECTURE.md` section 06.1 do not list                                                             | Phase [06]                              |
|  [94]   | The name and place of the module the engine writes for a Python app, how app code under a `src` layout imports it, and what writes the ignore rule that keeps it out of Git                                  | Phase [06]                              |
|  [95]   | The name and place of the `.d.ts` for a TypeScript app under a definition of another language, which command writes it, and how its program takes it in, since every name fails until it does                | Phase [10]                              |
|  [96]   | How the C# build target and a Rust `build.rs` take the document, from a run of the definition on each computer that builds and from the engine inside an image build                                         | Phase [07]                              |
|  [97]   | What a Rust `build.rs` names in `rerun-if-changed` when it takes the document from a run of the definition, since a file it writes under `OUT_DIR` leaves the package dirty on every build                   | Phase [06]                              |
|  [98]   | Whether C# Dev Kit and Rider complete over `obj/Zirbana.g.cs` and rerun the target after the definition changes, and whether rust-analyzer completes over an `include!` of `OUT_DIR`                         | Phase [06]                              |
|  [99]   | What `typeof` over a declaration that imports a whole backend costs the TypeScript checker                                                                                                                   | Phase [06]                              |
| [100]   | Two TypeScript apps in one program merge their `ProcessEnv` into one interface, so code of one reads the other's names unrefused                                                                             | Phase [06]                              |
| [101]   | A misspelled name under `ProcessEnv` is refused only where a `string` is wanted, or at its access under `noPropertyAccessFromIndexSignature`, which a consumer's `tsconfig.json` states                      | Phase [06]                              |
| [102]   | How TypeScript app code passes a queue's or a stream's link to the worker library, since `Variables` types `store` as `string` where a link's `store` is its member's word                                   | Phase [W3]                              |
| [103]   | What a TypeScript fixture returns, since decision [292] of `DESIGN.md` returns the accessor's record and TypeScript app code reads variables, not a record                                                   | Phase [06]                              |
