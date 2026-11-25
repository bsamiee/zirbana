# [STRUCTURE]

The first run of `.claude/briefs/investigate.md`, by `agy` on the `structure` facet on 2026-11-24 at `6a58e00`: fifteen findings on crates, folders, and files, each with its paths and its change, grouped at the end by consumer set. It found both answers the trial knew, the 20-line `executor` crate and the six 3-line files of `catalog` and `codegen`. A report for `.claude/briefs/land.md`, each structural finding owing proof from two named projects where `CLAUDE.md` section 02 asks it, and the file leaves when its last finding is landed.

BASE: 1bea4d8

## Standing `docs/research/behind/` Structural Findings

Landed since `b9c39e9`: `foundation.md` 1.1/1.3/1.5 (`account.rs` derives, `ZIRBANA_OUTDIR` + `written.json`); `crates-and-language.md` D1–D3, R1 (`types::Keep<S, R>`), P1 (`shlex`), V1–V2, V5; `resolver/src/lib.rs` split (now 65L across 6 files).
Unlanded in `behind/guidance-and-repository.md`: row 1 remainder (`.claude/tools/land-tree.sh`), row 3 (`deny.toml` phantom wrappers + missing `zirbana-live-tests`), rows 4–6 (test locations, `[lib] test = false`, 20 `live-tests` binaries), row 8 (six 3-line files in `catalog`/`codegen` — lacked 2-project proofs, settled in `F3`), row 9 (error-type sprawl — extended in `F5`), row 10 (`executor` fold — disputed and lacked proofs, settled in `F1`), row 11 (`.pin` scatter — extended in `F10`), row 13 (`Queue::Stated`), row 15 (`metrics.rs` `EFFECTS`), row 16 (`systemd_*/*.Dockerfile`), plus `foundation.md` 1.2 (data-driven builders, owner choice). None of their prose is repeated below; findings below settle disputes, supply missing proofs/costs, and add unraised structural defects.

---

## 1. Findings (Ranked by What Each Removes)

### `F1` — `structure` — `crates/executor/src/lib.rs:1-20`, `Cargo.toml:23`, `deny.toml:27,32,33`
`zirbana-executor` is a 20-line crate exporting one pure closure runner (`applied`) that defends no crate direction, since it names no driver or procedure trait (`crates/executor/Cargo.toml:9-11` depends only on `futures`, `nonempty-collections`, `zirbana-planner`).
**Precedents**: `oxidecomputer/omicron@0d3e93096828` splits `nexus/reconfigurator/execution/Cargo.toml` from `planning/Cargo.toml` only because execution links real I/O clients (`sled-agent-client`, `cockroach-admin-client`, `nexus-db-queries`, `reqwest`); `pola-rs/polars@08b2814ce638` splits `crates/polars-mem-engine/Cargo.toml` from `crates/polars-plan/Cargo.toml` only because execution links `polars-expr`, `polars-ops`, and `polars-io/cloud`.
**Resolution of row 10 dispute**: Folding into `drivers` would either force `zirbana-tests` to link `bollard`/`aws-lc-sys` (breaking `deny.toml:35`) or banish 139L of pure unit tests (`tests/src/executor.rs`) to skipped `live-tests`. Folding `applied` into `crates/planner/src/docker.rs` adds only `futures = { workspace = true, features = ["alloc"] }` to `crates/planner/Cargo.toml` (`Cargo.lock` closure: 14 crates, zero crates in `tests/src/metrics.rs:122` `EFFECTS`), keeping `planner` pure and `tests/src/executor.rs` in `zirbana-tests` until Phase 06/07 procedure traits warrant a crate.
**Change**:
```rust
// Append to crates/planner/src/docker.rs (add `use core::num::NonZero;` and `use futures::{StreamExt as _, stream};`)
pub async fn applied<E>(changed: impl AsyncFn(Change) -> Result<(), NEVec<E>>, bound: NonZero<usize>, steps: Steps) -> Result<(), NEVec<E>> {
    let Steps { prepared, wanted, pooled, cleared } = steps;
    for step in [prepared, wanted, pooled, cleared] {
        let failed = stream::iter(step).map(|change| changed(change)).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).flat_map(stream::iter).collect().await;
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
    }
    Ok(())
}
```
Delete `crates/executor/{Cargo.toml,src/lib.rs}`; remove `zirbana-executor` from `Cargo.toml:23`, `crates/cli/Cargo.toml:15`, `tests/Cargo.toml:30`, `live-tests/Cargo.toml:15`, `deny.toml:27,32,33`; change `zirbana_executor::applied` to `zirbana_planner::docker::applied` in `crates/cli/src/commands/apply.rs:19`, `tests/src/executor.rs:20`, `live-tests/tests/apply_brings_docker_to_local.rs:29`, `live-tests/tests/traffic_renews_a_deadline.rs:25`; update `tests/src/snapshots/metrics.snap`.
**Cost**: 1 crate (2 files) deleted; 4 source readers + 5 manifests + 1 snapshot updated; build time drops by 1 crate compile/link unit (`futures` already compiles for `cli`/`drivers`).

### `F2` — `structure` — `crates/resolver/src/local.rs:17`, `crates/drivers/Cargo.toml:30`, `deny.toml:31`
Placing `Os` in `zirbana-resolver` forces a false `drivers -> resolver` crate edge (`crates/drivers/src/supervisor.rs:23`, `crates/drivers/src/tend.rs:25` import only `Os` and the 1-line alias `Keep` from `zirbana-resolver`).
**Precedents**: `astral-sh/uv@e3e7c1eacb98` puts platform tags in low crate `crates/uv-platform-tags/src/platform.rs`, never in `uv-resolver`; `oxidecomputer/omicron@0d3e93096828` keeps shared host enums in `nexus-types` so execution does not depend on planning/resolution.
**Change**: Move `pub enum Os { Macos, Linux }` from `crates/resolver/src/local.rs:15-20` into `crates/types/src/refusal.rs` beside `Supervisor` (`refusal.rs:245`) and re-export `pub use refusal::Os;` in `crates/types/src/lib.rs:15`. Remove `pub use local::Os;` in `crates/resolver/src/lib.rs:16` and `pub type Keep` at `crates/resolver/src/lib.rs:36` (or spell `zirbana_types::Keep<Start, Restart>` in `drivers`, keeping `Keep` in `resolver` only if desired — moving both removes the alias too). Remove `zirbana-resolver.workspace = true` from `crates/drivers/Cargo.toml:30` and `"zirbana-drivers"` from `deny.toml:31`.
**Cost**: 0 files moved; 10 production files (`drivers/src/{supervisor,tend}.rs`, `planner/src/{access,docker,supervisor,tend}.rs`, `cli/src/commands/{apply,plan}.rs`, `resolver/src/{lib,local}.rs`) + 24 test/live-test imports + 2 manifests updated; removes 1 crate-graph edge so `drivers` no longer waits on `resolver` in parallel builds.

### `F3` — `structure` — `crates/catalog/src/{cache,stream,object_storage,relational_database}.rs`, `crates/catalog/src/{cache,stream}/valkey.rs`, `crates/codegen/src/{python,typescript}.rs`
Eight trivial files (six 3-line re-export shims plus two 13–14L one-call `valkey.rs` wrappers) add directory depth where every category currently has 1 member and every language has 1 file (`ARCHITECTURE.md` 06.1 explicitly calls for one file per member until a second form exists).
**Precedents**: `testcontainers/testcontainers-rs-modules-community@d69e3a093975` (`src/lib.rs:11-60`) declares every member directly at crate root without category shim files; `vectordotdev/vector@c879bd677429` (`src/sinks/mod.rs:8-45`) keeps component modules flat beside shared modules (`azure_common`); `1Password/typeshare@7d3189c9cbca` (`core/src/language/{mod,python,typescript}.rs`) keeps one file per language until sub-modules exist; `mozilla/uniffi-rs@a90e9ad4f469` (`uniffi_bindgen/src/bindings/mod.rs:16-20`) only nests language folders when each holds multiple real modules.
**Change**:
- In `crates/catalog/src/`: delete `cache.rs`, `cache/valkey.rs`, `stream.rs`, `stream/valkey.rs`, `object_storage.rs`, `relational_database.rs`; move `object_storage/seaweedfs.rs` -> `seaweedfs.rs` and `relational_database/postgres.rs` -> `postgres.rs` (bonus: now every `*.pin`, `postgres.Dockerfile`, and `postgres.extensions` sits beside its `.rs` module, closing row 11 for `catalog`!); inline the two 1-line `valkey::machine(&[...], secrets)` calls as `valkey::cache` and `valkey::stream` in `crates/catalog/src/valkey.rs` (34L -> ~44L); declare `mod bases; mod postgres; mod seaweedfs; mod valkey;` in `crates/catalog/src/lib.rs:15-23` with `pub use postgres::{Postgres, Structure};`.
- In `crates/codegen/src/`: move `python/builders.rs` -> `python.rs` and `typescript/builders.rs` -> `typescript.rs`, deleting the two 3-line shims and empty dirs; update `python::builders::modules` -> `python::modules` and `typescript::builders::modules` -> `typescript::modules` in `xtask/src/lib.rs:72` and `crates/codegen/tests/builders.rs` (10 lines).
**Cost**: 8 files deleted, 4 moved; 0 external readers changed for `catalog` (all category modules were private), 2 readers changed for `codegen` (`xtask/src/lib.rs`, `crates/codegen/tests/builders.rs`); neutral build time, minus 8 file parses.

### `F4` — `fault` / `structure` — `crates/document/src/document.rs:83`, `crates/store/src/record.rs:87-95`, `crates/cli/src/commands/{session.rs:144,257,emit.rs:63}`
Generic JSON object decoding (`read<T>`) lives in `zirbana-document` while `Object<T>` lives in `zirbana-types`, forcing `store` (barred from `document` by `deny.toml:30`) and `cli` to hand-write 4 separate `serde_json::Deserializer + Track` decoders — and `crates/store/src/record.rs:90` omits `Object::<Record>`, silently accepting a JSON array as a `Record`, while `cli/src/commands/emit.rs:63` omits `json.end()`.
**Precedents**: `restatedev/restate@d0c6ad2046cd` (`Cargo.toml:57`) centralizes wire codec helpers in low crate `crates/encoding`; `astral-sh/uv@e3e7c1eacb98` centralizes validated readers in low crate `crates/uv-fs/src/lib.rs:33`.
**Change**: Add `serde_json.workspace = true` (already in `zirbana-types`'s `Cargo.lock` closure via `schemars`) and `serde_path_to_error.workspace = true` (0 `EFFECTS` crates) to `crates/types/Cargo.toml`. Move `pub fn read<T>(bytes: &[u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>>` from `crates/document/src/document.rs:83-92` to `crates/types/src/tagged.rs` and re-export in `crates/types/src/lib.rs:16`. Replace `store/src/record.rs:87-95` (`decoded`) with `zirbana_types::read(bytes)`, `planner/src/guest.rs:138`, `drivers/src/docker/deadline.rs:23`, and `xtask/src/lib.rs:110` with `zirbana_types::read`, and reuse a str-taking sibling `read_str<'de, T: Deserialize<'de>>` (or `read(line.as_bytes())` where owned) at `cli/src/commands/session.rs:144,257` and `emit.rs:63`.
**Cost**: 0 files moved; 7 production files + `tests/src/deadline.rs:98` + `crates/types/Cargo.toml` updated; 0 new transitive crates in `Cargo.lock` (`serde_json` already built under `types`).

### `F5` — `structure` — `crates/planner/src/{access,deadline,docker,guest,supervisor}.rs`, `crates/drivers/src/{docker,docker/guest,docker/probe,fetch,supervisor}.rs`
Extends `behind` row 9 (`ARCHITECTURE.md:531` "Each crate has one error type with `thiserror`"): `planner` declares 6 error types (`Unregrouped`, `RenewalError`, `HeldError`, `PartError`, `Unplanned`, `ParseStatusError`) **plus fabricates `std::io::Error` as a 7th error type** for pure UTF-8/newline checks (`guest.rs:179,181`, `supervisor.rs:99,281`, `supervisor/systemd.rs:43`); `drivers` declares 5 (`DriverError`, `Unmet`, `Unready`, `Unfetched`, `JobError`).
**Precedents**: `restatedev/restate@d0c6ad2046cd` (`Cargo.toml:58`) and `pola-rs/polars@08b2814ce638` (`crates/polars-error`) standardize on one crate error enum with typed variants instead of per-module error enums and synthetic `io::Error`.
**Change**: Define `pub enum PlanError` in `crates/planner/src/lib.rs` (absorbing `Unregrouped`, `Renewal`, `Held`, `Part`, `Unplanned`, `Status`, `NonUtf8Path`, `UnitLineBreak`) and fold `Unmet`, `Unready`, `Unfetched`, `JobError` into `pub enum DriverError` in `crates/drivers/src/lib.rs` (replacing `io::Result` in `planner/guest.rs:167` and `planner/supervisor.rs:97,277`).
**Cost**: 0 files moved; ~12 files in `planner`/`drivers`/`cli` + ~10 test files updated; neutral build time, removes 9 error types and 5 fake `io::Error` constructions.

### `F6` — `structure` — `crates/planner/src/session.rs` (108L), `crates/cli/Cargo.toml`
Every production reader of `crates/planner/src/session.rs` sits in `crates/cli/src/commands/session.rs:40` (0 readers in `planner` or `drivers`; 0 imports of any workspace crate); it was exiled into `planner` solely because `crates/cli` exposes no `lib.rs` for `tests/src/session.rs`.
**Precedents**: `BurntSushi/ripgrep@3e85c6c148fd` (`crates/cli/src/lib.rs`) and `rust-lang/rust-analyzer@9c74e78e01d7` (`crates/rust-analyzer/src/lib.rs`) give the CLI package a library target for CLI-owned pure state machines rather than placing them in an unrelated core crate.
**Change**: Move `crates/planner/src/session.rs` into `crates/cli/src/session.rs` (exposed through `crates/cli/src/lib.rs` or kept `pub(crate)` beside `crates/cli/tests/session.rs`, moving `tests/src/session.rs` into `crates/cli/tests/session.rs`). Remove `pub mod session;` from `crates/planner/src/lib.rs:10`.
**Cost**: 1 file moved (2 if `tests/src/session.rs` merges into `crates/cli/tests/session.rs`); 2 readers updated (`cli/src/commands/session.rs:40`, `cli/tests/session.rs:26`); neutral build time.

### `F7` — `structure` — `crates/planner/src/deadline.rs` (49L), `crates/drivers/src/docker/deadline.rs` (49L), `crates/drivers/src/docker/removal.rs` (53L), `crates/drivers/src/docker/install.rs` (60L)
Four single-concern sub-60L modules have zero intra-module consumers or sit under the wrong parent:
- `planner/src/deadline.rs` (49L) is used inside `planner` only by `planner/src/tend.rs:15`, and `drivers/src/docker/deadline.rs` (49L, doc: "where `tend` runs") is called only by `drivers/src/tend.rs:61` and `cli/src/commands/tend.rs:44`.
- `drivers/src/docker/removal.rs` (53L, 1 fn `removed`) has 0 readers in `drivers` (only `cli/src/commands/session.rs:37`) and duplicates the exact container->network->volume removal + `gone` loop of `drivers/src/tend.rs:103-110,204` (`cleared` + `each`).
- `drivers/src/docker/install.rs` (60L, 1 fn `accessed`) has 0 readers in `drivers` (only `cli/src/commands/plan.rs:21`).
- Also `crates/planner/src/access.rs:18-102` exports 7 items read only outside `planner` (`drivers`/`cli`), pulling `shlex` into `planner/Cargo.toml:22` solely for `drivers/src/docker/install.rs:17` (`planner/guest.rs:18` reads only `const RELEASE`).
**Precedents**: `rust-lang/rust-analyzer@9c74e78e01d7` and `biomejs/biome@caaa90bc8307` colocate single-caller helpers with their caller module rather than exporting sibling one-function files.
**Change**: Fold `planner/src/deadline.rs` into `planner/src/tend.rs` (159+49=208L) and `drivers/src/docker/deadline.rs` into `drivers/src/tend.rs` (215+49=264L); extract shared `remove_objects` in `drivers/src/docker.rs` (used by both `tend::cleared` and session removal, deleting `docker/removal.rs`); fold `docker/install.rs` into `drivers/src/docker.rs` (or `docker/access.rs` beside moved `access::regrouped`/`installing`, dropping `shlex` from `planner/Cargo.toml` — caveat: requires moving pure `tests/src/access.rs` or keeping `access` pure in `planner` if `live-tests`-free unit tests stay prioritized).
**Cost**: 3–4 files deleted; 7 files (`cli/commands/{tend,session,plan}.rs`, `drivers/src/{docker,tend}.rs`, `planner/src/{lib,tend}.rs`) + 4 test files updated; neutral build time.

### `F8` — `structure` — `crates/planner/src/supervisor.rs:72-89,240-255` + 15 call sites across `planner`, `drivers`, `cli`, `store`
Engine folder layout (`Own` + `kept`) is stated twice: 15+ raw `.join(...)` literals bypass `Own` (`planner/access.rs:49`, `planner/guest.rs:134,182,184`, `drivers/docker/guest.rs:25,48,50,59,82,83,110,112`, `drivers/supervisor.rs:50,183`, `drivers/tend.rs:60,63,83,86,92,121,140`, `cli/commands/apply.rs:46`, `cli/commands/session.rs:90,103,106,272-273`, `store/file.rs:15,32`); `"zirbana."` (`supervisor::OWN`) is re-hardcoded in `planner/tend.rs:129` and `drivers/tend.rs:87`; and macOS default `PATH` `"/usr/bin:/bin:/usr/sbin:/sbin"` is duplicated in `planner/supervisor/launchd.rs:46` and `planner/guest.rs:184`.
**Precedents**: `rust-lang/rust-analyzer@9c74e78e01d7` (`crates/paths`) and `astral-sh/uv@e3e7c1eacb98` (`crates/uv-fs/src/path.rs`) define every managed directory path once as typed constructors.
**Change**: Extend `Own` (or move a small `EnginePaths` struct into `types` so `store` can also read `store/<backend>.{json,lock}` without depending on `planner`) with variants/methods for `Bin`, `Limactl`, `LimaHome`, `LimaGuest`, `LimaSocket`, `LimaLock`, `InstallScript`, `LogsDir`, `DaemonsDir`, `DeadlinesDir`, `SessionsDir`, `SessionLock`, `SessionLog`, `EngineDir`, `StoreDir`; replace the 2 `"zirbana."` literals with `supervisor::OWN` and share `pub(crate) const DEFAULT_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";`.
**Cost**: 0 files moved; 9 production files updated; neutral build time.

### `F9` — `structure` — `crates/store/src/file.rs:53-57`, `crates/drivers/src/docker/deadline.rs:39-45`, `crates/drivers/src/tend.rs:178-185`, `crates/drivers/src/fetch.rs:100-126`, `crates/drivers/src/supervisor.rs:178-180`
Atomic write-by-rename (`create_dir_all` + `NamedTempFile::new_in` + write/chmod + `persist`) is hand-written 4 different times in Rust (only `store/src/file.rs:55,57` syncs file + parent dir; `deadline.rs`, `tend.rs`, and `fetch.rs` skip both `sync_all`s) plus a 5th shell script (`sh -c`) in `drivers/src/supervisor.rs:178-180` even for non-root user scope.
**Precedents**: `astral-sh/uv@e3e7c1eacb98` (`crates/uv-fs/src/lib.rs:28-31`) exposes one `tempfile_in_with_permissions` + atomic persist helper across all crates; `restatedev/restate@d0c6ad2046cd` centralizes fs helpers in one internal utility module.
**Change**: Add one `pub(crate) fn write_atomic(path: &Path, mode: u32, sync: bool, write: impl FnOnce(&mut fs_err::File) -> io::Result<()>) -> io::Result<()>` helper in `crates/drivers/src/lib.rs` (or a shared helper in `store` once Phase 06 links `drivers -> store`), used by `deadline.rs`, `tend.rs::copied`, `fetch.rs`, and user-scope writes in `drivers/src/supervisor.rs` (keeping `sh -c` only when `root == true`).
**Cost**: 0 files moved; 4 files in `drivers` updated; neutral build time.

### `F10` — `structure` — `crates/planner/src/access.rs:18-24`, `crates/planner/src/guest.rs:74,83-90`, `crates/drivers/src/docker/lima.pin`, `crates/planner/src/probe.pin`, `crates/catalog/src/*.pin`
Upstream version/digest pins are stated in 3 incompatible forms across 3 crates: 1-line OCI digest `.pin` files (`catalog/src/*.pin`, `planner/src/probe.pin`), a 2-line `<arch> <url> <sha256>` file (`drivers/src/docker/lima.pin`, parsed by `planner/src/guest.rs:193`), and inline Rust `const`s (`access.rs:18-24` Docker install script URL/SHA-256 + release `"29.10.1"`; `guest.rs:74,83-90` Debian 13 amd64/arm64 qcow2 URLs + SHA-512s) — defeating automated pin bumping (row [188]).
**Precedents**: `astral-sh/uv@e3e7c1eacb98` and `oxidecomputer/omicron@0d3e93096828` keep external artifact manifests in one uniform machine-readable format rather than mixing data files with inline source constants.
**Change**: Move `SCRIPT`/`SCRIPT_SHA256`/`RELEASE` and Debian cloud image URLs/digests into `.pin` files beside `lima.pin` (e.g. `docker.pin`, `debian.pin`) parsed by the same `pinned()` parser (generalized to accept `sha256:` / `sha512:` or single-row pins).
**Cost**: 2 small `.pin` files added; 2 files (`planner/src/{access,guest}.rs`) updated; neutral build time.

### `F11` — `structure` — `crates/cli/src/commands.rs:1`, `crates/cli/src/commands/plan.rs:37-182`, `crates/cli/src/commands/apply.rs:29,47-53`, `session.rs:43`, `tend.rs:23`
`crates/cli/src/commands/plan.rs` violates `commands.rs:1` ("One file per command") by acting as a grab-bag shared module (`apply.rs:29` imports 11 items from `super::plan`, `session.rs:43` and `tend.rs:23` import `SYSTEM`/`processors`/`runtime`), and `apply.rs:47-53` duplicates the exact 7-line `Guest` empty-containers filter of `plan.rs:74-80`.
**Precedents**: `biomejs/biome@caaa90bc8307` (`crates/biome_cli/src/commands/mod.rs`) and `rust-lang/rust-analyzer@9c74e78e01d7` (`crates/rust-analyzer/src/cli.rs:30-60`) put cross-command helpers (`Verbosity`, `runtime`, shared execution) in the parent `commands.rs` / `cli.rs` module, never inside one subcommand file.
**Change**: Move `SYSTEM`, `runtime`, `processors`, `folder`, `docker`, `named`, `refused`, `needed`, `filtered_guest` (deduping `plan.rs:74-80` & `apply.rs:47-53`), `steps`, `changes`, and `install` up into `crates/cli/src/commands.rs` (currently 7L), leaving `plan.rs` at ~50L for `zirbana plan` alone.
**Cost**: 0 files moved; 5 files in `crates/cli/src/` updated; neutral build time.

### `F12` — `structure` — `crates/codegen/src/description.rs` (767L), `crates/codegen/src/python/builders.rs` (479L), `crates/document/src/environment.rs` (417L), `crates/document/src/local.rs` (261L)
Three production files exceed rule [09] (~400 lines), and `crates/document/src/local.rs` violates rule [12] by hosting cross-environment types (`Container`, `Daemon`, `Scope`, `CommandLine`, `Binary`, `Program`, `Limits`, `Logs` used by `environment.rs:21` and `resolver`):
- `STANDARD.md` row [156] (`docs/STANDARD.md:221`) blames Rasm's `single_reader` lint for `description.rs` staying at 767L (with 281L `fn read` / 186L `fn built`). That premise is false: `/Users/bardiasamiee/Developer/Rasm/tools/dylint/items/modules.rs:45` defines `SINGLE_READER` as exempting any item whose signature names a type declared by its module (`"with no signature type their module declares"`).
**Precedents**: `1Password/typeshare@7d3189c9cbca` separates `parser.rs`/`rust_types.rs` from per-language writers; `biomejs/biome@caaa90bc8307` splits schema/config deserialization from rule validation across sibling modules.
**Change**:
- Split `crates/codegen/src/description.rs` into `schema.rs` (~260L: `Root`, `Raw`, `Json`, `Role`, `Node`, `Shape`, `Fields`, `Untyped` + `TryFrom<Raw>`, whose helpers take/return `Node`/`Raw` so `single_reader` passes) and `description.rs` (~360L: `CodegenError`, `Fault`, `Unbuilt`, `Description`, `Builder`, `Placed`, with `built`/`marks` as methods on `Description`/`Node` — methods are never flagged by `single_reader` per `modules.rs:77`).
- Split `crates/codegen/src/python/builders.rs` (479L) either via `foundation.md` 1.2 (data-driven builders, cutting ~150L) or by separating Python type-rendering (`typed`/`classes`) from builder emission.
- Extract cross-environment workload types (`Container`, `Daemon`, `CommandLine`, `Program`, `Binary`, `Limits`, `Logs`, `Scope`) out of `crates/document/src/local.rs` into `crates/document/src/workload.rs` (or `process.rs` / `kept.rs`), and move `environment::broken`/`kept` (lines 285–417, 132L) into `crates/document/src/rules.rs` (taking `environment.rs` from 417L to ~285L).
**Cost**: 2–3 internal files added; 0 external crate readers changed (all re-exported at crate roots); neutral build time.

### `F13` — `structure` — `xtask/src/main.rs:27-53`, `live-tests/tests/lima_alone_runs_docker.rs` (796L), `crates/codegen/tests/builders.rs` (2,167L), `xtask/tests/check.rs` (277L), `live-tests/tests/` (20 binaries)
Extends `behind` rows 4–6 (tests currently span **5 layouts**: `tests/src/`, `live-tests/tests/`, `crates/cli/tests/`, `crates/worker/tests/`, `crates/codegen/tests/` + `xtask/tests/`, plus the workspace's **only** inline `#[cfg(test)] mod tests` at `xtask/src/main.rs:27-53`). Also `live-tests/tests/lima_alone_runs_docker.rs` (796L) is the superseded DEC2 exploratory trial overlapping `guest_starts_under_its_home.rs` (301L) and duplicating `limactl` setup (`engine_written` vs `planner::guest::file`).
**Precedents**: `astral-sh/uv@e3e7c1eacb98` (`crates/uv/tests/it/main.rs:1-40`) compiles all integration suites into a single test binary to avoid N× link overhead; `oxidecomputer/omicron@0d3e93096828` keeps live/integration suites in dedicated test crates with `[lib] test = false` on pure library crates.
**Change**:
- Land `behind` rows 4–6: add `[lib] test = false` to all 11 library crates lacking inline tests; move `crates/codegen/tests/builders.rs` (splitting into `tests/src/codegen/{types,typescript,python,errors}.rs` so no 2,167L monolith remains) and `xtask/tests/check.rs` + `xtask/src/main.rs:27-53` (exposing `xtask::execute` or keeping binary check in `tests`) into `tests/src/` (keeping `crates/cli/tests/` and `crates/worker/tests/` per `R7`/`R8`); consolidate `live-tests/tests/*.rs` into one `live-tests/tests/main.rs` with 19 modules (updating `.config/nextest.toml` filters from `binary_id(...)` to `test(/^module::/)`).
- Prune `live-tests/tests/lima_alone_runs_docker.rs` (796L) by porting any unique assertions (e.g., `host.docker.internal`, Rosetta-off `amd64`, launchd relaunch) onto `planner::guest::file` inside `guest_starts_under_its_home.rs` and deleting the standalone trial file.
**Cost**: 20 live-test binaries -> 1 binary (saves 19 links per live build); 11 crate `Cargo.toml` edits (saves 11 empty unit-test harness links per workspace build); 1 `.config/nextest.toml` edit; `tests/Cargo.toml` adds `zirbana-codegen` and `xtask` (`deny.toml:36,38` updated for `zirbana-tests`).

### `F14` — `structure` / `tooling` — `tests/ahead/.ignore`, `.claude/tools/land-tree.sh`, `deny.toml:27-38`
Dead/placeholder files and phantom/over-broad `deny.toml` wrappers remain uncleaned:
- `tests/ahead/.ignore` (2L) is the sole file in empty `tests/ahead/` after row [123] deleted all 15 ahead tests, violating `CLAUDE.md` 02 ("no placeholder file").
- `.claude/tools/land-tree.sh` (17L) has 0 callers anywhere in the repository (`git grep land-tree.sh` matches only its own comment).
- Beyond `behind` row 3 (`zirbana-worker-c`, `-napi`, `-py` and missing `zirbana-live-tests` on `deny.toml:37`), `deny.toml:27-36` lists **14 additional unused wrappers**: `zirbana-types` (`xtask`, `zirbana-codegen`, `zirbana-executor`), `zirbana-catalog` (`xtask`, `zirbana-cli`), `zirbana-providers` (`xtask`, `zirbana-cli`, `zirbana-resolver`), `zirbana-store` (`zirbana-cli`, `zirbana-drivers`), `zirbana-codegen` (`zirbana-cli`, `zirbana-tests`), `zirbana-worker` (`zirbana-tests` — `tests/Cargo.toml` does not depend on `zirbana-worker`!).
**Change**: Delete `tests/ahead/.ignore` (and `tests/ahead/`) and `.claude/tools/land-tree.sh`. Tighten `deny.toml:27-37` to exact current direct dependents (plus `zirbana-live-tests` on `zirbana-worker` when Phase W2 adds it, or drop `-A unused-wrapper` in `mise.toml` so `cargo deny` enforces exactness automatically).
**Cost**: 2 files deleted, 1 config tightened; 0 code readers changed; 0 build-time cost.

### `F15` — `structure` — `crates/drivers/src/lib.rs:4`, `crates/drivers/src/docker.rs:37`
`drivers::fetch` and `drivers::docker::probe` have zero outside-crate production readers (`cli` never imports either); both are `pub mod` solely so `live-tests` can unit-test internal driver helpers.
**Change**: Keep `probe` `pub(crate)` unless `live-tests` must call `probe::ready` directly (it does in `ready_holds_until_the_probe_passes.rs`), in which case document that boundary explicitly, or expose only the single tested entrypoint via `#[doc(hidden)]` / re-export on `docker` rather than exposing internal module hierarchy (`Unready` collapses under `F5`).
**Cost**: 0 files moved; 2 `live-tests` import paths if narrowed; 0 build-time cost.

---

### Refused Alternatives (With Facts)

- **`R1` — `refused` — Fold `crates/providers` (117L, 0 fns)**: Defends `document -> providers -> types` direction (`deny.toml:29`) and holds Phase 07 Terraform provider versions/lock hashes (`DESIGN.md` [140], `ARCHITECTURE.md:422`).
- **`R2` — `refused` — Fold `crates/store` (213L, 0 prod readers)**: Links I/O crates (`tokio`, `fs-err`, `tempfile`), defending the purity of `types`/`document`/`resolver`/`planner`; Phase 06 S6 wires its first production callers (`STANDARD.md` row [197]).
- **`R3` — `refused` — Fold `crates/codegen` into `xtask`**: Defends pure codegen (`tests/src/metrics.rs:120`, 0 I/O crates) from `xtask`'s `fs-err`/`ignore`/`clap`, and serves `zirbana-cli` in Phase 06 S10 (`ARCHITECTURE.md:424,494`).
- **`R4` — `refused` — Share `worker::decisions::duration` with `types::Duration`**: Forbidden by `ARCHITECTURE.md:518` rule [05] ("No worker crate uses an engine crate, and no engine crate uses a worker crate") and `DESIGN.md` [504] (worker builds on stable Rust).
- **`R5` — `refused` — Replace hand-written `Tagged` decoders (`Lifetime`, `Binary`, `Setting`, `Request`, `Ready`, `Source`) with `#[derive(Deserialize)]`**: Blocked by `STANDARD.md` row [113] (serde derived unit variants accept `{"<word>": null}`) and `Source::Base(Base)` nesting (`behind/foundation.md` 1.1).
- **`R6` — `refused` — Deduplicate `postgres.pin` vs `postgres.Dockerfile:9`**: Temporary until Phase 06 S1 points `postgres.pin` at the built image digest (`STANDARD.md` row [188]).
- **`R7` — `refused` — Move `crates/cli/tests/*` into `tests/src/`**: Blocked by `CARGO_BIN_EXE_zirbana`, which Cargo sets only for integration tests inside the binary's own package (`crates/cli`).
- **`R8` — `refused` — Move `crates/worker/tests/*` into `tests/src/`**: Required by `DESIGN.md` [504] so `cargo +stable check -p zirbana-worker --tests` validates `worker` on stable Rust without nightly engine crates.

---

## 2. Findings Grouped by Owning Consumer Set

One rebuild lands each group cleanly without cascading edits across unrelated packages:

1. **Core low-layer types & crate graph (`types`, `resolver`, `document`, `store`, `planner`, `drivers`, `cli`, `xtask`, `tests`, `live-tests`)**: `F2` (`Os` to `types`, drop `drivers -> resolver`), `F4` (`read<T>` to `types`, fix `store::record::decoded`), `F1` (fold `executor::applied` into `planner::docker`), `F14` (`deny.toml` exact wrappers + delete `tests/ahead/.ignore` and `.claude/tools/land-tree.sh`).
2. **Planner & drivers internals (`planner`, `drivers`, `cli`, `tests`, `live-tests`)**: `F5` (single `PlanError` + single `DriverError`, remove fake `io::Error`), `F7` (fold `deadline`, `removal`, `install`), `F8` (`Own`/paths + `OWN` + `DEFAULT_PATH`), `F9` (shared `write_atomic`), `F10` (uniform `.pin` files), `F15` (`fetch`/`probe` visibility).
3. **CLI command & session ownership (`cli`, `planner`, `tests`)**: `F6` (move `session` into `cli`), `F11` (shared helpers into `cli/src/commands.rs`, dedupe `Guest` filter).
4. **Catalog & codegen flat layout and splits (`catalog`, `codegen`, `document`, `xtask`, `tests`)**: `F3` (remove eight 3–14L files across `catalog` and `codegen`), `F12` (split `codegen/description.rs`, `codegen/python.rs`, `document/environment.rs`, extract `document/workload.rs`).
5. **Workspace test topology (`Cargo.toml` targets, `tests`, `live-tests`, `xtask`, `.config/nextest.toml`)**: `F13` (`[lib] test = false`, consolidate `live-tests` to 1 binary, prune `lima_alone_runs_docker.rs`, move `codegen/tests` and `xtask` tests into `tests/src`).

---

## Closing Summary

- **What changed and why**: Read-only audit (`MODE: structure`); no repository files were modified. Proposed public shape changes and their readers:
  - `zirbana_executor::applied` -> `zirbana_planner::docker::applied` (readers: `crates/cli/src/commands/apply.rs`, `tests/src/executor.rs`, `live-tests/tests/{apply_brings_docker_to_local,traffic_renews_a_deadline}.rs`).
  - `zirbana_resolver::Os` -> `zirbana_types::Os` (readers: `crates/resolver`, `crates/planner`, `crates/drivers`, `crates/cli`, `tests`, `live-tests`).
  - `zirbana_document::read` -> `zirbana_types::read` (readers: `crates/document`, `crates/store`, `crates/planner`, `crates/drivers`, `crates/cli`, `xtask`, `tests`).
  - `zirbana_codegen::{python,typescript}::builders::modules` -> `zirbana_codegen::{python,typescript}::modules` (readers: `xtask/src/lib.rs`, `crates/codegen/tests/builders.rs`).
  - `zirbana_planner::session`, `zirbana_planner::deadline`, `zirbana_drivers::docker::{deadline,removal,install}` and crate error types (`PlanError`, `DriverError`) -> readers listed in `F5`–`F7`.
  - Alternatives tried and refused: `R1`–`R8` above.
- **`held.patch` and breaks**: None (read-only audit).
- **Decisions & `docs/STANDARD.md` section 08 rows closed or amended**:
  - `docs/STANDARD.md:221` row `[156]` — remove the false `single_reader` excuse for `description.rs`: replace `"crates/codegen/src/description.rs is 767 lines, since Rasm's discarded_error, untyped_error, and single_reader lints each refused a reduction two audits proposed;"` with `"crates/codegen/src/description.rs is 767 lines (split into schema.rs and description.rs with methods on Description/Node satisfies single_reader);"`.
  - `docs/STANDARD.md:224` row `[165]` — both `resolver::Keep` and the `resolver/src/lib.rs` split already landed (`crates/resolver/src/lib.rs` is 65L, `placed` is 44L in `environment.rs`); shorten `[WHAT]` to: `"What the resolver's rebuild and decisions [527] to [530] left: which certificate a machine's instance holds behind a record its DNS vendor proxies under decision [530], whether Traefik's TLS challenge completes there or a Cloudflare origin certificate replaces it"` and `[CLEARS_IN]` to `"A trial of one route on a real zone with proxied: true before the hosted form is built"`.
  - `docs/STANDARD.md:228` row `[171]` — closes together with `F14` (`deny.toml` exact wrapper sweep).
  - `docs/STANDARD.md:251` row `[200]` — `investigate.md` on `structure` criterion satisfied (`F1` + `F3` with 2-project proofs and exact costs).
- **Spec lines contradicted (`path:line`)**:
  - `docs/ARCHITECTURE.md:419,478-479,487,503`: draws `executor --> types`, `executor --> planner`, `cli --> executor`, and claims `executor` hands changes to `drivers`; in code `executor` does not depend on `types` and is a 20-line pure loop (`F1`).
  - `docs/ARCHITECTURE.md:470,482,485,489,504`: draws `resolver --> providers`, `drivers --> store`, `codegen --> types`, `cli --> codegen`, and claims `codegen` names `types` alone; in code none of those 4 edges exist (`codegen` has 0 internal deps), while actual `planner --> document` (`crates/planner/Cargo.toml:25`) and `drivers --> document` (`crates/drivers/Cargo.toml:28`) edges are omitted from the diagram.
  - `docs/ARCHITECTURE.md:484`: draws `drivers --> resolver`, which exists only because `Os` sits in `resolver` (`F2`).
  - `docs/ARCHITECTURE.md:522,525,531`: rules [09], [12], and one-error-type convention contradicted by `F5`, `F11`, `F12`, `F14`.
  - `docs/STANDARD.md:221,224`: rows [156] (`single_reader` on `description.rs`) and [165] (`resolver::Keep` & `resolver/src/lib.rs` already landed).
- **`Unverified:`**
  - `Unverified: moving futures (features = ["alloc"]) into zirbana-planner and serde_json + serde_path_to_error into zirbana-types passes cargo nextest run -p zirbana-tests pure_crates_reach_no_crate_that_does_io` — run in scratch check folder after applying `F1`+`F4`: `cargo nextest run -p zirbana-tests pure_crates_reach_no_crate_that_does_io` (note: `Cargo.lock` closures checked statically show 0 `EFFECTS` crates).
  - `Unverified: splitting crates/codegen/src/description.rs into schema.rs + methods in description.rs produces zero cargo dylint --all findings` — run after applying `F12`: `cargo dylint --all -- --all-targets`.
  - `Unverified: dropping -A unused-wrapper in mise.toml passes cargo deny check bans after F14 tightening` — run after applying `F14`: `cargo deny check bans`.
