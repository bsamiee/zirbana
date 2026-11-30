# [PHASE_06_PLAN]

Plan of phase [06] of `STANDARD.md` section 06, "Parts", read on 2026-11-24 while phase [05] closes with its `tend`, `plan`, and `apply` uncommitted in the tree and the resolver's form choice and placement under way, before a line of phase [06] is written. It holds each governing line a fact read or run today makes false or stale, each crate the phase calls at its newest release with the members it calls, the slices in build order with what each reads and adds, the gaps each slice's tests meet, the trials owed, the open rows of `STANDARD.md` section 08 the phase answers, and what phase [06] needs from other work and gives it. Spec lines are `FILE:line`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`, and research lines are `research/<file>:line`. Specs read: `CLAUDE.md`, `STANDARD.md`, `BRIEF.md`, `SHAPE.md`, and `ARCHITECTURE.md` whole, `DESIGN.md` sections 05, 06, 08.2, 10 to 12, and every decision of section 16 that names a part, a share, a fixture, an accessor, `up`, `exec`, or `install`; research files `parts.md` and `reachability.md` whole, with `postgres-19.md`, `queue-store.md`, `queue-alternatives.md`, `worker-contract.md`, and the four accessor files read for this phase by agents whose reports cite each fact. Code was read at `HEAD` `b9c39e9` and in the uncommitted tree. Crates were read in their published source under `~/.cargo/registry/src` after a `cargo fetch` of a scratch copy of the workspace with one member named `probe-drivers`, checked by cargo-deny 0.21.0, and releases were read from crates.io, GitHub, Docker Hub, and PGDG's archive on the same day. Rows marked run or tried ran on this Mac under Colima with Docker Engine 29.5.2 at API 1.54 on arm64, every object named `zirbana-trial-...` and removed by that name. S1's registries, pin, and local build rest on `research/image-distribution.md`, read and run on the same day. It decides nothing: each pick in section 04 is a proposal the directing session accepts or refuses.

Refreshed late on 2026-11-24 at `cfe6a82`, once slices S3, S4, and S5 landed (`c78c5f8`, `8f53c99`, `cc3ce7b`, `73720f1`) and the cases of trials [12] and [38] passed as nine live cases (`926d78e`). The refresh holds this file's own stale lines with their right text (section 01.4), drafted rows of later research that change an owed slice (section 01.5), the slices still owed in build order with what each reads at `cfe6a82` (section 03), corrected and added gaps (section 04), the runs made for it (section 05.3), and drafted decisions (section 08). It was held against decisions [506] to [536] and [484] as amended, `research/behind/decisions-to-write.md`, `research/queue-model.md`, `research/work-model.md`, `research/growth.md`, `research/observation.md`, `research/durable-key-value.md`, `research/lima-alone.md`, and `research/image-distribution.md` read whole, `research/shape-whole.md`, `research/integrations.md`, and `research/work-tools.md` read whole for it by one agent, and open rows [173], [188], [189], and [197] of `STANDARD.md` section 08. Its runs used this Mac's Docker 29.5.2 under Colima, a guest Lima 2.3.0 started alone, and a scratch copy of the workspace checked by cargo-deny 0.21.0, every object named `zirbana-trial-plan-06-refresh-...` and removed by that name.

## [01]-[CONTRADICTIONS]

### [01.1]-[SPECS]

Each governing line a fact read or run today makes false or stale, with replacement text:
- Row [01]: DESIGN:1478, decision [260]
  - Stale because: `valkey-cli ping` exits 0 under `-NOAUTH`, `WRONGPASS`, and `-LOADING`, so the gate passes a server that answers no share command; `-e` exits 1 under each (section 05.2 [04])
  - Replacement: "The Valkey member's `ready` is `{ exec: ['valkey-cli', '-e', 'ping'] }`, with the instance's admin password in the container's `VALKEYCLI_AUTH`"
- Row [02]: ARCH:647, trial [33]
  - Stale because: Same run: the claim as worded fails, and the probe with `-e` holds it
  - Replacement: "… `valkey-cli -e ping` exiting non-zero under `-LOADING` and `-NOAUTH`, where `valkey-cli ping` exits 0 …"
- Row [03]: DESIGN:1483, decision [265]
  - Stale because: `-volume.preStopSeconds` defaults to 10, so the stop takes 12 s and Docker's 10 s default of `keep.stop` (DESIGN:669) ends it by `SIGKILL`, exit 137 (section 05.2 [06])
  - Replacement: The same command with `-volume.preStopSeconds=1`, as `weed mini` presets it, which stopped in 1.78 s with exit 0
- Row [04]: DESIGN:1487, decision [269]
  - Stale because: `pgbouncer` as root exits `FATAL PgBouncer should not run as root`, and the member image's entrypoint runs any command but `postgres` as root
  - Replacement: "… runs PgBouncer as a second container from the member's image as user `postgres` …"
- Row [05]: DESIGN:399, :400
  - Stale because: PGDG published `postgresql-19-partman` 5.5.1-1.pgdg13+1 on 2026-11-24 for amd64 and arm64, and its worker ran maintenance on 19.0 with exit 0
  - Replacement: "The member's image holds PGDG's pgvector 0.8.7, PostGIS 3.7.0, and pg_partman 5.5.1", and line 400 leaves
- Row [06]: DESIGN:1536, decision [318]
  - Stale because: Its condition, "until PGDG publishes 5.5.1 for 19", is met
  - Replacement (decision [560]):
    - "The member image takes PGDG's pg_partman 5.5.1 as an extension a request may create, with no worker preloaded and no queue reading it"
- Row [07]: DESIGN:1541, decision [323]; ARCH:626, trial [12]
  - Stale because: Same fact: "pg_partman 5.5.1 from source" and "pg_partman from its tag"
  - Replacement: "pg_partman 5.5.1 from PGDG" in both
- Row [08]: DESIGN:1021, section 11 row [06]
  - Stale because: Decision [336] has `exec` start a development part where no `up` runs
  - Replacement: `[CREATED_BY]` reads "`up` or `exec`"
- Row [09]: ARCH:498
  - Stale because: Decisions [344] and [353] and ARCH:214 have the writers of each app's file take a document
    - `codegen` cannot take one, reading the description alone
  - Replacement, in 2 parts:
    - "`codegen` reads the interface description for builders, …"
    - "… and its writers of each app's file take one record per app that the binary builds from a resolved document, so `codegen` names `types` alone"
- Row [10]: DESIGN:1521, decision [303]
  - Stale because: Its reason "neither `sqlx` nor `tokio-postgres` decodes `timestamptz` into `jiff`" predates `jiff-sqlx` 1.0.0 of 2026-11-15, which names `sqlx` ^0.9 and `jiff` ^1.0
  - Replacement: Corrected by decision [532]: `jiff-sqlx` 1.0.0 decodes `timestamptz` into `jiff::Timestamp`, read in source (`behind/open-rows-7.md` section 03)
- Row [11]: DESIGN:1493, decision [275]; DESIGN:1499, decision [281]
  - Stale because: "IAM goes over filer gRPC, which no crate speaks" is false (`behind/stores.md` F2):
    - S3 port serves the IAM API under `-s3.iam.readOnly=false`
    - Share took 27 to 31 ms there against 634 to 1014 ms by `weed shell`
  - Replacement, in 2 parts:
    - "… and SeaweedFS shares through the IAM API of its S3 port, signed by the admin key of decision [266], …"
    - "… with `-s3.iam.readOnly=false` among the flags of decision [265]"
- Row [12]: DESIGN:1483, decision [265]
  - Stale because: `weed server -s3` stores lifecycle rules and never applies them, since no admin server or worker runs (`behind/stores.md` F1), and the owner gave `bucket` an `expire` on 2026-11-24
  - Replacement: "… and the engine runs SeaweedFS's lifecycle pass for each instance once a day", as gap [04.8][08] places it
- Row [13]: DESIGN:1484, decision [266]
  - Stale because: An SSE-S3 write answered `500 InternalError` under the member's flags (`behind/stores.md` D3)
  - Replacement: "… and `WEED_S3_SSE_KEK` to a generated key held beside it, so an SSE-S3 write is served", decided by the directing session
- Row [14]: DESIGN:1486, decision [268]
  - Stale because: The directing session put `pg_textsearch` into the image, and it needs `shared_preload_libraries` (`behind/stores.md` O2)
  - Replacement: "`shared_preload_libraries = 'pg_stat_statements,auto_explain,pg_textsearch'`", `pg_partman_bgw` leaving under decision [560]
- Row [15]: DESIGN:1246, decision [28]; DESIGN:341-343
  - Stale because: Garage v2.6.0 overwrote an object under `If-None-Match: *` and refuses policy and versioning; RustFS is at 1.0.6; `minio/minio` answers 404 (`behind/stores.md` F3, F5)
  - Replacement:
    - "Object storage defaults to SeaweedFS, with RustFS as its other member", and rows [02] to [04] at their releases of 2026-11-24
    - No slice of phase [06] reads either
- Row [16]: DESIGN:283, the entry rule
  - Stale because: Neither Valkey nor SeaweedFS states a backup path, and each image holds one: `weed filer.backup`, and `BGREWRITEAOF` with a copy of `appendonlydir` (`behind/stores.md` P1)
  - Replacement: A backup procedure on each member's form, built with backup at step [04] (section 06.2)
- Row [17]: SHAPE:176, `files: bucket()`
  - Stale because: The owner gave `bucket` the options `public`, `cors`, `expire`, and `versions` on 2026-11-24, which no line of `SHAPE.md` section 03.3 draws
  - Replacement: One sketched line, `files: bucket({ public: true, expire: '30d' })`, with the rules of gap [04.8][05] to [10]
- Row [18]: DESIGN:1426, decision [201]
  - Stale because:
    - Owner decided on 2026-11-24 that the image is published to GHCR and Docker Hub and can be built on the consumer's computer
    - Pull by an index digest gives an image `Id` no local build gives (`research/image-distribution.md` section 01)
  - Replacement, as gap [04.1][12] states, in 2 parts:
    - "… published at each release as one index to `ghcr.io/<organization>/zirbana-postgres` and `docker.io/<organization>/zirbana-postgres`, …"
    - "… its build definition held by the catalog, and the pin names it by the manifest digest of each platform"
- Row [19]: DESIGN:1439, decision [214]
  - Stale because:
    - "With the image as its row writes it" gives 2 hashes to one image pulled from 2 registries
    - Docker created a container from `sha256:<digest>` alone (`research/image-distribution.md` section 01)
  - Replacement: "… and with the image as its row writes it, a catalog member's image written `sha256:<platform manifest digest>`"

Contradictions between 2 governing lines:
- Row [01]: ARCH:498: "`codegen` reads the interface description alone"
  - Other side: ARCH:214: "Writers of the file an app reads take a document alone", and ARCH:196, where those writers belong to `codegen`
- Row [02]: ARCH:626: trial [12] builds the image with pg_partman, pgmq's files, and PgBouncer
  - Other side:
    - DESIGN:1573, decision [355]: the same image builds pgschema, which no trial builds
    - DESIGN:392-393 names pgBackRest and pgschema in it
- Row [03]: DESIGN:1541, decision [323]: the trial's image holds pgvector, PostGIS, pg_partman, pgmq, and PgBouncer
  - Other side: DESIGN:1574, decision [356]: "The PostgreSQL image takes pgBackRest 2.60.1 from PGDG", which the trial's list leaves out
- Row [04]: STANDARD:185 and ARCH:499: `live-tests` alone names a worker crate and `drivers`, so a store is tested on real Docker
  - Other side: `deny.toml:37`, whose wrappers of `zirbana-worker` leave out `zirbana-live-tests`, as section 06 of `research/phase-05-plan.md` already found
- Row [05]: DESIGN:1282, decision [64]: "four tools elsewhere"
  - Other side: DESIGN:1544, decision [326], and BRIEF:263, which add pg_partman, while row [64] carries no "amended by" (`behind/stores.md` F7)
- Row [06]: DESIGN:1513, decision [295]: `internal sealed record` types
  - Other side:
    - DESIGN:1570, decision [352]: a test in any language takes `fixtures.<key>`, which a C# test project cannot read (CS0122, tried)
    - Closed for C# by decision [295] as amended, whose `public` types in a namespace per app a test project reads
- Row [07]: DESIGN:1565, decision [347]: the file is a module of the binary
  - Other side:
    - DESIGN:1570, decision [352]: a Rust integration test is a crate of its own that reaches no module of a binary
    - Closed by decision [499], whose library form an integration test reaches
- Row [08]: DESIGN:1611, decision [393]: a Rust app depends on crate `zirbana` of crates.io
  - Other side: ARCH:304, where `zirbana-worker` is the one crate published, and SHAPE:788-791, whose Rust lines name no `zirbana` development dependency
- Row [09]: DESIGN:1511 to 1514, decisions [293] to [296]: `zirbana.gen.ts`, `zirbana_gen.py`, `Zirbana.Gen.cs`, `zirbana_gen.rs`
  - Other side: DESIGN:1562 and 1571, decisions [344] and [353], which rename the TypeScript path alone by name and the other 3 by "at its path"

### [01.2]-[CODE_AGAINST_SPECS]

What landed code holds against a decision phase [06] builds, each settled by its slice:
- `crates/catalog/src/postgres.pin` names the official `postgres:19`, where DESIGN:390 and decision [201] name this repository's image: S1
- `crates/catalog/src/lib.rs:77` refuses 3 extensions by hand, where decision [364] refuses any the image lacks: S1 and S2 (open row [135])
- `crates/types/src/refusal.rs:141` prints "which PostgreSQL cannot install" for `pg_cron`, which PGDG builds for 19: S2
- `crates/types/src/lib.rs:1` states that the crate holds the traits of procedures, and the one trait is `Tagged` (`tagged.rs:13`): S7
- `crates/planner/src/docker.rs:139-141` writes no `zirbana.session` label, which decision [361] needs on a development part: S5
- `crates/drivers/src/docker/removal.rs:31-32` and in-flight `crates/planner/src/tend.rs:77` remove every volume holding `zirbana.session`, so a part's volume must hold none for decision [362] to keep it: S5
- `crates/planner/src/docker.rs:231` names a derived instance `zirbana.<backend>.local.<instance>`, which a declared container `postgres` also takes: S2
- `crates/planner/src/probe.rs:21` takes a `Container<Keep>`, so SeaweedFS's `{ http }` of decision [261] has no helper: S5
- `crates/resolver/src/lib.rs:47-51`: `Instance` holds no name, form, keep, ready, volume, or port, and `resolved` (`:79`) reads `local` alone: S2, S3, and the resolver's work in flight

### [01.3]-[RESEARCH_FILES]

- Row [01]: `research/parts.md:42`, `:43`
  - Stale because: Decisions [259] and [300]: PostgreSQL's `ready` is stated, and pgmq installs as an extension
  - Replacement: "`{ exec: ['pg_isready', …] }`, decision [259]" and "the work schema the engine installs in each PostgreSQL database of an app naming a queue, decision [560]"
- Row [02]: `research/parts.md:117`, `:118`, `:127`
  - Stale because: Decisions [344], [349], and [353]: one file per app under a folder `zirbana`, never committed
  - Replacement: The paths of decision [344], and "Git ignores it, and no stale check reads it"
- Row [03]: `research/parts.md:439`
  - Stale because: Decision [275] names `sqlx` and `redis` for the engine's shares
  - Replacement: "`sqlx` and `redis` make PostgreSQL and Valkey shares (decision [275])"
- Row [04]: `research/parts.md:626`, `:630`
  - Stale because: Settled by section 05.2 [05] to [08]
  - Replacement: Both leave the unverified list
- Row [05]: `research/postgres-19.md:16`
  - Stale because: Docker Hub moved `19` and `19.0` to `sha256:aaa10f7b…a4d1` on 2026-11-24
  - Replacement: That digest, with `e99b3320…` still resolving
- Row [06]: `research/postgres-19.md:186`, `:190`; `research/queue-store.md:11`, `:172`, `:175`
  - Stale because: PGDG publishes pg_partman 5.5.1 for 19
  - Replacement: "PGDG's `postgresql-19-partman` 5.5.1-1.pgdg13+1, 2026-11-24"
- Row [07]: `research/postgres-19.md` sections 06 and 07 [12], [45], [25], [52], [21], [30]; `research/parts.md` 03.4 [04], [07], 04.4
  - Stale because: `pg_textsearch` 1.6.0 is packaged for 19, and the other rows `behind/stores.md` F6 lists
  - Replacement: As `behind/stores.md` F6 states each
- Row [08]: `research/accessor-shapes.md:484`; `research/accessor-consumers.md:59`, `:324`
  - Stale because: `zirbana/init.py` stands for `__init__.py`, and "no fixture crate" predates decision [393]
  - Replacement: `zirbana/__init__.py`, and the crate `zirbana` of decision [393]

### [01.4]-[THIS_FILE]

Lines of this file at `cfe6a82` that work landed or decided after 19:22 makes stale, each with its right text, where the line is not corrected in place:
- Row [01]: :3, :129
  - Stale because: Phase [05]'s front landed whole (`STANDARD.md:171`), and the resolver's form choice and placement landed in six files (`dcc559b`)
  - Right text: Section 03's opening paragraph
- Row [02]: :165, :166, :190
  - Stale because: The binary is `zirbana-cli` in `crates/cli` (decision [492], `b5b4b98`)
  - Right text: `crates/cli/src/commands/up.rs`, `exec.rs`, and `session.rs`
- Row [03]: :156, :162, :177, :258
  - Stale because: Decision [484] as amended (`6efd449`) gives `kv()` a derived instance of its own under a stream's settings:
    - So a `kv()` and a `stream()` of one spelling never meet (`crates/catalog/src/lib.rs:32-33`, `:73`, `:156`)
  - Right text:
    - S2 holds no refusal between them
    - S8's `kv()` share is decision [279]'s ACL user on that instance, and its case restarts that instance
    - Gap [04.3][13] corrected in place
- Row [04]: :54 to :58
  - Stale because: Slice S5 landed (`73720f1`):
    - Part's volume takes `zirbana.project` and `zirbana.name` (`crates/planner/src/docker.rs:319-320`)
    - Declared container under a part's name is refused (`:199-202`)
    - Probe reads a part as a container row (`:206-208`)
  - Right text: Rows [05] to [08] of section 01.2 leave, row [05]'s `<backend>.local` being decision [361]'s label of `up` and `exec`
- Row [05]: :50 to :53
  - Stale because: Still owed at `cfe6a82`, at new lines
  - Right text: `postgres.pin` names `postgres:19@sha256:aaa10f7b…` (decision [512]); `UNINSTALLABLE` sits at `crates/catalog/src/lib.rs:107`; `By::Postgres` at `crates/types/src/refusal.rs:164`
- Row [06]: :170
  - Stale because: Both live cases landed in `926d78e` and pass nine cases on arm64
  - Right text: S1's tests are the rows of section 03's S1a and S1b
- Row [07]: :170, :226, decision [397]
  - Stale because: Quiet `/build` sends the head of its answer when the build ends (case of trial [38], `926d78e`):
    - Build from nothing passes the driver's 120 s limit under emulation and came within 30 s of it on arm64
    - Trial's transport waited 600 s
  - Right text: Gap [04.1][21]
- Row [08]: :119
  - Stale because: `toml` 1.2.3+spec-1.1.0 was published on 2026-11-25 UTC (crates.io)
  - Right text: "`toml` 1.2.3 of 2026-11-25"; with `jsonc-parser` 0.34.0 it passed `cargo deny check` and `cargo check` on the workspace's nightly (section 05.3)
- Row [09]: :123
  - Stale because: Ledger rows [24] and [44] name `rusty-s3` 0.12.0 for every SigV4 call of phase [06]
  - Right text: Section 05.3's signer rows
- Row [10]: :197
  - Stale because: Decision [492] landed in `b5b4b98`
  - Right text: "… decided as decision [492] and landed in `b5b4b98`"
- Row [11]: :200
  - Stale because: The list is 55 names, and the extension refusal reads it through `creatable`
  - Right text: "… the member image 55 (gap [04.1][05]); S1a gives `creatable`, S2 refuses a name outside it …"
- Row [12]: :436, :437
  - Stale because: `planned` leaves every container holding `zirbana.session` (`crates/planner/src/docker.rs:325`, decision [458]), and `SESSION` is public at `:37`
  - Right text: Rows [03] and [04] of section 06.1 leave
- Row [13]: :283, :402, decision [459]
  - Stale because: Guest is Lima alone (decisions [208] and [516] as amended, `research/lima-alone.md` section 08 row [11]):
    - Lima forwards a guest port to the Mac's `127.0.0.1` alone where Colima opened `0.0.0.0`
  - Right text: Section 05.3's port rows and decisions [360] and [459]
- Row [14]: :471, :482, :485
  - Stale because: Settled by runs
  - Right text: Section 05.3

### [01.5]-[RESEARCH_SINCE]

Drafted rows of research written after this file that change an owed slice. Rows [01] to [06] became decisions [559] to [575] on 2026-11-25, and each slice of section 03 names the decision it takes; every other row is no decision of `DESIGN.md` section 16, so each slice it names is built on the decisions as they stand and leaves room where the row says:
- Row [01]: `research/work-model.md` [new-1] to [new-5], [new-7]
  - Slice: S9, S1
  - Changes:
    - Each queue is a column value of `zirbana.job` in its one home database, the receiving app's (decision [559])
    - One mover per environment moves each queue (decision [562])
    - `pgmq` leaves the member image and `pg_partman_bgw` the preload, pg_partman staying an extension a request creates (decision [560])
    - `research/queue-model.md` [new-1] to [new-8] stand replaced in part
  - Against: [282], [287], [300] to [302], [326], [342]
- Row [02]: `research/work-tools.md:228`
  - Slice: S9, S1
  - Changes: pgmq issue #583: once a burst outruns pg_partman's premade partitions, `run_maintenance` fails for that queue for good, which S9's one case never meets
  - Against: [302], [342]
- Row [03]: `research/work-model.md` [new-6]
  - Slice: S7
  - Changes: Each runtime role takes `idle_in_transaction_session_timeout`, `CONNECTION LIMIT`, and `temp_file_limit` by `ALTER ROLE … IN DATABASE … SET` (decision [566])
  - Against: [277], [329]
- Row [04]: `research/work-model.md` [new-10]
  - Slice: S2, S6, S8
  - Changes: One derived Valkey server per `kv()` request, every app's cache on one, and no stream on Valkey (decisions [568] and [572])
  - Against: [109], [264], [484]
- Row [05]: `research/work-model.md` [new-3]; `research/shape-whole.md:580`
  - Slice: S10
  - Changes: Each queue's `URL` names (decision [564]):
    - Its home, for its receiver and for a sender holding no PostgreSQL request
    - Sender's own database, for any other sender
  - Against: [287], [376], [498]
- Row [06]: `research/work-model.md` [new-12]
  - Slice: S12
  - Changes: A queue fixture names the template copy its app's PostgreSQL fixture of the same scope takes
  - Against: [291]
- Row [07]: decisions [580], [593], [594]
  - Slice: S11, S6
  - Changes (decision [590]):
    - `exec` and each container take OpenTelemetry's own variables
    - `up` and `exec` start the Collector and 3 stores as development parts
    - `exec` holds its output on 2 raw pseudo-terminals, each line exported as a log record
    - Log records go through `opentelemetry-proto`'s messages, which pass `deny.toml`
  - Against: [473], [45], DESIGN section 11 row [06]
- Row [08]: decision [581]
  - Slice: S6
  - Changes: Every container's log driver is `json-file`, so `logs()` of `crates/planner/src/docker.rs:331`, which every part's body takes, changes beside S6
  - Against: [211]
- Row [09]: decision [582]
  - Slice: S7, S8
  - Changes:
    - Monitoring role on PostgreSQL
    - `info`-only user and a backup user on each `kv()` and stream instance, which S8's `ACL SAVE` and its remake after a recreate keep
  - Against: [265], [454], [493]
- Row [10]: `research/shape-whole.md` [new-1], [new-8], [new-15], `:704`
  - Slice: S2, S7, S8, S10
  - Changes, each changing a fixture S2, S8, or S10 writes:
    - Reshaped refusals that name the `forms` value
    - Derived instance named `main`
    - `TLS` with `READ_URL` in every record
  - Against: [270], [287], [464], [531]
- Row [11]: `research/integrations.md` [new-1], [new-3], [new-4]; `research/shape-whole.md` [new-13], [new-14]
  - Slice: S6, S7, S10, S11, S12
  - Changes: `up` starts Mailpit, an identity member on a PostgreSQL instance of its own, and Stripe's event forwarding:
    - Each with a record of its own, and their fields differ between the 2 files
  - Against: [596], which replaces [481]
- Row [12]: `once: 'seed'` and tests in a build container
  - Slice: S7, S11, S12
  - Changes:
    - `once: 'seed'` runs in each database the engine creates, development and fixture databases among them
    - Tests may run in a build container that reaches the session socket
  - Against: [473], [476]

- `research/behind/second-round-work-model.md` (`3424678`):
  - Overturned row [01]'s transfer between apps
  - Keeps pgmq until a measured gap justifies the schema of the product's own
  - Finds row [04]'s instance per app still couples 2 `kv()` requests of one app
  - Finds `XACKDEL … ACKED` deleting an entry a later consumer replays, against `SHAPE.md:225`, which bears on S8 under decisions [313] and [470]
- Decision [533] was written before this file's slices were tabled and left out of them:
  - It hands an app `HOST` and `PORT` of another app's process named under `needs`, `127.0.0.1` and its `port` under `local`
  - S10 types it and S11 writes it
- `research/growth.md` [new-5] keeps `HOST` the target's name on machines and `127.0.0.1` under `local`, so it changes no phase [06] slice
- `research/lima-alone.md` moved the guest off Colima, which changes S6's port check alone (section 05.3)
- `research/durable-key-value.md` stands behind decision [484] as amended, and `research/image-distribution.md` behind gaps [04.1][12] to [19]

## [02]-[LEDGER]

### [02.1]-[ROWS]

Each ledger row phase [06] calls, read at its newest release on 2026-11-24 in a scratch copy of the workspace with one added member, checked by cargo-deny 0.21.0 against the repository's `deny.toml` beside every version `Cargo.lock` holds:

| [INDEX] | [ROW] | [CRATE]                   | [NEWEST]                      | [DATE]     | [FEATURES]                  |
| :-----: | :---- | :------------------------ | :---------------------------- | :--------- | :-------------------------- |
|  [01]   | [19]  | `sqlx`                    | 0.9.1, no 0.10 prerelease     | 2026-11-18 | `postgres`, `runtime-tokio` |
|  [02]   | [20]  | `redis`                   | 2.0.0-rc.4, with 1.8.3 stable | 2026-11-23 | `acl`, `tokio-comp`         |
|  [03]   | [34]  | `sha2`                    | 0.11.1                        | In use     | None                        |
|  [04]   | [37]  | `hex`                     | 0.4.3                         | In use     | `alloc`                     |
|  [05]   | [30]  | `genco`                   | 0.20.1                        | 2026-11-21 | `alloc`                     |
|  [06]   | [33]  | `tempfile`                | 3.27.0                        | In use     | None                        |
|  [07]   | [05]  | `cargo_metadata`          | As locked                     | In use     | As locked                   |
|  [08]   | [41]  | None: `File::lock` of std | Std                           | In use     | None                        |

Deny result of each crate:
- Row [01]: Bans fail: `hashbrown` 0.16.1 through `sqlx-core` and `hashlink` 0.11, beside 0.17.2 that `indexmap` 2.14.2 takes; 38 crates added; decision [532] patches `c7f014b897` of `main`, which holds one `hashbrown`
- Row [02]: Pass, 8 crates added; `connection-manager` and `token-based-authentication` pull `backon`, which the bans refuse
- Row [03]: Pass
- Row [04]: Pass
- Row [05]: Pass; `lang::csharp` and `lang::rust` sit under no feature
- Row [06]: Pass; `Builder::permissions` writes mode 0600 before `persist`
- Row [07]: Pass; moves from tests into the binary, which finds a Rust app's binary root (decision [347])
- Row [08]: No crate

2 fixes pass the bans for `sqlx`, and neither is free: a `skip` row for `hashbrown` 0.16, which widens the rule of `STANDARD.md` section 01 that keeps `skip` for a release a dependency's macros pin; or `indexmap` held at 2.13.1, which needs `hashbrown` 0.16 and breaks newest-only. Decision [532] takes neither: `sqlx`, `sqlx-core`, and `sqlx-postgres` at `launchbadge/sqlx` `c7f014b897` through `[patch.crates-io]`, which names `hashbrown` 0.17 and passes every check, with one Git source allowed in `deny.toml` until the first release past 0.9.1 (`behind/open-rows-7.md` section 03).

Members phase [06] calls, each read at that release:
- Row [01]: `sqlx`
  - Member: `raw_sql` and `RawSql::execute`, one statement per call, since 2 `CREATE DATABASE` in one string ran inside a transaction block and were refused
  - Source: `sqlx-core-0.9.1/src/raw_sql.rs:119`, `:144`, tried
- Row [02]: `sqlx`
  - Member: `AssertSqlSafe` around a statement built at run time, since `SqlSafeStr` holds for `&'static str` alone
  - Source: `sqlx-core-0.9.1/src/sql_str.rs:47`, `:52`, `:74`
- Row [03]: `sqlx`
  - Member: `query_scalar`, `Connection::connect_with`, `close`, `begin`
  - Source: `sqlx-core-0.9.1/src/query_scalar.rs:322`, `src/connection.rs:37`, `:51`, `:183`
- Row [04]: `sqlx`
  - Member: `PgConnectOptions::new_without_pgpass`, then `host`, `hostaddr`, `port`, `username`, `password`, `database`, `ssl_mode(PgSslMode::Disable)`:
    - It still reads `PGHOST`, `PGHOSTADDR`, `PGPASSWORD`, `PGSSLMODE`, `PGAPPNAME`, and `PGOPTIONS`, so each field is set
    - Share procedure run under `PGOPTIONS` is refused, since no setter clears it (decision [546])
  - Source: `sqlx-postgres-0.9.1/src/options/mod.rs:67-113`, `:146`, `:162`, `:179`, `:205`, `:220`, `:234`, `:259`
- Row [05]: `sqlx`
  - Member: No quoting member; its own test databases quote by `{:?}`
  - Source: `sqlx-postgres-0.9.1/src/testing/mod.rs:167`
- Row [06]: PostgreSQL
  - Member: `SELECT format('CREATE ROLE %I LOGIN PASSWORD %L', $1::text, $2::text)` with bound values quotes as the server does, and its text runs through `raw_sql`
  - Source: Tried: `CREATE ROLE "app One" LOGIN PASSWORD '…'`
- Row [07]: `redis`
  - Member: `AsyncTypedCommands::{acl_setuser_rules, acl_save, acl_getuser}`, and `acl::Rule` with a variant for each token of decisions [279] and [280]: `On`, `AddHashedPass`, `ResetKeys`, `Pattern`, `ResetChannels`, `Channel`, `AddCategory`, `RemoveCategory`, `AddCommand`, `Reset`
  - Source: `redis-2.0.0-rc.4/src/commands/mod.rs:1707`, `:1732`, `:1749`, `src/commands/acl.rs:16-69`
- Row [08]: `redis`
  - Member: `ConnectionAddr::Tcp`, `ConnectionInfo::set_redis_settings`, `RedisConnectionInfo::{set_username, set_password}`, `Client::open`, `get_multiplexed_async_connection`
  - Source: `src/connection.rs:180`, `:350`, `:412`, `:418`, `src/client.rs:55`, `:476`
- Row [09]: `rand`
  - Member: `Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32)`: 62 characters by rejection, from `getrandom` 0.4.3's source, which panics in the wrapper should the system's source fail
  - Source: `rand-0.10.4/src/distr/other.rs:71`, `:137`, `src/distr/distribution.rs:200`, `src/rngs/mod.rs:119`, `rand_core-0.10.1/src/unwrap_err.rs:30`
- Row [10]: `genco`
  - Member: `csharp::Config::with_namespace`, `csharp::import`, `rust::Config`, `rust::import`
  - Source: `genco-0.20.1/src/lang/csharp/mod.rs:135`, `:243`, `src/lang/rust.rs:145`, `:698`
- Row [11]: `bollard`
  - Member: `create_volume`, `inspect_volume`, `upload_to_container` with a tar body, `create_exec`, `start_exec` answering `StartExecResults::Attached { output, input }` over an upgraded connection, `inspect_exec` for its exit code
  - Source: `bollard-0.21.1/src/volume.rs:92`, `:129`, `src/container.rs:1412`, `src/exec.rs:99-105`, `:172`, `:225`, `:315`; the transport's upgrade at `crates/drivers/src/docker.rs:93`

- With `--aclfile` set, `--requirepass` set no password: `ACL SAVE` wrote `user default on nopass`, so the default user's password sits in the file as decision [262] writes it (tried on `valkey/valkey:9.2.0`)
- Rules sent through `acl_setuser_rules` saved as `user shop on #820c… ~shop:* resetchannels +@all -@admin`, whose `SET shop:a` passed and `SET other` answered `NoPerm` (tried)
- `raw_sql` string that opens with `BEGIN` and fails leaves its connection aborted, and the next statement answers `25P02` (tried)
- Decision [337]'s one transaction therefore takes `Connection::begin`

### [02.2]-[CONCERNS_WITHOUT_A_ROW]

- Row [01]: Generated passwords and keys of 32 letters and digits
  - Owner read: `rand` 0.10.4 at `alloc` and `sys_rng`, already locked through `sqlx-postgres`, adding no crate
  - Searched: `getrandom` 0.4.3 alone needs a hand-written draw over 62 characters
- Row [02]: Identifier and literal quoting in PostgreSQL DDL
  - Owner read: None: the server's `format('%I', …)` and `format('%L', …)` with bound values
  - Searched: `postgres-protocol` 0.6.12 `escape::escape_identifier` adds 3 crates; `pg_escape` 0.1.1 fails the bans on a second `rand`
- Row [03]: `tsconfig.json`, which holds comments and trailing commas
  - Owner read: `jsonc-parser` 0.34.0 of 2026-09-27 at `serde`, `parse_to_serde_value`, adding no second version
  - Searched: `serde_json` refuses both forms; an `extends` into a package needs Node's resolution, which no crate does, or `tsc --showConfig`
- Row [04]: `[project].name` of `pyproject.toml`
  - Owner read: `toml` 1.2.2 of 2026-11-21 at `std`, `parse`, `serde`, `toml::from_str`, adding no second version
  - Searched: `toml_edit` writes, which no slice needs
- Row [05]: A loopback port drawn and kept
  - Owner read: None: the store draws it before the first create by `std::net::TcpListener::bind` of `127.0.0.1:0` and keeps it (decision [360]), and checks a kept one as decision [459] states
  - Searched: `portpicker` 0.1.1 of 2021 fails licenses and bans, and binds `0.0.0.0`
- Row [06]: Archive of a file written into a created container
  - Owner read: `tar` 0.4.46, row [40], with `bollard`'s `upload_to_container`
  - Searched: Row [40] already names it for fetched programs
- Row [07]: The store's file form
  - Owner read: No crate: `serde_json` records written through `tempfile` at mode 0600 and locked by `File::lock` on a blocking task
  - Searched: Row [24] names `object_store` for the bucket form of phase [07] alone
- Row [08]: SigV4 signing of an IAM `POST /` on SeaweedFS's S3 port, and of a bucket's options
  - Owner read: `rusty-s3` 0.12.0 at `default-features = false` and `aws-lc-rs` (ledger rows [24] and [44], decision [544]):
    - With `md-5` 0.11 for a signed `content-md5`, base64 0.22 being `bollard`'s
    - Its default `full` feature fails the bans on a second `base64` 0.23
    - Without `full`, `GetBucketPolicy` loses its type and reads through `signing::sign` (section 05.3)
  - Searched: Read in source for the refresh, and one signed call of each kind run against SeaweedFS 4.55 (section 05.3, gap [04.8][14])
- Row [09]: Exporter attributes of a quiet build, for S1's local build
  - Owner read: None: `bollard-stubs` 1.53.1-rc.29.3.1 types `outputs` behind `buildkit` as `tar` or `local` alone:
    - So the `moby` exporter's attributes go as the raw `outputs` query value the transport of decision [202] already rewrites
  - Searched: `bollard` `master` and `bollard-stubs` 1.53.2-rc.29.3.1 not read for it; the native gRPC route needs `tonic` and `prost`, unread rows of `behind/docker-api-150-newest.md` 4.1
- Row [10]: Verifying a pulled image's signature or provenance
  - Owner read: Not needed: the engine checks no signature or attestation and pulls by the pinned platform manifest digest alone (decision [508])
  - Searched: `sigstore` of crates.io, and Docker's own `Identity` of image inspect (Engine 29.2.0) and `/images/{name}/attestations` (29.6.0), past the API 1.53 the engine names
- Row [11]: `Content-MD5` of a signed SeaweedFS call's body (decision [544])
  - Owner read: `md-5` 0.11 of RustCrypto, beside `sha2` 0.11 of ledger row [34], and `base64` 0.22, `bollard`'s
  - Searched: `sha2` holds no MD5, and SeaweedFS checks no `x-amz-content-sha256` of a presigned call (section 05.3)
- Row [12]: A bind on `[::1]` with `IPV6_V6ONLY` and no `SO_REUSEADDR` before a part's create (decision [459])
  - Owner read: `socket2` 0.6.5, in `Cargo.lock` through `tokio`
  - Searched: `std::net::TcpListener::bind` sets `SO_REUSEADDR` and states no `IPV6_V6ONLY` (section 05.3 row [11])
- Row [13]: Log records `exec` exports (decision [594])
  - Owner read: `opentelemetry-proto`'s log messages encoded by `prost` and posted over `hyper` (decision [590]), where `opentelemetry-otlp` 0.33.1 fails the bans on `anyhow` and a second `rand` (section 05.3 row [02])
  - Searched: Decision [595]'s `wrappers` row letting `prost-derive` name `anyhow`; spans wait on `opentelemetry_sdk` naming `rand` 0.10, which its `main` does not

## [03]-[SLICES]

Each slice sits where phase [05]'s rule places it: data in `catalog`, rules over a document in `resolver`, a plan over observed state in `planner`, I/O in `drivers`, order and bounds in `executor`, stored records in `store`, source text in `codegen`, and commands in the binary crate `zirbana-cli` at `crates/cli` (decision [492]). Landed and read by every slice at `cfe6a82`: phase [05] whole (`plan`, `apply`, `tend`, and `session` in `crates/cli/src/commands`), the resolver's form choice and placement (`resolver::{resolved, placed}`, `crates/resolver/src/lib.rs:15-17`), slice S3's member forms (`catalog::{machine, secrets}`, `crates/catalog/src/lib.rs:153-172`), slice S4's `store` (`crates/store/src/lib.rs:8-9`), and slice S5's `planner::docker::part` (`crates/planner/src/docker.rs:196-228`) with its volume changes (`:319-320`). The member image's Dockerfile and its list stand in `catalog`, held by the 2 cases of trials [12] and [38] (`926d78e`), and nothing reads them yet.

Slices in build order as of `cfe6a82`, S1 split into its catalog half, which S2 reads, and its driver half, which reads the pin's form:

```mermaid
flowchart LR
    s1a["S1a pin and list in catalog"] --> s2["S2 spellings and refusals"]
    s1a --> s1b["S1b pull routes and local build"]
    s6["S6 instance apply"] --> s7["S7 database share"]
    s2 --> s7
    s7 --> s8["S8 cache, kv, stream, bucket"]
    s7 --> s9["S9 queue share"]
    w2["W2 work schema SQL"] --> s9
    s10["S10 accessor writers"] --> s11["S11 up and exec"]
    s1b --> s11
    s8 --> s11
    s9 -.-> s11
    s11 --> s12["S12 fixtures"]
```

- Row [01]: S1a Pin and list
  - Standing: Landed, and again at `4e8873c` for decision [560] as slice [09] of `research/work-model.md` section 09:
    - Image holds no pgmq and preloads no `pg_partman_bgw` of decision [268]
    - `pg_partman` stays an extension a request may create (decision [318])
  - Owner: `crates/catalog/src/postgres.Dockerfile`, `crates/catalog/src/relational_database/postgres.rs`, `crates/catalog/src/postgres.pin`, `crates/catalog/src/lib.rs`
- Row [02]: S1b Pull routes and local build
  - Standing: Owed: `changed` pulls one reference (`crates/drivers/src/docker.rs:184-191`, `:228`), and `part` hashes the pin's text whole (`crates/planner/src/docker.rs:204-208`)
  - Owner: `crates/planner/src/docker.rs`, `crates/drivers/src/docker.rs`
- Row [03]: S2 Spellings and refusals
  - Standing:
    - Owed, its tests written ahead and unregistered in `0d2c786`: the resolver refuses by `UNINSTALLABLE` (`crates/resolver/src/parts.rs:7`, `:207`), and `By::Postgres` reads "which PostgreSQL cannot install" (`crates/types/src/refusal.rs:164`)
    - Decision [559] adds slice [08] of `research/work-model.md` section 09: `receive(<queue>)`, `database` on it and on a private `queue`, and their refusals at check
  - Owner: `crates/resolver/src/parts.rs`, `crates/resolver/src/rules.rs`, `crates/types/src/refusal.rs`, the spelling data in `crates/catalog/src/lib.rs`, `crates/document/src/app.rs`
- Row [04]: S3 Members as data
  - Standing: Landed `c78c5f8`, rebuilt `cc3ce7b`
  - Owner: As built
- Row [05]: S4 Store, file form
  - Standing: Landed `8f53c99`, rebuilt `cc3ce7b`
  - Owner: As built
- Row [06]: S5 Instance plan
  - Standing: Landed `73720f1`, its rebuild owed; open row [197] holds what it left
  - Owner: As built
- Row [07]: S6 Instance apply
  - Standing: Owed whole
  - Owner: `crates/planner/src/docker.rs` (`Wanted` holding uploads), `crates/drivers/src/docker.rs`
- Row [08]: S7 Database share
  - Standing: Landed `6910c42`; decision [566]'s role bounds re-enter it as slice [11] of `research/work-model.md` section 09
  - Owner: As built
- Row [09]: S8 Cache, kv, stream, bucket
  - Standing:
    - Landed `65c8349` (decisions [279], [461], [545]):
      - Stream's `retention`, and the cache and `kv()` users of Valkey
      - Bucket shares of SeaweedFS through `drivers::procedure`'s `match` over the member
    - Owed: the four options of `bucket` and its lifecycle pass
  - Owner: `crates/drivers/src/procedure.rs`, `crates/drivers/src/valkey.rs`, `crates/drivers/src/seaweedfs.rs`, `Request::Stream` in `crates/document/src/app.rs`
- Row [10]: S9 Queue share
  - Standing: Owed on decisions [559] to [564], [566], and [571] to [574] as slice [10] of `research/work-model.md` section 09:
    - Queue share resolves to its home database and a stream share to a database of its own
    - Work schema and the mover's roles sit in each database
    - Waits on phase [W2]'s slices [01] and [03] and S2's `receive`
  - Owner: `crates/resolver/src/parts.rs`, `crates/drivers/src/postgres.rs`
- Row [11]: S10 Accessor writers
  - Standing:
    - TypeScript writer and engine half landed (`8eb44dd`, `1504a9a`), the C# writer (`da6d121`), the Python writer (`4458b15`), and the Rust writer (`7aa1260`)
    - Owed:
      - Decision [564]'s queue and stream records with decision [568]'s `kv()` (slice [12] of `research/work-model.md` section 09)
      - One record per category in the Python file
      - Key any language reserves refused at check in place of each writer's own mark or refusal (decision [500])
  - Owner: `crates/codegen/src/{typescript,python,csharp,rust}/resources.rs` (new); paths found in the binary
- Row [12]: S11 `up` and `exec`
  - Standing: Owed whole, with the mover as a derived process of `up` (decision [562], slice [14] of `research/work-model.md` section 09)
  - Owner: `crates/cli/src/commands/up.rs`, `exec.rs` (new)
- Row [13]: S12 Fixtures
  - Standing: Owed whole; trial [37] passed (section 05.3); decision [570]'s template copy per test scope, slice [13] of `research/work-model.md` section 09
  - Owner: `crates/cli/src/commands/session.rs`, `packages/javascript/zirbana/src/test.ts` (new)

What each owed slice reads today, adds, tests, and waits on:

| [INDEX] | [SLICE] | [WAITS_ON]                                                                                                                    |
| :-----: | :------ | :---------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | S1a     | Gap [04.1][20], the owner's, for the pin's repository lines alone                                                             |
|  [02]   | S2      | S1a                                                                                                                           |
|  [03]   | S6      | None: S4 and S5 landed                                                                                                        |
|  [04]   | S1b     | S1a                                                                                                                           |
|  [05]   | S7      | S6, S2                                                                                                                        |
|  [06]   | S8      | S7's share procedure                                                                                                          |
|  [07]   | S9      | S7, S2's `receive`, phase [W2]'s slices [01] and [03]                                                                         |
|  [08]   | S10     | None for what is decided; a queue's and a stream's record is decision [564]'s                                                 |
|  [09]   | S11     | S1b, S6 to S8, S10; its first case is the portfolio backend without `jobs` and `uploads`, and a queue row joins when S9 lands |
|  [10]   | S12     | S11; a fixture per test scope is decision [570]'s                                                                             |

- Row [01]: S1a
  - Reads today: `image` and `major` over the pin's one line (`crates/catalog/src/lib.rs:82-102`), `postgres.extensions` (55 names), decisions [443], [482], and [540] as written in `1a0ca09`, open rows [173] and [188]
  - Adds: The pin's form of decision [540] with `base`, read by `image`, `major`, and `part`; `creatable(name)` over `include_str!("postgres.extensions")` in place of `UNINSTALLABLE`, as decision [443] as amended states
  - Tests: Rows of `tests/src/catalog.rs`: the pin's 2 repositories, index, epoch, and each platform's 2 digests read back; `creatable` true for `vector` and `pg_textsearch`, false for `pg_cron`, `postgis-3`, and `auto_explain`
  - Decisions: [201], [214], [443], [482], [509], [512], [524], [540]
- Row [02]: S2
  - Reads today: `requested` and the extension filter of `crates/resolver/src/parts.rs:180-207`, `Interface` (`crates/catalog/src/lib.rs:49-78`), `By` (`crates/types/src/refusal.rs:160-200`), S1a's `creatable`
  - Adds:
    - Spelling per category as `Interface` data, and the `By` words of decisions [447] and [448]
    - App `pg` refused at check (decision [365]), and `--` refused in a name (decision [92])
  - Tests:
    - Rows of `tests/src/parts.rs` and `tests/src/resolver.rs`: a spelling per category, each refusal at its subjects, and an extension outside the list `Unhonored` by the reworded `By::Postgres`
    - No row joins a `kv()` and a `stream()`, which decision [484] as amended keeps apart
  - Decisions: [92], [270] to [274], [327], [364], [365], [446] to [448], [484] as amended
- Row [03]: S6
  - Reads today: `part`, which drops each server's `uploads` (`crates/planner/src/docker.rs:206`); the driver's `CreateVolume` arm (`crates/drivers/src/docker.rs:240-241`); `store::{drawn, replaced, updated}`; open row [197]
  - Adds:
    - `Wanted` holding each upload, sent by `upload_to_container` with a one-entry `tar::Builder` archive between create and first start
    - Port step of gap [04.5][05]
    - Wanted volume held outside the project refused at planning as a wanted network's name is (gap [04.6][06])
  - Tests:
    - `live-tests/tests/parts_start_under_up.rs`:
      - Each member started over a kept volume, ready, reached at its loopback port, and started again on that port
      - Valkey's ACL file and PgBouncer's 2 files read back from inside the container
    - Rows of `tests/src/plan.rs` for `volume <name>: create`
  - Decisions: [360], [452], [457], [459], [460]
- Row [04]: S1b
  - Reads today: S1a's pin, `changed` and `digest` of `crates/drivers/src/docker.rs:124-133`, `:184-191`, `:221-228`, `built` at `:274`, the cases of trials [12] and [38]
  - Adds:
    - `Change::Pull` over the pin's repositories in order, and the local build checked against the pin's digest
    - Create naming the digest its daemon's store takes, and decision [214]'s hash over that text
    - Build's wait of decision [397]
  - Tests: Rows of `tests/src/docker.rs`:
    - One pull row naming both repositories in order, and the passage to the next on `not found` and on no connection
    - `DriverError::Registry` naming each, and a built `Id` at another digest refused naming both
    - One config hash across both routes
  - Decisions: [214], [397], [482], [508], [510], [524], [540]
- Row [05]: S7
  - Reads today: A resolved `Share::Database` (`crates/resolver/src/parts.rs:28-46`), a store record's `Share` (`crates/store/src/record.rs:47-50`), S6's port, `crates/executor/src/lib.rs` (20 lines)
  - Adds:
    - PostgreSQL database share in `drivers` through `sqlx` at `c7f014b897`, chosen by a `match` over the member form (decision [461]):
      - Its connection of decision [546]
      - `ShareKind::Database { extensions, structure: Option<Structure> }` with the folder resolved against its app's folder
      - Where `crates/resolver/src/parts.rs:39-41` and `:210` drop `structure`
    - `[patch.crates-io]` rows and `deny.toml`'s one `allow-git` row of decision [532] as exact edits
  - Tests: `live-tests/tests/database_share_holds_its_grants.rs` in the member image built by `built`:
    - Share made twice is one, its roles' privileges read back, and a retired role refused at login
    - `structure` folder applied, and one login through PgBouncer under decision [494]'s files
  - Decisions: [33], [106], [275] to [278], [328] to [330], [337], [398], [461] to [463], [494], [532], [546]
- Row [06]: S8
  - Reads today: S7's share procedure; `Objects` (`crates/document/src/app.rs:127-137`); `Request::Stream` with no field (`:109`); the kv instance of `Category::KeyValue` (`crates/catalog/src/lib.rs:73`, `:156`); `rusty-s3` 0.12.0 (ledger rows [24] and [44])
  - Adds:
    - Valkey's cache and kv users through `redis` with `ACL SAVE`
    - SeaweedFS's bucket and identity and the four options of `bucket` through the S3 port, signed as section 05.3 settles
    - `retention` of `stream()` with its decoder in the form of decision [541] and its property (gap [04.8][13])
    - Role of decision [542] and the refusal of decision [543], with which form holds which option of `bucket` from `research/bucket-options.md`
  - Tests:
    - `live-tests/tests/shares_of_valkey_and_seaweedfs.rs` as this file's first plan states it, with the `kv()` user's keys kept across a restart of its own instance
    - Fixture of `stream({ retention: '3d' })` and its refusals at their paths
  - Decisions: [262], [265], [266], [275], [278] to [281], [333], [464] to [470], [484] as amended, [493], [502], [525], [531], [541] to [545]
- Row [07]: S9
  - Reads today: Decisions [283], [287], [299], [340], [559] to [564], [566], and [571] to [574]; `crates/worker/src/postgres.sql` of phase [W2], which does not exist
  - Adds:
    - Queue share resolved to its home database and a stream share to a database of its own, the work schema installed in each
    - Mover's role in each database it takes from or admits into
    - Role granted `send` and `emit` alone for a sender holding no PostgreSQL request
  - Tests: `live-tests/tests/queue_share_sends_once.rs`: decision [324]'s send arriving once through the mover
  - Decisions: [283], [287], [299], [324], [340], [559] to [564], [566], [571] to [574]
- Row [08]: S10
  - Reads today:
    - `codegen` with `genco` (ledger row [30])
    - Decisions [292] to [298], [331], [344] to [353], [376], [388], [471], [472], [495] to [502]
    - Decision [533], which hands an app `HOST` and `PORT` of another app's process named under `needs`, `127.0.0.1` and its `port` under `local`
  - Adds: Four writers, each typing its app's keys and settings, a process key's `HOST` and `PORT` included, and holding `fixtures`
  - Tests:
    - Kept files under `tests/fixtures/resources/<case>/` per language, compared byte for byte:
      - TypeScript one checked by gate [08], the Python one by gate [09], the Rust one under the lints of decision [499]
    - Case with a `needs` key holding a process reference
  - Decisions: As listed, with [533]
- Row [09]: S11
  - Reads today: `plan`, `apply`, `emit`, and `session` of `crates/cli/src/commands`; the definition's run of decisions [517] to [523]; `SESSION` of `crates/planner/src/docker.rs:37`, which `part` writes as `<backend>.local` (`:221`)
  - Adds:
    - `zirbana up` and `zirbana exec <app> -- <command>`, each starting its parts under the session label `<backend>.local` of decision [361], making shares, and writing each app's file
    - `exec` holding its command's output as 2 raw pseudo-terminals (decision [594])
  - Tests: `live-tests/tests/up_serves_an_app.rs` as this file's first plan states it, with a part's `zirbana.session` read back as `<backend>.local` and an `exec` beside `up` starting no second part
  - Decisions: [284] to [288], [331], [332], [335], [336], [361], [362], [473], [474], [528], [533]
- Row [10]: S12
  - Reads today: S11; `session.rs`'s `hold`; trial [37]'s run (section 05.3)
  - Adds: Methods of the session process, the TypeScript client `zirbana/test`
  - Tests: `live-tests/tests/fixture_gives_each_test_a_database.rs` through the built engine, and a TypeScript case run by Node 26 over `await using`
  - Decisions: [56], [246], [247], [278], [289] to [292], [338], [352], [361], [363], [459], [475], [476], [503] to [505], [534]

Slices that run beside each other with no shared file:
- S6, S1a, and S10 start now: `planner` and `drivers`, `catalog`, and `codegen`
- S2 follows S1a, since it reads `creatable`, and runs beside S6
- S1b follows S1a and runs beside S6, both editing `crates/planner/src/docker.rs` and `crates/drivers/src/docker.rs` by exact edits
- Until S1b lands, S7 builds the member image with `built` from the Dockerfile, as trial [12]'s case does
- S7 follows S6 and S2; S8 follows S7's share procedure; S9 follows S7, S2's `receive`, and phase [W2]'s `postgres.sql` and mover
- Rebuild of S5 (open row [197]) runs beside S6 in `crates/planner/src/docker.rs`, each by exact edits
- S11 follows S1b, S6 to S8, and S10; S12 follows S11 in `crates/cli/src/commands/session.rs`, which S11 does not open

Open rows of `STANDARD.md` section 08 that phase [06] answers, each placed:

| [INDEX] | [ROW] | [SLICE] |
| :-----: | :---- | :------ |
|  [01]   | [73]  | S12     |
|  [02]   | [74]  | S12     |
|  [03]   | [94]  | S10     |
|  [04]   | [119] | S10     |
|  [05]   | [135] | S1, S2  |
|  [06]   | [136] | S2      |

Answer to each open row:
- Row [01]: Answered:
  - C#: a test project reads its app's `public` types in the app's namespace through its reference to the app, in `namespace <App>.Tests;` with no `using` (decision [295] as amended, `research/csharp-app-file.md`)
  - C#: a test project passes a fixture's values to its host through `UseSetting` (decision [503])
  - Rust: a unit test reads `crate::backend::fixtures`, and an app with a library declares `#[rustfmt::skip] pub mod backend;` in it, which its integration tests reach (decision [499])
  - Rust: an integration test of a binary alone declares `#[path = "../src/backend/mod.rs"] mod backend;` (`research/accessors-rust.md` section 06 row [16])
  - Python: the `pytest11` plugin of the `zirbana` development package writes the app's file at `pytest_configure` in the controller alone (decision [497])
  - Python: a clone passed with no file
- Row [02]:
  - `zirbana-cli` with `[[bin]] name = "zirbana"`, the form of five projects beside Biome whose library of the product's name is what users depend on: `sqlx-cli` (`sqlx@v0.9.1:sqlx-cli/Cargo.toml:2`, `:20`), `wasm-bindgen-cli` (`wasm-bindgen@0.2.130:crates/cli/Cargo.toml:14`, `:24`), `wasmtime-cli` (`wasmtime@v51.0.0:Cargo.toml:2`, `:55`), `tree-sitter-cli` (`tree-sitter@v0.27.2:crates/cli/Cargo.toml:2`, `:24`), `diesel_cli` (`diesel@v2.4.0:diesel_cli/Cargo.toml:2`, `:31`)
  - Rename lands when S12's Rust client needs crate `zirbana`, and no slice of phase [06] waits on it
  - Decided as decision [492], and the binary's package `zirbana-cli` in `crates/cli` landed in `b5b4b98`
- Row [03]:
  - Answered by decisions [344] and [497]. Under `uv init --app --no-package`, a folder `zirbana` at the app's root shadows the declaring package for `uv run main.py` and `python -m pytest`
  - File sits at `<project name>/zirbana/__init__.py`, an implicit namespace package:
    - `from <name>.zirbana import resources` reaches it while the declaring package stays reachable
    - `ty` and Pyright refuse an unknown name in it
  - Script run by its path inside a package reaches the declaring package under `python -P`, `PYTHONSAFEPATH=1`, or `-m`
- Row [04]:
  - TypeScript 7.1's language server, Roslyn's, `ty`, Pyright, and basedpyright each read a rewrite with no restart once the client sends `workspace/didChangeWatchedFiles`
  - None does without it
  - `rust-analyzer` walks its roots with no regard to `.gitignore` (`research/accessors-python.md` section 09, `-csharp.md` section 08 row [09], `-rust.md` section 06)
  - Whether VS Code, C# Dev Kit, and Rider send that event for a folder whose `.gitignore` is `*` stays a manual step
  - Build reading `tsconfig.build.json` with `rootDir: "src"` failed TS6059 on `<app>/zirbana/resources.ts` and passed on `src/zirbana/resources.ts`
    - So the writer reads `rootDir` from every `tsconfig*.json` of the app folder and refuses where they disagree
- Row [05]:
  - Official image holds 47 extensions, PostgreSQL's own modules alone, and the member image 54 once pgmq left (gap [04.1][05], decision [560])
  - Trial [12]'s case holds that list in `postgres.extensions` against `pg_available_extension_versions`, and S1a reads it through `creatable`
  - S2 refuses a name outside it as `Unhonored` by a reworded `By::Postgres`
  - `UNINSTALLABLE` leaves, `timescaledb`, `pg_search`, and `pg_cron` being absent from the image
- Row [06]:
  - Decision [274] is `Unhonored` at `Field::Name` by one new word for a spelling a member refuses
  - Decision [365] is `Duplicate` of both owners for 2 equal names and `Unhonored` by a second new word for a reserved one (gaps [04.2][02], [03])
  - Pgmq refused `a--b` and capped a name at 47, and SeaweedFS refused `xn--abc`

## [04]-[GAPS]

Each behavior a slice's tests need that no decision states, with the pick this file proposes. Marks: `fact` (a named source or a run settles it), `default` (this product chooses), `owner` (only the owner holds it).

### [04.1]-[S1_POSTGRESQL_IMAGE]

- Row [01]: Where pg_partman comes from
  - Options: Its tag built with `postgresql-server-dev-19`; PGDG's package
  - Pick: PGDG's `postgresql-19-partman` 5.5.1-1.pgdg13+1, published 2026-11-24 for amd64 and arm64
    - Its worker ran maintenance and exited 0 with no `cannot drop portal`, as decision [318]'s own condition asks
  - Mark: `fact`: PGDG pool, trial for this file, decision [318] amended
- Row [02]: Where pgmq comes from
  - Options: A PGDG package; its tag's files
  - Pick: Neither: pgmq leaves the image at `4e8873c`, the queue being SQL of the worker's own
  - Mark: `fact`: decision [560]
- Row [03]: Where the Dockerfile and the extension list sit
  - Options: A folder of images; beside the pin
  - Pick: `crates/catalog/src/postgres.Dockerfile` and `postgres.extensions` beside `postgres.pin`, the list read by `include_str!` as `image` reads the pin (`crates/catalog/src/lib.rs:64-71`)
  - Mark: `default`, decision [443]
- Row [04]: What writes `postgres.extensions`
  - Options: `xtask`; a case of `live-tests`
  - Pick: The case of trial [12], which builds the image, reads `pg_available_extensions`, and fails on a difference from the file, since `xtask` runs no Docker (`xtask/src/lib.rs:21`)
  - Mark: `fact` for `xtask`, `default` for the case, decision [443]
- Row [05]: What the list holds
  - Options: Every name; names a request may create
  - Pick:
    - Every name `pg_available_extension_versions` gives, 54 in the image of `crates/catalog/src/postgres.Dockerfile`: the official 47, `pg_partman`, `pg_textsearch`, `vector`, and four PostGIS names, since `pg_available_extensions` also gives `postgis-3`, `postgis_raster-3`, `postgis_sfcgal-3`, and `postgis_topology-3`, which no database creates
    - Preload alone such as `auto_explain` is absent and refused (corrected after `926d78e`)
  - Mark: `fact`: case of trial [12], decision [443] as amended in `1a0ca09`, decision [560]
- Row [06]: Which registry publishes the image, and under which name
  - Options: The owner's GitHub container registry; Docker Hub; built on each computer
  - Pick: All 3, as the owner decided on 2026-11-24 (gaps [12] to [19]):
    - One index pushed unchanged to `ghcr.io/<organization>/zirbana-postgres` and `docker.io/<organization>/zirbana-postgres`
    - Each package made public while the repository stays private (BRIEF decision [36])
    - Catalog's Dockerfile built on a consumer's computer to the same digest
  - Mark: `owner`, decided, decision [445]
- Row [07]: What builds amd64 before release CI exists (phase [08])
  - Options: Emulation on this Mac; a native runner
  - Pick: Emulation on this Mac until phase [08]'s native runners (corrected after `926d78e`):
    - Case of trial [38] built amd64 under emulation twice to one digest in 103 to 139 s with every package pinned
    - This file's first build, unpinned, failed `py3compile` in `python3-psycopg2`'s install with `BrokenPipeError` at 6 minutes
  - Mark: `fact` for emulation, `default` for the runner
- Row [08]: Whether the image holds pgschema and pgBackRest in phase [06]
  - Options: With them; without until step [04]
  - Pick: pgBackRest from PGDG now, as decision [356] states, and pgschema at step [04] with its structure slice
    - Trial [12] never builds pgschema, and phase [06] applies a folder with no diff tool (decision [339])
  - Mark: `default`, decisions [323] and [355] amended
- Row [09]: Which digest the base takes
  - Options: The pinned `e99b3320…`; the moved `19` tag
  - Pick: The `19` tag's newest digest at each release: Docker Hub moved `19` and `19.0` to `sha256:aaa10f7b…a4d1` on 2026-11-24, and the pinned digest still resolves
  - Mark: `fact`: Docker Hub tag API, `default` for the rule, decision [443]
- Row [10]: What every PostgreSQL slice runs before S1's image publishes
  - Options: The official image; S1's image built locally
  - Pick: S1's image built by the trial's case, since decision [268] preloads `pg_textsearch`, which the official image lacks, and the server would not start
  - Mark: `fact`: section 05.2 [01]
- Row [11]: Whether BM25 search enters the image
  - Options: No category; `pg_textsearch` in the image; `valkey/valkey-bundle` as Valkey's pin
  - Pick: PGDG's `postgresql-19-pg-textsearch` 1.6.0 in the image and `pg_textsearch` in decision [268]'s preload list
    - Directing session decided it from `behind/stores.md` O2
    - Trial [37] copies a template beside its preload
  - Mark: `fact`: PGDG index, `default` by the directing session, decision [444]
- Row [12]: Which digest a pin names
  - Options: The index's; each platform manifest's; both
  - Pick (`research/image-distribution.md` section 01 rows [05], [06]):
    - Index digest for the release and for a copy between registries
    - Per platform, its manifest digest and its config digest, with the release's `SOURCE_DATE_EPOCH`
    - Reasons:
      - Local build reaches the published digest under that epoch alone
      - Pull by a platform manifest digest gave image `Id` equal to it, and a reproducible local build gave that same `Id`
      - Index's digest differs between 2 builds of equal platforms by its attestation manifests
  - Mark: `fact`: run, decision [482]
- Row [13]: How one image reaches both registries
  - Options: One build pushed with a tag in each; a copy by `crane` or `imagetools create`
  - Pick:
    - One build per platform on a native runner pushed by digest, merged by one `imagetools create` naming a tag in each registry
      - Its `org.opencontainers.image.description` written on the index at that merge for GHCR's page
    - Every route of `research/image-distribution.md` section 01 rows [01] to [03] kept one digest, and an annotation added on copy did not
    - Valkey, Supabase, and Coolify serve one digest from both
  - Mark: `fact` for the digests, `default` for the route
- Row [14]: Whether the image carries attestations and a signature
  - Options: BuildKit provenance and SBOM in the index; cosign keyless; GitHub artifact attestations; none
  - Pick:
    - Keyless cosign at each release, with no key, notation signature, or GitHub artifact attestation:
      - `cosign sign --recursive` on the index digest in GHCR
      - `regctl image copy --referrers` carrying the signature to Docker Hub
    - `provenance: mode=max` and `sbom: true` set explicitly by the release workflow, since `build-push-action` gives a private repository `mode=min,inline-only=true`
    - Engine checks no signature or attestation, pulling and creating by the pinned platform manifest digest alone
      - Since containerd refuses bytes whose hash differs from the descriptor (`research/image-distribution.md` sections 04 and 05)
  - Mark: `fact`: decisions [483] amended, [506] to [508]
- Row [15]: Which route is tried first, and who chooses
  - Options: Fixed by the pin; a consumer's flag; a field of the definition
  - Pick:
    - GHCR, then Docker Hub, then the local build, fixed by the pin (decision [510]):
      - GHCR's public bandwidth is free with no documented per-address limit
      - Docker Hub's limit read `100;w=3600` for an anonymous address and `200;w=3600` for an account on 2026-11-24
      - One pull counted per 2 `GET`s of a manifest, and its 429 holding no `retry-after`
      - Exhausted address read 100 again 31 minutes after its 429, so the window is about an hour
      - Engine's own pulls carry no credentials and count against the daemon's address
        - About 6 a full live run with every image held and about 16 with none, a pull by digest of a held image counting nothing
      - Sponsored Open Source requires publicly accessible source, which this private repository lacks whatever its MIT license
    - Consumer's own mirror is Docker's `registry-mirrors` for Docker Hub or `hosts.toml` under `/etc/docker/certs.d/<host>/` for either
    - `--build` on `up`, `exec`, and `apply` builds first, since the route is a fact of one computer's network and never of a backend
  - Mark: `owner`: the flag is something a consumer writes, decision [482], accepted as a default by the directing session
- Row [16]: What a local build at another digest does
  - Options: Refused naming both digests; run under a label holding its definition's hash
  - Pick: Refused at `apply` naming the built and the pinned digest, since a fixture must run production's image (BRIEF section 08 [09])
    - With every input pinned (gap [17]), a refusal means an archive lost a file
  - Mark: `owner`, decision [482], accepted as a default by the directing session
- Row [17]: What makes the build reproducible
  - Options: Settings alone; settings and pinned inputs
  - Pick:
    - `SOURCE_DATE_EPOCH` of the release commit, `rewrite-timestamp=true`, `oci-mediatypes=true`, and `unpack=false` on the `moby` exporter
    - `var/cache/ldconfig/aux-cache`, `var/log/dpkg.log`, `var/log/alternatives.log`, and `var/log/apt/*` removed in the same `RUN`
    - Every package of PGDG origin `=<version>` from `trixie-pgdg-archive`, its ten dependencies included, since the archive has no dated view
      - Snapshot's `ca-certificates` installed first, since the archive answers HTTPS alone
    - Debian from `snapshot.debian.org` at the date the base names in a comment of its own sources (`crates/catalog/src/postgres.Dockerfile:6-39`, corrected after `926d78e`)
    - With the settings and the removal, 2 builds gave one digest, and without the removal five files differed
  - Mark: `fact` for the settings and files, `default` for the pins
- Row [18]: Which call builds the image locally
  - Options: Quiet `/build` with `outputs`; `docker buildx` as a helper; BuildKit's gRPC on the socket
  - Pick: Quiet `/build?version=2` with `buildargs` holding `SOURCE_DATE_EPOCH` and `outputs` the `moby` exporter's attributes
    - `outputs` written as the raw query value (section 02.2 [09])
    - Its base pulled first by `create_image`, since a quiet `/build` with no session fails with `no active sessions` where its base is not held
    - It answered the pinned digest alone and the image ran
    - `rewrite-timestamp` without `unpack=false` failed with `conflicts with "unpack"`
  - Mark: `fact`: run
- Row [19]: How the create body names the image, and what the driver checks
  - Options: The reference pulled; `sha256:<digest>`
  - Pick:
    - `sha256:<platform manifest digest>` on Docker's containerd image store and `sha256:<config digest>` on its graph-driver store
      - Each store refuses the other's text (case of trial [38], `926d78e`)
      - So the driver names the one its daemon's store takes, and decision [214]'s hash covers that text, equal on every route (decision [214])
    - `Change::Pull` carries the repositories in order and passes to the next where Docker answers `not found` or no connection, `DriverError::Registry` naming each where all fail
    - Local build checks its `Id` and fails naming both digests where they differ
    - `Moved` stays a tag's, since Docker refuses a pull by digest that lands elsewhere
    - `plan` prints one pull with its repositories in order, or the build with its definition's SHA-256 under `--build`
    - Machine with no route takes the image through the tunnelled registry of `DESIGN.md` section 09.2, where a push kept the stored digest
  - Mark: `fact` for the create and the push, `default` for the rest
- Row [20]: Who publishes the first index before S1a's pin names `ghcr.io/bsamiee/zirbana-postgres` and `docker.io/bsamiee/zirbana-postgres` (decision [509])
  - Options: The directing session from this Mac; release CI of phase [08]; the pin keeps the stock base until then
  - Pick:
    - Owner: the first push is an act no later commit undoes:
      - Public GHCR package never returns to private
      - Version past 5,000 downloads is deleted by GitHub Support alone (`research/image-distribution.md` section 04 rows [06], [07])
    - Until it is made, every pull of the pin answers `not found`
    - Local build of gap [16] serves each computer until then, 21.5 s with the base held and about 96 s without (`research/image-distribution.md` section 02)
  - Mark: `owner`
- Row [21]: How long the driver waits on a quiet `/build`
  - Options: Decision [397]'s 120 s limit on an answer's head; a bound of the build's own
  - Pick: A bound of its own, 600 s, the wait the trial's transport took (case of trial [38], `926d78e`):
    - Quiet `/build` sends its answer's head when the build ends
    - Build from nothing passes 120 s under emulation and came within 30 s of it on arm64
  - Mark: `fact` for the head, `default` for the bound, decision [397]

### [04.2]-[S2_SPELLINGS_AND_REFUSALS]

- Row [01]: Where decision [271]'s spelling rule sits
  - Options: A function in the resolver; data of each category in `catalog`
  - Pick: Data of `Interface`: the character that stands for `.`, beside the limit it already holds, read by one function of the resolver
  - Mark: `default`, decision [446]
- Row [02]: Which relation refuses a bucket spelling that ends `-s3alias`
  - Options: `Value` at the name; `Unhonored` by the member
  - Pick:
    - `Unhonored { subject: Owner, field: Field::Name, by }` with a new member-neutral `By` word, "a spelling its member refuses", since `types` names no `Member`
    - Name holds no `--` under decision [92], and SeaweedFS 4.55 refuses a bucket ending `-s3alias`, which decision [274] states
  - Mark: `default`, decision [447]
- Row [03]: Which relation refuses 2 equal database or role names on one instance, and a reserved one
  - Options: `Duplicate` for both; `Duplicate` and `Unhonored`
  - Pick:
    - Neither arises: decision [365] refuses app `pg` at check, the one spelling that meets PostgreSQL's `pg_`, and no 2 names of an instance can be equal
    - `By::Postgres` is reworded "which the member's image does not hold", since PGDG builds `pg_cron` for 19 and its words are false for it
  - Mark: `default`, decision [448]
- Row [04]: Where decision [365]'s reserved words sit
  - Options: The resolver; the PostgreSQL member
  - Pick: Nowhere: decision [365] refuses app `pg` at check, and no reserved word is data
  - Mark: `default`, decisions [365] and [446]
- Row [05]: A derived instance's container name equal to a declared container's, `postgres` or `valkey-cache`
  - Options: Prefix instances; refuse
  - Pick: Refused at planning as `Duplicate` of the name `zirbana.<backend>.local.<name>`, naming the container and the instance, since decision [213] gives one name per daemon
  - Mark: `default`, decision [449]
- Row [06]: A queue's limit, 47 in `crates/catalog/src/lib.rs:57`, against decision [273]'s 63
  - Options: One limit; both
  - Pick: One (decisions [111], [273], and [560]):
    - Queue's name is a value of the work schema that nothing cuts, pgmq's 47 leaving with it
    - Named queue's request holds 63, which its role takes
  - Mark: `fact`: decisions [111], [273], and [560]
- Row [07]: A `kv()` and a `stream()` of one spelling
  - Options: `Duplicate` of both owners; nothing
  - Pick: Nothing (decisions [568] and [572]):
    - `kv()` takes a Valkey server of its own and a stream a database of its own on PostgreSQL, so neither meets the other
  - Mark: `fact`

### [04.3]-[S3_MEMBERS_AS_DATA]

- Row [01]: What decision [260]'s probe runs
  - Options: `valkey-cli ping`; `valkey-cli -e ping`
  - Pick: `['valkey-cli', '-e', 'ping']`, since plain `ping` exits 0 under `-NOAUTH`, `WRONGPASS`, and `-LOADING`
  - Mark: `fact`: section 05.2 [04], decision [260] amended
- Row [02]: How SeaweedFS stops within decision [55]'s 10 seconds of `keep.stop`
  - Options: `-volume.preStopSeconds=1`, as `weed mini` sets; a `stop.within` of the member above 12 s
  - Pick: `-volume.preStopSeconds=1` added to decision [265]'s flags: a single node has no master to drain from, and the stop took 1.78 s
  - Mark: `fact` for the times, `default` for the flag, decision [265] amended
- Row [03]: Container ports
  - Options: Read from each image
  - Pick: 5432 for PostgreSQL, 6432 for PgBouncer, 6379 for Valkey, 8333 for SeaweedFS's S3
  - Mark: `fact`: `research/parts.md` 02 [08], 03.4 [07], decision [265]
- Row [04]: Volume paths
  - Options: Read from each image
  - Pick: `/var/lib/postgresql`, the image's `VOLUME`, and `/data` for Valkey and SeaweedFS
  - Mark: `fact`: `research/parts.md` 02 [01], 03.4 [06], 04.2 [05]
- Row [05]: Files of Valkey's 2 categories
  - Options: One `valkey.rs`; a file per category folder
  - Pick: `cache/valkey.rs` and `key_value/valkey.rs`, each holding its settings of decisions [263] and [568], both reading `image(Member::Valkey)`, as ARCH:429 keeps a shared pin in one module
  - Mark: `default`
- Row [06]: How the ACL file of decision [262] reaches the volume before the first start
  - Options: A helper container; an upload into the created, unstarted container
  - Pick: `upload_to_container` of a one-file tar into the created container, whose `/data` is the volume
  - Mark: `default`, decision [452]
- Row [07]: How PgBouncer's configuration and its auth file reach its container
  - Options: Command arguments; an upload as row [06]
  - Pick: `pgbouncer.ini` and its auth file uploaded into the created container, run as user `postgres`
    - `pgbouncer` as root exits `FATAL PgBouncer should not run as root`, and the image's entrypoint runs any other command as root
  - Mark: `default`, decisions [269] amended, [452], and [494]
- Row [08]: Memory settings computed at a container's start (DESIGN 06.6 [07])
  - Options: An entrypoint of S1's image in phase [06]; at phase [07]
  - Pick: Phase [07], with the machine form: a development part and a fixture run 19.0's own defaults, which decision [268] keeps
  - Mark: `default`, decision [453]
- Row [09]: Stop signal of each part
  - Options: The image's; a stated one
  - Pick: The image's, `SIGINT` for PostgreSQL (decision [378]), and Docker's `SIGTERM` for Valkey and SeaweedFS, whose images state none
  - Mark: `fact`: section 05.2 [09], decision [378]
- Row [10]: Whether SeaweedFS serves an SSE-S3 write
  - Options: No key, a write answering `500 InternalError`; a generated key
  - Pick: `WEED_S3_SSE_KEK` set to a key the store keeps beside the admin key, 32 random bytes written as 64 hex digits (row [18])
    - Amends decisions [266] and [286], as the directing session decided from `behind/stores.md` D3
  - Mark: `fact`: `behind/stores.md` D3, run T3, decision [266] amended
- Row [11]: Whether the S3 port's IAM API takes writes
  - Options: `-s3.iam.readOnly` on, its default; off
  - Pick: `-s3.iam.readOnly=false` among decision [265]'s flags, so S8 makes shares through it (`behind/stores.md` F2)
  - Mark: `fact`: `behind/stores.md` F2, run T4, decision [265] amended
- Row [12]: Who applies a bucket's lifecycle rules, which `weed server` stores and never applies
  - Options: An admin server and a worker beside the server; the engine running `s3.lifecycle.run-shard`
  - Pick: The engine, through `weed shell`'s `s3.lifecycle.run-shard` in an exec, as gap [04.8][08] states (`behind/stores.md` F1)
  - Mark: `fact` for the fault, `default`, decision [467]
- Row [13]: A kept key-value request beside `cache()` (DESIGN:359)
  - Options: A `durable` form of `cache`; a share on the stream instance; none
  - Pick: `kv()`, a request of its own in a category of its own, built in S8 (decisions [484] and [568]):
    - Its share is decision [279]'s ACL user on a derived Valkey server of its own per request
    - Its `maxmemory` is drawn from its machine's memory
    - One eviction policy per server evicts by expiry, so a cache instance evicts each kept key holding a TTL
    - Job state is the queue's (`research/durable-key-value.md`)
  - Mark: `owner`, decided by the directing session, decision [484]
- Row [14]: SeaweedFS's metrics port, and pub/sub on a cache share
  - Options: Turned on; left
  - Pick: Metrics on, `-metricsPort` scraped by its machine's Collector (decision [582]), and pub/sub left (`behind/stores.md` P3, P4)
    - Share's `&n:*` already allows pub/sub under its prefix, which `cache`'s generated doc comment can say
  - Mark: `default`, decisions [454] and [582]
- Row [15]: Whole bytes of PgBouncer's `pgbouncer.ini` and its auth file (gap G1 of `tests/ahead/members/members.rs`)
  - Options: A SCRAM secret or a plain password; `auth_query` written or its default; a line per database or a `*` fallback
  - Pick, `<instance>` being the alias of decision [213]:
    - `/etc/pgbouncer/pgbouncer.ini` holding `[databases]\n* = host=<instance> port=5432\n\n[pgbouncer]\nlisten_addr = *\nauth_type = scram-sha-256\nauth_file = /etc/pgbouncer/userlist.txt\nauth_user = postgres\npool_mode = transaction\nignore_startup_parameters = extra_float_digits\n`
    - `/etc/pgbouncer/userlist.txt` holding `"postgres" "<password>"` and a newline
    - SCRAM secret logs `auth_user` into no server, and the default query reads `pg_authid` as `postgres`
    - Fallback routes each new database with no rewrite
    - `sqlx` sends `extra_float_digits` at startup, and `max_prepared_statements` keeps its default of 200
  - Mark:
    - `fact` for `listen_addr`, the plain password, and the paths: PgBouncer 1.26.1 `doc/config.md`, Debian's `pgbouncer` files
    - `default` for the fallback and the order
    - `fact` for the ignored parameter: `research/accessors-rust.md` section 04
    - Decisions [269] and [494] amended
- Row [16]: Whether Valkey's uploaded ACL file holds each share user (gap G2)
  - Options: The default user alone; each share user too
  - Pick: The default user alone, `user default on #<sha256> ~* &* +@all` and a newline, each share user entering by `ACL SAVE` after the gate and made again after a recreate
  - Mark: `fact`: decisions [262], [460], [461]; decision [493]
- Row [17]: First words of SeaweedFS's command (gap G3)
  - Options: `weed server`; `server`
  - Pick: `server`, then decision [265]'s eight flags:
    - Image's entrypoint runs `weed` before a first word it holds no case for, so `weed server` ran as `weed weed server`
    - Its `server` case adds `-dir=/data`, `-master.volumeSizeLimitMB=1024`, and `-volume.max=0` where the command holds none
  - Mark: `fact`: SeaweedFS 4.55 `docker/entrypoint.sh:116-122`, `:152-153`; decision [265] amended
- Row [18]: Variable and value of SeaweedFS's SSE key (gap G4)
  - Options: `WEED_S3_SSE_KEK`, 64 hex digits; `WEED_S3_SSE_KEY`, any text derived by HKDF
  - Pick: `WEED_S3_SSE_KEK`, the key-encryption key, 32 bytes from the system's random source written as 64 hex digits, since `rand` and `hex` of the ledger draw and write it
  - Mark: `fact`: `weed/s3api/s3_sse_s3.go:299-308`, `:466-530`; decisions [266] and [286] amended

### [04.4]-[S4_STORE]

| [INDEX] | [QUESTION]                                    | [OPTIONS]                                           | [MARK]                    |
| :-----: | :-------------------------------------------- | :-------------------------------------------------- | :------------------------ |
|  [01]   | Which phase the crate enters                  | Phase [06] with its file form; phase [07] with both | `fact`                    |
|  [02]   | Path and shape of a record                    | One file per backend; one per instance              | `default`, decision [455] |
|  [03]   | 2 commands of one backend writing at once     | Lock; last writer wins                              | `default`, decision [455] |
|  [04]   | Record lost while a volume keeps its password | Generate again; refuse                              | `default`, decision [456] |
|  [05]   | Random source                                 | `rand` over `getrandom`; `getrandom` by hand        | `fact`: decision [286]    |

Pick of each question:
- Row [01]: Phase [06], the file form alone, as ARCH:405 and decisions [286] and [366] state
  - Bucket form joins at phase [07] under ledger row [24]
- Row [02]: One JSON file per backend, `store/<backend>.json` in the engine's folder, holding each instance's passwords, keys, and ports and each share's credential
- Row [03]: `File::lock` on `store/<backend>.lock` on a blocking task, the second waking at release, as Colima's start lock does
- Row [04]: Refuse naming the instance and its volume, since `initdb` wrote the old password and a new one cannot log in
- Row [05]: Section 02.2 [01]

### [04.5]-[S5_INSTANCE_PLAN]

| [INDEX] | [QUESTION]                                                   | [OPTIONS]                                                  |
| :-----: | :----------------------------------------------------------- | :--------------------------------------------------------- |
|  [01]   | Labels of a development part's volume                        | With the session label; without                            |
|  [02]   | How a volume gets its labels                                 | Change of its own; Docker's create at a container's create |
|  [03]   | What `apply` of `local` does with a running development part | Remove it as an orphan; leave it                           |
|  [04]   | Whether a part's config hash covers its `HostPort`           | Covered; left out                                          |
|  [05]   | Kept port another process of this computer holds             | Docker's refusal; a bind on this computer first            |
|  [06]   | Name of PgBouncer's container and alias                      | `<instance>-pgbouncer`; a second instance word             |
|  [07]   | Order of one part's changes                                  | Any; volume, network, server, gate, pooler, gate, shares   |
|  [08]   | Probe helper over a part                                     | Second helper; one over `Ready` and a port                 |

- Row [01]: Labels of a development part's volume
  - Pick: `zirbana.project` and `zirbana.name` alone, since `removal::removed` deletes every volume holding `zirbana.session` (`crates/drivers/src/docker/removal.rs:31-32`) and decision [362] keeps it
  - Mark: `fact` for the removal, `default` for the labels, decision [457]
- Row [02]: How a volume gets its labels
  - Pick: A volume change in the plan, since a volume Docker makes for a mount holds no label
  - Mark: `fact`: Docker's API, `default` for the change, decision [457]
- Row [03]: What `apply` of `local` does with a running development part
  - Pick: Leave it: `planned` removes every project container it does not want (`crates/planner/src/docker.rs:223`), so it skips each that holds `zirbana.session`
  - Mark: `default`, decision [458]
- Row [04]: Whether a part's config hash covers its `HostPort`
  - Pick: Covered: the store keeps the port, so a later create sends the same body (decision [360])
  - Mark: `default`
- Row [05]: A kept port another process of this computer holds
  - Pick:
    - Under decisions [360] and [459]:
      - Engine draws the port on this computer before the first create
      - Before a create, for each kept port no container of the project publishes, it binds `127.0.0.1:<port>` with `std`'s bind and `[::1]:<port>` with `IPV6_V6ONLY` and no `SO_REUSEADDR`
        - It draws again where either bind fails
      - Recreate, which starts its new container beside the old (decision [213]), takes the kept port unchecked
    - Since under Lima alone as under Colima, Docker accepts a port a Mac process holds (section 05.3):
      - Mac's own listener answers, and Docker's own draw handed out such a port with no error
  - Mark: `fact`: section 05.3, decision [459] amended by [new-5]
- Row [06]: Name of PgBouncer's container and alias
  - Pick: `zirbana.<backend>.local.<instance>-pgbouncer`, alias `<instance>-pgbouncer`
  - Mark: `default`, decision [460]
- Row [07]: Order of one part's changes
  - Pick: That order, the pooler after the server's gate since its `auth_query` needs the server
  - Mark: `default`, decision [460]
- Row [08]: The probe helper over a part
  - Pick: `probe::helper` takes a `ready`, a port, and the probed name in place of a `Container<Keep>` (`crates/planner/src/probe.rs:21`)
  - Mark: `default`

### [04.6]-[S6_INSTANCE_APPLY]

| [INDEX] | [QUESTION]                                       | [OPTIONS]                                        |
| :-----: | :----------------------------------------------- | :----------------------------------------------- |
|  [01]   | Whether the driver needs an exec                 | `weed shell` through an exec; none               |
|  [02]   | How a drawn port is read                         | `inspect_container` after start; Docker's events |
|  [03]   | Archive of an uploaded file                      | `tar` row [40]; a hand-written header            |
|  [04]   | How a member's uploads reach the driver          | Field of `Wanted`; a change of their own         |
|  [05]   | Volume of a wanted name held outside the project | Taken; refused                                   |

- Row [01]: Whether the driver needs an exec
  - Pick:
    - One, for SeaweedFS's lifecycle pass of gap [04.8][08]:
      - `weed shell` takes one command on standard input of an attached exec and exits 1 on a failure (section 05.2 [07])
    - Shares go through the IAM API (gap [04.8][05])
  - Mark: `fact`, `default`, decision [467]
- Row [02]: How a drawn port is read
  - Pick: None is read (open row [197]):
    - Port is drawn on this computer and written to the store before the first create under decision [360]
    - So no create waits on `inspect_container` and no later create hashes apart
  - Mark: `fact`: section 05.3, decision [360]
- Row [03]: Archive of an uploaded file
  - Pick: One `tar::Builder` archive per container, an entry per file at its path, each at mode 0600 and the image's user (uid 999 for Valkey), unpacked at `/`
  - Mark: `fact` for the uid, `default`, decision [452]
- Row [04]: How a member's uploads reach the driver
  - Pick: A field of `Wanted` holding each `Upload` of its server, which `part` drops today (`crates/planner/src/docker.rs:206`), sent between the create and the first start, so a recreate sends them again
  - Mark: `fact` for the drop (open row [197]), `default`, decision [452]
- Row [05]: A volume of a wanted name held outside the project
  - Pick: Refused at planning naming the volume, since a part would mount another writer's data
    - As a wanted container's or network's name held outside the project fails the plan (`crates/planner/src/docker.rs:262-264`)
  - Mark: `default`, open row [197]

### [04.7]-[S7_DATABASE_SHARE]

| [INDEX] | [QUESTION]                                                            | [MARK]                    |
| :-----: | :-------------------------------------------------------------------- | :------------------------ |
|  [01]   | Shape of the share procedure's traits                                 | `default`, decision [461] |
|  [02]   | Which role makes a share                                              | `fact`                    |
|  [03]   | Where decision [337] records which folder a development database took | `default`, decision [462] |
|  [04]   | When a development share is retired                                   | `default`, decision [463] |
|  [05]   | Quoting                                                               | `default`                 |

- Row [01]: Shape of the share procedure's traits
  - Options: One trait with 3 methods; a trait per step
  - Pick: No trait: `observed`, `created`, and `retired` over a share and the instance's address in `drivers`, chosen there by a `match` over the member form, so `types` needs no `secrecy`
- Row [02]: Which role makes a share
  - Options: `postgres`; a `CREATEROLE` role
  - Pick: `postgres`, the image's superuser (decision [268])
- Row [03]: Where decision [337] records which folder a development database took
  - Options: A store record; a table in the database
  - Pick: The database's comment, `COMMENT ON DATABASE` last in the folder's transaction and read back through `shobj_description`, since `CREATE DATABASE` commits outside that transaction
- Row [04]: When a development share is retired
  - Options: Each `up` of a backend whose app no longer asks; never
  - Pick: Each `up` and `exec`, for a share its store record holds and no app asks, when its instance next runs
    - As decision [278] retires, the record keeping every share it held
- Row [05]: Quoting
  - Options: Section 02.2 [02]
  - Pick: The server's `format` with bound values

### [04.8]-[S8_CACHE_STREAM_BUCKET]

- Row [01]: How a bucket's identity is retired (decision [278])
  - Options: `s3.user.disable`; IAM `SetUserStatus`
  - Pick:
    - IAM `SetUserStatus Status=Inactive` through the signer of decision [544], so every share call takes one route and the exec serves the lifecycle pass alone (`seaweedfs@4.55:weed/s3api/s3api_embedded_iam.go:1866-1893`)
    - `s3.user.disable` refused the identity's next upload with 403, and the same of `SetUserStatus` is unverified
  - Mark: `fact` for the route, decision [545]
- Row [02]: How a bucket's existence is observed
  - Options: `s3.bucket.list`; IAM `GetUser` and an admin-signed `HeadBucket`
  - Pick: IAM `GetUser` and `ListAccessKeys` for the identity and an admin-signed `HeadBucket` for the bucket, through the same signer (`s3api_embedded_iam.go:3085`, `:3098`)
  - Mark: `default`, decision [545]
- Row [03]: Whether a stream user makes its group
  - Options: The engine; the worker
  - Pick: Worker core, reading as group `(app, worker)` past its kept position in the stream's database
  - Mark: `fact`: decision [572]
- Row [04]: `s3.configure` for a bucket that does not exist
  - Options: Refused; passed
  - Pick: Bucket first, identity second, since `s3.configure` checks no bucket
  - Mark: `fact`: section 05.2 [08]
- Row [05]: How a bucket share is made
  - Options: `weed shell` through an exec (decision [281]); the IAM API of the S3 port
  - Pick:
    - `CreateBucket`, `CreateUser`, `CreateAccessKey`, and `PutUserPolicy` on the S3 port, signed by the admin key of decision [266]:
      - 27 to 31 ms against 634 to 1014 ms by `weed shell`
      - Key confined to its bucket and refused every IAM write
    - Amends decisions [275] and [281], whose reason that IAM goes over filer gRPC alone is false
  - Mark: `fact`: `behind/stores.md` F2, run T4, decisions [275] and [281] amended
- Row [06]: Drafted decision: how `public` is written, and what it exposes where
  - Options: `public: true`; a list of prefixes; a policy text
  - Pick: `bucket({ public: true })`, `false` where unstated:
    - Anonymous `GET` and `HEAD` of every object at `<ENDPOINT>/<BUCKET>/<key>`, through a bucket policy of `Principal: *` and `s3:GetObject` on `arn:aws:s3:::<bucket>/*`
    - Listing and every write stay signed, as run T3 showed anonymous `PUT` and `LIST` refused under such a policy
  - Mark: `default`, `fact` for SeaweedFS: `behind/stores.md` run T3, decision [465]
- Row [07]: Drafted decision: what `cors` holds
  - Options: Origins alone; origins, methods, headers
  - Pick:
    - `bucket({ cors: ['https://<host>'] })`, a list of at least one origin, each `<scheme>://<host>[:<port>]` or `'*'`:
      - Sent as one `PutBucketCors` rule allowing `GET`, `HEAD`, `PUT`, and `POST`, every request header, `ETag` exposed, and a max age of 3600 s
      - So a browser uploads through a presigned URL
    - None where unstated
    - TypeScript's bucket record holds `requestChecksumCalculation: 'WHEN_REQUIRED'`, since the SDK's default presigned `PUT` failed `BadDigest` on SeaweedFS 4.55
  - Mark: `default`, decision [466]; `fact` for the checksum: `research/accessors-typescript.md` section 04, decision [502]
- Row [08]: Drafted decision: how `expire` is written, and who applies it
  - Options: A time; `{ after, prefix }` rows
  - Pick:
    - `bucket({ expire: '30d' })`, a time of decision [102] in whole days, since S3's `Expiration.Days` and B2's rules count days alone, a time of no whole days refused at its path as `Value`
    - With `versions: true` a noncurrent version expires after the same days
    - On SeaweedFS the engine runs `s3.lifecycle.run-shard` through `weed shell` as gap [16] states at each start of `up` and every 24 hours while it runs
    - Machine's supervisor timer takes it at phase [07]
  - Mark: `default`; `fact` that `weed server` applies no rule: `behind/stores.md` F1, decision [467]
- Row [09]: Drafted decision: what `versions` states
  - Options: `versions: true`; a count kept
  - Pick: `bucket({ versions: true })`, `PutBucketVersioning` `Enabled`, `false` where unstated, and never suspended once on, since S3 suspends and never removes versioning
  - Mark: `default`, decision [468]
- Row [10]: Where each field's support by form is stated
  - Options: Each option's annotation of the forms that hold it (ARCH:537); a table in the resolver
  - Pick: Each field's annotation on `Request::Bucket`'s option type, as ARCH:537 states for every option:
    - Annotation reaches the generated doc comment and the refusal at planning
    - Field refused as `Unhonored` by its form
  - Mark: `fact`: ARCH:537, decision [464]
- Row [11]: What a member is sent for each field
  - Options: The IAM and S3 API of the S3 port; `weed shell`
  - Pick:
    - `PutBucketPolicy`, `PutBucketCors`, `PutBucketLifecycleConfiguration`, and `PutBucketVersioning` signed by the admin key, each observed by its `Get` twin and set again where it differs
    - Share's own key is refused all four, which run T4 showed
  - Mark: `fact`: `behind/stores.md` run T4, decision [464]
- Row [12]: What keeps a stream instance from refusing every send once full (decision [264])
  - Options: `XADD n MINID ~ <now − retention> *` with `retention` on `stream()`; a fixed age; none
  - Pick:
    - `retention` on `stream()`, 7 days where unstated, as decision [340] states it for a queue
      - Mover drops each log partition whose newest entry passes it (decisions [571] and [574])
    - It adds a field a consumer writes
  - Mark: `owner`, decision [470], accepted as a default by the directing session
- Row [13]: How a stream's `retention` reaches the reader of its record (decisions [470] and [564])
  - Options: A property of the stream's record; a statement in the worker's code; the engine trimming
  - Pick:
    - Property `RETENTION` of the stream's record, the time of decision [102] as written
      - Worker library reads it from the app's file as it reads `STORE`, `URL`, and `NAME` (decision [564])
      - Mover drops partitions by it (decision [571])
    - Statement in code would be a second statement of one value
  - Mark: `default`, decision [333]; the request's form, decision [541]
- Row [14]: How the engine signs an IAM call and a bucket's option call through `rusty-s3` 0.12.0
  - Options: Its typed actions; `signing::sign`
  - Pick: `signing::sign` (`rusty-s3-0.12.0/src/signing/mod.rs:51-63`) for every call, `CreateBucket` and `PutObject` included (decision [558]):
    - It signs presigned URLs alone for service `s3` with `UNSIGNED-PAYLOAD` (`signing/canonical_request.rs:8`)
    - So an IAM `POST /` with its form body and a bucket option's `PUT ?<resource>` each sign `content-md5`
    - SeaweedFS checks `content-md5` against the body after the signature
    - Signed `x-amz-content-sha256` protected nothing, and one admin URL served any IAM body until it expired (section 05.3)
  - Mark: `fact`, decisions [544] and [558]
- Row [15]: What a bucket with no `cors` answers a browser
  - Options: Every origin, as `-s3.allowedOrigins` of `*` gives; none
  - Pick: None, by `-s3.allowedOrigins=` empty among decision [265]'s flags (section 05.3):
    - Bucket's own rule wins
    - With none, the server's `*` answered every origin's preflight with credentials allowed, against decision [466]'s "none where unstated"
  - Mark: `fact`, decision [265]
- Row [16]: The command of SeaweedFS's lifecycle pass (decision [467])
  - Options: `s3.lifecycle.run-shard` alone; with its shards and its S3 gRPC address
  - Pick: `s3.lifecycle.run-shard -shards 0-15 -s3 localhost:18333 -events 0` through `weed shell`, one call over every bucket, which removed an object past its rule in 1.83 s and exited 0; it refuses a call with no shard or no `-s3`
  - Mark: `fact`, decision [467]

What each hosted form honors of each field, from the vendor's own pages, beside the pinned member; Backblaze B2 is a form of a `backup` bucket alone (decision [556]), so its column binds no app's `bucket`:

| [INDEX] | [FIELD]    | [SEAWEEDFS_4_55]                                                   |
| :-----: | :--------- | :----------------------------------------------------------------- |
|  [01]   | `public`   | Bucket policy of `Principal: *` (run T3)                           |
|  [02]   | `cors`     | `PutBucketCors` (run T3)                                           |
|  [03]   | `expire`   | Stored, applied only by the lifecycle pass (`behind/stores.md` F1) |
|  [04]   | `versions` | Yes (run T3)                                                       |

- Row [01]: `public`
  - Cloudflare r2:
    - No bucket policy or ACL
    - Public through an `r2.dev` address or a custom domain (`developers.cloudflare.com/r2/buckets/public-buckets/`, `/r2/api/s3/api/`), so the address differs from `ENDPOINT`, and `public` is refused under R2 by name (decision [531])
  - Backblaze b2: No bucket policy; bucket type `allPublic` (`backblaze.com/apidocs/introduction-to-the-s3-compatible-api`)
- Row [02]: `cors`
  - Cloudflare r2: Yes (`/r2/api/s3/api/`)
  - Backblaze b2: Yes, as B2's own CORS rules (`backblaze.com/docs/cloud-storage-cross-origin-resource-sharing-rules`)
- Row [03]: `expire`
  - Cloudflare r2: Yes, within 24 hours of its date (`/r2/buckets/object-lifecycles/`)
  - Backblaze b2: `Days` alone, rules in pairs, on versioned buckets (`backblaze.com/apidocs/s3-put-lifecycle-configuration`)
- Row [04]: `versions`
  - Cloudflare r2: No (`/r2/api/s3/api/`), so `versions` is refused under R2 by name
  - Backblaze b2: Always on (`introduction-to-the-s3-compatible-api`), so `versions: true` holds and its absence still keeps versions

### [04.9]-[S9_QUEUE_SHARE]

| [INDEX] | [QUESTION]                                                     | [MARK]                 |
| :-----: | :------------------------------------------------------------- | :--------------------- |
|  [01]   | Who writes `crates/worker/src/postgres.sql`                    | `default`              |
|  [02]   | Whether `include_str!` across crates breaks ARCH:511 rule [05] | `fact`: decision [299] |
|  [03]   | When pg_partman's worker first runs on a new instance          | `fact`                 |

- Row [01]: Who writes `crates/worker/src/postgres.sql`
  - Options: Phase [W2]'s PostgreSQL store; S9
  - Pick: Phase [W2], tested in S1's image, since decision [299] places the file in the worker crate, and S9 reads it by `include_str!`
- Row [02]: Whether `include_str!` across crates breaks ARCH:511 rule [05]
  - Options: A crate edge; a path
  - Pick: No crate edge: rule [05] governs which crate uses which, and `catalog` and `drivers` name no worker crate
- Row [03]: When pg_partman's worker first runs on a new instance
  - Options: At the server's first start; after `queue` exists
  - Pick: Never: decision [560] takes `pg_partman_bgw` out of the preload, so no worker runs

### [04.10]-[S10_ACCESSOR_WRITERS]

| [INDEX] | [QUESTION]                                                        | [MARK]                                                      |
| :-----: | :---------------------------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | What a writer takes, and in which crate                           | `default`, section 01.1 [09], decision [471]                |
|  [02]   | Where a variable's name is computed                               | `default`, decision [471]                                   |
|  [03]   | How `rootDir` of a TypeScript app is read                         | `default`, section 02.2 [03]                                |
|  [04]   | How a Python app's package is found                               | `fact`, section 02.2 [04]                                   |
|  [05]   | How a Rust app's binary root is found                             | `fact`                                                      |
|  [06]   | What checks each kept file beyond a byte compare                  | `fact` for Pyright and the lints, decisions [497] and [499] |
|  [07]   | Where a Python app with no package takes its file (open row [94]) | `fact` for the shadow, `default`, decisions [344] and [497] |
|  [08]   | Which `tsconfig` gives `rootDir` (open row [119])                 | `fact`: TS6059, `default`                                   |
|  [09]   | Which kept files can be written now                               | `default`                                                   |
|  [10]   | What a file hands app code                                        | `fact`, decision [495]                                      |
|  [11]   | Each language's form of the file                                  | `fact`, decisions [496] to [499]                            |
|  [12]   | What a failing `resources()` names                                | `default`, decision [297] amended                           |
|  [13]   | What a printed record shows                                       | `fact`, decision [500]                                      |
|  [14]   | Who applies a cache's prefix                                      | `default`, decision [501]                                   |
|  [15]   | What a bucket's record adds to its five properties                | `fact`, decision [502]                                      |

- Row [01]: What a writer takes, and in which crate
  - Options: The document, with `codegen` naming `document`; a record the binary builds
  - Pick: One record per app in `codegen`, built by the binary, so `codegen` names `types` alone:
    - Base, each key with its category, member word, properties, and request in document form, and each setting
- Row [02]: Where a variable's name is computed
  - Options: In each writer; once
  - Pick: Once, in `document`, whose check already forms `ZIRBANA_<KEY>_<PROPERTY>` inside `broken` (`crates/document/src/app.rs:294-297`), passed in the record
- Row [03]: How `rootDir` of a TypeScript app is read
  - Options: `jsonc-parser` over each `extends`; `tsc --showConfig`
  - Pick: `jsonc-parser` over the app's `tsconfig.json` and each relative `extends`, with `${configDir}` as the app folder; an `extends` into a package is refused by name until `tsc --showConfig` is tried
- Row [04]: How a Python app's package is found
  - Options: `[project].name` of `pyproject.toml`
  - Pick: `toml` reads it, the package being `src/<name>` where it exists and `<name>` at the app's root otherwise (decision [344])
- Row [05]: How a Rust app's binary root is found
  - Options: `cargo metadata`; the `bin` option's name read by hand
  - Pick: `cargo_metadata` over the app's folder, the target the `rust` source's `bin` names (decision [347])
- Row [06]: What checks each kept file beyond a byte compare
  - Options: Nothing; each language's checker
  - Pick:
    - Gate [08] type-checks the TypeScript file
    - Gate [09] type-checks the Python one with Pyright in strict mode and `ty` with `respect-ignore-files = false`
    - Rust file compiles as a module of a test of `tests` under `missing_docs` and `clippy::allow_attributes_without_reason`
    - C# file waits on .NET in the gate at phase [08]
- Row [07]: Where a Python app with no package takes its file (open row [94])
  - Options: A folder `zirbana` at its root; `<project name>/zirbana/__init__.py`; refused
  - Pick: `<project name>/zirbana/__init__.py`, a namespace package, since a root folder `zirbana` shadows the declaring package
- Row [08]: Which `tsconfig` gives `rootDir` (open row [119])
  - Options: The app's `tsconfig.json`; every `tsconfig*.json` of its folder
  - Pick: Every one, refused by name where 2 disagree, since a build config stating `rootDir: "src"` failed TS6059 on a file outside it
- Row [09]: Which kept files can be written now
  - Options: Every language; those whose text no open row changes
  - Pick: Every language now, C#'s text fixed by decision [295] as amended
- Row [10]: What a file hands app code
  - Options: Values alone; a client factory; a ready client
  - Pick: Values alone, app code building each client it chooses, owning it, and closing it, each language's research finding it alone
- Row [11]: Each language's form of the file
  - Options: Its own research
  - Pick:
    - TypeScript's interfaces named as client options
    - Python's frozen dataclasses with `Fixture[R]`
    - C#'s records with `Load(IConfiguration)` and connection strings
    - Rust's std-only records with `#[rustfmt::skip]` on the `mod` line
- Row [12]: What a failing `resources()` names
  - Options: At the first value missing; at every one
  - Pick: Once, naming every variable missing or malformed
- Row [13]: What a printed record shows
  - Options: Every field; no secret
  - Pick: No password, URL, key, or secret in Python, C#, and Rust; TypeScript's means stays an open row of `STANDARD.md` section 08
- Row [14]: Who applies a cache's prefix
  - Options: A function of the file; app code
  - Pick: App code, through a client's own prefix or before each key, the prefix a field
- Row [15]: What a bucket's record adds to its five properties
  - Options: Nothing; path-style addressing
  - Pick: Path-style addressing in TypeScript, C#, and Rust, and TypeScript's checksum setting; none in Python

### [04.11]-[S11_UP_AND_EXEC]

| [INDEX] | [QUESTION]                                             | [MARK]                    |
| :-----: | :----------------------------------------------------- | :------------------------ |
|  [01]   | What `exec` accepts in phase [06]                      | `default`, decision [473] |
|  [02]   | Exit status of `exec`                                  | `default`, decision [473] |
|  [03]   | Signals to `exec`'s command                            | `default`, decision [473] |
|  [04]   | What `up` prints                                       | `default`, decision [474] |
|  [05]   | How an app process run by `exec` learns its own `port` | `default`, decision [473] |
|  [06]   | Which commands write each app's file                   | `fact`                    |
|  [07]   | Session label of a part `up` or `exec` starts          | `fact`: decision [361]    |
|  [08]   | What `exec` does with its command's output             | `fact`, decision [594]    |

- Row [01]: What `exec` accepts in phase [06]
  - Options: `<app>` alone; any name
  - Pick: `<app>` alone: `exec` on a machine waits on `ssh` in phase [07], and on an instance or a container on phase [09]'s acts
- Row [02]: Exit status of `exec`
  - Options: The engine's; its command's
  - Pick: Its command's, or the engine's own code where no command started
- Row [03]: Signals to `exec`'s command
  - Options: Forwarded; the process group's own
  - Pick: The command runs in the engine's process group, so a terminal's `INT` reaches both, and `exec` waits on it before it releases its hold
- Row [04]: What `up` prints
  - Options: Nothing; each part's address and each file written
  - Pick: Each part with its loopback port, a replaced port named (decision [332]), and each app's file written
- Row [05]: How an app process run by `exec` learns its own `port`
  - Options: A variable; nothing
  - Pick: Nothing in phase [06]: the process states its own port, and 2 processes stating one port are refused under `up` (SHAPE:395)
- Row [06]: Which commands write each app's file
  - Options: `up` and `exec`; every command that starts from a definition
  - Pick: Every one, as decision [344] states, so `plan`, `apply`, and `emit` of phase [05] call S10's writers too
- Row [07]: The session label of a part `up` or `exec` starts
  - Options: `<backend>.local`; decision [534]'s hash
  - Pick:
    - `<backend>.local`, as decision [361] states and `part` writes (`crates/planner/src/docker.rs:221`), so an `exec` beside an `up` joins the parts that `up` holds (decision [336])
    - Decision [534]'s hash labels a fixture under `attach` alone, and decision [246]'s last clause, which gives `up` that hash, goes (decision [246] as amended)
- Row [08]: What `exec` does with its command's output
  - Options: Inherited descriptors; 2 pipes it writes through
  - Pick: 2 raw pseudo-terminals, one each with output processing off, input left on the terminal (decision [594])
    - Each line written unchanged to the engine's own output or error and exported as a log record through decision [590]'s encoder

### [04.12]-[S12_FIXTURES]

- Row [01]: Who starts a fixture's containers
  - Options: `serve`; `attach`, the engine child of the test process
  - Pick: `attach`: it holds the session label of decision [246], reaches Docker, and answers its caller over stdio
    - `serve` counts and removes alone, as phase [05]'s gap [04.8][01] keeps it
  - Mark: `default`, decision [475]
- Row [02]: Methods between a client and `attach`
  - Options: One per fixture kind; `fixture` and `release`
  - Pick: `fixture` with `{ request, instance }`, the request in its document form, answered by its values in the form of decision [503], and `release` with their handle at the scope's end
  - Mark: `default`, decisions [475] and [503]
- Row [03]: How one server per run is found by a second test process
  - Options: A label on the server; a record in the store
  - Pick: Its container name `zirbana.fixture.<label>.<member>`, made once under a lock in the engine's folder, since fixture credentials are never kept (decision [286])
  - Mark: `default`, decision [476]
- Row [04]: Which network a fixture server joins
  - Options: A network per label; Docker's default bridge
  - Pick: The project network `zirbana.fixture.<label>` that `planned` makes, at a loopback port drawn on this computer and bind-checked at each start and never kept (decision [476])
    - Client container reaches the server by name there, and Docker's default bridge resolves no name
    - Docker's own draw handed out a port a Mac process held (section 05.3)
  - Mark: `default`, decision [476] amended by drafted [new-5]
- Row [05]: How the TypeScript client is imported
  - Options: `zirbana/test` under `./*`; an export of its own
  - Pick: An export `"./test"` in `packages/javascript/zirbana/package.json` beside `"./*"`, which maps to the generated folder alone
  - Mark: `fact` for the map, `default`
- Row [06]: How the client finds the engine before the platform packages of phase [08]
  - Options: `PATH`; the platform package `@zirbana/cli-<platform>`
  - Pick: The platform package by `import.meta.resolve`, as ARCH:273 has `npx zirbana` find it, with the live case writing a local platform package around the built engine
  - Mark: `default`
- Row [07]: Which languages' clients phase [06] builds
  - Options: TypeScript alone; every language
  - Pick: TypeScript, since declaring is built for TypeScript first (BRIEF decision [27])
    - Python, C#, and Rust clients enter with their packages, each reading open row [73]'s answer
  - Mark: `owner`
- Row [08]: How a C# test reads `fixtures` (open row [73])
  - Options: `InternalsVisibleTo` written by the engine; `public` types; a line of the consumer's; `build/Zirbana.targets` compiling the app's file into the test project
  - Pick: None: decision [295] as amended gives each app a namespace and `public` types, which a test project reads through its reference to the app
    - So `Zirbana` holds no `build/Zirbana.targets`, which failed CS0101 with 2 apps
  - Mark: `fact`: `research/csharp-app-file.md` section 08 [17], unneeded
- Row [09]: A test project that references 2 apps in C#
  - Options: Refused; a namespace per app
  - Pick: A namespace per app, the project's default `RootNamespace`, which the file's own `global using` brings into its app
  - Mark: `owner`, decided by the directing session, decision [295] amended
- Row [10]: `zirbana::fixture` at a Rust crate root beside `mod zirbana;` (decision [393])
  - Options: Rename the module; write `::zirbana::fixture`
  - Pick: The name clash fails E0425 at a crate root, so either the module of decision [347] takes another name or a test writes `::zirbana::fixture`
  - Mark: `owner`, decision [472]
- Row [11]: How a Python test finds its file before a first command
  - Options: A plugin of the development package; a command first
  - Pick:
    - `pytest11` plugin whose `pytest_configure` writes the file in the controller alone, never in a process holding `config.workerinput`, which passed on a clone with no file
    - `ty` still reports `import-not-found` until a command runs
  - Mark: `fact`, `default`, decision [497]
- Row [12]: Fixture costs per store (`behind/stores.md` section 06)
  - Options: Measured
  - Pick:
    - Database copy 11.7 to 26.5 ms
    - Valkey prefix share per test with `FLUSHDB` refused (R17), since an app's URL names database 0
      - Though `FLUSHDB` cleared 200,000 keys in 12 ms where `SCAN` with `UNLINK` by prefix took 1,550 ms
    - Bucket share 27 to 31 ms through the IAM API, and its drop 20 ms
    - Queue share untimed
  - Mark: `fact`
- Row [13]: What a fixture answers in each language
  - Options: One record of every language; each language's own form
  - Pick: TypeScript an object its interface accepts, Python the app's record class, C# a map of `ZIRBANA_` names, Rust values by property name that `read` of `backend` takes
  - Mark: `fact`, decision [503]
- Row [14]: How the engine reaches a Rust test
  - Options: One crate holding every binary; a crate per platform; `PATH`
  - Pick: A crate per platform at phase [08], `PATH` until then, since crates.io refuses a `.crate` over 10 MB
  - Mark: `fact`, decision [505]
- Row [15]: A template copy on a server preloading `pg_textsearch` (trial [37])
  - Options: Blocked as pg_cron's launcher blocks one; free
  - Pick: Free (section 05.3):
    - Neither `pg_textsearch` nor the `pg_partman_bgw` the run also preloaded holds a connection to the template
    - Five copies of a 16 MB template holding `vector`, `postgis`, `pg_textsearch`, `pgmq`, and `pg_partman` took 174 to 401 ms under `WAL_LOG`, the default
    - 3 more took 209 to 241 ms, and 3 under `FILE_COPY` 351 to 2,423 ms
    - Against 11.7 to 26.5 ms for the smaller template of `research/parts.md` section 06.3
  - Mark: `fact`

## [05]-[TRIALS]

### [05.1]-[OWED]

Trials of `ARCHITECTURE.md` section 09 that phase [06] owes, each a case of `live-tests` that stays, run before the slice it names (decision [325]):

| [INDEX] | [TRIAL] | [BEFORE]   |
| :-----: | :------ | :--------- |
|  [01]   | [12]    | S1, S7, S9 |
|  [02]   | [10]    | S9         |
|  [03]   | [33]    | S3, S8     |
|  [04]   | [34]    | S3, S8     |
|  [05]   | [35]    | S9, [W2]   |
|  [06]   | [36]    | S5, S11    |
|  [07]   | [37]    | S12        |
|  [08]   | [38]    | S1         |

- Row [01]: [12]
  - Ran for this file:
    - On arm64 in 1 m 36 s from the pinned digest:
      - With PGDG's pgvector 0.8.7, PostGIS 3.7.0, pg_partman 5.5.1, PgBouncer 1.26.1, pgBackRest 2.60.1, and pgmq 1.13.2's files
      - Each extension created in one database
      - `pg_partman`'s worker under decision [268]'s preload recreating a dropped partition within 4 s with exit 0
    - Amd64 under emulation failed at 6 minutes in `python3-psycopg2`'s install
  - Left:
    - Its case landed in `926d78e` and passes on arm64, amd64 built under emulation to one digest
    - Left are the same digests on a later day and on a native amd64 runner (open row [174])
- Row [02]: [10]
  - Ran for this file: Its pooled case ran for the refresh (section 05.3):
    - PgBouncer from the member image as `postgres` under decision [494]'s 2 files logged in `postgres` and a new login role through `auth_query`
    - It refused a wrong password
  - Left: Step [03] cases in trial [12]'s image:
    - Work schema installed in a database (decision [560]), and a queue homed there as decision [559] states
    - Keyed send twice giving one id, and a stale delivery refused (decision [563])
    - Send through PgBouncer and one direct
- Row [03]: [33]
  - Ran for this file:
    - Valkey 9.2.0 kept its ACL file and a share user across a restart
    - `valkey-cli ping` exited 0 under `-NOAUTH`, a wrong password, and `-LOADING`, and `valkey-cli -e ping` exited 1 under each
    - `SET … IFEQ` with a wrong token answered nil and `DELEX … IFEQ` 0
    - `XNACK` answered `ERR unknown command 'XNACK'` and `XREADGROUP … CLAIM` `ERR syntax error`
  - Left: The case in `live-tests`, with the probe of decision [260] amended to `-e`
- Row [04]: [34]
  - Ran for this file:
    - SeaweedFS 4.55 started under decision [265]'s flags, and `/healthz` answered 200 about 5 s after create
    - Unsigned request was refused 403
    - Bucket made at once by `s3.bucket.create` without `-owner` was read and written by its identity
      - That identity was refused 403 on another bucket and on deleting one
    - Docker's 10 s stop ended it by `SIGKILL` (exit 137)
  - Left: The case in `live-tests`; whether a request leaves for `telemetry.seaweedfs.com`, which needs a packet capture in the guest
- Row [05]: [35]
  - Ran for this file: Not run
  - Left: Whole:
    - Queue named with `-` and `_`, the key index, and the mover's retention batches (decision [571])
    - One slot and one key inserted by 2 sessions at one instant
- Row [06]: [36]
  - Ran for this file:
    - Under Colima, a drawn port held and given again to a second create answered `+PONG` about 0.5 s after start
    - For the refresh, under a guest Lima 2.3.0 started alone and under Colima (section 05.3):
      - Port drawn on the Mac before the first create taken and answered in 0.43 to 1.52 s
      - Port a Mac process held accepted by Docker with the Mac's listener answering
      - Docker's own draw handing out a held port
      - Kept port bindable 39 ms after removal
  - Left: Each member's port and PgBouncer's, the engine's own Debian 13 guest file, and Linux, where `docker-proxy` binds the host port itself
- Row [07]: [37]
  - Ran for this file: Run for the refresh in the member image under decision [268]'s preload (section 05.3):
    - Five copies of a 16 MB template took 174 to 401 ms with no copy refused
    - `pg_textsearch` holding no connection, and `pg_partman`'s worker connecting to `queue` alone
  - Left: The case in `live-tests` with S12
- Row [08]: [38]
  - Ran for this file (`research/image-distribution.md` sections 01 and 02):
    - Stand-in and trial [12]'s image built to one manifest digest on BuildKit v0.35.1 and through Docker's quiet `/build` on v0.30.0
    - One index pushed to 2 `registry:3` containers and pulled from each, and a create by `sha256:<digest>`
  - Left:
    - Its case landed in `926d78e`, its older-store case taking the config digest
    - Left are the pinned package versions on 2 days, a route stopped mid-pull, and Docker Hub's enforced window (open row [174])

- Trial [11] gates step [04]'s structure slice alone (decision [339]), so no slice of phase [06] waits on it
- Trials [33], [34], and [36] each ran by hand for this file, and each still owes its case of `live-tests`
- Trial [38], one member image reached through 2 registries and a local build at one digest, is row [38] of `ARCHITECTURE.md` section 09
- Trial [37]'s baseline ran nine copies per cell on `postgres:19-trixie` under Colima on arm64 with 4 CPUs, 6 GiB, and `fsync` on
- Empty template of 7657 kB: median 11.7 ms by `WAL_LOG`, 24.1 ms by `FILE_COPY` with `copy`, and 124.4 ms with `clone`
- Template of 19 MB, `pg_trgm` and an 11 MB table under a trigram GIN index: median 26.5, 33.7, and 129.8 ms by the same strategies
- `copy`, the default, and `clone` are values of `file_copy_method`, and `clone` was slower than `copy` on the guest's ext4 disk
- `DROP DATABASE … WITH (FORCE)` of a copy took 5 to 8 ms with no session open and 149 ms with one
- One `WAL_LOG` copy of the 19 MB template wrote 13 MB of WAL and requested no checkpoint, and one `FILE_COPY` copy wrote 872 bytes and requested 2

### [05.2]-[PROBES_RUN_FOR_THIS_FILE]

Each ran on this Mac on 2026-11-24 under Colima with Docker Engine 29.5.2 at API 1.54 on arm64, every object named `zirbana-trial-...` and removed by that name:
- Row [01]: `pg_available_extensions` of `postgres:19@sha256:e99b3320…`, the digest of `crates/catalog/src/postgres.pin`
  - Result: 19.0 (`19.0-2.pgdg13+1`) on Debian 13; 47 extensions, PostgreSQL's own modules alone: `amcheck` to `xml2`, `pg_stash_advice` and `pg_logicalinspect` among them, and no `vector`, `postgis`, `pg_partman`, or `pgmq`
- Row [02]: `apt-cache search '^postgresql-19-'` in that image after `apt-get update` against `trixie-pgdg main 19`
  - Result: PGDG builds for 19 `postgresql-19-partman`, `-pgvector`, `-postgis-3`, `-cron`, `-repack`, `-pgaudit`, and 70 more, no `pgmq`; `pgbouncer` 1.26.1 and `pgbackrest` sit in the same component
- Row [03]: Valkey 9.2.0 by its pin, `--aclfile /data/users.acl --dir /data`, the file written on the volume before the first start
  - Result: The default user took its `#<sha256>`; `ACL SETUSER` of a stream user then `ACL SAVE` wrote its line; `docker restart` kept both
- Row [04]: `valkey-cli ping` and `valkey-cli -e ping` with no password, a wrong one, `VALKEYCLI_AUTH`, and during the load of a 286 MB snapshot
  - Result: Plain: `NOAUTH`, `WRONGPASS` then `NOAUTH`, `PONG`, `LOADING`, each exit 0. With `-e`: exit 1, 1, 0, 1
- Row [05]: A stream user of decision [280] reaching keys
  - Result: `XADD` on its own key passed, on another key `NOPERM No permissions to access a key`, and `XGROUP CREATE` on its key passed
- Row [06]: SeaweedFS 4.55 by its pin under decision [265]'s flags, admin key from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`
  - Result:
    - As section 05.1 [04]
    - `docker stop` took 10.87 s and exit 137, `docker stop -t 90` 12.15 s and exit 0 after "stop send heartbeat and wait 10 seconds"
    - With `-volume.preStopSeconds=1` it took 1.78 s and exit 0
- Row [07]: `weed shell` fed one command on standard input through `docker exec -i`, with no `-master`
  - Result: It reached the master at its default; exit 0 on success, and exit 1 on a refused name (`bucket name must be between 3 and 63 characters`, `must not start with 'xn--'`) and on an unknown command
- Row [08]: `s3.configure -user b1 … -delete -apply` after the same without `-delete`; a bucket made twice; `s3.user.disable` and `s3.user.enable` of a bucket's identity
  - Result:
    - Listed action `Read:b1` and the credential left the identity, and `Write`, `List`, and `Tagging` stayed
    - `s3.configure` refused nothing for a bucket that did not exist
    - Second `s3.bucket.create` of `abc` exited 1 with `bucket abc already exists`
    - `s3.user.disable -name abc` answered `{"name":"abc","status":"disabled"}` and the identity's upload went from 200 to 403, and `s3.user.enable` back to 200
- Row [09]: `docker stop` of Valkey and of PostgreSQL
  - Result: 0.69 s and 0.37 s, each exit 0, PostgreSQL by its image's `SIGINT`

### [05.3]-[PROBES_RUN_FOR_THE_REFRESH]

Each ran on 2026-11-24 and 2026-11-25 on this Mac, every object named `zirbana-trial-plan-06-refresh-...` and removed by that name:
- Row [01]: `cargo deny check` of a scratch copy of `cfe6a82` with one member naming `sqlx` at `c7f014b897` through `[patch.crates-io]` (`postgres`, `runtime-tokio`), `jiff-sqlx` 1.0.0, `redis` 2.0.0-rc.4 (`acl`, `tokio-comp`), `jsonc-parser` 0.34.0 (`serde`), and `toml` 1.2.3 (`std`, `parse`, `serde`), with one `allow-git` row
  - Result: `advisories ok, bans ok, licenses ok, sources ok`, `hashbrown` 0.17.2 and `indexmap` 2.14.2 alone; `cargo check` of that member on `nightly-2026-11-23` passed in 27 s; crates.io holds no `sqlx` past 0.9.1
- Row [02]: The same check with a member naming `opentelemetry` 0.33.1, `opentelemetry_sdk` 0.33.1, and `opentelemetry-otlp` 0.33.1 at `http-proto` and `hyper-client`, at `logs` alone and with `trace` and `tracing-opentelemetry` 0.34.0
  - Result: `bans FAILED` both ways:
    - `anyhow` 1.0.105, which `deny.toml` refuses, through `prost-derive` 0.14.6 under `prost`
    - `rand` 0.9.5 beside the workspace's 0.10.4, which `opentelemetry_sdk` 0.33.1 takes through `opentelemetry-otlp`'s `http-proto` and the project's `main` still pins at 0.9
- Row [03]:
  - Member image built from `crates/catalog/src/postgres.Dockerfile` and run under decision [268]'s command
  - Template database with `vector`, `postgis`, `pg_textsearch`, `pgmq`, `pg_partman`, a table of 1,000 rows, and one queue
  - `CREATE DATABASE … TEMPLATE` five times, then 3 times under each `STRATEGY`
  - Result:
    - Ready in about 4 s
    - No background worker of `pg_textsearch`
    - `pg_partman`'s worker exited `FATAL: database "queue" does not exist` at each start
    - Template took 16 MB
    - Five copies 174 to 401 ms, `WAL_LOG` 209 to 241 ms, `FILE_COPY` 351 to 2,423 ms, none refused, each copy holding the rows, the six extensions, and the queue
- Row [04]: PgBouncer from the same image created as user `postgres` with decision [494]'s 2 files written before its start, the password holding a `"`
  - Result:
    - PgBouncer 1.26.1 listened on 6432
    - `postgres` and a new login role `app` each logged in through it, the second by the default `auth_query`, and a wrong password answered `SASL authentication failed`
- Row [05]: `rusty-s3` 0.12.0 read in source, and one signed call of each kind sent by `hyper` 1.13 to SeaweedFS 4.55 by its pin under decision [265]'s flags
  - Result:
    - Only `CreateBucket`, `PutObject`, and `GetBucketPolicy` are typed
    - Every signature is a presigned URL for service `s3` over `UNSIGNED-PAYLOAD`
    - `CreateBucket`, IAM `CreateUser`, `CreateAccessKey`, `PutUserPolicy`, and each `Put` and `Get` of policy, CORS, lifecycle, and versioning answered 200 or 204 in 10 to 112 ms
    - Share's key wrote its bucket and was refused 403 on another bucket, on each option call, and on IAM
    - Anonymous `GET` passed under `public` and an anonymous `PUT` did not
- Row [06]: One presigned IAM URL sent twice with 2 bodies, and with the body's hash in each place SigV4 holds it
  - Result:
    - Both bodies answered 200, so one admin URL ran any IAM call until it expired
    - Signed `x-amz-content-sha256` protected nothing
    - Signed `content-md5` held: the matching body 200, another 400, the header dropped 403
- Row [07]: `cargo deny check` of the signer's member
  - Result:
    - `rusty-s3` at its default `full` feature fails on a second `base64` (0.23.1 beside `bollard`'s 0.22.1)
    - `default-features = false` with `rustcrypto`, beside `md-5` 0.11 and `base64` 0.22, passes, and decision [544] takes `aws-lc-rs` in its place
- Row [08]: `s3.lifecycle.run-shard` through `weed shell`, and a 1-day rule over one back-dated object and one new
  - Result: It needs `-shards` and `-s3 <host:port of the S3 gRPC>`; `-shards 0-15 -s3 localhost:18333 -events 0` loaded every bucket's rules, passed in 1.83 s with exit 0, and removed the back-dated object alone
- Row [09]: Preflights against a bucket with a `cors` rule and one with none, under `-s3.allowedOrigins` unstated and then empty
  - Result:
    - Bucket's rule wins and refuses an origin it omits with 403
    - Bucket with none answered every origin with credentials allowed under the unstated `*`, and refused it with 403 under an empty value
    - `s3.bucket.quota` and `s3.bucket.quota.enforce` exist in 4.55
- Row [10]: A guest Lima 2.3.0 started alone (`template:docker-rootful`, Ubuntu 26.10, Docker 29.10.1) and the owner's Colima, each publishing Valkey on `127.0.0.1`
  - Result:
    - Both forward a guest `127.0.0.1` port to the Mac's `127.0.0.1` alone
    - Docker's draw takes 32768 onward in order inside the guest and handed out a port a Mac process held with no error
    - Mac-held port given to a create was accepted with the Mac's listener answering
      - Host agent's one warning (`failed to listen tcp`) was the only trace, with no retry for 60 s
    - Port drawn on the Mac by `127.0.0.1:0` was taken and answered in 0.43 to 1.52 s
    - Removed part's port was bindable 39 ms later and a create on it answered at once
- Row [11]: Binds on the Mac against holders on `127.0.0.1`, `0.0.0.0`, `[::1]`, and `[::]`
  - Result:
    - `std`'s bind on `127.0.0.1`, which sets `SO_REUSEADDR`, fails only for a `127.0.0.1` holder, and a `[::1]` holder takes `localhost` first
    - Bind on `[::1]` with `IPV6_V6ONLY` and no `SO_REUSEADDR` fails for a `[::1]` or dual-stack holder
    - Bind on `127.0.0.1` with no `SO_REUSEADDR` refused a removed part's port for 30 s while its clients' connections closed
- Row [12], run by the second round:
  - Part running on a kept port under Colima, a bind of that port on the Mac, and a create beside it naming the same `HostPort`
  - Result: The bind failed with `EADDRINUSE` with and without `SO_REUSEADDR`, and the create was accepted
    - New container answered `+PONG` once the old was removed, so a check before a recreate would replace a kept port

## [06]-[OTHER_PHASES]

### [06.1]-[WHAT_PHASE_06_NEEDS]

What each owed slice needs from other work, as of `cfe6a82`:

| [INDEX] | [FROM]                             | [SLICE]                |
| :-----: | :--------------------------------- | :--------------------- |
|  [01]   | Directing session                  | S9, S7, S10, S2, S12   |
|  [02]   | Directing session                  | S11, S6                |
|  [03]   | Owner                              | S1a's repository lines |
|  [04]   | Phase [W2] PostgreSQL store        | S9                     |
|  [05]   | Phase [04], owed                   | S8                     |
|  [06]   | Phase [05] `plan` and `apply`      | S11                    |
|  [07]   | Phase [05] `plan`, `apply`, `emit` | S10, S11               |
|  [08]   | Slice S5's rebuild                 | S6                     |
|  [09]   | Ledger                             | S11                    |
|  [10]   | Generators and kernels             | S2, S8                 |

What each source must give:
- Row [01]: Decisions [559] to [575], written from `research/work-model.md` section 06:
  - Decisions [559] to [563] and [565] give S9 its form, [566] S7's role bounds, and [564] S10's queue record
  - Decision [568] gives the Valkey servers S2 derives, and [570] S12's scope
- Row [02]: Written as decisions [580], [581], [593], and [594] on 2026-11-25:
  - What `exec` sets, starts, and exports, and the log driver of every part's body
- Row [03]: The first push of the member image's index to both registries (gap [04.1][20])
- Row [04]: The worker's SQL of decision [299], which does not exist, in whichever form row [01] decides
- Row [05]: Open rows [191] and [192], which decision [531]'s refusals under R2 name:
  - Description's key for the forms holding a field
  - `Field` variants for `bucket`'s four options
- Row [06]: The resolved instances, which both drop (`instances: _` at `crates/cli/src/commands/plan.rs:51` and `apply.rs:38`), and `docker` (`plan.rs:127`) and `emit::emitted` (`emit.rs:24`) reachable from `up` and `exec`
- Row [07]: A call of S10's writers, since every command that starts from the definition writes each app's file (decision [344])
  - `ci`, `rollback`, `restore`, and `relay` take it too
- Row [08]: Open row [197]'s faults, which S6 lands test-first where they are S6's own
- Row [09]: Rows for `opentelemetry-proto` and `prost`, whose log messages pass `deny.toml` where `opentelemetry-otlp` fails it (decisions [590] and [595], open row [198])
- Row [10]: The owner's decision that a refusal names the file and line of the writer's own TypeScript or Python source, decision [451]

### [06.2]-[WHAT_OTHER_PHASES_NEED]

| [INDEX] | [PHASE]                      |
| :-----: | :--------------------------- |
|  [01]   | [W2] PostgreSQL store        |
|  [02]   | [W2] Valkey store            |
|  [03]   | [07] One machine             |
|  [04]   | [08] Delivery                |
|  [05]   | [09] Acts and MCP            |
|  [06]   | [07] One machine, backup     |
|  [07]   | [07] One machine, store lock |
|  [08]   | [10] Breadth                 |
|  [09]   | [07] One machine, images     |

What each phase needs from phase [06]:
- Row [01]:
  - S1's image for its cases in `live-tests`, built from the Dockerfile of trial [12] until the image publishes
  - `deny.toml:37` gaining `zirbana-live-tests` among the wrappers of `zirbana-worker`
  - `sqlx` row of decision [532]
  - Trial [35]'s slot and key cases
- Row [02]:
  - Nothing of a member: it runs on `ghcr.io/valkey-io/valkey:9.2.0` by its pin now
  - `redis` 2.0.0-rc.4 row, and trial [33]'s facts of section 05.2 [04] and [05]:
    - `SET … IFEQ` answering nil and `DELEX … IFEQ` 0 on a wrong token
    - `XNACK` an unknown command, and `XREADGROUP … CLAIM` a syntax error
- Row [03]:
  - `store` crate, which gains its bucket form
  - Each member form and share procedure reached through a port an SSH channel forwards
  - S1's image published by digest
- Row [04]: S1's build for amd64 and arm64 on native runners in the release workflow:
  - Merged into one index pushed to GHCR and Docker Hub as gap [04.1][13] states
  - Extension list checked by trial [12]'s case, and each platform's manifest digest written into the pin
- Row [05]: `exec` on an instance or a container, and the session that holds an ephemeral container of a `local` row (decision [406])
- Row [06]:
  - Backup procedure, completing DESIGN:283's entry rule (`behind/stores.md` P1):
    - On the Valkey `kv()` form, `BGREWRITEAOF` and a copy of `appendonlydir`
    - On SeaweedFS, `weed filer.backup` into the environment's `backup` bucket
  - SeaweedFS's lifecycle pass on the supervisor timer of DESIGN:442
- Row [07]: Nothing: trial [04] ran on 2026-11-25, R2 holding the lock and B2 answering 501 to every conditional write
  - So stored state sits at `cloudflare.r2()`, and B2 is a `backup` bucket alone (decisions [548] and [556])
- Row [08]: Garage leaving object storage, RustFS at 1.0.6 with `RUSTFS_CHECK_UPDATE=false` (`behind/stores.md` F3, D4), and each vendor form's honoring of `bucket`'s four fields as section 04.8 lists it
- Row [09]:
  - Whether `tend` on a machine removes release images no container runs (`behind/open-rows-6-image-prune.md`):
    - Kamal prunes at each deploy and keeps images of the newest 5 containers
    - Coolify keeps images in use and the 2 newest unused per app each day
    - Dokku prunes at each deploy and keeps no earlier release
    - Dokploy runs `image prune --all` nightly, and Uncloud removes nothing
  - `ImageSummary.containers`, counted from API 1.51, lists what no container runs

Suites that can be written ahead now, because every input is settled by a decision or a run:
- S3: rows in `tests/src/catalog.rs` for each member's command, variables, port, volume path, and `ready`, from decisions [259] to [269] amended as section 01.1 states
- S4: `tests/src/store.rs`, from decisions [286], [360], and [366]
- S10: kept files of TypeScript, Python, and Rust for the portfolio app of SHAPE:171-181:
  - From decisions [292] to [298], [331], [344] to [353], [376], [388], and [495] to [502]
  - C# under decisions [295] as amended and [498]
- S1: `live-tests/tests/postgres_image_holds_its_extensions.rs`, from trial [12] and the Dockerfile of the trial for this file, and `member_image_reaches_one_digest.rs` from trial [38] once gaps [04.1][15] and [16] are answered
- Trials [33] and [34] as cases of `live-tests`, from section 05.2 [03] to [08]
- S2 waits on the resolver's shape, S5 on S3's records, and S11 and S12 on the commands of phase [05]
- S8's four fields of `bucket` wait on the drafted decision of gaps [04.8][06] to [11], then a fixture, a refused row, and a live case per field

## [07]-[UNVERIFIED]

- Unverified: whether SeaweedFS's master sends anything to `telemetry.seaweedfs.com` under `-master.telemetry=false`, settled by `tcpdump` in the guest during a start
- Unverified: whether `tsc --showConfig` expands `${configDir}` and an `extends` into a package, settled by `npx tsc --showConfig -p <app>` over such a `tsconfig.json`
- Unverified: the first `sqlx` release past 0.9.1 and whether it holds `c7f014b897`, settled by crates.io's `sqlx` versions when one appears
- Unverified: each member's loopback port and PgBouncer's under the engine's own Debian 13 guest file and on Linux
  - Settled by trial [36]'s case on each
  - On Linux, `docker-proxy` binds the host port itself
- Unverified: whether Lima retries a failed forward past 60 s, settled by holding the port 600 s and reading `ha.stderr.log` for `Forwarding`
- Unverified: a Mac process taking a part's port while the part is stopped and the guest restarts, settled by a listener on the port, `limactl stop`, `limactl start`, and `docker start`
- Unverified: whether a port drawn from the Mac's ephemeral range meets an outgoing connection holding it
  - Settled by 200 draws under a loop of outgoing connections, counting `failed to listen` lines
- Unverified: whether `NoncurrentVersionExpiration` under `versions: true` removes a noncurrent version in the lifecycle pass
  - Settled by one key written twice in a versioned bucket, its noncurrent entry back-dated, and the pass of decision [467]
- Unverified: the exit status of `s3.lifecycle.run-shard` when it refuses its arguments, settled by `printf 's3.lifecycle.run-shard -shards 0-15\n' | docker exec -i <container> weed shell; echo $?`
- Unverified: whether R2 and B2 take a presigned `PUT ?cors` and `?lifecycle` with a signed `content-md5`, settled by `signing::sign` against each vendor's endpoint
- Unverified: whether an R2 bucket made by API alone is served at a custom domain with no dashboard step, settled by `POST /accounts/:id/r2/buckets/:b/domains/custom`
- Unverified: whether VS Code, C# Dev Kit, and Rider forward a file event for a folder whose `.gitignore` is `*`, which stays a manual step of open row [119]
- Unverified: the member image giving one digest on 2 days and on a native amd64 runner (open row [174])
  - Settled by trial [38]'s case run a day apart and on such a runner
- Unverified: whether pgmq issue #583 occurs at decision [342]'s partition settings
  - Settled by a burst past pg_partman's premade partitions in the member image
- Unverified: an OpenTelemetry log exporter for `exec` that passes `deny.toml`, settled by `cargo deny check` over `opentelemetry-otlp` once `opentelemetry_sdk` names `rand` 0.10, or over a `wrappers` row letting `prost-derive` name `anyhow`
- Unverified: whether IAM `SetUserStatus Status=Inactive` refuses the identity's next upload with 403
  - Settled by one signed `POST /` with `Action=SetUserStatus&UserName=<identity>&Status=Inactive` against SeaweedFS 4.55, then a `PUT` with that identity's key
- Unverified: the check before a recreate under Lima alone, settled by the second round's run on the engine's own guest

## [08]-[DRAFTED_DECISIONS]

Rows [new-1] to [new-10] became decisions [214] and [482], [246], [333] and [470], [397], [360], [459], and [476], [265] and [466], [467], [544], [545], and [540] of `DESIGN.md` section 16 on 2026-11-25.
