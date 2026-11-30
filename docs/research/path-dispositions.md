# [PATH_DISPOSITIONS]

Disposition of every tracked and untracked path of the tree at `5f157c0` that a task of `docs/PLAN.md` still changes, under that task, from `git ls-files`, `git status --ignored --porcelain`, and `fd -H -I` with `.git`, `target`, `node_modules`, and `.venv` left out. Dispositions are `keep`, `rebuild` (in place), `relocate` (then rebuilt by its task), `regenerate` (generator from source), and `delete`, and a task's commit deletes its entries. Destinations follow the tree of `docs/ARCHITECTURE.md` and the test layout of foundations [05].

Paths `5f157c0` and the commits after it settled are gone: the cache ignore rules, the `live-tests` `obj` and `bin` folders, the `pnpm-workspace.yaml` exclusion, the cli manifest rows, the `Cargo.toml` metrics comment, the missing snapshots, `.venv/.venv`, the `clippy.toml` `"OpenTofu"` entry, and the `.vscode` `.scratch` entries.

## [01]-[CORRECTIONS]

Facts a fresh map of the tree corrects:
- `git ls-files` lists 636 tracked paths at `5f157c0`, and `tests/` holds 259, with 12 `bases-*` snapshots
- `packages/python/zirbana/.pytest_cache` and `.ruff_cache` sit on disk, now ignored, and `.mypy_cache` is absent
- Ignored `__pycache__` folders (11 files) sit under `packages/python/zirbana`
- `providers/src/digitalocean.rs:27-323` holds 297 sizes and 16 regions
- `live-tests` holds nine `[[test]]` targets after `f5fab88`
- `tests/fixtures/resources` has readers beyond `xtask`: `tests/src/resources.rs:175` reads the portfolio files
  - `tests/src/resources.rs:566` compiles portfolio's `backend/mod.rs` into the test binary by `#[path]`
  - `gate:tsc` checks every `.ts` file under `tests/fixtures`, since `tests/fixtures/tsconfig.json` holds no `include`
  - 24 of its 25 Rust files and all 25 C# files are compiled by nothing, the C# case compiling a temporary project
- `crates/worker/tests/messages/*.json` hold 11 decode inputs (`messages.rs:53-55, 74-75, 91-95, 102`), which no snapshot holds
  - They stay the worker suite's contract inputs, and the 4 encode expectations (`:173-177`) stay hand-written oracles
- `AGENTS.md` is a symlink to `CLAUDE.md`, which Codex reads, and stays one

## [02]-[PATHS]

### [02.1]-[R1]

- `docs/research/one-machine.md`: delete, its `one-machine 04[NN]` labels stripped from `phase-07-plan.md`

### [02.2]-[R3]

Each note leaves in the commit of the last task reading it, and R3 checks none survives its folds:
- `foundations.md`, the nine `code-*.md`, `capability-matrix.md`, `coverage.md`, `vendors-clients.md`, `vendors-audit.md`: keep until Z3
- `peers-{compute,engine,network,observation,stores,work}.md`: keep for the approach paths each D and F task reads
- `ORIGIN.md`: keep, the owner's words, binding nothing
- `rust-architecture-standard.md`, `test-architecture.md`, `vendors-history.md`, `vendors-plugins.md`: delete once ARCHITECTURE holds them
- `vendor-doubles.md`, `vendor-doubles-2.md`: delete once the Incus stand-in and the per-vendor stand-ins sit in ARCHITECTURE and `vendors.md`
- `crates.md`: delete once STANDARD's ledger holds its findings
- `findings.md`, `doc-faults.md`, `path-dispositions.md`: each leaves with its last entry

### [02.3]-[DS1]

- `docs/research/environment.md`: fold its open first-release question into `backend.md`, delete
- `docs/research/accessors-{csharp,python,rust,typescript}.md`: fold into `app-file.md` and the fixture clients of `fixtures.md`, delete
- `docs/research/shape-whole.md`: fold its unlanded rows into `backend.md`, `apps.md`, `secrets.md`, delete

### [02.4]-[DS2]

- `docs/research/{bucket-options,connection-bounds,postgres-19,image-distribution}.md`: fold into the store subjects, delete

### [02.5]-[DS3]

- `docs/research/{work-model,work-tools,queue-model,stream-outcomes,analytical-movement,worker-contract}.md`: fold, delete

### [02.6]-[DS4]

- `docs/research/{integrations,observation}.md`: fold into the subjects of the same name, their trials among them, delete

### [02.7]-[DS5]

- `docs/research/{growth,reachability,machine-vendors,machine-vendors-mechanism}.md`: fold, delete, Terraform provider facts dropped
- `docs/research/ready-probes.md`: fold its kubelet probe mapping (04.8) into `cluster.md`, delete

### [02.8]-[DS7]

- `docs/research/{build-input,delivery}.md`: fold into `builds.md`, `delivery.md`, and `data-movement.md`, delete

### [02.9]-[B4]

- `docs/DESIGN.md`: delete once every subject of `docs/design/` passes its review
- `README.md`: rebuild, `CLAUDE.md`: rebuild its doc table, `AGENTS.md`: keep the symlink

### [02.10]-[B5]

- `docs/research/{phase-06-plan,phase-07-plan,phase-08-plan,phase-w3-plan,phases-after-07}.md`: fold owed rows into PLAN, delete

### [02.11]-[X1]

Generated outputs, each with its generator and source:
- `zirbana.schema.json` <- `cargo xtask write` <- the `schemars` derive over `zirbana_document::Document`
- `packages/javascript/zirbana/src/generated/**`, `packages/python/zirbana/python/zirbana/_generated/**` <- the `codegen` builders
- `_generated/_version.py` <- `cargo xtask write` <- the workspace version
- App-file snapshots <- the `codegen` suite, in place of `tests/fixtures/resources`
- Catalog image pins and vendor size and region lists <- `cargo xtask bump`
- `crates/clients/<vendor>-client` <- OpenAPI Generator over the pinned spec and its patches
- Worker and session message types <- `codegen` over the `JsonSchema` derives `xtask` turns on
- `Directory.Build.props` <- `cargo xtask write` <- the workspace version
- `packages/javascript/zirbana/dist/**`, `*.tsbuildinfo` <- `tsc --build`, ignored
- `Cargo.lock`, `pnpm-lock.yaml`, `uv.lock`, and the fixture lockfiles <- cargo, pnpm, uv, each with its command

### [02.12]-[X2]

- `xtask/Cargo.toml`, `xtask/src/lib.rs`: rebuild; its path constants follow the tree, and vendor client generation joins
- `xtask/src/bump.rs`: rebuild to find pins by symbol, with the DigitalOcean lists read through its client
- `xtask/tests/generated.rs`: rebuild under the suite tree, its `tests/fixtures/resources/portfolio` constant gone
- `xtask/src/main.rs`: keep

### [02.13]-[X3]

- `tests/fixtures/resources/**` (102): delete for app-file snapshots compiled by each language's compiler
- `tests/fixtures/definitions/<case>/{backend.py,backend.ts,document.json}` (69): rebuild for the renames, `portfolio`'s `cors` gone
- `tests/fixtures/bases/{dotnet-graph.json,dotnet-preprocessed.xml,uv-ingest.pylock.toml}`: keep, each with a recorded producer
- `tests/fixtures/store/{full,lock}.json`: keep, read by the state suite's `include_str!`
- `tests/fixtures/tsconfig.json`: rebuild, its scope narrowed once the resources leave
- `live-tests/tests/bases_build_an_app/**` (35): relocate to `fixtures/` of the suite reading it, `.python-version` at 3.15, four lockfiles regenerated
- `live-tests/tests/engine_binary_arrives/**` (11): relocate; the NuGet stand-ins stay until `packages/dotnet` exists
- `live-tests/tests/systemd_keeps_a_unit/{apt,dnf}.Dockerfile`: relocate
- Root `pyproject.toml`: rebuild its `ty` and `pyright` includes and the tombi exclusion
- `.gitignore`, `.vscode/settings.json`: rebuild the `live-tests` rules for the suites' `fixtures/`

### [02.14]-[C2]

- `Cargo.toml`: rebuild members and `default-members`, path rows, groups, and the stale comments at `:101`, `:130`, `:188`
- `Cargo.lock`: regenerate
- `.cargo/deny.toml`: rebuild the `wrappers` rows naming old crates and the `strum@0.27` reason naming the planner
- `.config/mise.toml`: rebuild each gate task for the tree, the worker steps on its suite package
- `.config/nextest.toml`: rebuild the `here::` filter and the `live` profile as `default`, `hosted-mac`, `remote`, `account`
- `.gitattributes`: rebuild its generated-path rows with X1's register
- `clippy.toml`: rebuild the eight `disallowed-methods` reasons naming `zirbana_drivers::docker::*`
- `packages/python/zirbana/pyproject.toml:17`: rebuild `manifest-path` for `crates/interface/cli`
- `crates/catalog/src/postgres.rs:87-89`: rebuild the `include_str!` paths, which the worker's installer then replaces
- `crates/types/src/{identity,keep,measure,refusal,secret,category,role,tagged}.rs`: relocate to `interface/document`
- `crates/types/src/registry.rs`: relocate to `compute/image`, and `types/src/host.rs` to `hosts/supervisor`
- `crates/{document,catalog,providers}/src/*` options, pins, images, share plans: relocate to `interface/document`
- `crates/drivers/src/share/*`, `crates/planner/src/{share,proxy}.rs`: relocate to `reconciliation/shares`
- `crates/drivers/src/secrets.rs`, `crates/providers/src/*` calls: relocate to `integrations/vendors`
- `crates/resolver/src/*`, `crates/planner/src/plan.rs`: relocate to `reconciliation/plan`
- `crates/executor/src/lib.rs`: relocate to `reconciliation/deployment`
- `crates/store/src/{bucket,file,record,error}.rs`: relocate to `reconciliation/state`, `store/src/exchange.rs` deleted
- `crates/planner/src/{docker.rs,docker/,folder.rs}`, `crates/drivers/src/docker{.rs,/{access,context,guest,probe,sweep}.rs}`: to `compute/docker`
- `crates/drivers/src/{git,registry}.rs`, `drivers/src/docker/{solve,registry}.rs`, `catalog/src/bases/*`: relocate to `compute/image`
- `crates/drivers/src/ssh.rs`: relocate to `hosts/ssh`
- `crates/drivers/src/{fetch,machine}.rs`, `crates/planner/src/machine.rs`: relocate to `hosts/machine`
- `crates/{planner,drivers}/src/supervisor{.rs,/}`, `crates/planner/src/tend.rs`: relocate to `hosts/supervisor`
- `crates/planner/src/{session,variables}.rs`, `crates/cli/src/commands/session{.rs,/}`: relocate to `interface/session`
- `crates/cli/src/commands/{plan,apply,up,unlock,tend,probe,exec}.rs` logic: relocate to `reconciliation/deployment`
- `crates/cli/src/local.rs`: delete, its parts dissolved into their owners
- `crates/cli/src/resources{.rs,/}`, `crates/codegen/src/*`: relocate to `interface/codegen`
- `crates/worker/*`: relocate to `background-work/worker`
- `crates/{drivers,planner}/src/{lib,error}.rs` and the `types`, `catalog`, `providers`, `resolver`, `executor` crates: delete

### [02.15]-[W1]

- `crates/worker/src/postgres.sql`: rebuild as ordered SQLx migrations, and `crates/worker/src/postgres.version` deletes
- `crates/worker/tests/{main,decisions,memory,messages,task}.rs`: relocate to `tests/background-work/worker`
- `crates/worker/tests/messages/*.json` (15): keep as contract inputs

### [02.16]-[T2]

- `tests/Cargo.toml`, `tests/src/lib.rs`: delete for one manifest per suite and the support crate
- `live-tests/Cargo.toml`, `live-tests/tests/live.rs`: delete, each case moving to its crate's suite under a need module
- `live-tests/tests/support.rs`: relocate to `tests/support`
