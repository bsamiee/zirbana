# [PLAN]

Zirbana's phases, what the closed ones built, and every task the current phase owes. Work starts at the tasks whose prerequisites have closed, listed under [02.3].

## [01]-[PHASES]

| [INDEX] | [PHASE]                   | [BUILT]                                                                                    | [STANDING] |
| :-----: | :------------------------ | :----------------------------------------------------------------------------------------- | :--------: |
|  [01]   | [00] Tooling              | Toolchain, lints, bans, gate                                                               |   Closed   |
|  [02]   | [01] Envelope             | Document envelope, names, refusal, decode refusing each field at its path                  |   Closed   |
|  [03]   | [02] Description          | Entry point, `emit`, `zirbana.schema.json`, TypeScript and Python builders                 |   Closed   |
|  [04]   | [03] Shapes               | Container, daemon, app, environment, and vendor shapes with ids and references             |   Closed   |
|  [05]   | [04] Catalog and resolver | Member interface, four members as data, form choice, placement, refusals                   |   Closed   |
|  [06]   | [05] This computer        | Docker driver, Lima guest, labels and hash, lifetimes, supervisor, session process, `tend` |   Closed   |
|  [07]   | [W1] Worker decisions     | Retry, lease schedule, dead-lettering, cron, shutdown order, message format                |   Closed   |
|  [08]   | Rebuild                   | Every doc and code file rebuilt to the settled design, and the whole first-release scope   |  Current   |

Closed phases:
- Phases [00] to [02] built the gate, the document envelope with its names and refusals, and the description every builder and `emit` read
- Phases [03] and [04] built the declaration shapes and the catalog of four members with form choice and placement over machines
- Phase [05] built `local` on this computer: Docker through the socket or a Lima guest, labels and config hash, lifetimes, launchd and systemd units
  - It also built the session process with its PostgreSQL fixture, and `tend`'s sweep
- Phase [W1] built the worker's pure decisions: retries, lease schedule, dead-lettering, cron, shutdown order, and its messages
- Parts, reshape, one machine, observation, delivery, integrations, cluster, regions, GPUs, and worker surfaces fold into the rebuild
  - BRIEF puts the whole scope in the first release, so stage F of the rebuild builds each of them

## [02]-[REBUILD]

Zirbana is the one tool in place of OpenTofu, Pulumi, Alchemy, and Aspire, and runs none of their code. Peers are mined for their approach, vendor APIs and each resource's lifecycle are Zirbana's own Rust work, and every doc and code file is rebuilt to the design `docs/research/foundations.md` settles.

### [02.1]-[RULES]

Each task runs under these rules:
- R1: no agent owns, locks, or fences a file; the conductor reads every diff before its commit and settles overlapping edits there
- R2: each task whose prerequisites closed starts at once, one per agent, as many as the load of Docker, Lima, and BuildKit allows
- R3: each brief names its skills, the files and consumers to read whole, the note entries it closes, its done command, and its hazards
  - Hazards: no shell function named after a command it calls, at most 8 shell or network calls at once, builds and tests in the background
- R4: `pair` takes one `agy` and one `codex` read with a JSON verdict, one fix pass, and the conductor's check of each blocking item
  - Adversaries attack how a ruling is carried out, never whether, and Opus adjudicates a blocking disagreement alone
  - Each read checks names, approach, hand-rolled logic, crate boundaries and public API, manifest and `deny.toml` policy, oracles, litter
  - `conductor` marks a mechanical change, whose diff read is its review, and `owner` a change put through `sazandeh:ask`
- R5: the conductor makes one atomic commit per task with the owner's uncommitted changes beside it, and pushes only on the owner's word
- R6: a research note leaves in the commit of the last task reading it, and session scratch when its task closes
- R7: a test stays only with a real oracle a plausible fault fails, none is added for coverage, and a wait rests on the system's own signal
  - Each changed expectation and snapshot is read against its design row, never against what the code now prints
- R8: docs change only where they are wrong, stale, conflicting, or missing, and the writer names the fault each changed section fixes
- R9: the owner gets only product-shaping choices evidence cannot decide, and a doubt one read or trial settles is settled in place
- R10: a dependency row joins `Cargo.toml` and `deny.toml` in the diff adding its first reader and leaves with its last, `Cargo.lock` beside
- R11: the conductor sets a task's mark (Planned, Implemented, Reviewed, Verified) in that task's commit and moves a landed task to [02.2]
- R12: a crate task reads its inventory, design subject, consumers, peers' approach paths, and note entries, then rebuilds every file
  - Field names, verbs for functions, one root error enum, private modules under one `pub use` list, no nesting past 3, no dead code
  - Kept tests and live cases move into its suite under their need modules, rows cut to one per partition, each snapshot read against DESIGN

Crate tasks (D, W, P, V) are done when `cargo clippy -p <crate> --all-targets -- -D warnings`, `cargo nextest run -p <suite>`, and `cargo insta test -p <suite> --check --unreferenced reject` pass, `cargo deny check` and `cargo shear` are green, its note entries are closed, and its need-module cases pass under their profile.

Sizes: S is one agent under an hour, M one sitting, L a long sitting over a whole crate, doc cluster, or capability. The `[CLOSES]` column names the notes holding entries under the task: F `docs/research/findings.md`, D `docs/research/doc-faults.md`, P `docs/research/path-dispositions.md`.

### [02.2]-[LANDED]

| [INDEX] | [ID] | [WORK]                                                                                            | [RECORD]    |
| :-----: | :--- | :------------------------------------------------------------------------------------------------ | :---------- |
|  [01]   | K1   | Test functions without a real oracle deleted, the 12 intended snapshots accepted                  | `f5fab88`   |
|  [02]   | K2   | `gate:insta` after `gate:tsc` and `gate:uv`, cli manifest rows, caches ignored, missing snapshots | `5f157c0`   |
|  [03]   | K3   | Memories rebuilt, CLAUDE.md states the one-tool product and routes to `code:rebuild`              | `03db2b1`   |
|  [04]   | A1   | Foundations adjudicated, each to one form with the Opus verdict per open point                    | `0be6331`   |
|  [05]   | K6   | `tsconfig` trial: `tsc --showConfig` refuted, `codegen`'s resolution over `jsonc-parser` stays    | Foundations |
|  [06]   | A2   | O1: the workflow file and `actions.lock` are BRIEF's one committed derived output                 | `f802bc9`   |
|  [07]   | A2   | O2: an app is one value in any module; O3: this repository's own workflow returns                 | `f802bc9`   |
|  [08]   | A3   | BRIEF revision: logic across engine, relay, and worker library, supported forms, scope rows       | `f802bc9`   |
|  [09]   | K5   | Snapshots read against DESIGN, timers pointing at `/usr/local/sbin/zirbana`, notes deleted        | `60c7457`   |
|  [10]   | H1   | STANDARD ledger indexes run once each, the pasted `uv sync` row gone                              | `d92042e`   |
|  [11]   | B3   | STANDARD: one gate locally and in CI, pure crates checked over their closure, the ledger          | `d92042e`   |
|  [12]   | B2   | ARCHITECTURE: operation graph, vendor layer, `schemars` bind, crate tree, mirrored suites         | `dbb274a`   |
|  [13]   | A4a  | Capability matrix, scope half: every resource kind the ten companies need                         | `5721bbc`   |
|  [14]   | DS0  | `docs/design/model.md`: operation graph, identities, basis, journal, locks, ownership, terms      | `3096472`   |
|  [15]   | H2   | `clippy.toml` `"OpenTofu"`, the `.vscode` `.scratch` entries, and `.venv/.venv` gone              | `efb98a5`   |
|  [16]   | K7   | Default Cargo locking, `rust-docs-json` and `llvm-tools`, `overflow-checks` on `dist`             | `efb98a5`   |
|  [17]   | H4   | Six `zirbana` keys of `print-disabled gui/<uid>` removed from `disabled.<uid>.plist`              | System      |
|  [18]   | K4   | Findings, doc faults, and path dispositions traced to tasks                                       | Notes       |

### [02.3]-[GRAPH]

Ready now: H3, A4b, A4c, A4d, A5, A6, A7, A8, A9, A10, R1, R2, X1, X4, X5. Each later task starts when its prerequisites close:

```mermaid
flowchart LR
  subgraph NOW[ready now]
    H3; A4b; A4c; A4d; A5; A6; A7; A8; A9; A10; R1; R2; X1; X4; X5
  end
  A4b & A7 --> B1
  B1 --> DS1 & DS2 & DS3 & DS4 & DS5 & DS6 & DS7
  A7 --> DS1; A4d & A8 --> DS4; A4b & A4c & A4d --> DS5
  A7 & A8 & A9 & A10 --> C1 --> C2
  DS1 & DS2 & DS3 & DS4 & DS5 & DS6 & DS7 --> B4
  DS1 & DS2 & DS3 & DS4 & DS5 & DS6 & DS7 & B1 & A6 --> R3
  B4 & R3 --> B5
  C2 --> T1 --> T2
  C2 & T1 & DS1 --> D01
  D01 & DS2 --> D02
  D01 & DS5 --> D03
  D02 & D03 & DS1 --> D04
  D01 & T1 --> D05
  D04 & D05 & DS5 --> D06
  D05 & DS7 --> D07
  D05 & D07 --> D08
  D05 & DS6 --> D09 --> D10
  D09 & D02 & DS7 --> D11
  D01 & DS5 & T1 --> D12
  D12 & D05 --> D13
  D12 & D05 & DS6 --> D14
  D02 & D05 & D09 & DS2 --> D15
  D04 --> D17 --> D18
  DS1 --> D18
  C2 & D17 & X1 --> X2
  X2 & D04 & D18 & T2 --> X3
  A5 & A4b & A4c & A4d & X2 & DS5 --> V1
  V1 & D03 & D07 --> D16
  D06 & D08 & D11 & D13 & D14 & D15 & D16 & D18 --> D19
  D06 & D09 & D15 & DS6 --> D20
  C2 & T1 & DS3 --> W1 --> W2
  D18 & X2 --> P1 & P2
  P1 & P2 & X3 & D19 --> T3
  V1 & D08 --> F111
  D19 & F10 --> F01
  F01 & F111 --> F02
  D06 & D02 --> F03
  D06 & D15 & D18 --> F05
  D20 & F70 --> F06
  D13 & D14 & T2 --> F10
  F111 & F10 --> F11a & F11b & F11c & F11d
  D13 & F10 --> F11e
  F01 & F10 --> F12a
  F12a & F03 --> F12b
  D11 & D19 --> F13
  F01 & F32 --> F14
  D09 & D14 & D19 --> F15
  F11a & D06 --> F16
  F01 & F33 --> F17
  F16 & F32 & F20 --> F18
  D04 & D02 --> F20
  D15 & D16 --> F21
  D20 & P1 & P2 & F100a & F100b --> F22
  F111 & D06 --> F23a & F23b
  D15 & DS2 --> F24
  F20 & D15 --> F25
  F20 --> F26
  F111 & F01 --> F30
  F30 & D07 & D14 --> F31
  D15 & F01 --> F32
  D16 & D13 --> F33
  F30 & F32 --> F34a
  F34a & F111 --> F34b
  F01 & F70 --> F35
  F32 & F90a --> F36
  F10 & F33 --> F37
  F32 & F31 & F20 --> F38
  F20 & F32 & F95a --> F40
  D07 --> F41
  F40 --> F42
  F50 & F40 --> F43
  F10 & D19 --> F50
  F50 & D02 --> F51
  F51 & F95a --> F52a
  F51 & F32 --> F52b
  F50 & F17 --> F52c
  F01 & X5 --> F60
  F14 & F52a & D07 --> F61
  F61 & F80 --> F62a
  F11a & F60 --> F62b
  F61 & F30 & F60 --> F62c
  F71e & F100a & F100b & X5 --> F63
  F20 & D18 --> F64
  W2 --> F70
  F70 & D18 --> F71a
  F71a --> F71b & F71c & F71d
  F71b & F71c & F71d --> F71e
  F70 --> F72
  F01 & D15 --> F80
  F80 & F23a --> F81
  F80 --> F82
  F32 --> F90a
  F10 & F13 --> F90b
  F70 & F30 & D02 --> F95a
  F95a & F30 --> F95b
  F95a --> F95c & F95d & F96
  D18 & T3 --> F100a & F100b
  F17 & F52c --> F102
  F02 & F05 & F06 & F11b & F11c & F11d & F11e & F12b & F15 & F18 & F21 & F22 & F23b & F24 & F25 & F26 --> Z1
  F34b & F35 & F36 & F37 & F38 & F41 & F42 & F43 & F52b & F62a & F62b & F62c & F63 & F64 & F72 & F81 --> Z1
  F82 & F90b & F95b & F95c & F95d & F96 & F102 & D10 & B5 & X3 & X4 & W2 & H3 & R1 & R2 --> Z1
  Z1 --> Z2 --> Z3
```

### [02.4]-[STAGE_A_AND_H]

| [INDEX] | [ID] | [TASK]                                       | [AFTER] | [REVIEW]    | [SIZE] | [MARK]  | [CLOSES] |
| :-----: | :--- | :------------------------------------------- | :------ | :---------- | :----: | :------ | :------- |
|  [01]   | H3   | Toolchain pair and lint rows left            | None    | Pair        |   M    | Planned | F        |
|  [02]   | A4b  | Matrix rows: compute, network, edge, certs   | None    | Pair        |   M    | Planned |          |
|  [03]   | A4c  | Matrix rows: stores and data                 | None    | Pair        |   M    | Planned | F        |
|  [04]   | A4d  | Matrix rows: identity, secrets, integrations | None    | Pair        |   M    | Planned | F        |
|  [05]   | A5   | Vendor generation trial                      | None    | Conductor   |   M    | Planned | F        |
|  [06]   | A6   | BRIEF rows the revision left                 | None    | Pair, owner |   S    | Planned | D        |
|  [07]   | A7   | How a Rust definition runs                   | None    | Pair        |   S    | Planned |          |
|  [08]   | A8   | Directions of `relay`                        | None    | Pair        |   S    | Planned |          |
|  [09]   | A9   | `shares` reaching Docker and loopback ports  | None    | Pair        |   S    | Planned |          |
|  [10]   | A10  | `docker` reaching `limactl`                  | None    | Pair        |   S    | Planned |          |

- H3: Rasm's dylint library rev and its nightly move to Rasm's current pair, and `deprecated_attributes_without_note` joins the lint rows
  - Rules forcing the five-arm `Refusal` discard and `expect` on a saturating `try_from` are rebuilt in Rasm, per CLAUDE.md's checker rule
  - Paths: `rust-toolchain.toml`, `Cargo.toml` `[workspace.metadata.dylint]` and lint rows
  - Done: `mise run gate` is green on the new pair
- A4b: vendor rows of `docs/research/capability-matrix.md` for compute, machines, network, DNS, edge, CDN, and certificates
  - Vendors: DigitalOcean, Hetzner, and the rest the rows need, Cloudflare, Tailscale, AWS, Google, Azure, bunny.net, Fastly
  - Done: each kind row names its spec or SDK operations, its ARM, CloudFormation, or descriptor source, and its recovery evidence
- A4c: matrix rows for Neon, Aiven, ClickHouse Cloud, R2, B2, S3, GCS, Azure Blob, hosted caches and queues; done as A4b
- A4d: matrix rows for Doppler, GitHub, Stripe, Resend, APNs, FCM, model providers, notification vendors; done as A4b
- A5: OpenAPI Generator's async Rust target over trial operations of Cloudflare, DigitalOcean, Stripe, and one ARM provider
  - Filtered by Redocly `filter-in`, on Apple silicon and Linux, with `aws-sdk-cloudcontrol`, `google-cloud-storage`, both musl targets
  - Done: `docs/research/vendor-generation-trial.md` records commands, timings, `cargo deny check` output, and a consumer build with no JVM
- A6: BRIEF's cluster line, its Dagger row, and its Compose row take the settled model
  - Done: each entry of `doc-faults.md` A6 is closed, and the owner approves the diff
- A7: the Rust definition's file, runner, and command, its row of ARCHITECTURE's definition table, and the crate fetching its engine
- A8: which crates `relay` reads and which read it, the engine's deploy of it, and its edges in `deny.toml`
- A9: how `reconciliation/shares` reaches Docker's archive API and loopback ports without reading `docker` or `ssh`
- A10: how `docker` gets `limactl` while pinned downloads sit in `machine`
- A7 to A10 are done when `foundations.md` states one form each with both verdicts, and ARCHITECTURE's directions name it

### [02.5]-[STAGE_R_AND_B]

| [INDEX] | [ID] | [TASK]                                                                | [AFTER]         | [REVIEW]  | [SIZE] | [MARK]  | [CLOSES] |
| :-----: | :--- | :-------------------------------------------------------------------- | :-------------- | :-------- | :----: | :------ | :------- |
|  [01]   | R1   | Research notes no reader holds deleted                                | None            | Conductor |   S    | Planned | P        |
|  [02]   | R2   | Scratch citations stripped from kept notes                            | None            | Conductor |   S    | Planned |          |
|  [03]   | R3   | Research custody check                                                | DS1-DS7, B1, A6 | Conductor |   S    | Planned | P        |
|  [04]   | B1   | SHAPE                                                                 | A4b, A7         | Pair      |   M    | Planned | F, D     |
|  [05]   | B4   | DESIGN closed, README and CLAUDE.md entries                           | DS1-DS7         | Pair      |   S    | Planned | D, P     |
|  [06]   | B5   | Phase notes folded and deleted                                        | B4, R3          | Pair      |   M    | Planned | P        |
|  [07]   | DS1  | `document`, `declaring`, `backend`, `apps`, `app-file`                | B1, A7          | Pair      |   L    | Planned | F, D, P  |
|  [08]   | DS2  | `catalog`, `postgresql`, `valkey`, `object-storage`                   | B1              | Pair      |   L    | Planned | D, P     |
|  [09]   | DS3  | `queues-and-streams`, `worker`                                        | B1              | Pair      |   L    | Planned | F, D, P  |
|  [10]   | DS4  | `integrations`, `observation`, `hardening`                            | B1, A4d, A8     | Pair      |   L    | Planned | F, D, P  |
|  [11]   | DS5  | Vendors, placement, network, machines, cluster, regions, models       | B1, A4b-A4d     | Pair      |   L    | Planned | F, D, P  |
|  [12]   | DS6  | `docker`, `keep-and-lifetimes`, `daemons`, `local`, `fixtures`        | B1              | Pair      |   L    | Planned | F, D     |
|  [13]   | DS7  | `state`, `secrets`, `builds`, `delivery`, `data-movement`, `commands` | B1              | Pair      |   L    | Planned | D, P     |

- R1: delete the notes `path-dispositions.md` R1 lists, stripping their citations from the notes that keep them
  - Done: `rg -l '<note>\.md' docs CLAUDE.md README.md` hits only notes with a fold entry
- R2: strip session scratch citations from `peers-engine`, `peers-network`, `peers-observation`, `peers-work`, and `vendors-audit`
  - Done: `rg -n 'scratchpad|SCRATCH|claude-501' <five notes>` is empty
- R3: no folded note survives; done when the notes left are those `path-dispositions.md` R3 keeps and `rg -n 'scratchpad|/tmp/claude' docs/research` is empty
- B1: SHAPE takes Rust definitions per A7, the matrix's machine vendors, the vendor client's variable names, `each`, `test`, `rollback`, `restore`
  - Also the cluster scheduler placing nodes, `--parallel` bounding each endpoint, and `SCOPES`
  - Done: each `doc-faults.md` B1 entry is closed, and `rg -n 'provider' docs/SHAPE.md` finds no Terraform sense
- B4: delete `docs/DESIGN.md`, point CLAUDE.md's doc table at `docs/design/`, fix README's entries, keep `AGENTS.md` a symlink
  - Done: `test ! -e docs/DESIGN.md`, `test -L AGENTS.md`, and `rg -n 'DESIGN\.md' docs CLAUDE.md README.md` is empty
- B5: confirm each owed row of `phase-06-plan`, `phase-07-plan`, `phase-08-plan`, `phase-w3-plan`, `phases-after-07` sits in a task here
  - Done: the five notes are gone, every task holds its mark, and PLAN cites no tag, decision number, or path of the old crates
- Each DS cluster writes its files of `docs/design/`, fixes its `doc-faults.md` entries, settles its points with its pair, and folds its notes
- DS1 points: the Rust definition's form from A7, `emit` against the engine folder (DESIGN 19.6 and 05.4), Python build backends
  - Also the attach records in the interface description
- DS2 points: search as a category with PostgreSQL's text search, the S3 rows on `aws-sdk-s3`
- DS3 points: `croner` nicknames such as `@daily`, a delivery token per stream entry, the worker's one installer on SQLx's migrator
- DS4 points: Svix or relay outbound, models and notifications as categories or vendor modules, the authorization category, the OTLP crate
  - It writes the foundations [08] owes for the relay and integrations runtime and for observation and hardening, with the pair
- DS5 points: Traefik or Pingora, CoreDNS or `hickory-server`, Kubernetes 1.37's `restart` and `stop.signal` from its own source
- DS6 points: the `tend` name, sandbox isolation, `systemctl cat docker.socket` on a host booted without systemd by trial
  - Also the snapshot gaps: the system timer after `/var/lib/zirbana` goes, `RunAtLoad` of `tend`'s property list, `plan-placed`'s lines
- DS7 points: the `repository` unit, one lock takeover rule, the typed build plan as LLB, and the data movement foundation [08] owes

### [02.6]-[STAGE_X_C_T]

| [INDEX] | [ID] | [TASK]                                        | [AFTER]          | [REVIEW]     | [SIZE] | [MARK]  | [CLOSES] |
| :-----: | :--- | :-------------------------------------------- | :--------------- | :----------- | :----: | :------ | :------- |
|  [01]   | X1   | Generated-output register                     | None             | Pair         |   S    | Planned | F, P     |
|  [02]   | X2   | `xtask` rebuild                               | C2, D17, X1      | Pair         |   M    | Planned | F, P     |
|  [03]   | X3   | Fixture trees                                 | X2, D04, D18, T2 | Pair         |   M    | Planned | F, P     |
|  [04]   | X4   | PostgreSQL 19 member image on amd64 and arm64 | None             | Conductor    |   M    | Planned | F        |
|  [05]   | X5   | This repository's gate and release workflow   | None             | Pair         |   M    | Planned |          |
|  [06]   | C1   | Destination map                               | A7, A8, A9, A10  | Pair (names) |   S    | Planned | F        |
|  [07]   | C2   | Move                                          | C1               | Pair         |   L    | Planned | F, P     |
|  [08]   | T1   | Support crate `zirbana-testing`               | C2               | Pair         |   M    | Planned | F        |
|  [09]   | T2   | Need modules and profiles                     | T1               | Pair         |   M    | Planned | F, P     |
|  [10]   | T3   | Cross-language contract suite                 | P1, P2, X3, D19  | Pair         |   M    | Planned | F        |

- X1: one STANDARD table of output, generator, and source for the outputs `path-dispositions.md` X1 lists, each a `.gitattributes` row
  - Done: `git ls-files -- ':(attr:linguist-generated)'` matches the table
- X2: description bound in process, `zirbana.schema.json` from the derive, an orphan walk over every X1 output, `write` of every version
  - Bump finds pins by symbol with `PLATFORMS` derived, DigitalOcean lists come through its client once V1 lands
  - Reachability and purity of `document`, `codegen`, and `plan` checked over `cargo metadata` in `cargo xtask check`
  - Done: `cargo xtask write && git diff --exit-code` holds, `check` fails on a planted stale or orphan output, a renamed pin still bumps
- X3: app-file snapshots compiled by `tsc`, `ty`, `pyright`, `rustc`, and `dotnet build` in place of `tests/fixtures/resources`
  - `definitions` renamed with D04 and `portfolio`'s `cors`, `Origin`, `versions` dropped, the `live-tests` material trees moved
  - Python fixtures at 3.15, the four fixture lockfiles regenerated by recorded commands, `linux.Dockerfile` pins from `.config/mise.toml`
  - Done: `fd . tests/fixtures/resources` and `rg -n '3\.14' tests` are empty, every app file compiles, `mise run gate` is green
- X4: build the image on a rented amd64 builder, as Colima's QEMU segfaults at `python3.13`, and on arm64, then push both registries
  - `BUILT` of the catalog's PostgreSQL module names amd64 digests of the Dockerfile before pgschema, so every pull builds locally
  - Done: `regctl manifest get ghcr.io/bsamiee/zirbana-postgres:19` and Docker Hub's copy answer `BUILT`, and the image case pulls
- X5: `.github/` holds the gate on each change and the release jobs of this repository, per O3
  - Done: `actionlint` and `zizmor` pass, and a run on a test branch passes the gate
- C1: every crate file's old and new path under ARCHITECTURE's tree from `path-dispositions.md` C2, each crate's concern and edges
  - Done: each of the 166 crate paths appears once, and a planned-edge walk holds no cycle and no pure crate reaching an I/O client
- C2: `git mv` per the map with no `src/`, `[lib] path = "lib.rs"`, `test`, `doctest`, `bench` off, one description per manifest
  - Every path-dependent file follows, with mechanical import rewrites and error splits alone, and no folder for an unbuilt crate
  - Done: `cargo check --workspace --all-targets`, `cargo deny check`, `mise run gate` are green, and `fd -t d '^src$' crates xtask` is empty
- T1: `tests/support`, stable and free of engine crates: one error type for the 23 and 20 per-file enums, homes, the run label and reaper
  - Also the engine through Cargo's artifact edge, one Docker reach, the Lima and Incus stand-ins, served fakes, the `proptest` form
  - Disposable PostgreSQL starts once per run through a nextest setup script filtered to `docker` modules, exporting by `NEXTEST_ENV`
  - Done: `cargo nextest run -p zirbana-testing` passes, `cargo shear` and `cargo dylint` run under the artifact edge
- T2: cases needing a system sit in need modules `docker`, `lima`, `remote`, `account`, and `inside`, with no test package apart
  - Profiles `default`, `hosted-mac`, `remote`, `account`, the `live` overrides joining `default` by module path, `#[ignore]` gone
  - Cases check their prerequisites at start, a missing system fails the case, and the `here::` filter and `sweep` group leave
  - Done: `cargo nextest list -P <profile>` lists each profile's modules, and a run lacking its system fails by name
- T3: the `codegen` suite runs `zirbana emit` over `tests/fixtures/definitions` in each language through `insta::glob!`
  - TypeScript and Python now, C# and Rust as F100a and F100b land
  - Done: every case prints byte-equal `document.json` in each language, and a planted divergence fails naming case and language

### [02.7]-[STAGE_D_V_W_P]

| [INDEX] | [ID] | [TASK]                                  | [AFTER]                                | [REVIEW] | [SIZE] | [MARK]  | [CLOSES] |
| :-----: | :--- | :-------------------------------------- | :------------------------------------- | :------- | :----: | :------ | :------- |
|  [01]   | D01  | Declaration values into `document`      | C2, T1, DS1                            | Pair     |   L    | Planned | F        |
|  [02]   | D02  | Catalog descriptions, pure              | D01, DS2                               | Pair     |   L    | Planned | F        |
|  [03]   | D03  | Vendor declarations of the five vendors | D01, DS5                               | Pair     |   M    | Planned | F        |
|  [04]   | D04  | `document`                              | D02, D03, DS1                          | Pair     |   L    | Planned | F        |
|  [05]   | D05  | `plan` core                             | D01, T1                                | Pair     |   L    | Planned | F        |
|  [06]   | D06  | Resolution and placement                | D04, D05, DS5                          | Pair     |   L    | Planned | F        |
|  [07]   | D07  | `state`                                 | D05, DS7                               | Pair     |   L    | Planned | F        |
|  [08]   | D08  | Apply walk in `deployment`              | D05, D07                               | Pair     |   M    | Planned | F        |
|  [09]   | D09  | `docker` core                           | D05, DS6                               | Pair     |   L    | Planned | F        |
|  [10]   | D10  | `docker` guest, access, context, sweep  | D09                                    | Pair     |   M    | Planned | F        |
|  [11]   | D11  | `image`                                 | D09, D02, DS7                          | Pair     |   L    | Planned | F        |
|  [12]   | D12  | `ssh`                                   | D01, DS5, T1                           | Pair     |   M    | Planned | F        |
|  [13]   | D13  | `machine`                               | D12, D05                               | Pair     |   M    | Planned | F        |
|  [14]   | D14  | `supervisor`                            | D12, D05, DS6                          | Pair     |   L    | Planned | F        |
|  [15]   | D15  | `shares`                                | D02, D05, D09, DS2                     | Pair     |   L    | Planned | F        |
|  [16]   | D16  | `vendors` runtime of the five vendors   | V1, D03, D07                           | Pair     |   M    | Planned | F        |
|  [17]   | D17  | `codegen` description bind              | D04                                    | Pair     |   L    | Planned | F        |
|  [18]   | D18  | `codegen` writers                       | D17, DS1                               | Pair     |   L    | Planned | F        |
|  [19]   | D19  | `cli` and `deployment` commands         | D06, D08, D11, D13, D14, D15, D16, D18 | Pair     |   L    | Planned | F        |
|  [20]   | D20  | `session`, `up`, `exec`, fixtures       | D06, D09, D15, DS6                     | Pair     |   M    | Planned | F        |
|  [21]   | V1   | Vendor client pipeline                  | A5, A4b-A4d, X2, DS5                   | Pair     |   L    | Planned | F        |
|  [22]   | W1   | Worker store                            | C2, T1, DS3                            | Pair     |   L    | Planned | F, P     |
|  [23]   | W2   | Worker runtime                          | W1                                     | Pair     |   L    | Planned | F        |
|  [24]   | P1   | TypeScript package                      | D18, X2                                | Pair     |   M    | Planned | F        |
|  [25]   | P2   | Python package                          | D18, X2                                | Pair     |   M    | Planned | F        |

- D01: `types` into `document`: `identity.rs` split by concept, `Strict`, `role`, `tagged`, registry to `image`, typed `Subject`, `Field`, `Refusal`
  - Moves the identity and keep cases; done when `rg -n 'Field::Window|By::' <crate>` shows no stub word
- D02: one member value per file (PostgreSQL, Valkey, SeaweedFS, RustFS, Traefik), no central `match`, `oci-spec` references, budgets
  - `Property` value type from `codegen`, bases option types; closure readers go to D11; done when no member file holds a `match` table
- D03: forms of DigitalOcean, Cloudflare, Backblaze, Doppler, Tailscale, slots from `document/slots.rs`, one credential variable each
  - Known names as data `bump` refreshes; done when `rg -n 'TF_|terraform' <crate>` is empty
- D04: decode at the one strict boundary, daemon cycles through `petgraph`, keyed lookups, path, limit, and argv grammars folded
  - Consumer names rebuilt (`Steady`, `Objects`, `Named`, `Serve`, `On`, `Thing`, `Form`, `DockerStart`, `Setting::Plain`, `Capacity::Digitalocean`)
  - Record paths owned for `emit`; moves apps, document, environments, local, homes, routes, and work cases, decode rows cut
- D05: one typed resource graph with `Address` and an operation identity, one `Action` and `Cause` set, a `petgraph` DAG, the plan basis
  - Typed unknowns, replacements as ordered operations, prior topology for deletes; eleven change vocabularies become one
  - Moves the plan cases and plan-text snapshots, `plan-placed`'s lines following DS6; done when one `Action` type spans every kind
- D06: `local` as an environment on one path, feasibility then ranking over `memory`, `cpus`, `gpus`, disk, and recorded stickiness
  - Ranking follows DESIGN 14.4: `plan-placed` gives `web (2), box (1)`, where `processes.rs` now splits replicas by name
  - Slots, `serves` of a named request, `validated` for accumulation, vendor matches out of `secrets.rs`, `shares.rs` split
  - Done: `rg -n 'Unplaced' <crate>` is empty, and `environment-production` plans
- D07: `Store` methods, file form, bucket form as the unit manifest, immutable journal entries with request identity and unresolved outcomes
  - Lineage and serial, `If-Match` snapshots, multi-recipient `age`, takeover with fencing, S3 calls through `aws-sdk-s3`
  - Port draws go to D09 and Cloudflare bootstrap to `deployment` with D16; moves the store, files, bucket, and `store_locks_a_unit` cases
  - Done: a killed writer leaves an unresolved entry the next run reads
- D08: semaphores per endpoint, rate apart from concurrency, a journal entry per operation, failures blocking their dependents alone
  - Done: an injected failure blocks only its dependents in the suite
- D09: endpoints, containers, networks, volumes as graph objects, config hash and classifier, start gate and probes, deadlines, port draws
  - Moves the docker, probe, deadline, and ready cases; done when `rg -n 'std::process::Command' <crate>` is empty outside the guest
- D10: Lima guest, `dial-stdio`, socket access without `Command`, sweep, `limactl` reached as A10 settles
  - `docker` of `tests/src/guest.rs` maps `Some(0)` to `None` by `NonZero::new`, where its helper takes `Option<NonZero<_>>`
  - Moves the guest, access, `lima_alone`, `guest_starts`, and `here` cases; done when `lima_alone_runs_docker` waits on Lima's own bound
- D11: registry, `git` snapshot, base closure readers, `recipe` as a typed build plan written as LLB, `solve`, the registry read
  - Processes of a virtual uv app, whose closure holds `installed: false`, state no `entry` and are refused nowhere today
  - `Box::leak` holders of `snapshot_equals_git` return to the case; done when `rg -n 'Dockerfile|FROM ' <crate>` hits no generated text
- D12: `russh` client, exec, staged writes, remote forwards with the held-port check, `dial-stdio`, one error, no `Ran` duplication
  - Done: `ssh_holds_a_bare_machine` passes on the stand-in
- D13: typed baseline facts, owned-file register, converge over SSH, one Docker install path, pinned downloads over `reqwest`
  - Done: `baseline_converges` passes, and a second plan is empty
- D14: launchd property lists by `plist`, systemd units by one `systemctl show`, unit diff into the one action set, `tend`'s timer an object
  - System timer ends once `/var/lib/zirbana` goes with the engine copy at `/usr/local/sbin/zirbana`, and `tend`'s list holds `RunAtLoad`
  - `systemd_keeps_a_unit` builds once before its six cases, for both architectures, with a trial user narrower than `NOPASSWD: ALL`
  - Done: the six systemd cases share one build, and DESIGN 19.3 and 19.6 hold against the snapshots
- D15: PostgreSQL pooled connection, typed SQLSTATE, fixture acts apart, `pgschema` hazards typed, queue revoke, Valkey ACL mapping
  - SeaweedFS and RustFS shares, Traefik's file at its owner, shares as graph kinds, Docker and ports reached as A9 settles
  - `v: true` on pooler removal, `Step::Limits` read in the share cases' step counts; done when the RustFS share passes
- D16: Doppler, Cloudflare (bucket bootstrap, R2), DigitalOcean, Backblaze, Tailscale on generated clients, each a kind of the graph
  - Moves `plan_reads_the_secret_store`; done when `rg -n 'api\.cloudflare|api\.digitalocean|api\.doppler' crates` hits generated code alone
- D17: `schema.rs` and `read.rs` replaced by the `schemars` projection with typed roles at fields, ordinals, checked references
  - Defaults reach builders, overlays per language; done when the 24 unstatable refusals are gone and `Unspelled` and `Collides` stay
- D18: TypeScript and Python builders without exponential overloads, app files in `genco` tokens, the `csharp.rs:156` `user[1]` panic fixed
  - `tsconfig` by `codegen`'s resolution over `jsonc-parser`, attach and worker records from the description
  - Moves builders, resources, and spellings cases, with `tsc`, `node`, `ty`, `python`, `rustc`, and `dotnet` as oracles
- D19: `local.rs` dissolved, exit categories owned by each crate's error, vendor variables from `vendors`, `emit` sites for every refusal
  - `plan` and `apply` on the one graph with no `Mode` flag, the `tend.rs` lock duplication fixed, a typed `Probe` name
  - Done: `rg -n 'StatusCode|match .*Vendor' <cli>` is empty, and every refusal of one `emit` run prints its site
- D20: `up` and the fixture share one orchestration, Docker answers through D09, typed JSON-RPC `data`, nesting cut to 3
  - Dead `exec.rs:72` branch dropped, connection values off loopback alone, `home` dropped once the session process exits
  - Done: `up_serves_an_app` and `session_outlives_its_caller` pass
- V1: spec pins with SHA-256, RFC 6902 patches opening with `test`, Redocly `filter-in`, packages `crates/clients/<vendor>-client`
  - Runtime at the `reqwest` owner (one retry owner per operation, `Retry-After`, pagination, `governor`), per-vendor auth, scheduled fetch
  - Operation selection read from `matrix.toml`; done when `cargo xtask check` is green, clients build on both musl targets, a pin regenerates
- W1: SQLx migrations in place of `postgres.sql` and `postgres.version`, conditional set-based renew, complete, and fail per delivery
  - Delivery-token invariants in the schema, typed SQLSTATE, DESIGN 11.3 messages on `serde` with a delivery-fenced `Cancel`, `publish = true`
  - Done: `gate:nextest-stable` and `gate:clippy-stable` pass on the mirrored suite without and with `postgres`
- W2: `decisions` takes the call order and pacing of `task.rs`, a poll reserving capacity, close then take on dropped polls
  - `croner` and `jiff` re-exports and dead `renewals` gone; one case list over `memory()` and PostgreSQL with no timed wait
  - Done: a handler holding a row lets no other lease lapse
- P1: regenerated builders, generated attach types for `src/test.ts`, no `RelationalDatabase`-only reader, `'SimpleWriteWrap'` settled
  - Done: `tsc --build` and `oxlint` gate steps pass
- P2: regenerated builders, `tests/test_fixtures.py` named for what it holds, `exec` against `importlib` settled, `manifest-path` moved
  - Done: `ruff`, `pytest`, `ty`, and `pyright` pass, and `uv build --wheel --package zirbana` builds

### [02.8]-[STAGE_F]

Each F task reads its design subject and its peers' approach paths, keeps one case per behavior under its need module, and adds its lines of [02.9]. Every F task takes the pair review.

| [INDEX] | [ID]  | [TASK]                                          | [AFTER]                   | [SIZE] | [MARK]  | [CLOSES] |
| :-----: | :---- | :---------------------------------------------- | :------------------------ | :----: | :------ | :------- |
|  [01]   | F01   | Named environment end to end                    | D19, F10                  |   L    | Planned | F        |
|  [02]   | F02   | Recovery trials                                 | F01, F111                 |   M    | Planned | F        |
|  [03]   | F03   | Operational values                              | D06, D02                  |   M    | Planned | F        |
|  [04]   | F05   | Read-only role and process references           | D06, D15, D18             |   M    | Planned |          |
|  [05]   | F06   | `kv()` servers, queue records, mover under `up` | D20, F70                  |   M    | Planned |          |
|  [06]   | F10   | Machine baseline                                | D13, D14, T2              |   L    | Planned | F        |
|  [07]   | F11a  | OpenAPI machine vendors                         | F111, F10                 |   L    | Planned | F        |
|  [08]   | F11b  | AWS machines                                    | F111, F10                 |   L    | Planned | F        |
|  [09]   | F11c  | Google Compute machines                         | F111, F10                 |   L    | Planned | F        |
|  [10]   | F11d  | Azure machines                                  | F111, F10                 |   L    | Planned | F        |
|  [11]   | F11e  | Owned machines and Incus                        | D13, F10                  |   M    | Planned | F        |
|  [12]   | F12a  | Cluster install                                 | F01, F10                  |   L    | Planned | F        |
|  [13]   | F12b  | Cluster forms and growth                        | F12a, F03                 |   L    | Planned | F        |
|  [14]   | F13   | Builds and registry                             | D11, D19                  |   L    | Planned | F        |
|  [15]   | F14   | Releases                                        | F01, F32                  |   L    | Planned | F        |
|  [16]   | F15   | Sandboxes and lifetimes                         | D09, D14, D19             |   M    | Planned | F        |
|  [17]   | F16   | GPUs                                            | F11a, D06                 |   M    | Planned |          |
|  [18]   | F17   | Acts by name                                    | F01, F33                  |   M    | Planned | F        |
|  [19]   | F18   | Model serving and the inference gateway         | F16, F32, F20             |   L    | Planned |          |
|  [20]   | F20   | Category and member completeness                | D04, D02                  |   M    | Planned | F        |
|  [21]   | F21   | Bucket options                                  | D15, D16                  |   M    | Planned | F        |
|  [22]   | F22   | Fixtures of every category                      | D20, P1, P2, F100a, F100b |   L    | Planned | F        |
|  [23]   | F23a  | Hosted stores from generated clients            | F111, D06                 |   L    | Planned | F        |
|  [24]   | F23b  | Hosted stores of AWS, Google, Azure             | F111, D06                 |   L    | Planned |          |
|  [25]   | F24   | Structure migrations                            | D15, DS2                  |   M    | Planned | F        |
|  [26]   | F25   | Self-hosted ClickHouse                          | F20, D15                  |   L    | Planned |          |
|  [27]   | F26   | Search and time series                          | F20                       |   M    | Planned |          |
|  [28]   | F30   | DNS records                                     | F111, F01                 |   M    | Planned | F        |
|  [29]   | F31   | Certificates                                    | F30, D07, D14             |   M    | Planned | F        |
|  [30]   | F32   | Reverse proxy whole                             | D15, F01                  |   L    | Planned | F        |
|  [31]   | F33   | Private network                                 | D16, D13                  |   M    | Planned | F        |
|  [32]   | F34a  | Cloudflare edge                                 | F30, F32                  |   M    | Planned | F        |
|  [33]   | F34b  | Hosted edge and CDN                             | F34a, F111                |   L    | Planned |          |
|  [34]   | F35   | Regions and cells                               | F01, F70                  |   L    | Planned |          |
|  [35]   | F36   | API keys, limits, metering                      | F32, F90a                 |   M    | Planned |          |
|  [36]   | F37   | Fixed egress                                    | F10, F33                  |   M    | Planned |          |
|  [37]   | F38   | Device ingress                                  | F32, F31, F20             |   L    | Planned |          |
|  [38]   | F40   | Identity                                        | F20, F32, F95a            |   L    | Planned | F        |
|  [39]   | F41   | Secrets                                         | D07                       |   M    | Planned | F        |
|  [40]   | F42   | Authorization                                   | F40                       |   M    | Planned | F        |
|  [41]   | F43   | Audit logs                                      | F50, F40                  |   M    | Planned |          |
|  [42]   | F50   | Act records, Collector, telemetry stores        | F10, D19                  |   L    | Planned | F        |
|  [43]   | F51   | Member telemetry, rules, dashboards             | F50, D02                  |   L    | Planned | F        |
|  [44]   | F52a  | Alerting and objectives                         | F51, F95a                 |   M    | Planned | F        |
|  [45]   | F52b  | Probes, uptime, status page, errors             | F51, F32                  |   M    | Planned | F        |
|  [46]   | F52c  | Reading interface                               | F50, F17                  |   M    | Planned | F        |
|  [47]   | F60   | `generate`, `ci`, repository unit               | F01, X5                   |   L    | Planned | F        |
|  [48]   | F61   | Artifacts and operations                        | F14, F52a, D07            |   L    | Planned | F        |
|  [49]   | F62a  | Rollback, drift, tried restores, expiry         | F61, F80                  |   M    | Planned | F        |
|  [50]   | F62b  | Cost                                            | F11a, F60                 |   M    | Planned | F        |
|  [51]   | F62c  | Previews and the runner daemon                  | F61, F30, F60             |   M    | Planned | F        |
|  [52]   | F63   | Zirbana's own publish                           | F71e, F100a, F100b, X5    |   L    | Planned | F        |
|  [53]   | F64   | Feature flags                                   | F20, D18                  |   M    | Planned |          |
|  [54]   | F70   | Worker core completion                          | W2                        |   L    | Planned | F        |
|  [55]   | F71a  | Worker Rust API                                 | F70, D18                  |   L    | Planned | F        |
|  [56]   | F71b  | `worker-c` and `Zirbana.Worker`                 | F71a                      |   L    | Planned | F        |
|  [57]   | F71c  | Node-API binding                                | F71a                      |   M    | Planned | F        |
|  [58]   | F71d  | PyO3 binding                                    | F71a                      |   M    | Planned | F        |
|  [59]   | F71e  | Platform packages                               | F71b, F71c, F71d          |   M    | Planned |          |
|  [60]   | F72   | Worker peer capability                          | F70                       |   L    | Planned | F        |
|  [61]   | F80   | Backups and restores                            | F01, D15                  |   L    | Planned | F        |
|  [62]   | F81   | Moves as journaled sequences                    | F80, F23a                 |   L    | Planned | F        |
|  [63]   | F82   | Major upgrades                                  | F80                       |   M    | Planned | F        |
|  [64]   | F90a  | Firewall and rate limits over routes            | F32                       |   M    | Planned | F        |
|  [65]   | F90b  | CrowdSec and image scanning                     | F10, F13                  |   M    | Planned | F        |
|  [66]   | F95a  | Relay and requests                              | F70, F30, D02             |   L    | Planned | F        |
|  [67]   | F95b  | Mail                                            | F95a, F30                 |   M    | Planned | F        |
|  [68]   | F95c  | Payments and push                               | F95a                      |   M    | Planned |          |
|  [69]   | F95d  | Outbound webhooks                               | F95a                      |   M    | Planned | F        |
|  [70]   | F96   | Notifications                                   | F95a                      |   M    | Planned | F        |
|  [71]   | F100a | C# declaring package                            | D18, T3                   |   L    | Planned | F        |
|  [72]   | F100b | Rust declaring package `zirbana`                | D18, T3                   |   L    | Planned | F        |
|  [73]   | F102  | MCP and act calls                               | F17, F52c                 |   M    | Planned | F        |
|  [74]   | F111  | Vendor lifecycle per kind                       | V1, D08                   |   L    | Planned | F        |

- F01: live reads of every system, one graph under locks, journal and state written, parts on machines, connection values off this computer
  - Its first apply makes the state bucket `<backend>-state`; done when `zirbana plan production` prints, `apply` runs, and a replan is `NoOp`
- F02: a kill between a vendor create and its commit, a second run on a held unit, an unknown-input re-render with a changed known field
- F03: memory budget per placement into `max_connections` and memory settings, Valkey `maxmemory` at 75%, pooler limits, replicas per share
  - Done: `SHOW max_connections` and `CONFIG GET maxmemory` equal the plan in a live part case
- F05: a read-only role behind `READ_URL`, and `<process>.<app>.internal` under `needs` with `HOST` and `PORT`
- F06: a Valkey server per `kv()` request, `STORE`, `URL`, `NAME`, `TLS`, `APP` records under `up` and `exec`, the mover as a derived process
- F10: Docker, group, Git, store filesystem with `xfsprogs`, `tend` system timer, engine copy, units, owned-file register, host-key records
  - Confirmed activation with rollback; done when a stand-in goes bare to baseline in one apply, replans `NoOp`, and a cut session rolls back
- F11a: Droplet, key, firewall, volume, reserved IP, Hetzner and the matrix's other OpenAPI machine vendors, first-boot fields create-only
  - F11a to F11d are done when a live case per vendor covers create, `NoOp`, drift, replace, import, and delete
- F11b: AWS machines through the official SDK or Cloud Control
- F11c: Google Compute machines with its guest agent and no cloud-init, `ssh-keys`, and host keys as guest attributes
- F11d: Azure machines over ARM with cloud-config as `custom_data`, an admin user other than `root`, `waagent`, receipts kept before polling
- F11e: owned machines by SSH (Hostinger and any owned host) and the Incus server module; done when an owned stand-in converges by name
- F12a: `kubernetes` on `kube` and `k8s-openapi`, K3s baseline in plan steps, server-side apply keeping other managers' fields
  - Dry-run, resource versions, UID preconditions, readiness per kind; done when a stand-in K3s comes up and replans `NoOp`
- F12b: cluster forms of every member, stateful parts on recorded nodes, Gateway API routes, staged node upgrade, growth as a derived move
  - Daemons no `place` row places, `ephemeral` and `expiring` lifetimes, and a machine in 2 environments each hold under `'cluster'`
- F13: BuildKit `Session` with `Auth` and secrets, `type=gha` and registry caches, export from a machine's solve, layers over SSH
  - Snapshot paths join `Snapshot.prefix`, as `git.rs` paths are relative to the repository root; done when `apply` builds an app's image
- F14: start, gate, switch, drain, stop, `once` tasks, release record, `tend` removing images outside `keep.json`'s last five releases
  - Each process starts with its `entry`, `memory`, and `cpus`
- F15: `zirbana sandbox`, pause as an end, warm pools, vendor expiry, isolation per DS6
  - Done: `zirbana sandbox <image>` runs, its lifetime removes it, and `tend` reports nothing left
- F16: GPU machine kinds, CDI devices, `gpus` placement; done when a `gpus` request lands only on a GPU machine and a CDI container runs
- F17: `logs`, `connect`, `exec` on a machine, part, app, or daemon, `up` answering over its socket, an act record per call
  - Each act renews an expiring container's deadline; done when each act resolves a name and its record reaches the act log
- F18: model members on GPU machines, a gateway falling back by provider health and budgets, provider credentials as vendor modules
- F20: every BRIEF [07] store category in `Category` and `Request`, RustFS and Zitadel forms, ClickHouse records in app files
  - RustFS gains its container form once its `--console-enable` default is read; done when each category resolves a form
- F21: named bucket, `public`, `expire`, `lock`, CORS, versioning, lifecycle, `PUBLIC_URL` of `https://<bucket>.<zone>`
  - Object storage sits behind the proxy under `up` and `exec`, which sets `If-None-Match: *`, its member publishing no host port
  - Done: each option set reads back on SeaweedFS and R2, and a locked bucket holds on SeaweedFS and RustFS
- F22: fixtures of cache, bucket, queue naming its copy, and stream, clients for Python, C#, and Rust from the session records, warm server
  - Done: each language's fixture case gets each category, and `rg -n 'Unfixed' crates` is empty
- F23a: `neon.postgres()`, `aiven.cache()`, ClickHouse Cloud, hosted buckets, each vendor's served majors, TLS connection values
  - F23a and F23b are done when each form creates, connects from `exec`, and replans `NoOp`
- F23b: hosted store forms of AWS, Google, and Azure through their SDKs
- F24: pgschema diff and apply under `allow`, hazards typed, its patch dropped once a release maps 19, and ClickHouse's structure tool
- F25: ClickHouse member records, streams into it, `structure`, the derived-to-stated switch
- F26: search and time series with DS2's defaults, each reachable from an app in a live case
- F30: records derived from routes, directory, relay, and mail domain, ownership in state, a change threshold at `plan`
  - Done: on a test zone, create, drift found, correct, and remove
- F31: `instant-acme` with its `time` wrappers, one order per name under the state lock, profiles, ARI renewal as a `tend` step
  - Done: Pebble orders and renews, and a second machine reuses the order
- F32: Traefik or Pingora per DS5 over every replica, active and passive checks, retries, failover, entry points, a typed file
- F33: tailnet join, container subnets, tags, grants, SSH rules, range ledger under `If-Match`, `internal` names per DS5
  - Done: `<process>.<app>.internal` resolves on a machine
- F34a: Cloudflare Tunnel, `port: { tcp }` on a process and a container, `ca` on routes, moves between edge forms, DNS-01 edge checks
- F34b: hosted edge and CDN forms of DigitalOcean, AWS, Google, Azure, Fastly, and bunny.net; each creates, answers, and replans `NoOp`
- F35: one environment over locations, a cell per jurisdiction, sends between environments, regional routing and residency
  - Done: a two-location stand-in plans with location placement, and a send lands once
- F36: API keys, limits per key, and metered usage over the proxy and Valkey; a key over its limit is refused and its meter reads the count
- F37: a stated outbound address per environment, seen on an app's outbound call
- F38: EMQX by `HostSNI` passthrough, device certificates and their CA, telemetry streams; a device publishes and the stream holds it
- F40: Zitadel instance with its login UI image pinned, login route, projects, clients, audiences per app, host rename refused
- F41: records sealed by `age` to every operator and CI, key groups, record MAC, root-key rotation, generated secrets per member
  - Definitions with machines and no `doppler.project()` hold the self-hosted store; done when each key decrypts and rotation re-seals
- F42: the authorization category per DS4; a request resolves its default member and a denied call is refused
- F43: act records and app audit events kept, queryable, retained; an act appears with actor and time
- F50: act records and `exec` lines as OTLP log records, a Collector per machine and `local` with derived config, Victoria on a store filesystem
  - `OTEL_EXPORTER_OTLP_ENDPOINT`, `service.version`, `zirbana.process` reach every process; done when `exec` output reaches VictoriaLogs
- F51: member telemetry, `alerts` rendered to PromQL under vmalert, derived Grafana dashboards, zero-code instrumentation
- F52a: Alertmanager to relay issues, silences, inhibition, Watchdog, objectives with burn rates, `oncall` typed on `Environment`
  - Done: an induced fault opens an issue through the relay and closes it on recovery
- F52b: probes inside and outside, uptime, status page, error grouping from OTLP exceptions
- F52c: `logs`, `connect telemetry`, the observation interface acts and MCP read; done when `zirbana logs <name>` answers from the store
- F60: `zirbana generate` writing the typed workflow and `actions.lock` with actions pinned by commit, `zirbana ci`, the repository unit
  - `access` typed on `Environment`; done when the output passes `actionlint` and `zizmor`, and `ci plan` posts one comment
- F61: artifacts record, OCI archives in backup buckets, release manifests, resumable operations, lock takeover, `once` tasks, batch watch
  - Done: an interrupted release resumes to completion
- F62a: `zirbana rollback` with its pin and `workflow_dispatch` job, a drift issue from a scheduled plan, tried restores, expiry
- F62b: committed and modeled cost from generated vendor size data; the plan prints cost per environment
- F62c: previews per pull request (`each`) with instances and buckets of their own and a wildcard certificate, `github.runner()`
- F63: one version, platform builds, npm, PyPI, NuGet, and crates.io, per-platform manifests, a signed member image, `packages/dotnet`
  - Names to claim: `@zirbana` and `zirbana` on npm, `zirbana` and `zirbana-worker` on PyPI and crates.io, `Zirbana` and `Zirbana.Worker` on NuGet
  - Done: `engine_binary_arrives` installs and starts the engine through npm, pnpm, uv, and NuGet on macOS and Linux
- F64: flagd over OFREP, `flags()` under `needs`; an app reads a flag the definition sets
- F70: stream source with a fresh token per entry, durable calls (step, sleep, wait, emit, key) with operation identities and code version
  - Memory store parity, receiver rows and `install` roles in the one installer, the mover's loop; one case list passes over both stores
- F71a: `queue`, `stream`, `schedule`, `worker`, `run`, `send`, `emit`, `install`, the serialized interface, sends on the app's connection
- F71b: `worker-c` with `Zirbana.Worker` through `csbindgen`, `Directory.Build.props` from the version; a .NET handler runs a queue
- F71c: Node-API binding with its idiomatic layer, `.d.ts`, and structured cancellation; a Node handler runs and cancels cleanly
- F71d: PyO3 binding at `abi3t` with async methods and structured cancellation; a handler runs on both CPython 3.15 builds
- F71e: platform packages for glibc and musl, amd64 and arm64; each base image loads the native module
- F72: concurrency and rate keys, priority, pause, cancel, redrive, code versions, fan-out and fan-in, adaptive slots, `xmin` metric, replay
  - Done: each feature has one kept case its removal fails
- F80: pgBackRest archive and base, Valkey and SeaweedFS copies, embedded backup, PITR, windows, `zirbana restore`, `delete` after a restore
  - Restore windows reach `zirbana.self.restore_window` and each queue row's `home_window`
  - Done: a restore to a time returns a known row, and `delete` is refused before a tried restore
- F81: PostgreSQL by standby or `pgcopydb`, Valkey failover, bucket transfer under a fence, part between machine and vendor, a log to ClickHouse
  - Done: per move the plan shows the sequence, and the data is checksum-equal after apply
- F82: a one-off `pg_upgrade --swap` job, an interruption lock, the old major's image kept
  - Done: a populated 18 upgrades to 19, and an interrupted run refuses a start
- F90a: firewall over routes with exclusions derived from apps, rate limits over Valkey; a CRS match is blocked and a declared upload admitted
- F90b: CrowdSec on machines with its stated failure mode, image scanning in builds; a banned address is refused, a vulnerable image fails
- F95a: `mail`, `webhooks`, `push`, `events`, backend `displayName`, the relay instance, inbound verification by each vendor's own scheme
  - Dedup by event id; done when each vendor's test vectors verify and an inbound event lands once in an app's database
- F95b: Mailpit by default, Resend domain with generated DKIM and its records, scoped key, webhook, receiving
- F95c: Stripe destinations, thin events and replay, VAPID, APNs, FCM, gone tokens
- F95d: outbound webhooks per DS4 signed by Standard Webhooks, partner senders with `ca`
- F96: notifications per DS4; one notification reaches its channel
- F100a: C# builders writing one method per `uncalled` field, vendor static classes, the `dotnet backend.cs` emit path
  - F100a and F100b are done when the contract suite prints identical documents in their language
- F100b: Rust declaring package `zirbana` with builders and fixture client, fetching its pinned engine release at first use
- F102: `rmcp` server over stdio, tools over the acts and the reading interface, act calls from each package
  - Done: an MCP client lists the tools and runs `logs` by name
- F111: plan, diff, apply, read, import per kind with lifecycle readers (CloudFormation, ARM, Kubernetes, descriptors), ownership marks
  - Recovery evidence, write-only fields, replace paths; done when foundations [02]'s trials pass with an interrupted create resumed

### [02.9]-[TRIALS]

Each line is a kept case under its need module, or a fact a read or trial settles, before its task closes:
- D10: the Mac slept five minutes, then restarted to a console login, the guest's `ha.pid`, uptime, and containers read each time
- D11: `snapshot` of `git.rs` in a Jujutsu workspace under jj 0.36.0 or newer reads the working-copy commit and refuses a conflict by path
- D14: a calendar job in `user/<uid>` loaded over SSH runs after the Mac was shut down across its hour, read with no login
- D14: launchd starting at login an agent turned off under Allow in the Background that a later `bootstrap` loaded, read by its PID
- D14: the system `tend` timer removing its own job once `/var/lib/zirbana` is gone, from `/Library/LaunchDaemons` and as a system unit
- D14: a sweep of `zirbana exec` by a Linux user with no user manager, beside an unwritable log past its limit, exits 0 with one warning
- D02: `valkey-cli -e ping` waits under `-LOADING` and `-NOAUTH`, and SeaweedFS starts under the member's flags with no telemetry request
- D18: Rider, Pylance, and C# Dev Kit see a rewritten app file whose folder's `.gitignore` is `*`, a resolved field an event received
- F02: an interrupted create stays an unresolved journal outcome, recovered only on the vendor's identical-request evidence
- F03: PgBouncer holds a role's sessions at `pool_size=40 max_user_connections=40` from the limits file under 300 pooled clients
- F03: Valkey at 75% of a 1 GiB budget survives `BGREWRITEAOF` under writes to `-OOM`, its peak and `OOMKilled` read
- F10: cloud-config boots byte for byte on a stand-in, a unit edited by hand shows in the next plan
- F10: a project limit, its rise and fall, and online growth of the store filesystem on Debian 13's kernel and its cloud flavour
- F10: PostgreSQL's commit rate on a store filesystem project against a plain volume, and a `local` PersistentVolume over a project
- F10: SeaweedFS turns a 2 GiB project's limit into writable volumes and takes a raise to 4 GiB within one heartbeat
- F10: Docker's `local` volume of `type=none,o=bind` keeps its labels and leaves its folder at `docker volume rm`
- F10: `xfsprogs` in the engine's guest provisioning on arm64 and amd64, read by `mkfs.xfs -V` after `limactl start`
- F12b: an ECR token past 12 hours, an own job reaching the SeaweedFS StatefulSet by ClusterIP, a pod's `nofile` at 1048576
- F12b: Traefik's Gateway provider on K3s takes `TLSRoute` in `Terminate`, `caCertificateRefs`, and `If-None-Match: *` on a `PUT`
- F12b: SeaweedFS's growth count over volume servers under `WEED_MASTER_VOLUME_GROWTH_COPY_1=2`
- F13: cold and warm `Control.Solve` per base with `type=gha` and `mode=max` on a hosted runner, and each base's peak build memory
- F13: an app per base built from its closure alone on a large workspace, a laptop's and a runner's builds sharing one registry cache
- F13: one tree built twice compares equal, and an app stating `build` and `cache` makes no release when nothing it reads changed
- F13: a private package pulled by digest through a machine's daemon over `dial-stdio`, Quay by robot, DigitalOcean by its token
- F13: ECR Public's quota counted per source address or per region, read and tried by 3 pulls in one second
- F14: an app replaced under Traefik's file provider under load with no failed request
- F21: R2 attaching a custom domain over a host holding a record, and the time `status.ssl` takes to read `active`
- F21: R2 lock rules of `Indefinite` and `Age` 3653 days, an abort to an absent key, a one-bucket token refused `PUT …/lock`
- F22: `#[tokio::test]` functions of one binary each taking a database fixture pass under `--test-threads=1` and `=2` and leave no copy
- F23a: Neon's compute suspending under scrapes, its `maintenance_window` on the Free plan, `lift` with fast-path `ROW EXCLUSIVE`
- F23a: `neon_superuser` setting `CONNECTION LIMIT`, and Aiven's maintenance window length
- F24: a structure diff naming a change that loses data, and a folder using syntax only PostgreSQL 19 has, on the image's pgschema
- F25: split and park of 1,000 entries holding 3 non-object payloads with the mover killed: 997 rows, 3 parked, same tokens on replay
- F25: the derived-to-stated switch over 1,000,000 rows killed once mid-copy, ClickHouse Cloud's and the server's deduplication window
- F31: a CNAME-delegated DNS-01 challenge with its propagation check
- F32: Traefik's h2c to each replica under `readIdleTimeout` and `pingTimeout` finds a dead connection by ping
- F33: a CI job joined by Tailscale's workload identity with kernel `tailscaled` reaches a machine by its SSH rule
- F34a: a tunnel at `fra1` and `nyc3` with a machine and a proxy stopped, and a 101 MB body on a Free zone
- F34a: an edge check of 2 Droplets with one stopped, then reserved IP reassignment, its detection time read
- F34a: records moved to Tunnel and back under 20 requests a second with a WebSocket open, no request failing
- F34a: a named tunnel's connector memory with four connections idle for 3 minutes
- F34b: Fastly's free allowance, bunny.net's load balancer out of preview, Google's load balancer client mTLS, each read
- F38: HTTP by `RequireAndVerifyClientCert` beside EMQX by `HostSNI`, with a device CA end to end
- F40: Zitadel under `ZITADEL_WEBAUTHNNAME` and the OTP issuer, read in a passkey's `rp.name` and a TOTP URI's issuer
- F51: hourly writes of a member instance under the Collector, read by `query_range` at `step=3600`
- F60: a release job started by `repository_dispatch` of type `release-<environment>` with the job before it skipped
- F62c: ten preview copies on one 4 GB machine, a runner's idle memory, a reviewer signing in before verifying the address
- F63: a musl host, Bun, a build with a runtime identifier, and one prerelease publish to each registry
- F63: a rename of `os` and `cpu` in the per-platform manifests fails the pnpm half
- F70: mover passes bounded by `work_mem` against counts of 100 and 200,000 over a backlog of 1,000,000 rows
- F70: the stream read window from the handler's rate at 1 ms and 5 ms, its lag, and its single reads after one `SIGKILL`
- F71d: a queue handler by Node-API, by PyO3 at `abi3t` on both CPython 3.15 builds, and by C
- F80: Hetzner Object Storage enforcing `If-Match` and `If-None-Match: *` on `PUT` and `DELETE`, unversioned and versioned
  - Credentials stored in 1Password as `HETZNER_S3_ACCESS_KEY_ID` and `HETZNER_S3_SECRET_ACCESS_KEY`
- F80: B2 as the daily pass's target: `Content-MD5` on `UploadPart` into a locked bucket, and its composite `ETag`
- F80: a backup verified and restored on 19 with pgBackRest, and a share restored to a time while its queue goes to another app
- F81: a 3-part copy from SeaweedFS into R2 keeping its `ETag`, `Date` correcting each clock, RustFS as source and target
- F81: SeaweedFS with `WEED_S3_SSE_KEK` giving a single-part SSE-S3 object its MD5 as `ETag`
- F81: passes over a bucket of 10,000 objects under writes, each converging pass's length and the fenced pass
- F82: writes held under PgBouncer `PAUSE` through a restart and `pg_upgrade --swap --jobs 4` at 200 transactions a second
- F95b: Mailpit's web interface at `search?q=tag:pr-12` through a forward, and Stalwart taking a name outside ASCII
- F95b: Resend taking a quoted name, RFC 2047 words, a `reply_to` list, a `+` subaddress both ways, and `GET /domains` listing the team
- Z1: `launchctl print-disabled gui/$(id -u)` lists no `zirbana` label after the next restart

### [02.10]-[STAGE_Z]

| [INDEX] | [ID] | [TASK]                        | [AFTER]                         | [REVIEW]  | [SIZE] | [MARK]  | [CLOSES] |
| :-----: | :--- | :---------------------------- | :------------------------------ | :-------- | :----: | :------ | :------- |
|  [01]   | Z1   | Clean-clone gate and profiles | Every D, W, P, T, V, and F task | Conductor |   M    | Planned | F        |
|  [02]   | Z2   | Final sweep in five shards    | Z1                              | Pair ×5   |   L    | Planned |          |
|  [03]   | Z3   | Closeout                      | Z2                              | Owner     |   S    | Planned |          |

- Z1: `tests/src`, `tests/Cargo.toml`, `live-tests/`, and `here::` are gone, every kept case in its crate's suite
  - Done: a fresh `git clone` passes `mise run gate` with `cargo shear`, the JVM, and both musl links, and each profile passes
  - `docker ps -a --filter label=zirbana.run` is empty after them, and `git status --ignored -s` shows only ignore-rule output
- Z2: docs against code, declaration and reconciliation crates, compute and hosts and background work, interface and packages, tests
  - Each shard checks for OpenTofu-era and old crate words and for litter; done when ten verdicts hold no blocking item
- Z3: delete `foundations.md`, the nine `code-*.md`, `capability-matrix.md`, `coverage.md`, `vendors-clients.md`, `vendors-audit.md`
  - Keep the `peers-*` notes PLAN reads, mark every task Verified, update memories with the owner's approval, delete session scratch
  - Done: `fd . docs/research` holds only notes PLAN cites, and the owner approves the memories
