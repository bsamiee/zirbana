BASE: 01a8f6b

## Standing `docs/research/behind/` Structural Findings

Landed since `1bea4d8` ([docs/research/behind/structure.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/structure.md)):
- `structure.md` F2 (`bc34837`): `Os` moved to `zirbana_types::Os`; `drivers -> resolver` removed.
- `structure.md` F4 (`bc34837`): `zirbana_types::read` replaced `document::read`, `store::record::decoded`, and `session.rs:143,254` (leaving `session.rs:145` and `emit.rs:63`, closed in `F8`).
- `structure.md` F8 partial (`5d30ced`): `planner::supervisor::path(os)` unified macOS/Linux `PATH` in `launchd.rs`, `systemd.rs`, and `drivers/src/supervisor.rs` (missing `guest.rs:184`, closed in `F10`).
- `structure.md` F13 partial & `guidance-and-repository.md` rows 1 (tools half), 2, 3, 5, 7 (partial), 16 (`plist` half) (`1dd4670`, `01a8f6b`): `[lib] test = false` and `doctest = false` on all library crates, `deny.toml` tightened with `-D warnings`, `.claude/tools/land-tree.sh` removed, `cargo shear`/`insta`/`dylint --lib --bins --tests` in `mise.toml`, `[profile.live]` in `.config/nextest.toml`, `tests-layout.md` F2 store half (`33af3bb`).
- Obsolete premise in `structure.md` F14: `tests/ahead/` is no longer empty (`0d2c786` and `33af3bb` added `tests/ahead/s2/` and `tests/ahead/s7/`), so `tests/ahead/.ignore` is active today solely as a workaround for `F5` below rather than an orphan in an empty directory.

Still stand unlanded in `docs/research/behind/` (not repeated below):
- [docs/research/behind/structure.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/structure.md): F1 (`crates/executor` fold), F3 (eight trivial files in `catalog`/`codegen`), F5 (`planner`/`drivers` error-type sprawl and fake `io::Error`), F6 (`planner/session.rs` to `cli`), F7 (`deadline`/`removal`/`install`/`access` single-reader files), F8 remainder (raw `.join(...)` engine paths and `"zirbana."` in `tend.rs`), F9 (shared `write_atomic`), F10 (uniform `.pin` files), F11 (`cli/commands/plan.rs` helpers into `commands.rs`), F12 (`description.rs`/`python/builders.rs`/`environment.rs` splits and `document/local.rs` workload extraction), F13 remainder (`codegen/tests`, `xtask/tests` + inline test, `live-tests` consolidation, `lima_alone_runs_docker.rs` prune), F15 (`drivers::fetch`/`probe` visibility).
- [docs/research/behind/guidance-and-repository.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/guidance-and-repository.md): rows 4, 6, 8–14, 15 remainder (`EFFECTS` drift, detailed in [docs/research/behind/crates.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/crates.md) F9), 16 remainder (`systemd_*/*.Dockerfile`), 18–22.
- [docs/research/behind/tests-layout.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/tests-layout.md): F1 remainder (`.cargo/mutants.toml`, `[tasks.mutate]`), F2 remainder (`drivers` local tests), F3–F10.
- [docs/research/behind/approach-03.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/approach-03.md) F1–F3, F5–F8; [docs/research/behind/approach-01-02.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/approach-01-02.md) F2, F7; [docs/research/behind/crates.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/crates.md) F4; [docs/research/behind/second-round-s7-gaps.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/second-round-s7-gaps.md) F9; [docs/research/behind/review-definition-run.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/review-definition-run.md) F8 (extended in `F8` below).

---

## 1. Findings (Ranked by What Each Removes)

### `F1` — `structure` — [crates/drivers/Cargo.toml:32](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/Cargo.toml#L32), [deny.toml:37](file:///Users/bardiasamiee/Developer/zirbana/deny.toml#L37), [crates/drivers/src/supervisor.rs:21,46,126](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs#L21), [crates/drivers/src/tend.rs:21](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/tend.rs#L21), [crates/document/src/local.rs:235](file:///Users/bardiasamiee/Developer/zirbana/crates/document/src/local.rs#L235), [crates/planner/src/supervisor.rs:142](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor.rs#L142)
`zirbana-drivers` depends on `zirbana-document` solely for the 2-variant `Scope` enum (`tend.rs:21`, `supervisor.rs:21`) and two `Daemon` slices in `supervisor::{observed,found}` where `observed` reads only a single boolean (`wanted.iter().any(|d| d.scope == Scope::System)` at `supervisor.rs:69`) and `found` duplicates `planner/src/supervisor.rs:145-150`'s exact `(&daemon.command.program, &daemon.binary)` match (`supervisor.rs:128-131`).
**Precedents**: `oxidecomputer/omicron@0d3e93096828` (`nexus/types/Cargo.toml`, `nexus/reconfigurator/execution/Cargo.toml:32`) puts shared host enums in `nexus-types` so execution depends on types and plans rather than AST/input crates; `astral-sh/uv@e3e7c1eacb98` (`crates/uv-dispatch/Cargo.toml:33,39`) shares low platform/target enums via `uv-platform-tags`/`uv-types`.
**Change**:
1. Move `pub enum Scope { User, System }` from `crates/document/src/local.rs:232-240` into `crates/types/src/refusal.rs` beside `Supervisor` and `Os` (`refusal.rs:250-265`), re-export `Scope` in `crates/types/src/lib.rs:15`, and update `Scope` imports across `document`, `resolver`, `planner`, `drivers`, `cli`, `tests`, and `live-tests`.
2. Add a pure extractor in `crates/planner/src/supervisor.rs` above `located`:
```rust
/// Each unqualified program of a daemon whose binary is present, to look up along [`path`].
pub fn bare<K, S>(daemons: &[Daemon<K, S>]) -> impl Iterator<Item = &str> {
    daemons.iter().filter_map(|daemon| match (&daemon.command.program, &daemon.binary) {
        (Program::Bare(program), Binary::Present) => Some(program.as_str()),
        (Program::Bare(_), Binary::File(_)) | (Program::Absolute(_), Binary::Present | Binary::File(_)) => None,
    })
}
```
3. Narrow `crates/drivers/src/supervisor.rs:46` to `pub async fn observed(os: Os, home: &Path, backend: &Name, environment: &Name, system: bool) -> Result<..., JobError>` (replacing `wanted.iter().any(...)` at `:69` with `system`), and `:126` to `pub async fn found(os: Os, programs: impl IntoIterator<Item = impl AsRef<str>>) -> Result<BTreeMap<String, String>, JobError>` (deleting lines 128–131 and iterating `programs`). Callers pass `bare(&stated)` (`cli/commands/{apply.rs:44,plan.rs:52}`) and `daemons.iter().any(|d| d.scope == Scope::System)` (`cli/commands/plan.rs:171`, `live-tests/tests/{supervisor_carries_out_a_plan,systemd_keeps_a_unit}.rs`).
4. Delete `zirbana-document.workspace = true` from `crates/drivers/Cargo.toml:32`, remove `"zirbana-drivers"` from `deny.toml:37`, and delete `drivers --> document` from `docs/ARCHITECTURE.md:485`.
**Cost**: 0 files moved; `drivers` drops `zirbana-document`, updating `drivers/src/{supervisor,tend}.rs`, `planner/src/supervisor.rs`, `document/src/{lib,local}.rs`, `types/src/{lib,refusal}.rs`, `cli/src/commands/{apply,plan}.rs`, `deny.toml`, `docs/ARCHITECTURE.md`, and `Scope`/driver callers in `tests`/`live-tests`; removes 1 direct crate-graph edge and 1 cross-crate match duplicate.

### `F2` — `structure` — [crates/cli/Cargo.toml:19](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/Cargo.toml#L19), [crates/cli/src/commands/plan.rs:15,147](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs#L15), [crates/planner/src/docker.rs:135,225](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/docker.rs#L135)
`planner::docker::wanted` exposes an internal `base: ContainerCreateBody` parameter that every external caller across the workspace passes as `ContainerCreateBody::default()` (`cli/commands/plan.rs:147`, `tests/src/{docker.rs:130,probe.rs:40}`, four `live-tests`), forcing `zirbana-cli` to depend directly on `bollard-stubs` solely to construct an empty default struct while `tests/src/probe.rs:8`'s own doc comment already spells the 5-argument signature without `base`.
**Precedents**: `kube-rs/kube@c5141098defd` (`kube-core/Cargo.toml:15`) isolates `k8s-openapi` wire models inside `kube-core` so higher crates do not import model types merely to pass empty defaults; `oxidecomputer/omicron@0d3e93096828` (`nexus/reconfigurator/planning/Cargo.toml`) keeps internal wire-body builders private inside planning.
**Change**:
```rust
// crates/planner/src/docker.rs:135
pub fn wanted(backend: &Name, container: &Container<Keep>, system: Os, digest: &str, deadline: Option<Timestamp>) -> Result<Wanted, serde_json::Error> {
    build(backend, container, ContainerCreateBody::default(), system, digest, deadline)
}

fn build(backend: &Name, container: &Container<Keep>, base: ContainerCreateBody, system: Os, digest: &str, deadline: Option<Timestamp>) -> Result<Wanted, serde_json::Error> {
    // existing body unchanged; `part` at :225 calls `build(backend, &row, base, system, digest, None)?`
}
```
Delete `bollard-stubs.workspace = true` from `crates/cli/Cargo.toml:19` and `use bollard_stubs::models::ContainerCreateBody;` from `crates/cli/src/commands/plan.rs:15`; drop `ContainerCreateBody::default()` from `plan.rs:147`, `tests/src/{docker.rs:130,probe.rs:40}`, and `live-tests/tests/{apply_brings_docker_to_local.rs:91,plan_sees_a_hand_change.rs:87,ready_holds_until_the_probe_passes.rs:95,traffic_renews_a_deadline.rs:93}`.
**Cost**: 0 files moved; 1 manifest dependency removed from `zirbana-cli`; 1 production caller + 6 test callers simplified; `zirbana-cli` drops its direct compile edge to `bollard-stubs`.

### `F3` — `structure` — [crates/drivers/src/supervisor.rs:46-265](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs#L46), [docs/ARCHITECTURE.md:516](file:///Users/bardiasamiee/Developer/zirbana/docs/ARCHITECTURE.md#L516), [docs/STANDARD.md:220](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L220)
`crates/drivers/src/supervisor.rs` (342L) packs both macOS launchd (`launchctl`, `plutil`, `/dev/console`) and Linux systemd (`systemctl`, `/run/systemd/system`, `DropInPaths`, `NeedDaemonReload`) into one flat file with a 111-line `changed` function (`:155-265`) holding a 59-line nested `async fn launchd`, contradicting `ARCHITECTURE.md:516` rule `[02]` ("One member, one driver: one folder, with files grouped by concern") and its pure twin `crates/planner/src/supervisor/{launchd,systemd}.rs`. `docs/STANDARD.md:220` row `[161]`'s excuse that Rasm's `single_reader` lint forced `changed` past 60 lines is false: `/Users/bardiasamiee/Developer/Rasm/tools/dylint/items/modules.rs:77,121,162-168` exempts both inherent methods (`DefKind::Impl`) and any child-module function reading private helpers of its own module (`reach.hidden`) or naming a module-local type, which is why `planner/src/supervisor/{launchd,systemd}.rs` passes `dylint`.
**Precedents**: `chipsenkbeil/service-manager-rs@91a85f078c47` (`src/{launchd.rs,systemd.rs}` dispatched by `src/lib.rs`) separates each OS service manager into its own module; `Homebrew/brew@6973e0be90cd` (`Library/Homebrew/services/system/` beside `system.rb`) isolates launchd and systemd backend commands apart from shared dispatch.
**Change**: Split `crates/drivers/src/supervisor.rs` into:
- `crates/drivers/src/supervisor.rs` (~110L): `mod launchd; mod systemd;`, `JobError`, `observed`, `observed_status`, `timed`, `found`, `changed` (dispatching `Os::Macos => launchd::changed(...)`, `Os::Linux => systemd::changed(...)`), plus `pub(super)` `written`, `command`, `ran`, `succeeded`.
- `crates/drivers/src/supervisor/launchd.rs` (~105L): `listed`, `reading`, `changed` (with private `domain` and `bootout` helpers, keeping every function under 45L).
- `crates/drivers/src/supervisor/systemd.rs` (~110L): `managed`, `listed`, `reading`, `timed`, `changed`, plus private `systemctl` and `runtime`.
**Cost**: 2 internal files added under `crates/drivers/src/supervisor/`; 0 external readers changed; neutral build time; removes 1 of `zirbana-drivers`'s 2 `long_functions` (`metrics.snap:92`) and settles `STANDARD.md:220` row `[161]`'s `changed` clause.

### `F4` — `structure` — [crates/drivers/src/tend.rs:1-215](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/tend.rs#L1), [crates/drivers/src/lib.rs:6](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/lib.rs#L6), [crates/cli/src/commands/apply.rs:19](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs#L19), [crates/cli/src/commands/plan.rs:24](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs#L24), [crates/cli/src/commands/tend.rs:18](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/tend.rs#L18)
`crates/drivers/src/tend.rs` is named after a CLI subcommand rather than a driver of `ARCHITECTURE.md` section 02.2 and merges three unrelated concerns: Docker label sweeping (`observed`, `cleared`, duplicating `docker/removal.rs` + a second `each` parallel loop at `:204`), host log trimming (`held`, `tidied`), and engine self-install plus generic file reading (`current`, `copied`, `contents`, lines 147–201) which `cli/src/commands/tend.rs` never calls (`plan.rs:160,162,176` calls `current`/`contents` even to read the Mac `lima` launchd agent plist, and `apply.rs:98` calls `copied`).
**Precedents**: `astral-sh/uv@e3e7c1eacb98` (`crates/uv-fs/src/lib.rs:28-34`) centralizes host file, copy, and atomic-persist primitives in one filesystem module rather than inside a command module; `rust-lang/cargo@df742db36461` (`crates/cargo-util/src/paths.rs`) isolates generic file utilities apart from domain drivers and subcommands.
**Change**:
- Move `observed` (`:49`) and `cleared` (`:103`) into `crates/drivers/src/docker/sweep.rs` (or `crates/drivers/src/docker.rs` alongside `structure.md` F7's unified `remove_objects`, deleting `each` at `tend.rs:204`).
- Move `held`, `tidied`, `current`, `copied`, and `contents` into `crates/drivers/src/host.rs` (beside `structure.md` F9's shared `write_atomic`), and delete `crates/drivers/src/tend.rs` and `pub mod tend;` from `crates/drivers/src/lib.rs:6`.
- Update imports in `crates/cli/src/commands/{apply.rs:19,plan.rs:24,tend.rs:18}` and `live-tests/tests/{systemd_keeps_a_unit.rs:31,tend_sweeps_this_computer.rs:41}`.
**Cost**: 1 misnamed module deleted, 1 `host.rs` module added; 3 production files + 2 live-test files updated; neutral build time; removes duplicated `each` and cross-command import inversion (`plan`/`apply` reading `drivers::tend`).

### `F5` — `structure` — [tests/src/metrics.rs:367-379](file:///Users/bardiasamiee/Developer/zirbana/tests/src/metrics.rs#L367), [tests/ahead/.ignore:1-2](file:///Users/bardiasamiee/Developer/zirbana/tests/ahead/.ignore#L1), [tests/src/snapshots/metrics.snap:40-65,216-230](file:///Users/bardiasamiee/Developer/zirbana/tests/src/snapshots/metrics.snap#L40)
`metrics_match_their_snapshot` (`tests/src/metrics.rs:375`) walks each package's entire directory (`package.manifest_path.with_file_name("")`) instead of separating `src/` from `tests/` as `:222` does, folding integration tests into production crate counts for `zirbana-cli` (reporting `long_files: 2` when `crates/cli/src/` has `0`), `zirbana-worker` (reporting `long_files: 1` when `crates/worker/src/` has `0`), `zirbana-codegen` (`crates/codegen/tests/builders.rs` contributes 2,167 of its 3,724 lines), and `xtask` — while forcing `tests/ahead/.ignore` to exist solely to hide `tests/ahead/**/*.rs` from that root walk (`tests/ahead/.ignore:1`).
**Precedents**: `rust-lang/rust-analyzer@9c74e78e01d7` (`xtask/src/metrics.rs`) measures defined source targets rather than arbitrary directory roots; `astral-sh/uv@e3e7c1eacb98` (`crates/uv/tests/it/main.rs`) keeps integration test targets distinct from library `src/` metrics.
**Change**:
```rust
// tests/src/metrics.rs:368-377
let mut members = BTreeMap::new();
for package in MetadataCommand::new().no_deps().exec()?.packages {
    let dependencies = package.dependencies.iter().map(|dependency| &dependency.name).collect::<BTreeSet<_>>().len();
    let (src, tests) = (package.manifest_path.with_file_name("src"), package.manifest_path.with_file_name("tests"));
    if src.is_dir() {
        members.insert(package.name.to_string(), walked(&src, Counts { dependencies, ..Counts::default() }, counted)?);
    }
    if tests.is_dir() {
        let key = if src.is_dir() { format!("{}::tests", package.name) } else { package.name.to_string() };
        let deps = if src.is_dir() { 0 } else { dependencies };
        members.insert(key, walked(&tests, Counts { dependencies: deps, ..Counts::default() }, counted)?);
    }
}
```
Delete `tests/ahead/.ignore` (walking `tests/src` never enters `tests/ahead/`) and refresh `tests/src/snapshots/metrics.snap`.
**Cost**: 1 workaround file (`tests/ahead/.ignore`) deleted; 1 test file + 1 snapshot updated; 0 production readers changed; neutral build time; restores apples-to-apples crate counts in `metrics.snap`.

### `F6` — `structure` — [crates/planner/src/plan.rs:23-30](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/plan.rs#L23), [crates/cli/src/commands/apply.rs:36-105](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs#L36), [crates/cli/src/commands/plan.rs:43-86](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs#L43)
Beyond `structure.md` F11, `apply::run` (`apply.rs:36-112`, 77L `long_function`, open row `[195]`) duplicates `plan::run`'s local planning pipeline (`emitted`, `named`, `resolved`, `supervisor::found`, `located`, macOS `needed` + empty-container filter + `restarted`, `reach` + `docker`, `steps`, `(install, changes)`, `Plan::Local`) and then writes an unreachable fallback `let Plan::Local { ... } = plan else { return Ok(()) };` at `apply.rs:101` on the `Plan::Local` it constructed eight lines earlier.
**Precedents**: `biomejs/biome@caaa90bc8307` (`crates/biome_cli/src/commands/mod.rs` backing thin `check.rs`/`format.rs`/`lint.rs`) and `rust-lang/rust-analyzer@9c74e78e01d7` share execution-setup pipelines in a parent command module with typed plan structs so subcommands neither duplicate setup nor re-match enum variants they just constructed.
**Change**:
1. Extract `pub struct Local { pub guest: Option<Guest>, pub restarted: Vec<String>, pub install: Install, pub containers: Option<Steps>, pub daemons: Vec<supervisor::Change> }` in `crates/planner/src/plan.rs:23-30` with `pub enum Plan { Local(Local), Placed(Placement) }`.
2. In `crates/cli/src/commands.rs` (combining with `structure.md` F11), add `pub(crate) async fn plan_local(document: &Document, environment: &Name, host: &Host, bound: NonZero<usize>, again: &[&str], apply_guest: bool) -> Result<(Local, Option<Docker>, Option<fs_err::File>), EngineError>` that runs `resolved`, `supervisor::found`, `located`, macOS guest check (locking and carrying out the guest when `apply_guest` is true), `restarted`, `docker`, `steps`, `install`, and `changes`.
3. `plan::run` calls `Plan::Local(plan_local(..., false).await?.0)`; `apply::run` prints `Plan::Local(local)` (after borrowing or via `Local`'s `Display`), then executes `local.install`, `local.containers`, and `local.daemons` directly with no dead `else` arm (~35L total).
**Cost**: 0 files moved; 4 production files (`planner/src/plan.rs`, `cli/src/commands.rs`, `cli/src/commands/{plan,apply}.rs`) + `tests/src/plan.rs` updated; neutral build time; removes dead destructure and settles row `[195]`'s `apply::run` > 60L.

### `F7` — `structure` — [crates/types/src/lib.rs:20-30](file:///Users/bardiasamiee/Developer/zirbana/crates/types/src/lib.rs#L20), [crates/document/src/app.rs:323-329](file:///Users/bardiasamiee/Developer/zirbana/crates/document/src/app.rs#L323), [crates/document/src/environment.rs:412-413](file:///Users/bardiasamiee/Developer/zirbana/crates/document/src/environment.rs#L412), [crates/resolver/src/local.rs:33-34](file:///Users/bardiasamiee/Developer/zirbana/crates/resolver/src/local.rs#L33), [crates/resolver/src/processes.rs:61-63](file:///Users/bardiasamiee/Developer/zirbana/crates/resolver/src/processes.rs#L61)
Five validation sites across four files in `document` and `resolver` repeat the same `grouped(...)` -> `NEBTreeSet::try_from_set(by).filter(|by| by.len().get() > 1)` -> `Refusal::Duplicate` pipeline. *(Caveat: `resolver/src/parts.rs:137-138` groups `Vec<Vec<Subject>>` at the instance-holder level before flattening so one instance holding multiple shares is not flagged as a self-collision, and stays distinct; `processes.rs:61-63` retains `.filter(|(_, by)| by.contains(&within))`.)*
**Precedents**: `restatedev/restate@d0c6ad2046cd` (`crates/types/src/`) and `astral-sh/uv@e3e7c1eacb98` (`crates/uv-distribution-types/src/`) factor recurring validation/collection combinators into their shared `types` crate rather than repeating them in every rule pass.
**Change**: Add beside `grouped` in `crates/types/src/lib.rs`:
```rust
/// Each key paired with two or more distinct subjects, in key order.
pub fn duplicates<K: Ord>(pairs: impl IntoIterator<Item = (K, Subject)>) -> impl Iterator<Item = (K, NEBTreeSet<Subject>)> {
    grouped::<_, _, BTreeSet<_>>(pairs.into_iter().map(|(key, by)| (key, [by])))
        .into_iter()
        .filter_map(|(key, by)| NEBTreeSet::try_from_set(by).filter(|by| by.len().get() > 1).map(|by| (key, by)))
}
```
Replace the pipelines at `document/src/app.rs:323-325,328-329`, `document/src/environment.rs:412-413`, `resolver/src/local.rs:33-34`, and `resolver/src/processes.rs:61-63`.
**Cost**: 0 files moved; 5 production files updated; neutral build time; removes 5 duplicated `NEBTreeSet` length-check chains.

### `F8` — `fault` / `structure` — [crates/cli/src/commands/session.rs:143-145](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/session.rs#L143), [crates/cli/src/commands/emit.rs:62-64](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs#L62)
Two JSON decode sites bypassed `zirbana_types::read` after `bc34837`:
1. `session.rs:145` calls `request.params().parse::<Hold>()`, which invokes raw `serde_json::from_str` (`jsonrpsee-types-0.26.2/src/params.rs:127`) without `Object<Hold>`, silently accepting positional arrays `{"jsonrpc":"2.0","id":1,"method":"hold","params":["foo"]}` against `DESIGN.md:1654` decision `[423]` (`{ "label": <text> }`).
2. `emit.rs:63` (not fixed by `behind/review-definition-run.md` F8, whose snippet still omitted `json.end()`) calls `serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&placed))` without `json.end()`, silently accepting trailing tokens in `written.json` while discarding the tracked path via `.into_inner()`.
**Precedents**: `restatedev/restate@d0c6ad2046cd` (`crates/types/src/config_loader.rs`) and `astral-sh/uv@e3e7c1eacb98` (`crates/uv-fs/src/lib.rs:33` `ValidatedReader`) route every wire decode through one strict checked decoder.
**Change**:
```rust
// crates/cli/src/commands/session.rs:144-145
Ok(request) if request.method_name() == HOLD => {
    let held = request
        .params()
        .as_str()
        .ok_or_else(|| ErrorObjectOwned::from(ErrorCode::InvalidParams))
        .and_then(|params| read::<Hold>(params.as_bytes()).map_err(|_| ErrorObjectOwned::from(ErrorCode::InvalidParams)))
        .and_then(|Hold { label }| (!label.is_empty()).then_some(label).ok_or_else(|| ErrorCode::InvalidParams.into()));
    (request.id().into_owned(), held)
}

// crates/cli/src/commands/emit.rs:62-64 (combining with review-definition-run.md F8's NotFound + tracing::debug! handling)
serde_json::from_slice::<Vec<(Vec<Value>, PathBuf, NonZero<u32>)>>(&bytes)
```
**Cost**: 0 files moved; 2 production files + 1 new `crates/cli/tests/session.rs` case for array `params` updated; neutral build time; removes 2 ad-hoc/unchecked JSON decoders.

### `F9` — `structure` — [crates/types/src/identity.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/types/src/identity.rs), [crates/catalog/src/lib.rs:119](file:///Users/bardiasamiee/Developer/zirbana/crates/catalog/src/lib.rs#L119), [crates/planner/src/docker.rs:205,312](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/docker.rs#L205), [crates/drivers/src/docker.rs:155,223](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/docker.rs#L155)
OCI image `@digest` splitting is hand-written in five production call sites across three crates and three test files (`tests/src/{catalog.rs:146,docker.rs:986,parts.rs:138}`), mixing `split_once('@')` (`catalog/src/lib.rs:119`) with `rsplit_once('@')` (`planner`/`drivers`).
**Precedents**: `containers/oci-spec-rs@0b57ea4eac24` (`src/distribution/reference.rs:17-40`) and `astral-sh/uv@e3e7c1eacb98` (`crates/uv-distribution-types/src/hash.rs`) centralize reference/digest parsing once in the lowest shared types crate.
**Change**: Add in `crates/types/src/identity.rs` (re-exported from `crates/types/src/lib.rs:12`):
```rust
/// An OCI image reference split into its name/tag and its `@digest` suffix, if pinned.
#[must_use]
pub fn split_digest(reference: &str) -> (&str, Option<&str>) {
    reference.rsplit_once('@').map_or((reference, None), |(name, digest)| (name, Some(digest)))
}
```
Replace all five production splits (`catalog/src/lib.rs:119`, `planner/src/docker.rs:205,312`, `drivers/src/docker.rs:155,223`) and `tests/src/parts.rs:138` (`fn digest`) with `split_digest`.
**Cost**: 0 files moved; 4 production files + 3 test files updated; neutral build time; removes 8 manual `@` splits and the `split_once`/`rsplit_once` mismatch.

### `F10` — `structure` — [crates/cli/src/commands/session.rs:135-319](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/session.rs#L135), [crates/planner/src/guest.rs:184](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/guest.rs#L184), [crates/planner/src/docker.rs:256,337](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/docker.rs#L256), [docs/STANDARD.md:221](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L221)
Three residual structural inconsistencies from recent landings:
1. `docs/STANDARD.md:221` row `[164]` keeps `served` (98L, `session.rs:135-232`) and `attach` (81L, `session.rs:239-319`) over 60 lines on the false premise that Rasm's `single_reader` lint forbids decomposing them; `/Users/bardiasamiee/Developer/Rasm/tools/dylint/items/modules.rs:77` restricts `SINGLE_READER` to `DefKind::Mod` free items and ignores inherent methods (`DefKind::Impl`).
2. `5d30ced` unified macOS/Linux default `PATH` in `planner::supervisor::path(os)` (`supervisor.rs:130`), but left `crates/planner/src/guest.rs:184` hardcoding `":/usr/bin:/bin:/usr/sbin:/sbin"` even though `guest.rs:19` already imports `crate::supervisor`.
3. `crates/planner/src/docker.rs:256,337` hardcodes `"zirbana."` instead of reusing `crate::supervisor::OWN` (`supervisor.rs:335`).
**Precedents**: `rust-lang/rust-analyzer@9c74e78e01d7` (`crates/rust-analyzer/`) and `biomejs/biome@caaa90bc8307` (`crates/biome_cli/src/commands/daemon.rs`) decompose long RPC/daemon event loops as inherent methods on private session/server structs.
**Change**:
- In `crates/cli/src/commands/session.rs`, wrap `served`'s connection handling and request decoding in `struct Server<'a>` inherent methods (`decode`, `handle_connection`, `run`) and `attach`'s connect/spawn loop in `struct Client<'a>` methods (`connect_or_spawn`, `hold`), bringing every function under 50L.
- In `crates/planner/src/guest.rs:184`, replace `format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", text(folder.join("bin"))?)` with `format!("{}:{}", text(folder.join("bin"))?, crate::supervisor::path(Os::Macos))` (importing `Os`).
- In `crates/planner/src/docker.rs:256,337`, use `crate::supervisor::OWN` (`format!("{OWN}{project}")`, `format!("{OWN}{}.{}", project(backend), container.id.name)`).
**Cost**: 0 files moved; 3 production files updated; neutral build time; removes 2 of `zirbana-cli`'s 4 `long_functions` (`metrics.snap:47`), settles row `[164]`'s `single_reader` clause, and closes the last raw `PATH` duplicate.

### `F11` — `structure` — [tests/src/{environments,docker,supervisor,apps,placement,resolver,store,local,vendors,tend,catalog,parts}.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/environments.rs), [crates/worker/tests/memory.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/worker/tests/memory.rs), [crates/cli/tests/{emit,session}.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/emit.rs), [live-tests/tests/{systemd_keeps_a_unit,engine_binary_arrives}.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/systemd_keeps_a_unit.rs)
Seventeen test files not flagged by `behind/structure.md` F12–F13 or `behind/tests-layout.md` exceed the 400-line ceiling (`STANDARD.md` section 02 rule `[12]`, `metrics.snap:48,123,198,228`): twelve in `tests/src/` (`environments.rs` 1,228L, `docker.rs` 1,223L, `supervisor.rs` 1,142L, `apps.rs` 841L, `placement.rs` 749L, `resolver.rs` 685L, `store.rs` 558L, `local.rs` 534L, `vendors.rs` 496L, `tend.rs` 463L, `catalog.rs` 458L, `parts.rs` 444L), `crates/worker/tests/memory.rs` (512L), `crates/cli/tests/{emit,session}.rs` (477L, 405L), and `live-tests/tests/{systemd_keeps_a_unit,engine_binary_arrives}.rs` (494L, 441L).
**Precedents**: `astral-sh/uv@e3e7c1eacb98` (`crates/uv/tests/it/main.rs`) and `biomejs/biome@caaa90bc8307` split large integration test modules into focused concern submodules compiled in one binary so no test file becomes a 1,000-line catch-all.
**Change**: Split each by concern using Rust 2018 module folders (`name.rs` + `name/`): e.g. `tests/src/environments/{decode,rules,routes}.rs`, `tests/src/docker/{wanted,hash,plan}.rs`, `tests/src/supervisor/{launchd,systemd,plan,timer}.rs`, `tests/src/apps/{decode,rules}.rs`, `tests/src/placement/{forms,machines,routes}.rs`, `tests/src/resolver/{containers,daemons}.rs`, `tests/src/store/{file,record}.rs`, and split the remaining 405–534L test files along their decode/behavior boundaries when touching each suite (paired with `behind/tests-layout.md` F8's `cli`/`worker` single-binary consolidation).
**Cost**: 0 production files changed; test-only concern splits; 0 extra test binaries compiled when kept as submodules; drops `long_files` in `zirbana-tests`, `zirbana-cli::tests`, `zirbana-worker::tests`, and `zirbana-live-tests` to `0`.

---

### Refused Alternatives (With Facts)

- **`R1` — `refused` — Deduplicate `Package`/`Dotnet`/`Crate` in [crates/catalog/src/bases.rs:33-89](file:///Users/bardiasamiee/Developer/zirbana/crates/catalog/src/bases.rs#L33) via `#[serde(flatten)]`**: Although `serde_derive-1.0.229/src/de/struct_.rs:347-360` permits `#[serde(flatten)]` alongside `#[serde(deny_unknown_fields)]`, `:280-283` and `:340-343` buffer flattened fields into `Content` and replay them through `FlatMapDeserializer`, bypassing `serde_path_to_error::Deserializer` and dropping child field path segments (`build`/`cache`/`env`) on decode errors in violation of `SHAPE.md` 07.1.
- **`R2` — `refused` — Drop `planner -> resolver` by moving `resolver::Keep` to `types` and `Plan::Placed` rendering to `cli`**: While 5 of 6 `planner` files import only `zirbana_resolver::Keep` (`docker.rs:21`, `guest.rs:15`, `supervisor.rs:18`, `supervisor/{launchd,systemd}.rs`), `planner/src/plan.rs:15` reads `Placement` and `docs/ARCHITECTURE.md:476,500` makes `planner -> resolver` the permanent Phase 07 machine-planning boundary.
- **`R3` — `refused` — Delete `crates/drivers/src/docker.rs:274` (`built`) as test-only**: Has zero production readers today (3 `live-tests` only), but backs Phase 06 S1 / Phase 07 image builds (`STANDARD.md:214` row `[120]`), and removing it would not remove `tar` from `drivers` (`drivers/src/fetch.rs` still requires `tar`).
- **`R4` — `refused` — Collapse `crates/providers/src/{backblaze,cloudflare,doppler,github,hetzner}.rs` (13–24L each) into one file**: Forbidden by `ARCHITECTURE.md:516-517` rules `[02]`–`[03]`; Phase 07 populates each vendor file with provider version pins, lock hashes, and resource mappings.
- **`R5` — `refused` — Merge `packages/python/zirbana/python/zirbana/__init__.py` (3L) into `_generated/__init__.py`**: Python requires a hand-written package root `__init__.py` so `xtask` can wipe and regenerate `_generated/` cleanly apart from `_kernel.py`/`definition.py` (`.gitattributes` marks `_generated/**` `linguist-generated`; `pyproject.toml:28` excludes `_generated` from `ruff`).
- **`R6` — `refused` — Move `ZIRBANA_<KEY>` env-var formatting ([crates/document/src/app.rs:317](file:///Users/bardiasamiee/Developer/zirbana/crates/document/src/app.rs#L317)) into `zirbana-types`**: Only one production caller exists today, and moving it now would add `heck` to `zirbana-types` ahead of Phase 06 S10 (`codegen`/accessors).

---

## 2. Findings Grouped by Owning Consumer Set

One rebuild lands each group cleanly:

1. **Low-layer `types` & crate-graph boundaries (`types`, `document`, `catalog`, `resolver`, `planner`, `drivers`, `cli`, `deny.toml`, `tests`, `live-tests`)**: `F1` (`Scope` to `types`, `planner::supervisor::bare`, drop `drivers -> document`), `F2` (drop `base` from `planner::docker::wanted`, drop `cli -> bollard-stubs`), `F7` (`zirbana_types::duplicates`), `F9` (`zirbana_types::split_digest`). Lands cleanly beside `behind/structure.md` F1 (`executor` fold).
2. **Drivers & planner host modules (`planner`, `drivers`, `cli`, `live-tests`)**: `F3` (split `drivers/src/supervisor.rs` into `supervisor/{launchd,systemd}.rs`), `F4` (delete `drivers/src/tend.rs`, move Docker sweep to `docker` and file/install helpers to `host.rs`), `F10` (`guest.rs:184` `path(Os::Macos)` + `docker.rs:256,337` `OWN`). Lands cleanly beside `behind/structure.md` F5, F7–F10.
3. **CLI commands & decoders (`planner`, `cli`, `tests`)**: `F6` (`Plan::Local(Local)` + shared `plan_local` in `commands.rs`), `F8` (`session.rs:145` `read::<Hold>` + `emit.rs:63` `serde_json::from_slice`), `F10` (`session.rs` `Server`/`Client` methods). Lands cleanly beside `behind/structure.md` F6, F11 and `behind/review-definition-run.md` F8.
4. **Metrics & test suites (`tests`, `crates/cli/tests`, `crates/worker/tests`, `live-tests`, `tests/ahead/`)**: `F5` (`metrics.rs:375` separate `src/` vs `tests/`, delete `tests/ahead/.ignore`), `F11` (concern splits of the 17 test files > 400L). Lands cleanly beside `behind/structure.md` F13 and `behind/tests-layout.md` F8.

---

## Closing Summary

- **What changed and why**: Read-only structural audit (`MODE: structure`); no repository files were modified. Proposed public shape changes and their readers:
  - `zirbana_document::Scope` -> `zirbana_types::Scope`; `zirbana_drivers::supervisor::{observed,found}` narrow to `system: bool` and `programs: impl IntoIterator<Item = impl AsRef<str>>` with new `zirbana_planner::supervisor::bare` (readers: `document`, `resolver`, `planner`, `drivers`, `cli/commands/{apply,plan,session,tend}.rs`, `tests`, `live-tests`).
  - `zirbana_planner::docker::wanted` drops `base: ContainerCreateBody` (readers: `cli/commands/plan.rs`, `tests/src/{docker,probe}.rs`, `live-tests/tests/{apply_brings_docker_to_local,plan_sees_a_hand_change,ready_holds_until_the_probe_passes,traffic_renews_a_deadline}.rs`).
  - `zirbana_drivers::tend` deleted -> `zirbana_drivers::docker` (sweep) and `zirbana_drivers::host` (`held`, `tidied`, `current`, `copied`, `contents`) (readers: `cli/commands/{apply,plan,tend}.rs`, `live-tests/tests/{systemd_keeps_a_unit,tend_sweeps_this_computer}.rs`).
  - `zirbana_planner::plan::Plan::Local { .. }` -> `Plan::Local(Local)` (readers: `cli/commands/{plan,apply}.rs`, `tests/src/plan.rs`).
  - New `zirbana_types::{duplicates, split_digest}` (readers: `catalog`, `document`, `resolver`, `planner`, `drivers`, `tests`).
  - Alternatives tried and refused: `R1`–`R6` above.
- **Breaks before and after**: None (read-only audit).
- **Decisions & `docs/STANDARD.md` section 08 rows closed or amended**:
  - [docs/STANDARD.md:211](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L211) row `[113]`: delete `"; and Rasm's single_reader lint names document::read under --all-targets, where a test harness supplies main"` (settled by `bc34837` moving `read` to `zirbana_types` and `01a8f6b` adding `[lib] test = false`).
  - [docs/STANDARD.md:217](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L217) row `[153]`: close (landed in `01a8f6b`: `[lib] test = false` on all library crates and `dylint --lib --bins --tests` in `mise.toml`).
  - [docs/STANDARD.md:219](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L219) row `[156]`: delete `"; and three changes of the gate wait on one verifying run: cargo insta test --workspace --test-runner nextest --check --unreferenced reject in place of the nextest step, cargo shear as a step, and --all-features dropped, since no crate declares a feature"` (`mise.toml` already runs all three at `01a8f6b`).
  - [docs/STANDARD.md:220](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L220) row `[161]`: delete `"; and changed of crates/drivers/src/supervisor.rs past 60 lines under Rasm's single_reader lint"` once `F3` lands (refuted by `Rasm/tools/dylint/items/modules.rs:77,121,162-168`).
  - [docs/STANDARD.md:221](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L221) row `[164]`: delete `"; attach and served of the binary's session sit past 60 lines under Rasm's single_reader lint"` once `F10` lands (refuted by `modules.rs:77`).
  - [docs/STANDARD.md:222](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L222) row `[165]`: delete `"; and resolver::Keep stays until types::Keep takes Start and Restart as parameters"` (already landed at `crates/resolver/src/lib.rs:36`).
  - [docs/STANDARD.md:238](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L238) row `[195]`: delete `"; run of crates/cli/src/commands/apply.rs is past 60 lines"` once `F6` lands.
- **Spec lines contradicted (`path:line`)**:
  - [docs/ARCHITECTURE.md:470,479,483,485,486,490,505](file:///Users/bardiasamiee/Developer/zirbana/docs/ARCHITECTURE.md#L470): still draws five nonexistent edges (`resolver --> providers`, `executor --> types`, `drivers --> store`, `codegen --> types`, `cli --> codegen`) and `drivers --> document` (removed by `F1`), while omitting `cli`'s current `bollard-stubs` edge (removed by `F2`).
  - [docs/ARCHITECTURE.md:516](file:///Users/bardiasamiee/Developer/zirbana/docs/ARCHITECTURE.md#L516): rule `[02]` ("One member, one driver: one folder, with files grouped by concern") contradicted by flat `crates/drivers/src/supervisor.rs` (`F3`) and command-named `crates/drivers/src/tend.rs` (`F4`).
  - [docs/STANDARD.md:211,217,219-222](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L211): stale landed clauses on rows `[113]`, `[153]`, `[156]`, `[165]` and false `single_reader` excuses on rows `[161]` and `[164]` (`F3`, `F10`).
  - [docs/DESIGN.md:1654](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1654): decision `[423]` (`hold` takes `{ "label": <text> }`) contradicted by `crates/cli/src/commands/session.rs:145` accepting positional JSON arrays (`F8`).
- **`Unverified:`**
  - `Unverified: splitting crates/drivers/src/supervisor.rs into supervisor/{launchd,systemd}.rs (F3) and refactoring cli/src/commands/session.rs into Server/Client methods (F10) pass Rasm's single_reader lint with zero diagnostics` — run after applying `F3` and `F10`: `cargo dylint --all --workspace --fail-on-no-libraries -- --lib --bins --tests`.
  - `Unverified: moving Scope into zirbana-types and removing zirbana-document from crates/drivers/Cargo.toml (F1) plus removing bollard-stubs from crates/cli/Cargo.toml (F2) pass cargo deny check bans and cargo shear` — run after applying `F1` and `F2`: `cargo deny check bans && cargo shear`.
  - `Unverified: session.rs:145 rejects {"jsonrpc":"2.0","id":1,"method":"hold","params":["x"]} with -32602 after F8` — run after applying `F8`: `cargo nextest run -p zirbana-cli --test session`.

