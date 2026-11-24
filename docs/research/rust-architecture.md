# [RUST_ARCHITECTURE]

Facts behind one decision, the layout of this repository: how 31 Rust repositories shape a workspace, name and split crates, lay out a crate, keep tests and fixtures, generate code, hold packages of other languages, and which files sit at their root. Each was read on 2026-11-14 through recursive trees, every manifest, `lib.rs`, `main.rs`, and `build.rs`, and each project's guidance documents, and every row names its page. No row recommends a layout: the tree sits in `ARCHITECTURE.md` section 06.

Also read: OpenDAL, LanceDB, delta-rs, Rspack, swc, lightningcss, Temporal's TypeScript, Python, .NET, and Ruby SDKs, Slint, bitwarden/sdk-sm, BAML, nixpacks, Komodo, System Initiative, sqlx, diesel, uniffi-rs, typeshare, and testcontainers-modules. Pulumi ESC is written in Go and was skipped, Shuttle and pydantic-core are archived, and pydantic-core moved to `pydantic/pydantic/pydantic-core`.

## [01]-[WORKSPACE_SHAPE]

| [INDEX] | [PROJECT]                                                                              | [LAYOUT]                                     | [VIRTUAL_ROOT] | [WS_PACKAGE] | [INTERNAL_CRATES_IN_WS_DEPS] | [WS_LINTS] | [DEFAULT_MEMBERS] | [RESOLVER] | [BINARY]                                    |
| :-----: | :------------------------------------------------------------------------------------- | :------------------------------------------- | :------------- | :----------- | :--------------------------- | :--------- | :---------------- | :--------- | :------------------------------------------ |
|  [01]   | [uv](https://github.com/astral-sh/uv/blob/main/Cargo.toml)                             | `crates/*` (91)                              | Y              | Y            | Y                            | Y          | None              | 2          | `crates/uv`                                 |
|  [02]   | [ruff](https://github.com/astral-sh/ruff/blob/main/Cargo.toml)                         | `crates/*`                                   | Y              | Y            | Y                            | Y          | None              | 2          | `crates/ruff`, `crates/ty`                  |
|  [03]   | [Biome](https://github.com/biomejs/biome/blob/main/Cargo.toml)                         | `crates/*`, `xtask/*`                        | Y              | Y            | Y                            | Y          | Y                 | 2          | `crates/biome_cli` → `biome`                |
|  [04]   | [oxc](https://github.com/oxc-project/oxc/blob/main/Cargo.toml)                         | `apps/* crates/* napi/* tasks/*`             | Y              | Y            | Y                            | Y          | None              | 3          | `apps/*`                                    |
|  [05]   | [Rolldown](https://github.com/rolldown/rolldown/blob/main/Cargo.toml)                  | `crates/*`, `tasks/*`                        | Y              | Y            | Y                            | Y          | None              | 3          | cdylib `crates/rolldown_binding`            |
|  [06]   | [Turso](https://github.com/tursodatabase/turso/blob/main/Cargo.toml)                   | `core cli bindings/* extensions/* testing/*` | Y              | Y            | Y                            | Y          | Y                 | 2          | `cli` (`turso_cli` → `tursodb`)             |
|  [07]   | [Restate](https://github.com/restatedev/restate/blob/main/Cargo.toml)                  | `crates/* tools/* util/* server cli`         | Y              | Y            | Y                            | Y          | Y                 | 2          | `server`, `cli` (`restate-cli` → `restate`) |
|  [08]   | [Deno](https://github.com/denoland/deno/blob/main/Cargo.toml)                          | `cli runtime ext/* libs/* tests/*`           | Y              | Y            | Y                            | None       | None              | 2          | `cli` (package `deno`)                      |
|  [09]   | [Nushell](https://github.com/nushell/nushell/blob/main/Cargo.toml)                     | `crates/*` + root package                    | N              | Y            | Y                            | Y          | None              | inferred   | root `nu`                                   |
|  [10]   | [Zed](https://github.com/zed-industries/zed/blob/main/Cargo.toml)                      | `crates/*` (253)                             | Y              | Y            | Y                            | Y          | Y                 | 2          | `crates/zed`                                |
|  [11]   | [Bevy](https://github.com/bevyengine/bevy/blob/main/Cargo.toml)                        | `crates/*` + root library                    | N              | None         | None                         | Y          | None              | 3          | none                                        |
|  [12]   | [tokio](https://github.com/tokio-rs/tokio/blob/master/Cargo.toml)                      | top-level folders                            | Y              | None         | None                         | Y          | None              | 2          | none                                        |
|  [13]   | [Cargo](https://github.com/rust-lang/cargo/blob/master/Cargo.toml)                     | `crates/*` + root package                    | N              | Y            | Y                            | Y          | None              | 2          | root `cargo`                                |
|  [14]   | [rust-analyzer](https://github.com/rust-lang/rust-analyzer/blob/master/Cargo.toml)     | `crates/* lib/* xtask`                       | Y              | Y            | Y                            | Y          | None              | 2          | `crates/rust-analyzer`                      |
|  [15]   | [Helix](https://github.com/helix-editor/helix/blob/master/Cargo.toml)                  | top-level `helix-*`                          | Y              | Y            | None                         | None       | Y                 | 2          | `helix-term` → `hx`                         |
|  [16]   | [Meilisearch](https://github.com/meilisearch/meilisearch/blob/main/Cargo.toml)         | `crates/*`                                   | Y              | Y            | None                         | None       | None              | 2          | `crates/meilisearch`                        |
|  [17]   | [Vector](https://github.com/vectordotdev/vector/blob/master/Cargo.toml)                | `lib/*` + root package                       | N              | None         | Y                            | Y          | None              | inferred   | root `vector`                               |
|  [18]   | [Materialize](https://github.com/MaterializeInc/materialize/blob/main/Cargo.toml)      | `src/*` (144)                                | Y              | Y            | None                         | Y          | Y                 | 3          | `src/<x>`                                   |
|  [19]   | [RisingWave](https://github.com/risingwavelabs/risingwave/blob/main/Cargo.toml)        | `src/*`, `src/*/*`                           | Y              | Y            | Y                            | Y          | None              | 2          | `src/cmd_all` → `risingwave`                |
|  [20]   | [InfluxDB 3](https://github.com/influxdata/influxdb/blob/main/Cargo.toml)              | top-level `influxdb3_*`, `core/*`            | Y              | Y            | Y                            | Y          | Y                 | 2          | `influxdb3`                                 |
|  [21]   | [Temporal sdk-rust](https://github.com/temporalio/sdk-rust/blob/main/Cargo.toml)       | `crates/*`                                   | Y              | Y            | None                         | Y          | None              | 3          | none                                        |
|  [22]   | [Apalis](https://github.com/apalis-dev/apalis/blob/main/Cargo.toml)                    | top-level, `utils/*`                         | Y              | Y            | None                         | Y          | Y                 | 2          | none                                        |
|  [23]   | [Shuttle](https://github.com/shuttle-hq/shuttle/blob/main/Cargo.toml)                  | top-level, `services/*`                      | Y              | Y            | Y                            | None       | None              | 2          | `cargo-shuttle`                             |
|  [24]   | [Omicron](https://github.com/oxidecomputer/omicron/blob/main/Cargo.toml)               | nested by component                          | Y              | Y            | Y                            | Y          | Y                 | 3          | `nexus` (`omicron-nexus` → `nexus`)         |
|  [25]   | [Propolis](https://github.com/oxidecomputer/propolis/blob/master/Cargo.toml)           | `crates/* bin/* lib/*`                       | Y              | None         | Y                            | None       | Y                 | 2          | `bin/*`                                     |
|  [26]   | [Spin](https://github.com/spinframework/spin/blob/main/Cargo.toml)                     | `crates/*` + root package                    | N              | Y            | 1                            | Y          | None              | inferred   | root `spin-cli` → `spin`                    |
|  [27]   | [Wasmtime](https://github.com/bytecodealliance/wasmtime/blob/main/Cargo.toml)          | `crates/*`, `cranelift/*` + root package     | N              | Y            | Y                            | Y          | None              | 2          | root `wasmtime-cli` → `wasmtime`            |
|  [28]   | [Firecracker](https://github.com/firecracker-microvm/firecracker/blob/main/Cargo.toml) | `src/*`                                      | Y              | None         | None                         | Y          | Y                 | 2          | `src/firecracker`                           |
|  [29]   | [Polars](https://github.com/pola-rs/polars/blob/main/Cargo.toml)                       | `crates/*`, `py-polars`                      | Y              | Y            | Y                            | Y          | Y                 | 2          | `crates/polars-cli` → `polars`              |

Counts over 29 workspaces:

| [INDEX] | [SETTING]                                            | [COUNT]                                 |
| :-----: | :--------------------------------------------------- | :-------------------------------------- |
|  [01]   | Virtual root manifest                                | 23                                      |
|  [02]   | `[workspace.package]`                                | 24                                      |
|  [03]   | Internal crates listed in `[workspace.dependencies]` | 21                                      |
|  [04]   | `[workspace.lints]`                                  | 24 (none of them empty)                 |
|  [05]   | `default-members`                                    | 12                                      |
|  [06]   | `resolver = "3"`                                     | 6 (`"2"`: 20; inferred from edition: 3) |
|  [07]   | One flat `crates/*` or `src/*` as the main layout    | 19                                      |

On binaries:
- Crate named for the product: 9 (uv, ruff, Zed, rust-analyzer, Meilisearch, InfluxDB, Firecracker, Deno's `cli`, Shuttle)
- `<product>-cli` crate renamed by `[[bin]]`: 6 (`biome_cli`, `restate-cli`, `turso_cli`, `polars-cli`, `wasmtime-cli`, `spin-cli`)
- Root package: 4
- `bin/` folder: Propolis, plus Komodo's [`bin/cli`](https://github.com/moghtech/komodo/tree/main/bin/cli)
- A binary crate named `engine`: none. Every crate named engine is a library: [`nu-engine`](https://github.com/nushell/nushell/tree/main/crates/nu-engine), [`polars-mem-engine`](https://github.com/pola-rs/polars/tree/main/crates/polars-mem-engine), [`turso_sync_engine`](https://github.com/tursodatabase/turso/tree/main/sync/engine)

Guidance:
- matklad recommends flat `crates/*`, a virtual root, folder name equal to crate name, xtask, and a separate `libs/` for published crates ([Large Rust Workspaces](https://matklad.github.io/2021/08/22/large-rust-workspaces.html))
- The Cargo Book says a virtual manifest must set `resolver` explicitly, and documents `default-members`, `workspace.package`, `workspace.dependencies` and `workspace.lints` ([workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html))

## [02]-[CRATE_NAMING]

- Separator: 16 projects use hyphens for most crates (uv, Polars, Restate, Materialize, Wasmtime, Spin, Temporal, Cargo, Helix, Nushell, Omicron, Vector, Meilisearch, Shuttle, tokio, Apalis). 10 use underscores (ruff, Biome, oxc, Rolldown, Bevy, Deno, InfluxDB, RisingWave, Turso, Zed)
- Folder carries the prefix: 13 projects (uv `crates/uv-resolver`, ruff, Biome, oxc, Rolldown, Polars, Helix, Nushell, InfluxDB, Bevy, Cargo, Meilisearch, Apalis)
- Folder drops the prefix, package keeps it: 11 projects. Examples: Restate [`crates/types` = `restate-types`](https://github.com/restatedev/restate/blob/main/crates/types/Cargo.toml), Temporal [`crates/sdk-core` = `temporalio-sdk-core`](https://github.com/temporalio/sdk-rust/blob/main/crates/sdk-core/Cargo.toml), Materialize `src/adapter` = `mz-adapter`, Wasmtime, Spin, Turso, RisingWave, Deno `ext/*`, Shuttle, OpenDAL [`core/services/s3` = `opendal-service-s3`](https://github.com/apache/opendal/blob/main/core/services/s3/Cargo.toml)
- No prefix at all: Zed (`editor`, `gpui`) and rust-analyzer (`hir`, `ide`)
- Guidance: matklad advises against dropping the prefix from folders. The API Guidelines leave crate-name case "unclear" and forbid only `-rs`/`-rust` ([naming](https://rust-lang.github.io/api-guidelines/naming.html))
- Published against internal crates:
  - Restate marks all 74 crates `publish = false`
  - Materialize marks 138 of 144
  - Zed sets `publish = false` once in [`[workspace.package]`](https://github.com/zed-industries/zed/blob/main/Cargo.toml) and 238 crates inherit it
  - Wasmtime publishes its internals under a `wasmtime-internal-*` name (`crates/core` = `wasmtime-internal-core`)
  - uv marks only 2 of 91 crates unpublishable

## [03]-[CRATE_BOUNDARIES]

| [INDEX] | [BOUNDARY]                                    | [PROJECTS_THAT_DRAW_IT_AND_THEIR_NAMES]                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| :-----: | :-------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Document shapes and types                     | [`cargo-util-schemas`](https://github.com/rust-lang/cargo/blob/master/crates/cargo-util-schemas/Cargo.toml) ("Deserialization schemas for Cargo"), [`spin-manifest`](https://github.com/spinframework/spin/tree/main/crates/manifest), `restate-types`, Omicron `nexus-types`                                                                                                                                                                                                                                                     |
|  [02]   | Resolving, pure                               | [`uv-resolver`](https://github.com/astral-sh/uv/tree/main/crates/uv-resolver), `biome_resolver`, `rolldown_resolver`, `deno_resolver` (agent nouns). Pure planner: Omicron [`nexus-reconfigurator-planning`](https://github.com/oxidecomputer/omicron/tree/main/nexus/reconfigurator/planning)                                                                                                                                                                                                                                    |
|  [03]   | Planning against execution                    | Split in 3 projects: Omicron `nexus-reconfigurator-planning` / [`-execution`](https://github.com/oxidecomputer/omicron/tree/main/nexus/reconfigurator/execution), Polars `polars-plan` / `polars-mem-engine`, Materialize `mz-sql` `plan/` / `mz-adapter` `coord/sequencer`. Combined only in [`uv-installer`](https://github.com/astral-sh/uv/blob/main/crates/uv-installer/src/lib.rs) (`Planner` and `Installer` in one crate), which is named for the act                                                                     |
|  [04]   | Many backends in one crate                    | Many unrelated backends in one crate, one module and one feature each: Vector [`src/sinks/mod.rs`](https://github.com/vectordotdev/vector/blob/master/src/sinks/mod.rs) (55 sinks), [`restate-metadata-providers`](https://github.com/restatedev/restate/blob/main/crates/metadata-providers/src/lib.rs) (`dynamodb`/`etcd`/`objstore`/`replicated`), diesel [`pg`/`mysql`/`sqlite`](https://github.com/diesel-rs/diesel/blob/main/diesel/src/lib.rs). The other pattern is one crate per backend: sqlx, OpenDAL, Spin `factor-*` |
|  [05]   | A set of ready-made parts, category then item | Meaning "ready-made parts": [testcontainers-modules](https://github.com/testcontainers/testcontainers-rs-modules-community/tree/main/src) (52 member folders, a feature each, `kafka/apache.rs` + `confluent.rs`), nixpacks [`src/providers`](https://github.com/railwayapp/nixpacks/blob/main/src/lib.rs). Category folder then item file: Biome `lint/<group>/<rule>.rs`, oxc `rules/<plugin>/<rule>.rs`, ruff `rules/<plugin>/rules/<rule>.rs`                                                                                 |
|  [06]   | One file per provider                         | Per-provider mapping, one file each: `restate-metadata-providers`, nixpacks `providers`                                                                                                                                                                                                                                                                                                                                                                                                                                           |
|  [07]   | Stored state                                  | [`restate-metadata-store`](https://github.com/restatedev/restate/tree/main/crates/metadata-store), Meilisearch `file-store`, `uv-state`, Omicron [`ledger`](https://github.com/oxidecomputer/omicron/blob/main/ledger/src/lib.rs)                                                                                                                                                                                                                                                                                                 |
|  [08]   | The binary crate                              | `crates/uv`, `crates/ruff`, `biome_cli`, `restate-cli`, with commands in `src/commands/` ([ruff](https://github.com/astral-sh/ruff/tree/main/crates/ruff/src/commands))                                                                                                                                                                                                                                                                                                                                                           |
|  [09]   | Code generation per language                  | [`uniffi_bindgen/src/bindings/<lang>`](https://github.com/mozilla/uniffi-rs/tree/main/uniffi_bindgen/src/bindings), [`typeshare-core/src/language/<lang>.rs`](https://github.com/1Password/typeshare/tree/main/core/src/language); verb precedent `wiggle-generate`                                                                                                                                                                                                                                                               |
|  [10]   | A core apart from its Rust API                | Temporal splits `temporalio-sdk-core` from `temporalio-sdk`; Apalis splits `apalis-core` from `apalis`                                                                                                                                                                                                                                                                                                                                                                                                                            |
|  [11]   | A C interface crate                           | [`temporalio-sdk-core-c-bridge`](https://github.com/temporalio/sdk-rust/blob/main/crates/sdk-core-c-bridge/Cargo.toml) (cdylib, cbindgen), [`bitwarden-c`](https://github.com/bitwarden/sdk-sm/tree/main/crates/bitwarden-c)                                                                                                                                                                                                                                                                                                      |
|  [12]   | Repository tasks                              | rust-analyzer, Helix, Propolis and diesel keep a root `xtask/`; Restate `tools/xtask`, Zed `tooling/xtask`, Omicron `dev-tools/xtask`                                                                                                                                                                                                                                                                                                                                                                                             |
|  [13]   | A root test package                           | Turso [`tests/Cargo.toml`](https://github.com/tursodatabase/turso/blob/main/tests/Cargo.toml) (`core_tester`), tokio `tests-integration`, Omicron `end-to-end-tests`                                                                                                                                                                                                                                                                                                                                                              |

Why real projects split crates:
- Independence and API boundaries. rust-analyzer's [architecture.md](https://github.com/rust-lang/rust-analyzer/blob/master/docs/book/src/contributing/architecture.md) states "`syntax` crate is completely independent… an API Boundary"
- Optional heavy dependencies. OpenDAL makes 68 service crates, each a feature of `opendal`
- Publishing. Wasmtime's `wasmtime-internal-*`
- cdylib bindings
- Compile time. uv recently split `uv-*-commands` crates out of `crates/uv`; this reason is UNVERIFIED

Typical crates are small: median files per crate is 5 in uv, 6 in Restate and 7 in Temporal.

## [04]-[INSIDE_A_CRATE]

- `lib.rs`:
  - Crate docs (`//!`): uv 38/91, Materialize 93/120, Omicron 136/173, rust-analyzer 44/45
  - `pub use` re-exports: uv 60/91, Biome 82/110
  - 60 lines or fewer: about 40%
  - Zed names the root after the crate (`[lib] path = "src/editor.rs"`, 239 crates) under its [`.rules`](https://github.com/zed-industries/zed/blob/main/.rules)
- `mod.rs` against `name.rs` + `name/`:
  - `name.rs` dominates in Materialize (0 `mod.rs`, 165 pairs), Zed (5/120, where `.rules` forbids `mod.rs`), rust-analyzer (8/74), InfluxDB (57/162), Helix (4/15) and Spin (7/21). Wasmtime is about even
  - `mod.rs` dominates in Vector, Polars, Bevy, Nushell, oxc, Rolldown, Cargo, Omicron, RisingWave, Restate, Biome, ruff and uv
  - Both are current in edition-2024 projects
- Depth under `src`: usually 1 to 3 levels. ruff's rules reach 4 (893 files)
- Grouping: files are grouped by concern, not one type per file. Vector's `sinks/postgres/{config,sink,service}.rs` is typical. One item per file is the norm for rule or provider sets
- Trait in one crate, implementations in another:
  - uv: [`BuildContext`](https://github.com/astral-sh/uv/blob/main/crates/uv-types/src/traits.rs) in `uv-types`, implemented by `uv-dispatch`
  - Restate: client in `restate-metadata-store`, providers in `restate-metadata-providers`
  - OpenDAL: `Access` in `opendal-core`, implemented by `opendal-service-*`
  - Apalis: `Backend` in [`apalis-core/src/backend`](https://github.com/apalis-dev/apalis/tree/main/apalis-core/src/backend), implemented in separate repositories (apalis-postgres, apalis-redis, apalis-pgmq…)
  - Vector: [`SinkConfig`](https://github.com/vectordotdev/vector/blob/master/src/config/sink.rs) and its implementations share the root crate
  - In all of these the trait sits in a low core, types or api crate. None puts it in a crate of callers
- Errors: `thiserror` is used in 25 of 31 repositories (uv 63 manifests, Omicron 73, RisingWave 65). `anyhow` is used at binaries and tests (Zed everywhere, 177). Vector and InfluxDB use `snafu`; Nushell uses `miette`
- Feature per backend: Vector `sinks-*`, Restate `etcd`/`dynamodb`, diesel `*_backend`, OpenDAL `services-*`, testcontainers-modules
- `build.rs`: used for protobuf (Temporal `protos`, Restate `types`), git version stamps (Zed, Restate), cbindgen (Temporal c-bridge) and napi-build (`oxc_napi`, `rolldown_binding`)
- Registering many items:
  - Static list: nixpacks `get_providers()`
  - Macro list: ruff `codes.rs` / `registry.rs`, oxc [`rules.rs`](https://github.com/oxc-project/oxc/blob/main/crates/oxc_linter/src/rules.rs) plus `generated/`
  - xtask-generated registry: Biome
  - `typetag`/`inventory`: Vector
  - `cfg`-gated `mod` lines: Restate, Vector

## [05]-[TESTS_AND_FIXTURES]

- Unit tests: in-file `#[cfg(test)]` everywhere; sibling `tests.rs` files in Restate (24) and rust-analyzer (24)
- Per-crate `tests/`: Biome 40 crates, Materialize 25, oxc 22. uv uses a single `crates/uv/tests/it`, following matklad's advice of [one integration test crate](https://matklad.github.io/2021/02/27/delete-cargo-integration-tests.html)
- Root test packages: Turso `tests/` (`core_tester`), tokio [`tests-integration`](https://github.com/tokio-rs/tokio/blob/master/tests-integration/Cargo.toml), Bevy `tests-integration/*`, Deno `tests/*` (10 packages), Omicron `end-to-end-tests` and [`live-tests`](https://github.com/oxidecomputer/omicron/blob/main/live-tests/README.adoc) (against a deployed system, not built by default)
- Snapshots:
  - `insta` in 9 repos: ruff 3,733 `.snap`, Biome 12,184, oxc 4,437, Rolldown 2,211, Meilisearch 810, InfluxDB 526, uv, Materialize, Deno
  - `expect-test`: rust-analyzer, RisingWave
  - `expectorate`: Omicron, Propolis
  - `snapbox`: Cargo, ruff, Spin
- Fixture folder names: `fixtures`, `specs` (Biome `tests/specs`), `test_data` (rust-analyzer), `resources/test/fixtures` (ruff), `snapshots`. Nobody uses `documents`
- Test-support crates: `cargo-test-support`, `nu-test-support`, `restate-test-util`, `omicron-test-utils`, `polars-testing`, `rolldown_testing`, `uv-test`
- Docker end-to-end: Vector's [`tests/integration/<name>/config/compose.yaml`](https://github.com/vectordotdev/vector/tree/master/tests/integration/postgres/config) (119 files) run by its `vdev` crate; Temporal [`etc/docker/docker-compose.yaml`](https://github.com/temporalio/sdk-rust/blob/main/etc/docker/docker-compose.yaml)

## [06]-[CODE_GENERATION_AND_TASKS]

- `xtask` alias in `.cargo/config.toml`: 7 repos (rust-analyzer, Helix, Zed, Omicron, Restate, Propolis, Meilisearch)
- Other forms:
  - A `dev` crate behind a cargo alias: [uv-dev](https://github.com/astral-sh/uv/tree/main/crates/uv-dev/src), `ruff_dev`
  - Named aliases: Biome `cargo codegen` → `xtask_codegen`; Cargo `crates/xtask-*` behind 5 aliases
  - `tasks/*` crates plus `just`: oxc, Rolldown
  - `just` driving xtask: Biome's [`justfile`](https://github.com/biomejs/biome/blob/main/justfile) `gen-*` recipes run `cargo run -p xtask_codegen`
  - `just`: Restate. Make: Polars, Turso, Vector (plus `vdev`). `cargo-make`: RisingWave, Shuttle. Nushell `toolkit.nu`
- What xtask holds: codegen, dist, release, metrics and tidy in rust-analyzer; config schema and docs in Restate's [`tools/xtask`](https://github.com/restatedev/restate/blob/main/tools/xtask/src/main.rs); CI workflow generation in Zed
- Marking generated files: a header comment ("Generated file, do not edit by hand, see `xtask/codegen`" in Biome; "Auto-generated code, DO NOT EDIT" in oxc), a `generated/` folder, and `linguist-generated` in [`.gitattributes`](https://github.com/oxc-project/oxc/blob/main/.gitattributes) (oxc, Biome, ruff)
- Schema files from schemars (24 repos use it):
  - At the repository root: `uv.schema.json`, `ruff.schema.json`, `ty.schema.json`, `maturin.schema.json`. uv's [`generate_json_schema.rs`](https://github.com/astral-sh/uv/blob/main/crates/uv-dev/src/generate_json_schema.rs) has `Mode::Check`
  - In the npm package: Biome `packages/@biomejs/biome/configuration_schema.json`, oxc `npm/oxlint/`
  - In a crate: Cargo `crates/cargo-util-schemas/*.schema.json`
  - Root-level schema files are always named `<product>.schema.json`, never bare `schema.json`

## [07]-[MULTI_LANGUAGE_PACKAGES]

| [INDEX] | [FOLDER]                              | [USERS]                                                                                                                                                                                                                                                        |
| :-----: | :------------------------------------ | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `bindings/<lang>`                     | [OpenDAL](https://github.com/apache/opendal/tree/main/bindings) (17 languages, including `dotnet`, `nodejs`, `python`), Turso (`dotnet`, `javascript`, `python`, …), swc                                                                                       |
|  [02]   | `packages/`                           | Biome, Rolldown, Rspack, Temporal TypeScript                                                                                                                                                                                                                   |
|  [03]   | `npm/`                                | oxc, Restate (`package.json.tmpl`), Rspack (per-platform packages)                                                                                                                                                                                             |
|  [04]   | `napi/`                               | oxc                                                                                                                                                                                                                                                            |
|  [05]   | `python/`, `nodejs/` at the root      | LanceDB, delta-rs (python)                                                                                                                                                                                                                                     |
|  [06]   | `py-polars/` + `crates/polars-python` | Polars                                                                                                                                                                                                                                                         |
|  [07]   | `api/<lang>`                          | Slint                                                                                                                                                                                                                                                          |
|  [08]   | `languages/<lang>`                    | [bitwarden/sdk-sm](https://github.com/bitwarden/sdk-sm/tree/main/languages) (`csharp`, `python`, `js` …, with `crates/bitwarden-{c,napi,py}`), [bloock-sdk](https://github.com/bloock/bloock-sdk/tree/master/languages), BAML (`languages/{csharp,rust}` only) |

So `languages/` appears 3 times in about 45 repositories; `bindings/` and `packages/` are the norm.

Where binding crates sit:
- Inside the language package folder (Cargo.toml beside package.json or pyproject.toml): Temporal [`packages/core-bridge`](https://github.com/temporalio/sdk-typescript/tree/main/packages/core-bridge), `temporalio/bridge`, OpenDAL `bindings/nodejs`, LanceDB, oxc `napi/parser`, pydantic-core
- In `crates/`: `rolldown_binding`, Rspack `node_binding`, `bitwarden-napi`, `polars-python`
- Names: `<x>-nodejs`, `<x>-python`, `<x>_napi`, `<x>_binding`; the Python library is often `_<x>`
- Separate JavaScript source folder next to Rust `src`: oxc [`napi/parser/src-js`](https://github.com/oxc-project/oxc/tree/main/napi/parser/src-js), Bitwarden `src-ts`, Temporal `ts/`

Biome commits its per-platform packages (`packages/@biomejs/cli-*`); Restate generates them from a template.

## [08]-[ROOT_FILES]

| [INDEX] | [FILE]                                      | [COUNT_OF_31] | [EXAMPLES]                                                                                                 |
| :-----: | :------------------------------------------ | :------------ | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | `Cargo.lock`                                | 26            | absent: Bevy, tokio, Temporal (libraries)                                                                  |
|  [02]   | `rust-toolchain.toml`                       | 19            | uv, ruff, Biome, oxc, Restate, Temporal, Zed, Omicron                                                      |
|  [03]   | `rustfmt.toml`                              | 24            | most                                                                                                       |
|  [04]   | `clippy.toml`                               | 19            | uv, ruff, Biome, Restate, Zed, Cargo                                                                       |
|  [05]   | `deny.toml`                                 | 13            | Restate, oxc, Bevy, Wasmtime, Vector, Polars                                                               |
|  [06]   | `.cargo/config.toml`                        | 24            | most                                                                                                       |
|  [07]   | `justfile`                                  | 4             | Biome, oxc, Rolldown, Restate                                                                              |
|  [08]   | Makefile / `Makefile.toml`                  | 8             | Polars, Turso, Vector, RisingWave                                                                          |
|  [09]   | `mise.toml`                                 | 1 here        | [Temporal sdk-rust](https://github.com/temporalio/sdk-rust/blob/main/mise.toml); also sdk-dotnet, sdk-ruby |
|  [10]   | Release config                              | 7             | `dist-workspace.toml`: uv, ruff, Restate, Turso; `cliff.toml`: oxc, Rolldown, Shuttle                      |
|  [11]   | `.config/nextest.toml`                      | 10            | uv, ruff, Zed, Omicron, Restate                                                                            |
|  [12]   | Root `package.json` + `pnpm-workspace.yaml` | 3             | Biome, oxc, Rolldown (also Rspack)                                                                         |
|  [13]   | Root `pyproject.toml` + `uv.lock`           | 1             | Turso, `bindings/python` a member, and pydantic outside the 31, `pydantic-core` a member, read 2026-11-24  |

## [09]-[UNVERIFIED]

- Unverified: that compile time is why uv split its `uv-*-commands` crates out of `crates/uv`
- Unverified: absence of a Rust project whose golden documents are read by the test runner of each other language, where none was found
- Firecracker was read and held nothing relevant to these tables
