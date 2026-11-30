# [FINDINGS]

Open findings of the nine code inventories, the peer and vendor notes, `rust-architecture-standard.md`, `test-architecture.md`, and Codex's verdict on the foundations, each traced to the task of `docs/PLAN.md` that closes it. Rows sit under the task that closes them, a row naming more tasks sits under each, and a task's commit deletes its rows. Rows closed by a landed commit, by an owner ruling (no case is added for coverage), or by another row stating the same finding are gone.

Row identifiers keep their source in a prefix, and a section number without a file names a section of that source:
- `MOD` `code-model.md`, `RES` `code-resolve.md`, `PLN` `code-planner.md`, `DRV` `code-drivers.md`, `CGN` `code-codegen.md`
- `SRF` `code-surface.md`, `WRK` `code-worker.md`, `TST` `code-tests.md`, `LIV` `code-live.md`
- `PEN`, `PCM`, `PNT`, `PST`, `POB`, `PWK` the `peers-*.md` note of engine, compute, network, stores, observation, and work
- `VND` `vendors-clients.md`, `vendors-audit.md`, `vendors-history.md`, `vendors-plugins.md`
- `RAS` `rust-architecture-standard.md` sections 13 and 14, `TAR` `test-architecture.md` sections 10 and 12
- `AF` Codex's verdict on a foundation section and its finding number, `SNP` the reading of the snapshots against DESIGN

Code paths sit under `crates/` unless they open with `tests/`, `live-tests/`, `packages/`, `xtask/`, or `docs/`. Line numbers of `tests/src` and `live-tests` moved when `f5fab88` cut those files, and each task reads its own lines from the tree it starts on.

## [01]-[INVENTORY_CORRECTIONS]

Claims of the inventories that a read of the tree at `5f157c0` found wrong or stale, which each task reading that inventory takes as corrected. Crate source the six crate inventories cite is unchanged since `02cb5cc`, and every finding a rebuild rests on holds.

Wrong:
- `code-model.md` reads 26 files with 18 to rebuild, and `providers/digitalocean.rs` holds 297 sizes and 16 regions
- `code-codegen.md`: `crates/codegen` is 3,972 lines, and `read(Property)` has 4 arms over the 27 variants of `catalog/lib.rs:26-54`
- `code-drivers.md`: 34 of the 40 `live-tests` files of `02cb5cc` name `zirbana_drivers`, and `Unanswered` sits at `error.rs:140`, made at 12 sites
- `code-planner.md`: `PlanError` holds 27 variants, and supervisor `planned` holds 9 lines past 150 columns
- `code-planner.md:151`: daemons in an `after` cycle take rank 0, so only the quadratic layering and the unrefused cycle hold
- `code-resolve.md:54`: `Machine<Wanted>` is set at `planner/docker.rs:314,478` and `cli/local.rs:64`, so its parameter has consumers
- `code-tests.md`: 31 snapshots are accepted, `document.rs` helpers reach 21 files, and `local.rs` holds 81 rows (55 at `:177`, 26 at `:206`)

Stale after `f5fab88` and `5f157c0`:
- `code-surface.md`: the cli manifest holds no `bollard-stubs`, `nutype`, or `hyper`
- `code-tests.md`: no snapshot is pending, the missing `proxy-buckets`, `proxy-fronts`, and `bases-python-virtual` exist, `gate:insta` waits on `gate:tsc` and `gate:uv`, and `commands/` holds 55 functions
- `code-live.md`: nine `[[test]]` targets with 39 dev-dependencies, 28 `mod` lines in `live.rs`, 29 `404` arms in 16 files, the busybox digest in 9 files
- `code-live.md`: the 300 ms sleep is gone, the lima sleeps sit at `:203-239`, and 20 files hold an error enum
- Kept counts hold: `tests` has 355 functions (334 keep, 21 rebuild), and `live-tests` has 154 (119 keep, 35 rebuild)

## [02]-[ROWS]

### [02.1]-[H3]

- PLN70 `supervisor.rs:303-312, tend.rs:101-107`: Five-variant discard match: lint rebuilt in Rasm
- RAS10 13 [21] lint table lacks `deprecated_attributes_without_note`: Add
- RAS11 13 [22] dylint revision: `rasm-lints` at Rasm HEAD

### [02.2]-[A4C]

- PST22 06.1 Kafka-protocol reader over streams: Capability no phase names; matrix row and ruling

### [02.3]-[A4D]

- VND14 audit 07.5 Fly.io, APNs, Postmark, 1Password, B2 neither: Typed decode at boundary per vendor

### [02.4]-[A5]

- AF11 Codex 02 [01]: OpenAPI Generator async Rust target, pinned JVM, proven on Apple silicon and Linux incl. ARM; no JVM for consumers
- AF12 Codex 02 [02]: Redocly `filter-in` and `bundle --remove-unused-components` in place of an own slicer
- AF60 Codex 07 [07]: Deterministic private manifests, deliberate features, both musl targets link

### [02.5]-[B1]

- AF65 Codex BRIEF [05]: No separate app-description file beside the root declaration
- MOD71 `document/app.rs:177 `Steady``: Rename to the field's word
- MOD72 `document/request.rs:130 `Objects``: Rename to a bucket request's options
- MOD73 `document/request.rs:208 `Named``: Rename to a named queue's options
- MOD74 `document/environment.rs:211 `Serve``: Noun for a `serves` entry
- MOD75 `document/environment.rs:264 `On``: Placement target noun
- MOD76 `types/category.rs:46 `Form``: Name for hosted form values
- MOD78 `document/app.rs:141 `Setting::Plain``: Variant spelled as its tag
- MOD79 `document/slots.rs:40 `Capacity::Digitalocean``: Spelled `DigitalOcean`
- PEN04 01.3 configuration languages: Consumer's own language and compiler (held)
- PCM07 02 YAML or dashboard: Typed definition (held)

### [02.6]-[DS1]

- AF24 Codex 03 [08]: Decode contract: precise decode error, then accumulated semantic refusals
- CGN28 `python/resources.rs:61-70`: Placement per build backend (DESIGN 05.5 [03] ruling)
- SRF81 DESIGN 19.6 vs 05.4: `emit` and engine folder contradiction ruled

### [02.7]-[DS3]

- WRK19 `src/decisions.rs:53-55`: Croner's builder; `@daily` owner ruling

### [02.8]-[DS4]

- PNT30 07.4 authorization category: Category ruling and build
- PNT34 08.4 no DESIGN section: Hardening design subject
- PNT35 09 facts overturned (Traefik Redis limiter, `tailscale-rs`, versions): Folded into design subjects
- PWK20 05.7 relay absorbs Svix: Owner ruling
- PWK21 07 [03]-[04] sandbox isolation; models and notifications: Owner rulings

### [02.9]-[DS5]

- PNT12 04.4 atomic configuration: Staged rename kept; proxy ruling (Traefik or Pingora)
- PNT20 05.5 names under `internal`: CoreDNS or `hickory-server` ruling and build
- PNT35 09 facts overturned (Traefik Redis limiter, `tailscale-rs`, versions): Folded into design subjects

### [02.10]-[DS6]

- SRF43 `tend` command name: Owner naming ruling
- SRF81 DESIGN 19.6 vs 05.4: `emit` and engine folder contradiction ruled
- PWK21 07 [03]-[04] sandbox isolation; models and notifications: Owner rulings

### [02.11]-[X1]

- AF14 Codex 02 [04]: Generated clients as private packages regenerated without compiling themselves; checked by regeneration and compile
- SRF49 `cli/session.rs:93-111, fixture.rs:47-55`: Protocol records in the description, clients generated
- WRK17 `src/messages.rs schema`: Messages in the description, generated per language

### [02.12]-[X2]

- AF38 Codex 05 [06]: Graph reachability rules in `xtask check` over `cargo metadata`; stale metrics references removed
- RES05 `catalog/lib.rs:313,289`: Bump writes version and digest as typed pin fields
- RES24 `catalog/bases.rs:23,162, node.rs:112`: One placement rule for base pins
- PLN33 `docker.rs:445, access.rs:15-19`: Registry, script, release pins in the bumped pin place
- CGN19 `python/builders.rs:432, typescript/builders.rs:56, xtask/lib.rs:124`: One generated-file header
- CGN33 `xtask/lib.rs:167-179`: Orphan walk covers `tests/fixtures/resources`
- CGN34 `xtask/lib.rs:112-116,156-166`: Fixture app files as insta snapshots plus compiler checks
- CGN35 `xtask/lib.rs:138`: Fixture documents not templated by `replace`
- CGN36 `xtask/lib.rs:209-214`: `write` writes `Directory.Build.props`; `check` refuses every differing manifest
- CGN37 `xtask/bump.rs:58-98`: Pins found by symbol
- CGN38 `xtask/bump.rs:20`: `PLATFORMS` derived from the build targets
- CGN39 `xtask/bump.rs:152-159`: Keep `regctl`
- CGN40 `xtask/tests/generated.rs`: Keep four cases; orphan case widened
- CGN44 `zirbana.schema.json:651-988`: DigitalOcean lists in the description refreshed by bump
- CGN47 code-codegen 02.6 names: Renames to IDL words; verbs for functions
- LIV65 `engine_binary_arrives/linux.Dockerfile:1-8`: Pins from `.config/mise.toml` via bump

### [02.13]-[X3]

- CGN34 `xtask/lib.rs:112-116,156-166`: Fixture app files as insta snapshots plus compiler checks
- TST68 `fixtures/resources C# and Rust files`: Compiled by their compilers or snapshot alone
- LIV65 `engine_binary_arrives/linux.Dockerfile:1-8`: Pins from `.config/mise.toml` via bump
- LIV66 `bases_build_an_app/python 3.14`: 3.15
- LIV67 `three fixture trees under `tests/``: Moved to the fixtures folder, joins and ignores updated
- TAR07 10 [08] fixture directories: Fixture tree layout

### [02.14]-[X4]

- TST76 06 `BUILT` digests wrong: Image rebuilt on amd64, digests from both registries

### [02.15]-[C1]

- AF25 Codex 04 [01]: Compiler-held split of pure declaration and planning from runtime clients
- AF26 Codex 04 [02]: Typed resource contracts in pure `plan`; effect crates depend on them; `deployment` composes execution
- AF27 Codex 04 [03]: Engine installer, mover, relay may use worker; worker uses no engine crate; no duplicate installer
- AF28 Codex 04 [04]: Delete `model`; values go to their owners
- AF29 Codex 04 [05]: Catalog and vendor facts in document; procedures under reconciliation; API execution under `integrations`
- AF30 Codex 04 [06]: Keep `state`; delete `fetch`; `reqwest::Client` at owning boundaries
- AF32 Codex 04 [08]: `compute` over `containers`, `background-work` over `work`; close actual differences from Rasm
- RAS17 13 concept split table [01]-[08]: Each concept whole on one side of a closure boundary
- RAS22 14 [07] `catalog`: Members and bases apart (AG03)
- RAS27 14 categories vs `Category` values: Folder words from engine fields

### [02.16]-[C2]

- AF31 Codex 04 [07]: Binary `zirbana`, private package `zirbana-cli`, published SDK `zirbana`
- AF32 Codex 04 [08]: `compute` over `containers`, `background-work` over `work`; close actual differences from Rasm
- MOD63 `document/Cargo.toml:28`: Rows grouped and ordered
- PLN08 `error.rs:33-98`: One error per crate of the new tree, in place of `PlanError`'s 27 variants
- PLN09 `error.rs:39,76,78`: No `#[from]` funnel of decode errors into one variant
- PLN10 `error.rs:49-68`: Typed fields (`Name`, `Reference`) in errors
- DRV02 `lib.rs:1`: Crate doc in each new crate root
- DRV08 `error.rs:125-245`: One error per crate
- RAS01 13 [02] flat `crates/*`: Category folders
- RAS02 13 [04] `src/`: No `src/`
- RAS03 13 [07] binary name: Ruling held (AF31)
- RAS09 13 [17]-[19] catalog groups, order, member manifests: Responsibility groups, dividers
- RAS21 14 [06] `drivers`: Refused, split by system
- RAS23 14 [08] `providers`: `vendors`
- RAS24 14 [09] `store`: `state`
- RAS26 14 [11] `cli`: Ruled (AF31)

### [02.17]-[T1]

- AF35 Codex 05 [03]: One PostgreSQL per run by a setup script outside test processes; SQLx test databases; the worker's installer
- AF37 Codex 05 [05]: Disposable endpoints and cleanup independent of the feature tested
- WRK58 `tests/memory.rs:22-38, task.rs:21-43`: Helpers once in the suite
- TST01 `Cargo.toml`: Suite manifests without comment-bearing ignores, `futures` where `now_or_never` is read
- TST02 `src/lib.rs`: Dividers; one foundation module (support crate)
- TST07 02.2 23 `Failure` enums: One error type of the support crate
- TST08 `src/docker.rs:37-147`: Shared helpers into the support crate
- TST09 `src/document.rs:11-40`: Decode and refusal helpers into the support crate
- TST10 02.2 document builders x7, x5, x4, x3: One builder set
- TST11 02.2 owner builders: One set
- TST12 02.2 process builders: One engine-process helper (artifact edge)
- TST13 02.2 machine fixtures `ONE`/`TWO`: One set
- TST70 seven `proptest!` blocks: `#[property_test]` or the form N08 settles
- TST74 05 Pebble-style real fakes: Served fakes from the support crate
- LIV02 `support.rs`: Rebuilt as the live foundation
- LIV03 03.1 socket helper x8: One Docker reach
- LIV05 03.1 part start x4: One part start
- LIV06 03.1 project clear x4, `volumes_too`: Clear by run label
- LIV07 03.1 22 `docker` CLI calls: Clear through `bollard`
- LIV08 03.1 Lima home x5: One Lima home
- LIV09 03.1 stand-in guest x2: One stand-in (Incus or Lima per ruling)
- LIV10 03.1 polls, `awaited`: One poll bounded by the system's own signal
- LIV11 03.1 SQLSTATE x3: One helper
- LIV12 03.1 Doppler and Cloudflare calls x2: One vendor helper
- LIV13 03.1 B2 region parse x2: One
- LIV14 03.1 Zig wrappers x2: One musl build
- LIV15 03.1 404 as absence, 29 arms in 16 files: One
- LIV16 03.1 busybox pin in 9 files: One constant
- LIV17 03.1 `SYSTEM` `cfg_select!` x9: One
- LIV18 03.1 20 per-file error enums: One error type
- LIV19 03.1 case modules used as helpers: Helpers from the foundation only
- LIV57 `session_outlives_its_caller.rs:180-192, tend_sweeps_this_computer.rs:106-117`: Isolation by run label, no refusal of foreign sessions
- LIV95 06 [05] Incus stand-in booting cloud-config: Stand-in for machine cases
- TAR02 10 [03] one binary per crate or subject: One suite binary per crate
- TAR06 10 [07] real binary driven: Artifact edge in support crate
- TAR10 10 [11] support crate: `zirbana-testing`

### [02.18]-[T2]

- AF33 Codex 05 [01]: No custom harness; keep `rstest`, `proptest`
- AF34 Codex 05 [02]: Explicit nextest profiles; a selected case fails on a missing prerequisite
- AF36 Codex 05 [04]: Every snapshot case runs in default packages; no partial runs under the unreferenced check
- TST72 04 split facts: Suite selection per settled harness; `here::` rename
- LIV01 `Cargo.toml, live.rs`: Package and its nine `[[test]]` targets gone, cases in their crate suites under need modules
- LIV04 03.1 plan pipeline x4: One library entry the binary also calls
- LIV62 `live.rs:1, two binaries`: Nightly features only where read
- LIV63 `six `#![cfg]` files, live.rs:4,25`: One gating place
- LIV87 05 selection: Capability selection per the settled harness (AF33, AF34)
- LIV88 05 `#[ignore]` uses: Inner cases apart from dead cases
- LIV89 05 group `sweep`, `threads-required`: Run label replaces serialization once the shared object is gone
- LIV90 05 rows [01]-[02] in live for a crate edge: Move to ordinary suites
- RAS08 13 [16] suite placement: Per settled harness
- TAR01 10 [01]-[02] unit beside code, crate `tests/`: Weighed against Rasm mirror in the harness ruling
- TAR04 10 [05] Docker-needing tests run ordinarily: Profile ruling
- TAR05 10 [06] credentials off the ordinary path: Explicit profiles
- TAR09 10 [10] nextest `ci` profile, groups: One configuration

### [02.19]-[T3]

- AF40 Codex 05 [08]: Release conformance needs all four SDK languages, packaged SDKs, reviewed canonical document
- TAR11 10 [12] per-language suites plus engine conformance: Contract suite

### [02.20]-[D01]

- AF22 Codex 03 [01]: `facet` refused: the `serde` stack, `schemars`, and `nutype` stay, and a projection with typed roles binds
- AF28 Codex 04 [04]: Delete `model`; values go to their owners
- MOD01 `types/category.rs:46`: One `Form` per category; `holds` total over object-storage forms
- MOD03 `types/category.rs:58-60`: Tag text stated once (`strum` with serde rename), no `Display` via serializer
- MOD06 `types/identity.rs:1-464`: Split by concept: text rules, identities, `Part`, role names
- MOD08 `types/identity.rs:68-71,135-160`: `match` over `&str` in place of `binary_search` of hand-sorted lists
- MOD09 `types/identity.rs:228-248, document/lib.rs:99-107`: One schema macro (or derive per A2)
- MOD10 `types/identity.rs:310-316`: No listing of every `Refusal` to discard one; the lint forcing it rebuilt in Rasm
- MOD11 `types/identity.rs:343-354`: `Thing` renamed; `Subject::Thing` keeps one meaning
- MOD12 `types/identity.rs:371-389`: `Thing::word` parses once
- MOD13 `types/keep.rs:274`: `notify` decoded as a variant, not compared as text
- MOD14 `types/keep.rs:281, document/request.rs:275`: One codec in place of a private `Stated` in each file
- MOD15 `types/keep.rs:20, document/local.rs:143`: One argument-vector shape
- MOD16 `types/measure.rs:68`: Fractional bytes refused, not truncated
- MOD17 `types/refusal.rs:220`: Delete `Field::Window`
- MOD18 `types/refusal.rs:127-187`: `Subject`, `Field` hold `VariableName`, `Program`, `Reference`
- MOD19 `types/refusal.rs:277-279`: `By::Unformed` typed member, `By::Capacity` unsigned
- MOD21 `types/refusal.rs:27,94`: `Rule::Unit`, `Rule::Queue` out of the document rule set
- MOD22 `types/refusal.rs:300-320`: `grouped`, `repeated` replaced by one form (`itertools`)
- MOD23 DESIGN 02.5: Add `By::Postgres`
- MOD30 `types/secret.rs:11`: `Generated` renamed to its noun
- MOD76 `types/category.rs:46 `Form``: Name for hosted form values
- MOD80 code-model 02.4 participle list: Functions take verbs or nouns
- MOD81 `types/identity.rs:103, document/app.rs:370`: Each `named` function renamed apart
- MOD84 `tests/src/{identity,vendors}.rs`: Move into the subject suites
- MOD88 code-model 03 [05]: `Form` per category
- MOD90 code-model 03 [07]: `Refusal` one variant per relation; `By` loses release-limit words
- PLN66 `supervisor.rs:61, docker.rs:32`: `OWN` prefix in a shared owner of product identity
- CGN25 `csharp.rs:126, typescript/resources.rs:65`: `ReverseProxy` out of `Category` (member role)
- CGN42 `zirbana.schema.json grammar strings`: `Duration`, `Size`, `Days`, `Http`, ... carry pattern or format
- TST14 `keep.rs:51-56, resolver.rs:51, supervisor.rs:206`: Refusals compared as sets of values, not rendered text
- PWK14 03.3 output-line ready check, `after` conditions, D-Bus reads: Rows in `keep` and `after`

### [02.21]-[D02]

- AF29 Codex 04 [05]: Catalog and vendor facts in document; procedures under reconciliation; API execution under `integrations`
- MOD07 `types/identity.rs:56-80,403-410`: `EngineRole`, suffixes, `engine_role` into the PostgreSQL member module
- RES01 `catalog/lib.rs:216-330`: One member value per file and one list, in place of five `match` functions
- RES02 `catalog/lib.rs:88-90,244-246`: RustFS and Zitadel pins and ports in their own files
- RES04 `catalog/lib.rs:250,298`: `oci-spec` `Reference::tag`, `digest` in place of `const fn` parsers
- RES05 `catalog/lib.rs:313,289`: Bump writes version and digest as typed pin fields
- RES06 `catalog/lib.rs:96`: `instance` tuple as named fields
- RES08 `catalog/lib.rs:127,131`: Rename coined `Unit`, `Machine`
- RES09 `catalog/lib.rs:146, postgres.rs:97,203`: One source for a form's secrets and volume
- RES10 `catalog/lib.rs:12`: One derive for a fieldless word
- RES11 `catalog/lib.rs:59`: `Widening` to RFC 6749's client type
- RES12 `catalog/lib.rs:75,81`: `Use`, `Reach` renamed to nouns
- RES13 `catalog/lib.rs:321`: Name as a constant, no `expect` per call
- RES16 `catalog/postgres.rs:152`: Hazard kinds as a closed enum
- RES17 `catalog/postgres.rs:182, valkey.rs:42`: uid and gid `999` stated once
- RES20 `catalog/bases.rs:49-117`: One source option type for `build`, `cache`, `env`
- RES21 `catalog/bases.rs:76,148`: .NET project typed as a file
- RES22 `catalog/bases.rs:134`: Resources file as a named record
- RES24 `catalog/bases.rs:23,162, node.rs:112`: One placement rule for base pins
- RES25 `catalog/bases.rs:223, closure.rs:113, planner/docker.rs:368,474`: One RFC 8785 digest function
- RES28 `catalog/bases/recipe.rs:34, bases.rs:193-216`: Cache mounts formatted once
- RES75 code-resolve 02.5 participle functions: Verbs
- RES76 `catalog/lib.rs:111, resolver/instances.rs:24, closure.rs:16, bucket.rs:62`: Participle and broad type names renamed
- RES83 code-resolve 03 [06]: Member values with annotations, references resolved at apply
- RES84 code-resolve 03 [07]: `CONNECT` revoked from `PUBLIC`; image per major
- RES85 code-resolve 03 [08]: Extension levels per major as data
- PLN84 `variables.rs:133-166`: Ports named, not by list position
- CGN21 `codegen/lib.rs:12-67`: Property value type and secrecy stated in catalog
- TST40 `members.rs:84`: Rebuilt to secret draw and secret-free `Debug`
- TST41 `members.rs:124`: Rebuilt to quote doubling and include order
- PST08 02.1 grants from folder, structure hash: Held
- PST11 03.1 per-request kept server and shared cache: Held split
- PST16 04.1 MinIO archived: Members stand
- PST23 07.1 vector in PostgreSQL: Held

### [02.22]-[D03]

- MOD02 `types/category.rs:44-55`: Vendor description, slot, credential, and forms in the vendor's module
- MOD29 `types/secret.rs:25`: One typed variable name per credential, the vendor client's own
- MOD61 `document/slots.rs:10-63`: Vendor slots into vendor modules
- MOD64 `providers/digitalocean.rs:27-323`: 297 sizes and 16 regions written by `cargo xtask bump` through the generated client
- MOD65 `providers/digitalocean.rs:19,22`: `size`, `region` typed by the known names
- MOD66 `providers/lib.rs:6-19`: No central `serves`, `credential` matches
- MOD67 `providers/doppler.rs, tailscale.rs`: Vendor module holds its value types and credential
- MOD68 `providers/{backblaze,tailscale,digitalocean}.rs`: Credential names of the vendor client, not of Terraform providers
- MOD69 `providers/cloudflare.rs:11-36`: Keep `API`, `REGION`, `endpoint` in the Cloudflare module
- MOD70 `providers/Cargo.toml:5, ARCH 02.4, 06.2 [08]`: Provider-resource mapping text deleted
- MOD84 `tests/src/{identity,vendors}.rs`: Move into the subject suites
- MOD85 code-model 03 [01]-[02]: Vendor module owns forms, slot, credential, known names from vendor source
- MOD89 code-model 03 [06]: Product words over vendor fields (`server({ size, region })`)
- RES50 `resolver/secrets.rs:15-38`: Vendor value states its credential; no per-vendor `match`
- CGN44 `zirbana.schema.json:651-988`: DigitalOcean lists in the description refreshed by bump
- SRF12 `cli/host.rs:43-48`: Vendor variables map derived from vendor modules
- PEN11 03.3 raw vendor fields: Product words mapped with refusals
- VND20 history 09 [07] names break on regeneration: Product words absorb vendor names
- RAS28 14 vendor placement: Vendor facts in vendor units

### [02.23]-[D04]

- AF22 Codex 03 [01]: `facet` refused: the `serde` stack, `schemars`, and `nutype` stay, and a projection with typed roles binds
- AF24 Codex 03 [08]: Decode contract: precise decode error, then accumulated semantic refusals
- MOD05 `types/category.rs:24, document/request.rs:112`: One mapping into `Category`
- MOD15 `types/keep.rs:20, document/local.rs:143`: One argument-vector shape
- MOD31 `types/tagged.rs:81`: Decode refusals keep their `Rule`, not serde text
- MOD33 `document/lib.rs:53`: Environments keyed by name
- MOD34 `document/lib.rs:56`: `bucketed` renamed
- MOD35 `document/lib.rs:71-81`: Decode contract per A2 (first precise decode error, accumulated check)
- MOD36 `document/app.rs:205`: Delete forwarding `variable`
- MOD37 `document/app.rs:122-129`: `Need` holds a map keyed by `Property`
- MOD38 `document/app.rs:267`: `Interface` named fields in place of `.instance.1`
- MOD39 `document/app.rs:331-363`: `names` flattened under depth 3
- MOD40 `document/app.rs:92-106, request.rs:68-93`: No hand `Tagged` and tag enums for flattened `Base` and `Request`
- MOD41 `document/app.rs:187-200, local.rs:277-287`: One image-reference grammar
- MOD43 `document/environment.rs:440-474`: `broken` split by rule group
- MOD44 `document/environment.rs:547-576`: `routes` returns a named record
- MOD45 `document/environment.rs:429-435`: Daemon graph on `petgraph` `DiGraphMap`
- MOD46 `document/environment.rs:479`: Apps looked up by key
- MOD49 `document/environment.rs:154-155`: Empty weekday refusal prints the field, not `"[]"`
- MOD50 `document/local.rs:299-352`: One path grammar with `inside` and `HttpPath`
- MOD51 `document/local.rs:184-200`: `Bare` and `Absolute` as one type
- MOD52 `document/local.rs:255-262,44-51, app.rs:158-165`: One limits shape
- MOD53 `document/local.rs:22-25`: `DockerStart` folded into `Start`
- MOD54 `document/local.rs:267`: `expect` reason names `maxFiles`
- MOD55 `document/local.rs:249`: `Binary::File` typed path
- MOD56 `document/request.rs:95-110`: Derived serialize in place of six `collect_map` arms
- MOD57 `document/request.rs:286-292`: `holds` total over object storage; read by the resolution refusal
- MOD58 `document/request.rs:326`: `url::ParseError` kept as source
- MOD59 `document/request.rs:181-186`: Typed refusal for a named queue beside `database`
- MOD60 `document/request.rs:126-258`: Each request's options in its member's module
- MOD71 `document/app.rs:177 `Steady``: Rename to the field's word
- MOD72 `document/request.rs:130 `Objects``: Rename to a bucket request's options
- MOD73 `document/request.rs:208 `Named``: Rename to a named queue's options
- MOD74 `document/environment.rs:211 `Serve``: Noun for a `serves` entry
- MOD75 `document/environment.rs:264 `On``: Placement target noun
- MOD77 `document/local.rs:22 `DockerStart``: Folded (MOD53)
- MOD78 `document/app.rs:141 `Setting::Plain``: Variant spelled as its tag
- MOD79 `document/slots.rs:40 `Capacity::Digitalocean``: Spelled `DigitalOcean`
- MOD80 code-model 02.4 participle list: Functions take verbs or nouns
- MOD81 `types/identity.rs:103, document/app.rs:370`: Each `named` function renamed apart
- MOD82 `tests/src/document.rs:94-98`: Refusals compared as typed values
- MOD86 code-model 03 [03]: Strict closed records refusing at a path
- PLN17 `plan.rs:292-294`: Route type displays itself
- CGN04 `document/app.rs:51, environment.rs:82-380, slots.rs:15-61`: Builder names and positions compiler-checked (ordinals per AF23)
- CGN43 `zirbana.schema.json:1924-2524`: Request words stated once
- SRF18 `cli/emit.rs:69-95`: Record paths from the decode, not field text
- SRF19 `cli/emit.rs:96-118`: `Subject` to record mapping in document
- TST17 `document.rs:22-27, routes.rs:217, shares.rs:178,300, users.rs:67`: Set equality, not `len && all`
- TST46 `local.rs:177,206`: One row per partition, of 81 rows (55 at `:177`, 26 at `:206`)
- TST47 `local.rs:238,248`: Keep program grammar limits
- TST48 `apps.rs:40-63`: Distinct partitions only
- PEN01 01.3 live process: Declaration stays data a document holds

### [02.24]-[D05]

- AF01 Codex 01 [01]: Resource identity apart from operation identity; replacement journaled as create, ready, cutover, delete
- AF02 Codex 01 [02]: Journal holds request identity, fingerprint, idempotency, receipt, physical id, outcome; a timeout is unresolved
- AF05 Codex 01 [05]: Saved plan bound to input, revision, digests, versions, state revisions, observations; a re-diff only narrows
- AF06 Codex 01 [06]: Destroy order from prior and desired topology; a move is a durable sequence (provision, copy, verify, fence, cutover, retire)
- AF07 Codex 01 [07]: Store minimal last-applied fields or fingerprints of live objects to tell user change from drift
- AF08 Codex 01 [08]: `petgraph` `DiGraphMap` with typed ids; semaphores bound concurrency, rate limits apart; failures block dependents
- AF10 Codex 01 [10]: Plan never mutates; unavailable endpoint is a deferred observation; mutation-based checks move to apply
- AF26 Codex 04 [02]: Typed resource contracts in pure `plan`; effect crates depend on them; `deployment` composes execution
- RES81 code-resolve 03 [04]: Stale-plan refusal
- RES90 code-resolve 03 [14]: Pure reconcile then executor over one plan
- PLN01 code-planner 02 table: Eleven change vocabularies become one step set over one graph
- PLN02 `plan.rs:23-66,246-258`: Plan prints the step type, no printer arm per kind
- PLN03 code-planner 02: Every step carries cause, identity, edges; no order by position
- PLN04 code-planner 02, DESIGN 07.4: Part order (server, gate, pooler, gate, shares) as edges a plan prints
- PLN05 ARCH 02.1: Unit as a real type of the plan
- PLN07 `lib.rs:19, machine.rs:39, share.rs:166, tend.rs:52`: Four `Held` types renamed apart
- PLN11 `error.rs:87`: Refusals stay `Refusal`, not wrapped as error
- PLN13 `plan.rs:79-82`: `Local` and `Placed` no longer joined in one `Plan`
- PLN14 `plan.rs:23-66`: `Thing`, `Act` restatements deleted
- PLN15 `plan.rs:104-116,230-231`: Delete speculative `Local<C>` parameter
- PLN16 `plan.rs:119-123,217`: `Install.version` derived by the operation; engine-copy diff judged in plan
- PLN19 `plan.rs:236`: Engine row as a typed pair
- PLN20 `plan.rs:149-157`: `Copies` to replica count; `Runs` removed
- PLN23 `docker.rs:480,534`: Waves replaced by edges
- PLN54 `proxy.rs:72-81`: Proxy change as a step
- PLN89 code-planner 04 [01]-[06]: Compose plan graph, objects through consumers, Uncloud states and rollout, Pulumi steps, OpenTofu walk
- PLN93 code-planner 04 [10]: Plan carries observed basis apply checks
- DRV04 `docker.rs:55, supervisor.rs:46, error.rs:65`: `Reach`, `On`, `At` become one `Endpoint`
- DRV82 code-drivers 03 [01]: Observed, reconcile, executor split
- SRF27 `cli/commands/plan.rs:53-98, apply.rs:81`: Plan phases stated by the plan; no `Mode` flag
- SRF28 `cli/commands/plan.rs:78-86`: Endpoint from plan, not a tuple
- SRF64 code-surface 03 [01]: `local` guest and container phases as plan steps
- TST15 `access.rs:40-46, guest.rs, plan.rs:157`: Docker release read from `RELEASE`
- PEN06 02.4 one record for everything: Live systems read, not mirrored (with AF07 fingerprints)
- PEN07 02.4 no single plan across kinds: One graph
- VND24 plugins 01.4 unknown values: `Value<T>` with typed producer
- VND25 plugins 01.5 [02]-[03] plan validity, apply consistency: Apply re-render rule
- VND28 plugins 01.5 [08] import then read: Import step reads first
- SNP04 plan-placed: No DESIGN line states "running its base's entry continuously", `to container:search`, or the JSON nulls

### [02.25]-[D06]

- AF09 Codex 01 [09]: One placement requirements model; cluster placement observed from Kubernetes, never claimed
- MOD20 `types/refusal.rs:240-265`: `Cluster`, `Copies`, `Choice`, `Changed` leave as placement and cluster land
- MOD42 `document/app.rs:228-269`: `given` folder rewrite moves to resolution
- MOD47 `document/environment.rs:403-414`: Route host default moves to resolution
- MOD57 `document/request.rs:286-292`: `holds` total over object storage; read by the resolution refusal
- RES35 `resolver/lib.rs:30, placement.rs:34`: One path; `local` an environment of this computer
- RES36 `resolver/lib.rs:36, instances.rs:107`: Unformed member refused once
- RES37 `resolver/lib.rs:62`: `validated` or `partition_map` for accumulation
- RES38 resolver 10 sites of `Unhonored`: One constructor per relation
- RES39 `resolver/placement.rs:124-140`: Derived placement replaces `Several`, `Choice`, `Copies` refusals
- RES40 `resolver/placement.rs:109,119,133`: Place row as a named type
- RES41 `resolver/placement.rs:35-42`: Nesting under 3
- RES42 `resolver/placement.rs:148-156, instances.rs:46-47`: One `Member` enum
- RES43 `resolver/instances.rs:99-104`: Keep form order
- RES44 `resolver/instances.rs:57-62`: `serves` of named buckets and caches (DESIGN 14.2)
- RES46 `resolver/processes.rs:40-46`: Ranking: stay, fewest of process, fewest things, name; recorded
- RES47 `resolver/processes.rs:15`: `Run` renamed
- RES48 `resolver/keep.rs:36-40`: Keep row tables
- RES49 `resolver/keep.rs:14`: Bound moves to the duration decode; drop `serde_jcs` row
- RES50 `resolver/secrets.rs:15-38`: Vendor value states its credential; no per-vendor `match`
- RES51 `resolver/shares.rs:53-185`: Walk split; six local types named
- RES52 `resolver/shares.rs:15`: Each weight under a name of its own
- RES75 code-resolve 02.5 participle functions: Verbs
- RES76 `catalog/lib.rs:111, resolver/instances.rs:24, closure.rs:16, bucket.rs:62`: Participle and broad type names renamed
- RES80 code-resolve 03 [03]: Feasibility then ranking placement
- RES82 code-resolve 03 [05]: Request apart from recipe, one parameter order
- RES87 code-resolve 03 [10]-[11]: Lineage, serial, `If-Match`, per-unit journal
- RES89 code-resolve 03 [13]: Conditional put as typed mode per vendor (B2's 501)
- RES92 code-resolve 04 placement: Capacity, stateful stickiness, ranking, record read back
- PLN18 `plan.rs:220-228`: `unheld` secret check beside the secret store read
- PLN88 `variables.rs:51-52`: No proxy pulled in by category check
- TST14 `keep.rs:51-56, resolver.rs:51, supervisor.rs:206`: Refusals compared as sets of values, not rendered text
- TST61 `spellings.rs:106-108`: Strategy built to the rule, no `prop_filter`
- PCM12 02 own work: placement derived and recorded: Placement model
- PNT22 06.4 plan-time secret refusal: Held; through vendor modules
- PWK11 03.3 refusal per supervisor: Held
- SNP01 `resolver/processes.rs`: Replicas split by name: `plan-placed` shows `box (2), web (1)` where DESIGN 14.4's ranking gives `web (2), box (1)`

### [02.26]-[D07]

- AF02 Codex 01 [02]: Journal holds request identity, fingerprint, idempotency, receipt, physical id, outcome; a timeout is unresolved
- AF03 Codex 01 [03]: One versioned unit manifest (holder, generation, journal head, checkpoint); no takeover while a holder can mutate
- AF04 Codex 01 [04]: Logical ownership apart from mutation scope; untaggable objects need a durable claim or explicit import
- AF07 Codex 01 [07]: Store minimal last-applied fields or fingerprints of live objects to tell user change from drift
- AF58 Codex 07 [05]: Official AWS S3 SDK replaces `rusty-s3` for R2, SeaweedFS, B2
- RES53 `store/exchange.rs:31,39`: HTTP client leaves the store for `reqwest` at owners
- RES54 `store/file.rs:17`: Atomic writer moves to its non-store readers' owner
- RES55 `store/file.rs:30-51`: Keep file form
- RES57 `store/record.rs:97-144`: Keep secret draws
- RES58 `store/record.rs:38`: Shares keyed by a typed key
- RES59 `store/bucket.rs:256-263`: Conditional state writes, journal, lineage, serial
- RES60 `store/bucket.rs:257`: Seal to every operator and CI
- RES61 `store/bucket.rs:229-240`: Bounded claim retry
- RES62 `store/bucket.rs:248`: Flat result type
- RES63 `store/bucket.rs:103`: History keys unique per generation
- RES65 `store/bucket.rs free functions`: Methods of `Store`
- RES67 `store/error.rs:26-65`: Error split per concern
- RES74 executor (DESIGN 22.4): Journal per step, resume of unfinished generation
- RES75 code-resolve 02.5 participle functions: Verbs
- RES76 `catalog/lib.rs:111, resolver/instances.rs:24, closure.rs:16, bucket.rs:62`: Participle and broad type names renamed
- RES77 `tests/src/bucket.rs:27-57`: Object-key restatement and substring asserts rebuilt
- RES88 code-resolve 03 [12]: Every operator and CI as recipients, root key rotation
- RES96 code-resolve 04 stored things: Records for unit state, history, certificates, host keys
- RES97 code-resolve 04 locks: Account lock across units, resume, CI takeover
- TST52 `files.rs:106-120`: Lock case over a barrier
- TST64 `store.rs:233-243`: Reserved bound socket, no freed-port probe
- TST65 `store.rs:181-193`: Its cases as rows
- TST67 `bucket.rs:54-56`: One `assert_eq!` of the message
- LIV47 `store_locks_a_unit.rs:307`: Exact asserts
- PEN06 02.4 one record for everything: Live systems read, not mirrored (with AF07 fingerprints)
- PEN08 02.4 lock per state file: Account lock across dependent units
- PNT04 02.4 no lock across runs: Unit lock
- VND11 clients 07.4 ownership marks, record per resource: Marks and state records
- VND29 plugins 01.5 [09]-[10] sensitive, write-only: Marks and nullification in state

### [02.27]-[D08]

- AF08 Codex 01 [08]: `petgraph` `DiGraphMap` with typed ids; semaphores bound concurrency, rate limits apart; failures block dependents
- RES68 `executor/lib.rs:14-22`: Delete `Drivers`; walk joins `plan`
- RES69 `executor/lib.rs:26`: One calling form
- RES70 `executor/lib.rs:71-87`: One walk over shares, vendors, machines, containers, daemons
- RES71 `executor/lib.rs:29-39`: `NoOp` as a step action
- RES72 `executor/lib.rs:56-61`: Keep accumulation of daemon failures
- RES73 `executor/lib.rs:65`: `guested` renamed
- RES74 executor (DESIGN 22.4): Journal per step, resume of unfinished generation
- RES90 code-resolve 03 [14]: Pure reconcile then executor over one plan
- DRV19 `docker.rs:279-377`: Route fallback, undo, recreate order leave for the walk
- SRF33 `cli/commands/apply.rs:26`: `Here` deleted with `Drivers`

### [02.28]-[D09]

- RES56 `store/record.rs:146-201`: Port draws move to Docker
- PLN21 `docker.rs:483-498,536-537`: Networks and volumes as wanted objects
- PLN22 `docker.rs:513,658-671`: Container change as named states
- PLN23 `docker.rs:480,534`: Waves replaced by edges
- PLN24 `docker.rs:305`: Observed containers keyed by name
- PLN25 `docker.rs:322-359`: Reverse proxy not special-cased in the container planner
- PLN26 `docker.rs:324,352`: Loopback port as a typed value, not a nested result
- PLN28 `docker.rs:370-372,89-96`: Secrets typed in `Env`; redaction by type
- PLN29 `docker.rs:394-397`: One walk over names
- PLN30 `docker.rs:405-406`: Platforms typed (`oci-spec` platform), keyed lookup
- PLN31 `docker.rs:219-230`: Keep error-text judgments where Docker gives no code
- PLN32 `docker.rs:287-291`: CIDR by a network type crate (ledger row)
- PLN33 `docker.rs:445, access.rs:15-19`: Registry, script, release pins in the bumped pin place
- PLN34 `docker.rs:520-529`: Match naming every variant goes with uniform steps
- PLN35 `docker.rs:532-533`: Pulls as an ordered set keyed by name and digest
- PLN36 `docker.rs:649-652`: Label keys without per-lookup allocation
- PLN37 `docker.rs:654-680`: Keep `resources!` classification
- PLN38 `docker.rs density`: Lines past 150 columns rebuilt as declarations
- PLN47 `folder.rs:67-95`: `Own`, `kept` renamed
- PLN48 `folder.rs:38,17`: One `SESSION` word
- PLN49 `folder.rs:6`: Folder imports no `docker::guest::NAME` (cycle, AG03)
- PLN89 code-planner 04 [01]-[06]: Compose plan graph, objects through consumers, Uncloud states and rollout, Pulumi steps, OpenTofu walk
- PLN90 code-planner 04 [07]: Unit diff into stop, start, restart, reload sets
- PLN92 code-planner 04 [09]: Facts gathered as typed values first
- PLN102 code-planner 05 endpoint refusals: Refuse container defaults a guest or Linux daemon lacks (DESIGN 17.1)
- DRV03 crate-wide participles: Verbs (`connect`, `observe`, `apply`)
- DRV04 `docker.rs:55, supervisor.rs:46, error.rs:65`: `Reach`, `On`, `At` become one `Endpoint`
- DRV05 16 sites of `NotFound`: One absence rule
- DRV09 `error.rs coined variants`: Field names for variants
- DRV10 `error.rs:140`: `Unanswered`, made at 12 sites, split into typed missing fields
- DRV11 `error.rs:75-102, share/valkey.rs:120`: `Call` variants named for what they are
- DRV12 `error.rs:274-290`: Keep message-text classification (no API code)
- DRV13 `error.rs:284-287`: Error round trip through `bollard` IOError removed or contained
- DRV15 `docker.rs:107-141`: Keep custom transport
- DRV16 `docker.rs:116-119`: Keep `X-Registry-Auth` re-encode; record `bollard` defect
- DRV17 `docker.rs:120-130`: Pool or reuse `dial-stdio` channels per plan
- DRV18 `docker.rs:63-68`: No `Deref` to `bollard::Docker`
- DRV19 `docker.rs:279-377`: Route fallback, undo, recreate order leave for the walk
- DRV20 `docker.rs:164`: `archived` takes `Upload`
- DRV21 `docker.rs:242-294, context.rs:53-54`: One upload builder
- DRV22 `docker.rs:228-246`: Staged write without `mv` in the image
- DRV23 `docker.rs:234, context.rs:77, probe.rs:53`: One command-line renderer
- DRV24 `docker.rs:152`: Platform variant kept
- DRV35 `docker/probe.rs:37`: Keep `since` form
- DRV82 code-drivers 03 [01]: Observed, reconcile, executor split
- SRF50 `cli/fixture.rs:125-142`: Inspect answers judged by docker's owner, one port-map parse
- TST16 `docker.rs:37,322, parts.rs:260,281, docker.rs:485`: Pins read from their constants
- TST29 `docker.rs:152-153`: Bare-body case without pasted hashes
- TST30 `docker.rs:250`: Rows derived from `ContainerUpdateBody` keys
- TST32 `docker.rs:477`: Assert prints values
- TST33 `docker.rs:575-582`: Keep secret-free `Debug` case
- TST51 `deadline.rs:119`: Keep property, harness per N08
- TST57 `probe.rs:18-27`: Rebuilt to rounding-up behavior
- LIV23 `ready_holds_until_the_probe_passes.rs:109-124`: Docker events, no sleep, no polls
- LIV36 `docker_answers_at_the_named_version.rs:22-23`: Variant and Docker's own refusal
- LIV47 `apply_brings_docker_to_local.rs:175-186`: Exact asserts
- LIV73 04 [17] ready_holds: One table per stop kind
- PWK12 03.3 ready gate, rotation both: Held

### [02.29]-[D10]

- PLN12 `error.rs:13`: Error messages own no constant of another module
- PLN33 `docker.rs:445, access.rs:15-19`: Registry, script, release pins in the bumped pin place
- PLN39 `docker/access.rs:5,51-71`: Rerun as data; driver builds the process
- PLN40 `docker/access.rs:34-40,53-56`: Accounts through `sysinfo` users
- PLN41 `docker/access.rs:43-49`: One install form for computer and machine
- PLN42 `docker/guest.rs:39-69`: Lima file typed from `limactl generate-jsonschema`
- PLN43 `docker/guest.rs:101-105,33`: Guest edits as field changes, not `yq` text
- PLN44 `docker/guest.rs:84-88`: Every Lima status decoded
- PLN45 `docker/guest.rs:140-154`: Keep login agent through the supervisor model
- DRV03 crate-wide participles: Verbs (`connect`, `observe`, `apply`)
- DRV32 `docker/access.rs:24-35`: Keep `systemctl cat` presence rule
- DRV33 `docker/context.rs:41`: Log driver word stays text (bollard types it so)
- DRV34 `docker/guest.rs:43-48`: Keep Lima pin per architecture
- DRV36 `docker/sweep.rs:66-72, supervisor.rs:344-351`: One folder listing
- DRV37 `docker/sweep.rs:73-89`: Dedup without map round trip
- TST15 `access.rs:40-46, guest.rs, plan.rs:157`: Docker release read from `RELEASE`
- LIV21 `here/answered.rs:27,47,107,110`: Bound unlistened socket
- LIV22 `guest_starts_under_its_home.rs:174`: Reserved port
- LIV25 `lima_alone_runs_docker.rs:203-239`: Kept case bounded by Lima's own state
- LIV33 `here.rs:211-262`: Literal command lines, not production `steps`
- LIV39 `guest_starts_under_its_home.rs:70-71,135`: No pinned version or byte count
- LIV48 `here/answered.rs:21,25`: Probe under the host's own OS
- LIV68 04 [01] here.rs rebuilds: Its rebuilt cases
- PCM17 04 person-configured Mac runtime: Guest from definition (built)
- PWK13 03.3 sweep with no agent: Held

### [02.30]-[D11]

- MOD24 `types/registry.rs:30`: Host checked by a host type, not a fake reference
- MOD25 `types/registry.rs:33-41, document/local.rs:355-363`: One `ParseError` mapping
- MOD26 `types/registry.rs:82`: Inner `Key` renamed
- MOD27 `types/registry.rs:79-138`: `from_str` split per type
- RES23 `catalog/bases.rs:161`: Typed build plan of steps, layers, caches written as LLB
- RES25 `catalog/bases.rs:223, closure.rs:113, planner/docker.rs:368,474`: One RFC 8785 digest function
- RES26 `catalog/bases/recipe.rs:11`: Recipe as typed steps, not nine text fragments
- RES27 `catalog/bases/recipe.rs:68`: One quoting rule (`shlex`)
- RES28 `catalog/bases/recipe.rs:34, bases.rs:193-216`: Cache mounts formatted once
- RES29 `catalog/bases/closure.rs:26,40`: Per-base closure fields, not one bag
- RES30 `catalog/bases/closure.rs:27-31,120-134`: Paths typed, no text round trips
- RES31 `catalog/bases/closure.rs:151`: Mark visited on push
- RES32 `catalog/bases/node.rs:214,221`: Package manager as a decoded enum
- RES33 `catalog/bases/node.rs:134`: Typed decode of pnpm dependency specs
- RES34 `catalog/bases/rust.rs:42`: NUL rule shared with `Text`
- RES76 `catalog/lib.rs:111, resolver/instances.rs:24, closure.rs:16, bucket.rs:62`: Participle and broad type names renamed
- RES79 code-resolve 03 [01]-[02]: Plan of steps written as LLB; dependency layer from manifests
- PLN46 `docker/registry.rs:49-56`: `Unread` gains `Display` and carries status
- DRV03 crate-wide participles: Verbs (`connect`, `observe`, `apply`)
- DRV06 `registry.rs:28, secrets.rs:38, machine.rs:40, access.rs:39, guest.rs:51`: One shared HTTP client, roots loaded once
- DRV14 `error.rs:106-122`: `Unbuilt` with `git.rs`
- DRV25 `docker/solve.rs:109-116`: Inspect by platform, not whole store listing
- DRV26 `docker/solve.rs:126-132`: LLB from the typed build plan
- DRV27 `docker/solve.rs:59-70`: Keep `tower` connection
- DRV30 `docker/registry.rs:69-80`: Manifest read kept while the tunnelled registry stands; unregistry form ruling
- DRV31 `docker/registry.rs:28, registry.rs:27, fetch.rs:55`: One `WITHIN` bound
- DRV48 `git.rs:83-388`: `snapshot` split, nesting under 3
- DRV49 `git.rs:88`: Tree entry kinds named right
- DRV50 `git.rs:306-326`: Submodule reach via `gix` credentials once `reqwest` enters
- DRV51 `git.rs:390-445`: Keep `git daemon` rules
- DRV52 `registry.rs:25-82`: Keep driver-send, plan-judge registry flow
- TST22 `bases.rs:25-390`: Pins as inputs, kept
- TST23 `bases.rs:47-59`: `now_or_never`
- TST24 `bases.rs:292`: `oci_spec` `Reference` parse
- TST25 `bases.rs:63-79`: Stand-ins answer by typed args, not `contains`
- TST26 `bases.rs:449, :570`: Keep verified hash and `cargo metadata` oracle
- TST28 `bases.rs:756`: One assert per side, each naming it
- LIV27 `snapshot_equals_git.rs:534,549,628`: Daemon exit awaited
- LIV34 `bases_build_an_app.rs:125,130`: Labels compared across builds of one tree
- LIV35 `snapshot_equals_git.rs:555,639`: Next port as stated value
- LIV41 `member_image_reaches_one_digest.rs:175,194-198`: Routes that answer nothing; no runtime assert
- LIV42 `image_builds_over_grpc.rs:125-137`: Failing step alone
- LIV43 `image_builds_over_grpc.rs:84-85`: Base removed first
- LIV52 `snapshot_equals_git.rs:137,153`: Holders returned to the case, no `Box::leak`
- LIV54 `signed_pull_reaches_the_daemon.rs:71-73, image_builds_over_grpc.rs:69-74`: Removal on every path (guard)
- PCM19 05 detection peers: Declared base and closure (held)

### [02.31]-[D12]

- DRV03 crate-wide participles: Verbs (`connect`, `observe`, `apply`)
- DRV41 `ssh.rs:37-39`: Keep staged exec write
- DRV42 `ssh.rs:205-214, supervisor.rs:374-378`: Staged-write arguments built once
- DRV43 `ssh.rs:184-194, supervisor.rs:437-441`: Exit-status check once
- DRV44 `ssh.rs:216-238`: Keep forward refusal probe
- DRV45 `ssh.rs:96-102`: Relay panics resumed when they happen
- DRV46 `ssh.rs:44-48`: `Ran` replaced by a typed output
- DRV47 `ssh.rs:133`: Keep port 22
- LIV47 `ssh_holds_a_bare_machine.rs:81-82`: Exact asserts
- LIV49 `ssh_reaches_docker_on_a_machine.rs:158`: No machine-architecture assert
- PWK10 03.3 one value over SSH, drift by bytes: Held

### [02.32]-[D13]

- AF30 Codex 04 [06]: Keep `state`; delete `fetch`; `reqwest::Client` at owning boundaries
- AF55 Codex 07 [02]: `reqwest` defaults off with rustls and aws-lc; one retry owner per operation
- RES54 `store/file.rs:17`: Atomic writer moves to its non-store readers' owner
- PLN07 `lib.rs:19, machine.rs:39, share.rs:166, tend.rs:52`: Four `Held` types renamed apart
- PLN50 `machine.rs:25-57`: Typed exit codes and decoded release at read
- DRV03 crate-wide participles: Verbs (`connect`, `observe`, `apply`)
- DRV06 `registry.rs:28, secrets.rs:38, machine.rs:40, access.rs:39, guest.rs:51`: One shared HTTP client, roots loaded once
- DRV07 `access.rs:39, guest.rs:53, machine.rs:40`: One install-script fetch
- DRV31 `docker/registry.rs:28, registry.rs:27, fetch.rs:55`: One `WITHIN` bound
- DRV38 `fetch.rs:64-69`: Redirects by the HTTP crate (`reqwest` per A2)
- DRV39 `fetch.rs:85`: Tar entries through `unpack_in`
- DRV40 `fetch.rs:38-52`: Time bound inside the exchange
- DRV57 `machine.rs:17-31`: Baseline facts read typed
- LIV46 `parts_start_under_up.rs:119-133, baseline_converges.rs:248-255`: Typed compare
- LIV50 `baseline_converges.rs:92-126`: Asserts in the case, not a helper
- LIV61 `docker_installs_on_linux.rs:20,67`: `shlex`

### [02.33]-[D14]

- AF59 Codex 07 [06]: `plist` with serde replaces the hand property-list code
- PLN07 `lib.rs:19, machine.rs:39, share.rs:166, tend.rs:52`: Four `Held` types renamed apart
- PLN16 `plan.rs:119-123,217`: `Install.version` derived by the operation; engine-copy diff judged in plan
- PLN66 `supervisor.rs:61, docker.rs:32`: `OWN` prefix in a shared owner of product identity
- PLN67 `supervisor.rs:74-167`: `File`, `Filed`, `filed`, `files` renamed apart
- PLN68 `supervisor.rs:204-272`: Status text decoded directly, not via a fabricated JSON object
- PLN69 `supervisor.rs:224-229`: Keep hand wait-status decode
- PLN70 `supervisor.rs:303-312, tend.rs:101-107`: Five-variant discard match: lint rebuilt in Rasm
- PLN71 `supervisor.rs:317`: Held files matched by a typed name parse
- PLN72 `supervisor.rs:332-341`: `after` ranks by `petgraph` topological layers
- PLN73 `supervisor.rs:286-366`: `planned` split by concern
- PLN74 `supervisor.rs:390-398`: Keep `decided` act table
- PLN75 `launchd.rs:119-129`: Keep hand escape (or `plist` per A2)
- PLN76 `launchd.rs:174-221`: Reader recursion bounded (or `plist` per A2)
- PLN77 `launchd.rs:182-187`: Skip loop written plainly
- PLN78 `systemd.rs:143`: Value parsed once by key
- PLN79 `systemd.rs:206-228`: Keep systemd quoting reader
- PLN80 `tend.rs:79,125`: `FromStr` from `strum` for label words
- PLN81 `tend.rs:94,154`: Previous sweep instant computed once
- PLN82 `tend.rs:141`: Ownership of a log by typed name
- DRV03 crate-wide participles: Verbs (`connect`, `observe`, `apply`)
- DRV36 `docker/sweep.rs:66-72, supervisor.rs:344-351`: One folder listing
- DRV42 `ssh.rs:205-214, supervisor.rs:374-378`: Staged-write arguments built once
- DRV43 `ssh.rs:184-194, supervisor.rs:437-441`: Exit-status check once
- DRV74 `supervisor.rs:240-309`: `tend` trim to its owner
- DRV75 `supervisor.rs:390-415`: Command as typed argv data for SSH
- DRV76 `supervisor.rs:392-398`: One raise rule
- DRV77 `supervisor.rs:147-181`: One program lookup
- DRV78 `supervisor/systemd.rs:38-67`: `systemctl show --value`
- DRV79 `supervisor/systemd.rs:101-108`: One `show` of both states
- DRV80 `supervisor/launchd.rs:43-54`: Keep `bootout` retry
- DRV81 `supervisor/launchd.rs:87-96`: Keep domain rule
- DRV85 code-drivers 03 [08]-[11]: Unit diff, typed systemd D-Bus reads (trial), output-line ready check, field checklist
- SRF22 `cli/emit.rs:160-172`: Temp-folder sweep moves to `tend`
- TST14 `keep.rs:51-56, resolver.rs:51, supervisor.rs:206`: Refusals compared as sets of values, not rendered text
- LIV26 `launchd_keeps_a_job.rs:126`: Launchd run count, no 20 s wait
- LIV29 `tend_sweeps_this_computer.rs:223, systemd_keeps_a_unit.rs:337`: No sleep before rotated log
- LIV32 `systemd_keeps_a_unit.rs:451`: One build before the rows
- LIV40 `systemd_keeps_a_unit.rs:335`: Rotation count with a source
- LIV55 `launchd_keeps_a_job.rs:76-90, supervisor_carries_out_a_plan.rs:25-31`: Cases leave no `print-disabled` overrides; six existing logged
- LIV60 `systemd_keeps_a_unit.rs:436-459`: Runner's own listing
- LIV70 04 [13] launchd: Through the driver's change; launchd run count
- LIV76 04 [25] tend_sweeps: One case per partition, label through its type
- PWK14 03.3 output-line ready check, `after` conditions, D-Bus reads: Rows in `keep` and `after`
- SNP02 DESIGN 19.6: Deleting `/var/lib/zirbana` leaves the system timer running when the engine copy sits at `/usr/local/sbin/zirbana`
- SNP03 DESIGN 19.3: `tend`'s property list holds no `RunAtLoad`, which DESIGN states always true

### [02.34]-[D15]

- AF58 Codex 07 [05]: Official AWS S3 SDK replaces `rusty-s3` for R2, SeaweedFS, B2
- PLN04 code-planner 02, DESIGN 07.4: Part order (server, gate, pooler, gate, shares) as edges a plan prints
- PLN07 `lib.rs:19, machine.rs:39, share.rs:166, tend.rs:52`: Four `Held` types renamed apart
- PLN25 `docker.rs:322-359`: Reverse proxy not special-cased in the container planner
- PLN52 `proxy.rs:17-68`: Traefik dynamic file typed from Traefik's published schema
- PLN53 `proxy.rs:83-96`: One pass over fronts
- PLN54 `proxy.rs:72-81`: Proxy change as a step
- PLN55 `share.rs:54-62`: Per-member share types, no shared bag
- PLN56 `share.rs:66-77,222-237`: No copies of resolution's `Work`, `Home`; `stream` from `Category`
- PLN57 `share.rs:307,380,423`: One reconcile shape for PostgreSQL, Valkey, and SeaweedFS
- PLN58 `share.rs:272-357`: `planned` split; `MOVERS`, `SPARE`, `2048` named
- PLN59 `share.rs:299`: Roles observed once per server
- PLN60 `share.rs:338-350`: Revoke grants of senders no request names (DESIGN 06.4 [04])
- PLN61 `share.rs:295-297`: Keep `limits.ini` rendering and byte compare
- PLN62 `share.rs:148-163,362-369`: Valkey ACL categories and commands typed
- PLN63 `share.rs:45`: `IDLE` as a duration bound into SQL
- PLN64 `share.rs:392-396`: IAM policy typed
- PLN65 `share.rs:202`: IAM action names stated, not Rust identifiers
- DRV11 `error.rs:75-102, share/valkey.rs:120`: `Call` variants named for what they are
- DRV60 `share.rs:25,36, cli up.rs:123`: Traefik leaves `share`
- DRV61 `share.rs:55-86,48`: Names apart from store and planner names
- DRV62 `share/postgres.rs:315-361`: One connection per carry
- DRV63 `share/postgres.rs:99-102`: SQLSTATE typed
- DRV64 `share/postgres.rs:73-81`: `nofile` of the pooler, not the server
- DRV65 `share/postgres.rs:365-413`: Fixture acts out of share procedure
- DRV66 `share/postgres.rs:415-429`: Structure folder read at its owner
- DRV67 `share/postgres.rs:61-68`: `Address` renamed
- DRV68 `share/valkey.rs:31-91`: ACL mappings both ways kept to the direction rule, lossless
- DRV69 `share/valkey.rs:48`: Every `redis` ACL rule mapped, no `Other` text
- DRV70 `share/valkey.rs:53,100`: Port and admin lookup once
- DRV71 `share/seaweedfs.rs:119-123`: Client named for what it is
- DRV72 `share/seaweedfs.rs:154-166`: IAM by presigned form, or AWS SDK per A2 (AF58)
- DRV73 `share/traefik.rs:14-20`: Routers file named for the proxy
- WRK41 `worker/postgres.rs:218-236, drivers/share/postgres.rs:338-346`: One installer; revoke inside the script
- TST16 `docker.rs:37,322, parts.rs:260,281, docker.rs:485`: Pins read from their constants
- TST17 `document.rs:22-27, routes.rs:217, shares.rs:178,300, users.rs:67`: Set equality, not `len && all`
- TST54 `parts.rs:138`: Uploads hash by relation
- TST55 `parts.rs:182-184`: Snapshot kept, flags dropped
- LIV37 `shares_of_valkey_and_seaweedfs.rs:374`: Expected policy stated, not from planner
- LIV38 `database_share_holds_its_grants.rs:197`: Folder hash derived
- LIV44 `queue_share_sends_once.rs:244-264`: Whole plan compared
- LIV45 `database_share_holds_its_grants.rs:296-309`: Plan of today's steps, `Limits` among them
- LIV46 `parts_start_under_up.rs:119-133, baseline_converges.rs:248-255`: Typed compare
- LIV53 `fixture_gives_each_test_a_database.rs:342`: `v: true` on pooler removal
- LIV58 `parts_start_under_up.rs`: Name matches what it runs
- DRV88 code-drivers 03 [15]-[16]: `CONNECT` revoked; IAM and lifecycle read from RustFS sources

### [02.35]-[D16]

- AF21 Codex 02 [11]: Bootstrap objects get stable identity, documented recovery, persisted id; no ownership exemption
- RES64 `store/bucket.rs:112-160, error.rs:43-52`: Cloudflare calls into the Cloudflare module as bootstrap
- DRV53 `secrets.rs:26-47`: Doppler over its generated client
- DRV54 `secrets.rs:18-22`: Downloaded names typed
- SRF32 `cli/commands/plan.rs:101-130`: Secret store and R2 checks through vendor modules

### [02.36]-[D17]

- AF22 Codex 03 [01]: `facet` refused: the `serde` stack, `schemars`, and `nutype` stay, and a projection with typed roles binds
- AF23 Codex 03 [03]: Positional roles with explicit ordinals on fields; compiler-checked cross-field links
- MOD28 `types/role.rs:56-59`: Builder module stated by the vendor module, never by tag text
- MOD87 code-model 03 [04]: Builder module from vendor, not tag
- CGN01 `codegen/schema.rs:54-143`: Delete schema re-parse; bind from the typed source A2 settles
- CGN02 `codegen/schema.rs:104-109`: No keyword allow-list beside `$ref`
- CGN03 `codegen/schema.rs:203-204`: Defaults reach builders as values
- CGN04 `document/app.rs:51, environment.rs:82-380, slots.rs:15-61`: Builder names and positions compiler-checked (ordinals per AF23)
- CGN05 `types/role.rs:49-62, slots.rs:39`: One statement of a vendor builder's module and name
- CGN06 `read.rs:70-254, error.rs:8-73`: 24 of 26 refusals unstatable; keep `Unspelled`, `Collides`
- CGN07 `read.rs:11,431`: Neutral binder imports no Python rule; overlays per language
- CGN08 `read.rs:608-661, python/types.rs:16`: Reserved words from a language source where one exists
- CGN09 `description.rs:150-209`: Step facts bound once, not per field per write
- CGN10 `read.rs:526-593`: Word and record builder of one tag joined from the enum
- CGN11 `read.rs:139-146,316-333`: No repeated exhaustive `Role` matches
- CGN12 `tsconfig.rs:325-328, read.rs:139-146, python/builders.rs:186-200`: Nesting under 3
- CGN21 `codegen/lib.rs:12-67`: Property value type and secrecy stated in catalog
- CGN41 `zirbana.schema.json:1356-1421`: `Id` definitions named in one case
- CGN42 `zirbana.schema.json grammar strings`: `Duration`, `Size`, `Days`, `Http`, ... carry pattern or format
- CGN43 `zirbana.schema.json:1924-2524`: Request words stated once
- CGN45 `zirbana.schema.json:1509-1511,2279-2282`: No narrowing `required` beside `$ref`
- CGN46 `zirbana.schema.json:52-54`: Description states `$id` and version
- CGN47 code-codegen 02.6 names: Renames to IDL words; verbs for functions
- CGN48 code-codegen 03 designs: Typed metadata, bind with overlays, one context with diagnostics, schema for editors alone
- WRK17 `src/messages.rs schema`: Messages in the description, generated per language
- PEN01 01.3 live process: Declaration stays data a document holds

### [02.37]-[D18]

- CGN12 `tsconfig.rs:325-328, read.rs:139-146, python/builders.rs:186-200`: Nesting under 3
- CGN13 `typescript/builders.rs:59,81-84`: No `RelationalDatabase` fixture reader in root module
- CGN14 `typescript/builders.rs:487, python/builders.rs:185`: No exponential overloads
- CGN15 `python/builders.rs:50-88, typescript/builders.rs:277-307`: One neutral accept list
- CGN16 `python/builders.rs:454, typescript/builders.rs:68`: Kernel collision checked once in the bind
- CGN18 `python/builders.rs:110-113, typescript/builders.rs:337-340`: No walked row literals printed into bodies
- CGN19 `python/builders.rs:432, typescript/builders.rs:56, xtask/lib.rs:124`: One generated-file header
- CGN17 `python/types.rs:150, typescript/builders.rs:169`: Keep doc escaping
- CGN20 `python/types.rs:67-135`: No double `Shape` arms
- CGN22 `codegen/lib.rs:95-111`: Message templates as tokens, not `format!` with placeholders
- CGN23 `typescript/resources.rs:16-117`: Helpers as `genco` tokens
- CGN24 `csharp.rs:58-186`: C# bodies as tokens; no `user[1]` index throw
- CGN25 `csharp.rs:126, typescript/resources.rs:65`: `ReverseProxy` out of `Category` (member role)
- CGN26 `csharp.rs:124`: `ssl=` written as the client reads it, checked for GLIDE
- CGN27 `typescript/resources.rs:168-184`: Fixture reader shares `written` logic
- CGN28 `python/resources.rs:61-70`: Placement per build backend (DESIGN 05.5 [03] ruling)
- CGN29 `typescript/tsconfig.rs:146-249`: `extends` and `exports` resolution kept over `jsonc-parser`, as the trial refuted `tsc --showConfig`
- CGN30 `typescript/tsconfig.rs:264-291`: Globs by `globset` with `tsc`'s skips
- CGN31 `tsconfig.rs, python/resources.rs:266-289, csharp.rs:33-55`: Placement pure, reads in `cli`
- CGN32 `codegen/rust.rs`: Keep
- SRF11 `cli/error.rs, resources/cargo.rs:23-33 names`: Condition names in place of coined participles
- SRF24 `cli/resources.rs:27-108`: Nesting under 3, `tsconfig` reads at the `codegen` resolver
- SRF25 `cli/resources.rs:22,60, cargo.rs:43,68`: One absence match
- SRF26 `cli/resources/cargo.rs:49,53`: Cargo's own name normalization and library-kind test
- TST18 `builders.rs:16-155`: Runner scripts as fixture files; `ty --output-format json`
- TST20 `builders.rs:1316`: Property as `#[property_test]` (or per N08)
- TST21 `builders.rs two-language cost`: Keep: the one oracle that builders type-check
- PEN02 01.3 Node under every language: Native generators per language, no shared runtime
- VND21 history 09 [08] no per-vendor consumer bindings: Held

### [02.38]-[D19]

- AF10 Codex 01 [10]: Plan never mutates; unavailable endpoint is a deferred observation; mutation-based checks move to apply
- DRV01 `lib.rs:11-32`: `locked`, `tried` to their owner's module
- SRF03 `cli/main.rs:102`: `Probe` name as `Name`
- SRF04 `cli/main.rs:118-121,140-146`: Keep verbosity and exit mapping
- SRF05 `cli/error.rs:214-418`: Exit category stated by each error's owner
- SRF06 `cli/error.rs:241-244,296,377-379`: HTTP status judged once
- SRF07 `cli/error.rs:122-192`: One operation-with-subject error in place of seven message types
- SRF08 `cli/error.rs:126`: No `io::Error` catch-all; operation on every I/O error
- SRF10 `cli/error.rs:174-177,423-433`: No Cloudflare or Doppler constants in the binary
- SRF11 `cli/error.rs, resources/cargo.rs:23-33 names`: Condition names in place of coined participles
- SRF12 `cli/host.rs:43-48`: Vendor variables map derived from vendor modules
- SRF13 `cli/host.rs:79`: `unread` renamed for the reader that left
- SRF14 `cli/host.rs:17-20`: Platform arms by `cfg`, not runtime branch
- SRF15 `cli/local.rs`: Helper bag dissolved into owners
- SRF16 `cli/local.rs:125-130`: Every planning error kept
- SRF18 `cli/emit.rs:69-95`: Record paths from the decode, not field text
- SRF20 `cli/emit.rs:122`: Site for every refusal
- SRF21 `cli/emit.rs:54-59,196-200`: `Step` type and `written.json` shape stated as Rust types the runners read
- SRF22 `cli/emit.rs:160-172`: Temp-folder sweep moves to `tend`
- SRF27 `cli/commands/plan.rs:53-98, apply.rs:81`: Plan phases stated by the plan; no `Mode` flag
- SRF28 `cli/commands/plan.rs:78-86`: Endpoint from plan, not a tuple
- SRF29 `cli/commands/plan.rs:46-47`: No text compare for `local`
- SRF30 `cli/commands/plan.rs:63-64, apply.rs:58-59`: Guest lock taken once
- SRF31 `cli/commands/plan.rs:137, apply.rs:74`: One `Absent` refusal
- SRF32 `cli/commands/plan.rs:101-130`: Secret store and R2 checks through vendor modules
- SRF33 `cli/commands/apply.rs:26`: `Here` deleted with `Drivers`
- SRF42 `cli/tend.rs:67-83`: Lock through the one lock operation, no `spawn_blocking`
- SRF64 code-surface 03 [01]: `local` guest and container phases as plan steps
- SRF67 code-surface 03 [05]: Runner contract as Rust types published by the description
- TST35 `commands/emit.rs:136`: No Node warning-code assert
- PEN05 01.3 `written.json`: Keep source sites; every refusal (SRF20)
- RAS04 13 [08] binary depth: Thin binary

### [02.39]-[D20]

- PLN83 `variables.rs:87`: No empty-string defaults
- PLN84 `variables.rs:133-166`: Ports named, not by list position
- PLN86 `variables.rs:56-105`: `connected` split
- PLN87 `variables.rs:182-200`: OpenTelemetry variables in observation's owner
- PLN88 `variables.rs:51-52`: No proxy pulled in by category check
- PLN94 code-planner 04 [11]: Keep session (Ryuk form)
- SRF17 `cli/local.rs:99, session.rs:64`: One `VERSION`
- SRF34 `cli/commands/up.rs:98-178`: One record per instance
- SRF35 `cli/up.rs:146-193, fixture.rs:145-175`: One orchestration of draw, plan, carry
- SRF36 `cli/up.rs:151-161`: Nesting under 3
- SRF37 `cli/up.rs:95-96`: Label from typed parts, no `expect`
- SRF38 `cli/exec.rs:41-160`: Nesting under 3
- SRF39 `cli/exec.rs:72`: Delete check clap already holds
- SRF41 `cli/exec.rs:84-97`: Keep pty handling
- SRF44 `cli/session.rs`: Keep protocol behavior
- SRF45 `cli/session.rs:147`: Error `data` carries exit category
- SRF46 `cli/session.rs:196-272`: Nesting under 3
- SRF47 `cli/session.rs:202,383`: Keep `Framed` rebuild
- SRF48 `cli/session.rs:48-60`: Keep `FromStr` method decode
- SRF49 `cli/session.rs:93-111, fixture.rs:47-55`: Protocol records in the description, clients generated
- SRF50 `cli/fixture.rs:125-142`: Inspect answers judged by docker's owner, one port-map parse
- SRF52 `cli/fixture.rs:95-113`: Keep root walk
- TST37 `commands/session.rs:334-354`: One case per outcome; spawned `serve` held as child
- TST38 `commands/session.rs:221`: Recorded Docker answer served by `hyper`
- TST60 `variables.rs:60-127`: Five cases as rows
- LIV24 `session_outlives_its_caller.rs:165-204`: Ordered by process exit and events
- LIV30 `up_serves_an_app.rs:174`: No wall-clock bound
- LIV47 `fixture_gives_each_test_a_database.rs:322`: Exact asserts
- LIV72 04 [16] up_serves_an_app: Foundation home, values decoded by app-file names

### [02.40]-[V1]

- AF12 Codex 02 [02]: Redocly `filter-in` and `bundle --remove-unused-components` in place of an own slicer
- AF13 Codex 02 [03]: Generator templates keep status, headers, typed bodies and errors; receipts persisted before polling; `azure_identity`
- AF14 Codex 02 [04]: Generated clients as private packages regenerated without compiling themselves; checked by regeneration and compile
- AF16 Codex 02 [06]: RFC 6902 patches with `test` ops; no Speakeasy vocabulary as an interpreter
- AF17 Codex 02 [07]: Decode CloudFormation metadata directly; Cloud Control where handlers suffice, service SDK elsewhere; no Typify before a need
- AF54 Codex 07 [01]: `time` admitted by exact resolved edges; `jiff` the only owned time
- MOD64 `providers/digitalocean.rs:27-323`: 297 sizes and 16 regions written by `cargo xtask bump` through the generated client
- DRV53 `secrets.rs:26-47`: Doppler over its generated client
- PNT06 02.5 substrate `terraform-provider-cloudflare`: Cloudflare generated client (route refused)
- VND02 clients 05 OpenAPI vendors state none: Per-vendor patch marks of replacing and computed fields
- VND04 clients 06 coverage table: Spec pin per vendor with SHA-256
- VND05 clients 06 freshness (Hetzner 380 breaks): Scheduled fetch, regeneration in review
- VND07 clients 07.2 pins, Azure sparse checkout, assembled Doppler and B2 docs: Build
- VND09 clients 07.4 runtime: retries, pagination, waits: Runtime layer at the HTTP client
- VND10 clients 07.4 per-vendor auth: SigV4, Google auth, `azure_identity`, B2 authorization
- VND14 audit 07.5 Fly.io, APNs, Postmark, 1Password, B2 neither: Typed decode at boundary per vendor

### [02.41]-[W1]

- AF27 Codex 04 [03]: Engine installer, mover, relay may use worker; worker uses no engine crate; no duplicate installer
- AF39 Codex 05 [07]: Worker suite forwards `postgres` feature; stable checks with and without it
- AF41 Codex 06 [01]: Conditional set-based mutations with per-delivery Applied, Busy, Lost; bounded waits; renewal priority
- AF43 Codex 06 [03]: Lease invariants in schema; non-null token and unexpired deadline in every fenced mutation
- AF46 Codex 06 [06]: Send fingerprint over normalized values with PostgreSQL digest; restore suspends transfer
- AF50 Codex 06 [10]: SQLx `migrate!` through one worker installer on a direct connection
- WRK01 `Cargo.toml`: `publish` set per ARCH 04.3
- WRK05 `src/error.rs:31-34`: One variant for one field
- WRK06 `src/error.rs:45-50`: One "serving task ended" variant
- WRK07 `src/error.rs:63, postgres.rs:337`: SQLSTATE decoded once into typed codes
- WRK08 `src/error.rs:15-20`: Cron parse errors out of the operational error
- WRK09 `src/messages.rs:118-140`: Poll request, Work, Cancel, Shutdown answers
- WRK10 `src/messages.rs:162`: `Message` renamed Send
- WRK11 `src/messages.rs:171-175`: Stop request apart from Shutdown answer
- WRK12 `src/messages.rs:24-25,41-51`: `Time` agrees with the engine's `Duration` name
- WRK13 `src/messages.rs:138`: Cancel names its delivery
- WRK14 `src/messages.rs:83`: `PgConnectOptions` checked at construction
- WRK17 `src/messages.rs schema`: Messages in the description, generated per language
- WRK26 `src/memory.rs:92-104`: Memory store keeps done work
- WRK27 `src/memory.rs:121`: Retention from the queue's field
- WRK29 `src/memory.rs:45-47`: Key drop stated as the design's merge
- WRK37 `src/postgres.rs:154, postgres.sql:306`: Lease derives its cause
- WRK38 `src/postgres.rs:168-179, postgres.sql:345`: `fail` takes one outcome; `dead` cause as SQL enum
- WRK39 `src/postgres.rs:113-121`: Version and `work_mem` revalidated on reconnect
- WRK40 `src/postgres.rs:106`: Pool bound named
- WRK41 `worker/postgres.rs:218-236, drivers/share/postgres.rs:338-346`: One installer; revoke inside the script
- WRK43 `src/postgres.rs:222-228`: Migrations through SQLx migrator
- WRK45 `src/postgres.rs:281-291`: Keep `trim` outside a transaction
- WRK46 `src/postgres.rs:293-332`: Keep gathered sends
- WRK48 `src/postgres.sql:762-777`: One retention form (partition drop)
- WRK49 `src/postgres.sql seven budget walks`: One set-based running sum
- WRK50 `src/postgres.sql:316,342`: Drop redundant `lease_until`
- WRK52 `src/postgres.sql:39-140, messages.rs:163`: One name for the sent value
- WRK53 `src/postgres.sql:7,536`: `admit` answers an enum
- WRK54 `src/postgres.sql:576-577`: `after is null or r.id > after`
- WRK55 `src/postgres.sql:270,483`: Digests over normalized values
- WRK56 `src/postgres.sql kept functions`: Keep fence, floors, first emission, slots, send ids, receipts
- WRK60 `tests/messages.rs:163-181, messages/*.json`: Hand JSON as snapshots or the binding fixture set
- PST20 06.1 delivery token, outbox, home per queue: Held
- PST21 06.1 floor: Held
- PWK02 02.3 transfer with receipts: Held
- PWK03 02.3 no added server: Held
- PWK05 02.3 stale completion by read count: Fence held

### [02.42]-[W2]

- AF42 Codex 06 [02]: Dropped polls close then retrieve; store-authoritative expiry on running and buffered deliveries; cancel names delivery
- AF48 Codex 06 [08]: Bounded poll reserving capacity; zero-capacity poll still gets cancel and shutdown
- AF49 Codex 06 [09]: Memory store holds the same transitions; one contract against both stores
- AF51 Codex 06 [11]: Schedule occurrences keyed by schedule id and UTC instant; monotonic waits; drop the 400-year shift
- AF53 Codex 06 [13]: No 10,000 jobs/s number before contracts are proven
- WRK02 `src/lib.rs:13,16`: No `croner`, `jiff` re-exports
- WRK03 `src/lib.rs:14, decisions.rs:246`: Delete dead `renewals` and test-only exports
- WRK18 `src/decisions.rs:258-269`: Delete 400-year shift
- WRK19 `src/decisions.rs:53-55`: Croner's builder; `@daily` owner ruling
- WRK20 `src/decisions.rs:53`: Keep empty-element check
- WRK21 `decisions.rs:64,143, task.rs:63,102, postgres.rs:159`: One lease identity type
- WRK22 `src/decisions.rs:41`: `Next::Removed` named for completion
- WRK23 `src/decisions.rs:26-66, task.rs:52`: "step", "end" each one meaning
- WRK24 `src/decisions.rs:107-229, task.rs:229-372`: Call order, rests, hand-off move into the machine
- WRK25 `src/decisions.rs:233-244`: Keep `next`
- WRK30 `src/task.rs:187,280,530`: Batched completions and renewals
- WRK31 `src/task.rs:291-295, postgres.rs:159-166`: Set-based renew with per-delivery outcomes, row lock not stalling the pass
- WRK32 `src/task.rs:306`: Leases sized by free slots
- WRK33 `src/task.rs:69-74,46,61`: `Reader`, `Queued`, `Called` renamed
- WRK34 `task.rs:183, decisions.rs:102, postgres.rs:334`: `held` renamed apart
- WRK35 `src/task.rs:491-503`: Keep `Reading` drop
- WRK36 `src/task.rs:517-518`: Keep clock
- WRK57 `tests/memory.rs, task.rs`: Typed test errors, no `Box<dyn Error>`
- WRK58 `tests/memory.rs:22-38, task.rs:21-43`: Helpers once in the suite
- WRK59 `tests/decisions.rs:117-125`: Shutdown restatement removed
- WRK61 `tests/memory.rs, task.rs, live postgres_store`: One case list over both stores
- WRK62 `tests/decisions.rs:46-83`: Keep `slot` model test
- WRK68 code-worker 03 [06]-[07]: Batched completion, poll buffer
- WRK73 code-worker 03 [12]: Pure machine, I/O host
- LIV28 `postgres_store_keeps_its_work.rs:280-851`: Lapse by SQL, wait from `pg_locks`, no call-count window
- LIV59 `postgres_store_keeps_its_work.rs:195-357`: Behavior names, not `w1`-`w8`

### [02.43]-[P1]

- CGN13 `typescript/builders.rs:59,81-84`: No `RelationalDatabase` fixture reader in root module
- CGN18 `python/builders.rs:110-113, typescript/builders.rs:337-340`: No walked row literals printed into bodies
- SRF21 `cli/emit.rs:54-59,196-200`: `Step` type and `written.json` shape stated as Rust types the runners read
- SRF49 `cli/session.rs:93-111, fixture.rs:47-55`: Protocol records in the description, clients generated
- SRF53 `packages/javascript/zirbana/src/test.ts:12-109`: Wire types generated
- SRF54 `test.ts:10,120`: Fixture client per category
- SRF55 `test.ts:31`: Messages from typed reasons
- SRF56 `definition.ts:78`: `'SimpleWriteWrap'` read against Pulumi's runner drain; public form or recorded exception
- SRF57 `kernel.ts:53-54`: Keep platform package resolution
- SRF58 `kernel.ts, _kernel.py`: Keep six kernel operations
- SRF67 code-surface 03 [05]: Runner contract as Rust types published by the description

### [02.44]-[P2]

- CGN18 `python/builders.rs:110-113, typescript/builders.rs:337-340`: No walked row literals printed into bodies
- SRF21 `cli/emit.rs:54-59,196-200`: `Step` type and `written.json` shape stated as Rust types the runners read
- SRF58 `kernel.ts, _kernel.py`: Keep six kernel operations
- SRF59 `python definition.py:22, pyproject.toml:30`: `importlib` `exec_module` trial; drop `S102`, `BLE001` suppressions if it holds
- SRF60 `_kernel.py:95-100`: Keep hand disjunction
- SRF61 `_kernel.py:36-37`: Stack walk cost measured once
- SRF62 `tests/test_fixtures.py`: Renamed for runner cases (`test_runner.py`)
- SRF67 code-surface 03 [05]: Runner contract as Rust types published by the description

### [02.45]-[F01]

- RES66 `store/bucket.rs, cli callers`: Engine commands take locks, write state, read credentials
- RES70 `executor/lib.rs:71-87`: One walk over shares, vendors, machines, containers, daemons
- PLN06 `plan.rs:81`: Named environment plan observes live state and names changes
- PLN27 `docker.rs:379-381`: Parts planned for machines too
- PLN85 `variables.rs:107-179`: Connection values for machines, hosted forms, TLS
- DRV101 code-drivers 01, 05 engine reach: Machines, snapshots, builds wired into engine commands
- SRF09 `cli/error.rs:144`: `Unplaced` goes when named-environment apply lands
- PEN07 02.4 no single plan across kinds: One graph
- PCM01 01 none places containers, parts, daemons from one definition: One plan over machine contents

### [02.46]-[F02]

- AF02 Codex 01 [02]: Journal holds request identity, fingerprint, idempotency, receipt, physical id, outcome; a timeout is unresolved
- AF20 Codex 02 [10]: Matrix records each API's idempotency scope, retention, secret-return rules; no evidence means unresolved stop
- PEN09 02.4 interrupted apply outside state: Journal resume trial

### [02.47]-[F03]

- RES14 `catalog/postgres.rs:171`: Memory budget into `max_connections` and memory settings
- RES19 `catalog/valkey.rs:22,26`: `maxmemory` 75% of the budget
- DRV64 `share/postgres.rs:73-81`: `nofile` of the pooler, not the server
- PST02 01.1 memory and connection limits per placement: Operational values

### [02.48]-[F10]

- RES96 code-resolve 04 stored things: Records for unit state, history, certificates, host keys
- PLN41 `docker/access.rs:43-49`: One install form for computer and machine
- PLN51 `machine.rs:62-75`: Store filesystem, `xfsprogs`, tailnet join, `tend` timer, engine copy, units, owned-file register
- PLN91 code-planner 04 [08]: Register of every file and unit written
- DRV07 `access.rs:39, guest.rs:53, machine.rs:40`: One install-script fetch
- DRV56 `machine.rs:35`: Package manager chosen by plan facts
- DRV58 `machine.rs:40`: Install script kept with its receipt
- DRV84 code-drivers 03 [05]-[07]: Register, confirmed activation and rollback, phases
- LIV95 06 [05] Incus stand-in booting cloud-config: Stand-in for machine cases
- LIV96 06 [06] register as oracle: Owned-file register
- PCM01 01 none places containers, parts, daemons from one definition: One plan over machine contents
- PCM02 01 Nix on host: No host tool beyond the baseline
- PCM03 01 no ownership record: Owned-file register
- PCM04 01 image OSes refuse stock Debian: Baseline from stock vendor image
- PCM06 01 own work: SSH converge, register, confirmed switch: Confirmed activation with rollback

### [02.49]-[F11A]

- PEN12 03.3 first-boot fields replace: First-boot fields kept out of replacement by kind rule
- PEN15 04.3 no rented machine, repo settings, private network: Machines, repository unit, tailnet

### [02.50]-[F11B]

- MOD91 code-model 04 DESIGN 04.7: `aws`, `azure`, `google`, `incus` machine modules

### [02.51]-[F11C]

- MOD91 code-model 04 DESIGN 04.7: `aws`, `azure`, `google`, `incus` machine modules

### [02.52]-[F11D]

- MOD91 code-model 04 DESIGN 04.7: `aws`, `azure`, `google`, `incus` machine modules

### [02.53]-[F11E]

- MOD91 code-model 04 DESIGN 04.7: `aws`, `azure`, `google`, `incus` machine modules

### [02.54]-[F12A]

- AF19 Codex 02 [09]: `kube` typed resources, stable field manager, dry-run, resourceVersion and UID preconditions, others' fields kept
- PLN104 code-planner 05 cluster: K3s and objects
- DRV96 code-drivers 04 DESIGN 16.4: `cluster` driver, `kube`
- PCM14 03 bootstrap stops after cluster: Workloads, parts, routes, backups by plan

### [02.55]-[F12B]

- AF09 Codex 01 [09]: One placement requirements model; cluster placement observed from Kubernetes, never claimed
- MOD20 `types/refusal.rs:240-265`: `Cluster`, `Copies`, `Choice`, `Changed` leave as placement and cluster land
- RES94 code-resolve 04 form levels [07]-[11]: Cluster forms, vendor forms as data, backup and restore, upgrade, `scheduling`
- PEN18 04.3 rows identical across machines and cluster: Cluster form of every row
- PCM13 03 none moves rows from machines to cluster: Derived move to cluster
- PCM15 03 upgrades apart from definition: Staged node upgrade as plan steps
- PCM16 03 stateful part on recorded node: Local PV on recorded node
- PNT15 04.4 Gateway API under cluster: Routes to Gateway API
- PST01 01.1 one substrate: One form on Mac, machine, cluster

### [02.56]-[F13]

- RES23 `catalog/bases.rs:161`: Typed build plan of steps, layers, caches written as LLB
- RES79 code-resolve 03 [01]-[02]: Plan of steps written as LLB; dependency layer from manifests
- DRV26 `docker/solve.rs:126-132`: LLB from the typed build plan
- DRV28 `docker/solve.rs:176-189`: Build vertexes, logs, warnings shown
- DRV29 `docker/solve.rs:133-141`: Cache exports and imports, `Session`
- DRV30 `docker/registry.rs:69-80`: Manifest read kept while the tunnelled registry stands; unregistry form ruling
- DRV83 code-drivers 03 [02]-[04]: Layers over SSH (unregistry), LLB from plan, served session
- DRV93 code-drivers 04 DESIGN 23.5: `type=gha`, registry caches, secrets, `Control.Session`
- DRV94 code-drivers 04 DESIGN 23.7: Export from a machine's solve to the tunnelled registry
- DRV101 code-drivers 01, 05 engine reach: Machines, snapshots, builds wired into engine commands
- PCM10 02 Swarm registry: Tunnelled or unregistry transport
- PCM20 05 snapshot served by Git, rebuild from tree ids: Keep; wire into engine

### [02.57]-[F14]

- PLN103 code-planner 05 release order: Add replica, wait every proxy, remove old
- PNT13 04.4 gate and drain: Release gate and drain

### [02.58]-[F15]

- DRV86 code-drivers 03 [12]: libkrun or `objc2-virtualization` trial before ruling
- DRV89 code-drivers 03 [17]: Warm pools, `Retain`, dormancy
- SRF71 code-surface 04 [01]: `generate`, `connect`, `logs`, `sandbox`, `delete`, `rollback`, `restore`, `ci`
- PCM18 04 libkrun or `objc2-virtualization` trial: Trial before ruling
- PWK15 04.3 one lifetime across uses: Held; vendor database `expires_at`
- PWK16 04.3 isolation beyond container, pause, wake, warm pools: Sandbox build and ruling
- PWK21 07 [03]-[04] sandbox isolation; models and notifications: Owner rulings

### [02.59]-[F17]

- DRV87 code-drivers 03 [13]-[14]: In-process tailnet node once out of preview; per-act record
- DRV99 code-drivers 04 DESIGN 18.6, 20.2: `connect`, `exec`, `logs` driver calls
- SRF65 code-surface 03 [02]: Running `up` answers parts' state and logs over its socket
- SRF71 code-surface 04 [01]: `generate`, `connect`, `logs`, `sandbox`, `delete`, `rollback`, `restore`, `ci`
- SRF76 code-surface 04 [06]: `exec` on a machine, instance, container
- PCM22 06 host and login, never part by name: Acts by name
- PCM23 06 no record of an agent's act: Act record per call

### [02.60]-[F20]

- MOD04 `types/category.rs:12-22`: All 17 categories of DESIGN 06.1; `Mail` reached by a request
- MOD62 `document/slots.rs:22-26`: Member set beyond `Rustfs`
- MOD93 code-model 04 DESIGN 05.3, 06.1: `clickhouse`, `mail` requests; analytical, embedded, telemetry, backup, secrets, DNS, edge categories
- RES03 `catalog/lib.rs:340`: RustFS and Zitadel gain forms
- DRV59 `share.rs:28-39`: RustFS shares served
- CGN53 code-codegen 04 [05]: ClickHouse records
- PST09 02.1 ClickHouse structure diff: Own diff tool choice

### [02.61]-[F21]

- DRV88 code-drivers 03 [15]-[16]: `CONNECT` revoked; IAM and lifecycle read from RustFS sources
- DRV91 code-drivers 04 DESIGN 09.5: Versioning, CORS, lifecycle, lock
- PST14 04.1 lifecycle with no scheduled pass: Lifecycle applied by the member or `tend`

### [02.62]-[F22]

- DRV65 `share/postgres.rs:365-413`: Fixture acts out of share procedure
- CGN54 code-codegen 04 [06]: Fixture reader per category in every language
- SRF51 `cli/fixture.rs:82-91`: Fixtures of cache, bucket, queue, stream
- SRF54 `test.ts:10,120`: Fixture client per category
- SRF63 Python package: Python fixture client and act calls
- SRF69 code-surface 03 [11]: Warm fixture server
- SRF77 code-surface 04 [07]: Queue fixture naming its test's copy
- SRF78 code-surface 04 [08]: `with fixture(...)` in Python
- LIV98 08 Rust fixture client: Rust declaring and fixture client
- LIV99 08 queue, stream, cache, bucket fixtures: Fixture categories

### [02.63]-[F23A]

- MOD92 code-model 04 DESIGN 06.3: `neon.postgres()`, `aiven.cache()`, `cloudflare.tunnel()` forms
- RES94 code-resolve 04 form levels [07]-[11]: Cluster forms, vendor forms as data, backup and restore, upgrade, `scheduling`
- PLN85 `variables.rs:107-179`: Connection values for machines, hosted forms, TLS
- PEN14 04.3 self-hosted and hosted per member, derived move: Hosted forms and moves

### [02.64]-[F24]

- RES18 `catalog/postgres.Dockerfile:10`: `sed` patch of pgschema dropped once a release carries 19
- PST07 02.1 tools refuse 19: pgschema patch or Rust diff ruling
- PST09 02.1 ClickHouse structure diff: Own diff tool choice
- PST10 02.1 Rust diff from pg-schema-diff, Squawk, sqldef: Ruling with F24

### [02.65]-[F30]

- PNT01 02.4 records not derived: Records from routes, directory, relay, mail domain
- PNT03 02.4 TXT ownership: Ownership in state, no second record
- PNT07 02.5 change threshold at `plan`: Threshold refusal
- PNT14 04.4 route as one value: Route with DNS, cert, firewall, edge form
- PWK19 05.7 mail domain records, vendor keys away from apps: Relay and DNS

### [02.66]-[F31]

- RES96 code-resolve 04 stored things: Records for unit state, history, certificates, host keys
- DRV98 code-drivers 04 DESIGN 19.6: ACME Renewal Information renewal on machines
- PNT08 03.4 one order per name across proxies: Order under state lock
- PNT09 03.4 profile per route: Profile per host
- PNT10 03.4 one record to machines and Secrets: Writes to every proxy and Secret
- PNT11 03.4 47-day lifetimes: ARI renewal as weekly `tend` step

### [02.67]-[F32]

- PLN99 code-planner 05 proxy: Services over replicas, checks, retries, failover, entry points
- PNT12 04.4 atomic configuration: Staged rename kept; proxy ruling (Traefik or Pingora)
- PNT13 04.4 gate and drain: Release gate and drain
- PNT14 04.4 route as one value: Route with DNS, cert, firewall, edge form
- PNT16 04.5 failover across locations: Failover
- PNT18 05.4 Services without readiness: Caller's proxy checks

### [02.68]-[F33]

- DRV87 code-drivers 03 [13]-[14]: In-process tailnet node once out of preview; per-act record
- DRV97 code-drivers 04 ARCH 02.2 [05]: `network` driver for `tailscaled`
- PEN15 04.3 no rented machine, repo settings, private network: Machines, repository unit, tailnet
- PNT17 05.4 container ranges across backends: Range ledger in policy under `If-Match`
- PNT19 05.4 `tailscale-rs` lacks subnets: Kernel `tailscaled` kept
- PNT20 05.5 names under `internal`: CoreDNS or `hickory-server` ruling and build
- PNT21 05.5 tags, grants, SSH rules: Build

### [02.69]-[F34A]

- MOD92 code-model 04 DESIGN 06.3: `neon.postgres()`, `aiven.cache()`, `cloudflare.tunnel()` forms
- PNT02 02.4 edge form moves: A to Tunnel CNAME move with keep-serving hour

### [02.70]-[F40]

- RES03 `catalog/lib.rs:340`: RustFS and Zitadel gain forms
- PNT27 07.4 projects, clients from apps: Derived
- PNT28 07.4 host rename breaks passkeys: Refused move
- PNT29 07.4 tenants, SAML, SCIM, passkeys: Member choice recorded

### [02.71]-[F41]

- RES60 `store/bucket.rs:257`: Seal to every operator and CI
- RES88 code-resolve 03 [12]: Every operator and CI as recipients, root key rotation
- DRV90 code-drivers 03 [18]: Record MAC, key groups, leases
- PNT23 06.4 operator list from collaborators: Operator records
- PNT24 06.4 server unsealed first: None run
- PNT25 06.4 hardware keys via age plugins: Plugin trial
- PNT26 06.5 key groups, MAC, leases: Records

### [02.72]-[F42]

- PNT30 07.4 authorization category: Category ruling and build

### [02.73]-[F50]

- PLN87 `variables.rs:182-200`: OpenTelemetry variables in observation's owner
- SRF40 `cli/exec.rs:41-70`: Each line exported as an OTLP log record
- PCM23 06 no record of an agent's act: Act record per call
- POB01 01.3 producer share of a pipeline: Per-producer bound
- POB02 01.3 config from a declaration: Collector config derived
- POB04 01.3 build: joins, sizing, act and `exec` export: Build
- POB06 02.3 tenant disk bound: Store filesystem per instance
- POB07 02.3 build: store filesystem, retention, move by `place`, one interface: Build

### [02.74]-[F51]

- POB03 01.3 zero-code Rust: OBI trial
- POB05 02.3 stores told what runs: Derived dashboards and retention
- POB08 03.3 derived rules and dashboards: Build
- POB09 03.3 conditions in app instrument names: Build

### [02.75]-[F52A]

- MOD95 code-model 04 DESIGN 04.4: Environment `oncall`
- POB10 03.3 alerts to issues: Relay issues
- POB11 03.3 SLO condition: Objectives (BRIEF 07 [05])

### [02.76]-[F52B]

- POB12 04.3 probes from routes: Build
- POB13 04.3 bounded by free plan limits: Build
- POB14 04.3 status page, heartbeat of schedules: Build
- POB15 05.3 own envelope and DSN: OTLP exceptions
- POB16 05.3 grouping across replicas, issues: Build

### [02.77]-[F52C]

- POB07 02.3 build: store filesystem, retention, move by `place`, one interface: Build

### [02.78]-[F60]

- AF66 Codex BRIEF [06]: Generated workflow committed where GitHub requires it, drift-checked
- SRF71 code-surface 04 [01]: `generate`, `connect`, `logs`, `sandbox`, `delete`, `rollback`, `restore`, `ci`
- PEN15 04.3 no rented machine, repo settings, private network: Machines, repository unit, tailnet
- POB17 06.3 GitOps needs agent: Push from CI
- POB18 06.3 workflow written by hand: Generated workflow
- POB23 06.3 typed workflow model, expression check: Owner choice with F60
- TAR12 10 [13] whole local suite per PR, schedules for paid: CI cadence in the generated workflow

### [02.79]-[F61]

- RES97 code-resolve 04 locks: Account lock across units, resume, CI takeover
- POB19 06.3 progressive delivery needs Kubernetes: Batch watch on machines

### [02.80]-[F62A]

- SRF71 code-surface 04 [01]: `generate`, `connect`, `logs`, `sandbox`, `delete`, `rollback`, `restore`, `ci`
- PEN10 02.4 drift as separate run: Scheduled plan reports drift
- PCM05 01 no scheduled drift as plan: Scheduled plan drift
- POB20 06.3 drift across every driver: Build

### [02.81]-[F62B]

- POB21 06.3 cost of small vendors: Build

### [02.82]-[F62C]

- POB22 06.3 previews with own instances: Build

### [02.83]-[F63]

- LIV64 `engine_binary_arrives.rs:221-246`: Reads the release job's manifests
- LIV80 04 [35] engine_binary_arrives: Product packages and release manifests

### [02.84]-[F70]

- AF27 Codex 04 [03]: Engine installer, mover, relay may use worker; worker uses no engine crate; no duplicate installer
- AF44 Codex 06 [04]: Step journal records operation identity at first call, pending and done outcomes, code version
- AF45 Codex 06 [05]: Fresh delivery token per stream entry attempt; park and advance atomic; report retention gaps
- AF46 Codex 06 [06]: Send fingerprint over normalized values with PostgreSQL digest; restore suspends transfer
- WRK04 `src/lib.rs:19`: Mover functions behind the mover program
- WRK15 `src/messages.rs:89-96`: `Stream` source
- WRK16 DESIGN 11.3 [09]-[13]: Step, sleep, wait, emit, key messages
- WRK28 `src/memory.rs:14-34`: Operations, suspensions, waits, events in memory store
- WRK42 `drivers/share/postgres.rs:284-287`: Schema function for receiver rows
- WRK44 `src/postgres.rs:238-249`: Transfer lifts once per pass inside the mover loop
- WRK47 `src/postgres.sql:652-674,152-159`: Stream reads `hand`, `renew`, `park`; reader `attempt`, `reach`
- WRK79 code-worker 04 [06]: Mover program with lift, retention, reopening, replicas
- WRK80 code-worker 04 [07]: `install` with home roles and receiver rows
- PST04 01.1 restore tied to receipts: Restore window per form read by the work schema
- PWK04 02.3 suspension in free tier: Durable calls

### [02.85]-[F71A]

- AF47 Codex 06 [07]: Transactional sends and checkpoints as one PostgreSQL contract on the app's own transaction, bindings generated
- WRK74 code-worker 04 [01]: Rust API: typed queues, closures, concurrency, `run` on `TERM`/`INT`
- WRK75 code-worker 04 [02]: Serialized interface every binding uses
- WRK76 code-worker 04 [03]: Bindings and `worker-c`
- WRK82 code-worker 04 [09]: `run` resolves and rejects as stated
- PWK01 02.3 transactional send from four languages: Bindings

### [02.86]-[F71B]

- AF52 Codex 06 [12]: Bindings unwind through each language's cancellation; tests of suspension and shutdown
- CGN52 code-codegen 04 [04]: `csbindgen` C# of the C interface
- RAS16 13 [28] absent crates (`zirbana`, `worker-c`, bindings): Built

### [02.87]-[F71C]

- AF52 Codex 06 [12]: Bindings unwind through each language's cancellation; tests of suspension and shutdown

### [02.88]-[F71D]

- AF52 Codex 06 [12]: Bindings unwind through each language's cancellation; tests of suspension and shutdown

### [02.89]-[F72]

- WRK51 `src/postgres.sql:5`: `paused`, `cancelled` states
- WRK63 code-worker 03 [01]: Concurrency and rate limits by key; dedup key renamed
- WRK64 code-worker 03 [02]: Priority
- WRK65 code-worker 03 [03]: Pause, cancel, redrive
- WRK66 code-worker 03 [04]: Code versions, `patched`
- WRK67 code-worker 03 [05]: Fan-out and fan-in
- WRK69 code-worker 03 [08]: Replay tests over recorded `zirbana.op` rows
- WRK71 code-worker 03 [10]: Scheduled reindex, `xmin` horizon metric
- PWK06 02.4 [01]-[04], [06]-[08] behind-on rows: Keys, priority, pause, versions, fan-out, reindex, replay
- PWK07 02.4 [05] adaptive slots: Resource-based slot tuning
- PWK22 07 [05] worker rows in scope: Whole scope: all enter

### [02.90]-[F80]

- RES91 code-resolve 03 [15]: Forkless RDB save for kept server
- RES94 code-resolve 04 form levels [07]-[11]: Cluster forms, vendor forms as data, backup and restore, upgrade, `scheduling`
- DRV100 code-drivers 04 DESIGN 25.3-25.6: Backup, restore, transfer tools driven
- SRF71 code-surface 04 [01]: `generate`, `connect`, `logs`, `sandbox`, `delete`, `rollback`, `restore`, `ci`
- PCM08 02 no whole part life: Version, shares, backup, restore, upgrade
- PST04 01.1 restore tied to receipts: Restore window per form read by the work schema
- PST05 01.1 backup tool on 19 unproven: pgBackRest 19 trial
- PST12 03.1 `appendonlydir` backup: Valkey backup
- PST13 03.1 forkless AOF: Forkless RDB where backed up by RDB
- PST19 05.1 DuckDB backup and move: Embedded backup form

### [02.91]-[F81]

- AF06 Codex 01 [06]: Destroy order from prior and desired topology; a move is a durable sequence (provision, copy, verify, fence, cutover, retire)
- MOD48 `document/environment.rs:43-52,204`: `Move` honored as a derived move sequence
- DRV100 code-drivers 04 DESIGN 25.3-25.6: Backup, restore, transfer tools driven
- PEN14 04.3 self-hosted and hosted per member, derived move: Hosted forms and moves
- PCM13 03 none moves rows from machines to cluster: Derived move to cluster
- PST06 01.1 failover by lease: Replica switch
- PST15 04.1 bucket move under write fence: Transfer with record
- PST17 05.1 PostgreSQL log to ClickHouse exactly once: Movement (DESIGN 10.10)
- PST24 08.1 database and queues moved with receipts: Move preserving receipts
- PST26 08.1 part between machine and vendor under one plan: Move

### [02.92]-[F82]

- RES15 `catalog/postgres.rs:101`: Old major's image kept for `pg_upgrade`
- RES84 code-resolve 03 [07]: `CONNECT` revoked from `PUBLIC`; image per major
- RES86 code-resolve 03 [09]: Major upgrade job, interruption lock
- RES94 code-resolve 04 form levels [07]-[11]: Cluster forms, vendor forms as data, backup and restore, upgrade, `scheduling`
- PCM08 02 no whole part life: Version, shares, backup, restore, upgrade
- PST03 01.1 no way back after upgrade: Old major kept

### [02.93]-[F90A]

- PNT31 08.4 WAF exclusions from apps: Derived exclusions
- PNT32 08.4 Coraza in Traefik: Route per proxy ruling

### [02.94]-[F90B]

- PNT33 08.4 CrowdSec fail-closed: Stated failure mode

### [02.95]-[F95A]

- AF67 Codex BRIEF [07]: One relay contract; each vendor's own signature protocol; Standard Webhooks outbound
- MOD94 code-model 04 DESIGN 04.1: Root `displayName`
- PWK17 05.7 verify, dedup, commit before answer: Relay inbound

### [02.96]-[F95B]

- PNT05 02.4 DKIM keys generated: Engine generates DKIM
- PWK19 05.7 mail domain records, vendor keys away from apps: Relay and DNS

### [02.97]-[F95D]

- AF67 Codex BRIEF [07]: One relay contract; each vendor's own signature protocol; Standard Webhooks outbound
- PWK18 05.7 outbound in sender's transaction: Relay outbound
- PWK20 05.7 relay absorbs Svix: Owner ruling

### [02.98]-[F96]

- PWK21 07 [03]-[04] sandbox isolation; models and notifications: Owner rulings

### [02.99]-[F100A]

- AF40 Codex 05 [08]: Release conformance needs all four SDK languages, packaged SDKs, reviewed canonical document
- CGN49 code-codegen 04 [01]: C# and Rust builders, C# vendor static classes
- SRF23 `cli/emit.rs:22-42,155-158`: C# definition run and input path
- PEN03 01.3 one-language peers: Four declaring languages

### [02.100]-[F100B]

- AF40 Codex 05 [08]: Release conformance needs all four SDK languages, packaged SDKs, reviewed canonical document
- CGN49 code-codegen 04 [01]: C# and Rust builders, C# vendor static classes
- LIV98 08 Rust fixture client: Rust declaring and fixture client
- PEN03 01.3 one-language peers: Four declaring languages
- RAS16 13 [28] absent crates (`zirbana`, `worker-c`, bindings): Built

### [02.101]-[F102]

- SRF63 Python package: Python fixture client and act calls
- SRF66 code-surface 03 [03]: MCP over stdio from the binary, agent configs written
- SRF68 code-surface 03 [07]: Act calls from each declaring package
- SRF70 code-surface 03 [12]: Local parts per app and namespace, MCP over them
- PEN19 05.3 one vendor or app per MCP server: Acts by name across the whole backend
- PEN17 05.3 tools vanish outside local: MCP over every environment
- PEN20 05.3 tools take ids, ARNs: Names alone

### [02.102]-[F111]

- AF04 Codex 01 [04]: Logical ownership apart from mutation scope; untaggable objects need a durable claim or explicit import
- AF17 Codex 02 [07]: Decode CloudFormation metadata directly; Cloud Control where handlers suffice, service SDK elsewhere; no Typify before a need
- AF18 Codex 02 [08]: Google via SDK pagination, LRO, retry; descriptors by `protoc` and `prost-reflect` where a kind needs them
- PEN11 03.3 raw vendor fields: Product words mapped with refusals
- PEN12 03.3 first-boot fields replace: First-boot fields kept out of replacement by kind rule
- VND01 clients 05 lifecycle vocabularies: Readers of CloudFormation, Google annotations, ARM extensions, Kubernetes
- VND03 clients 05 behavior beyond marks: Per-kind Rust code (actions, lag, enable vs replace, delete-before-create)
- VND08 clients 07.3 lifecycle as data: Data where stated, code elsewhere
- VND11 clients 07.4 ownership marks, record per resource: Marks and state records
- VND12 clients 07.5 limits: Recorded as costs; live case per kind
- VND13 audit 07.4 per-vendor knowledge (Compute ops, EC2 waiters, DO actions): Per-kind code where needed
- VND19 history 09 [04] generated providers broke 15%: Live case per kind before claim
- VND23 history 08 recurring faults (write-only, defaults as drift, no delete, consistency): Lifecycle rules per kind
- VND26 plugins 01.5 [05] ignored changes: Kind rule set (first-boot fields)
- VND27 plugins 01.5 [06] replace paths: Kind rule set
- VND29 plugins 01.5 [09]-[10] sensitive, write-only: Marks and nullification in state

### [02.103]-[Z1]

- AF60 Codex 07 [07]: Deterministic private manifests, deliberate features, both musl targets link
