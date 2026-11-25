BASE: fcb727a

# Approach Audit — Phase [00] Tooling

Scope: `docs/STANDARD.md` section 06 row `[00]` (toolchain, lints, bans, the gate, the metrics test, and one worker crate), audited across `.cargo/config.toml`, `rust-toolchain.toml`, `Cargo.toml`, `rustfmt.toml`, `clippy.toml`, `deny.toml`, `.config/nextest.toml`, `mise.toml`, `.claude/tools/*`, `.claude/settings.json`, `.codex/config.toml`, `tests/src/metrics.rs`, `tests/src/snapshots/metrics.snap`, `xtask`, `crates/worker`, and the JS/Python package tooling hooks at `fcb727a`.

## Standing `docs/research/behind/` Findings on Phase [00]

Unlanded at `fcb727a` (not repeated below; items settled or given new consequences are noted in `F1`–`F10`):
- `guidance-and-repository.md`: row 1 remainder (`land-tree.sh` removed in `fcb727a`), row 2 (`dylint --all-targets`, drop `--all-features`, `cargo shear`, `cargo insta test`), row 3 (`deny.toml` phantom worker wrappers + missing `zirbana-live-tests`), row 4 (moving `codegen`/`xtask` tests into `tests`), row 5 (`[lib] test = false`), row 6 (20 `live-tests` binaries), row 7 (`[profile.live]` + fewer nextest overrides), row 14 (unused plugins in `.claude/settings.json` and `.codex/config.toml`), row 15 (`metrics.rs` `EFFECTS` drift), row 16 (`plist` bans in `clippy.toml`), row 17 (settled below in `F10`), row 18 (`exactOptionalPropertyTypes`), row 19 (newest-only automation / `hk`), row 22 (splitting `metrics.rs` from invariants).
- `foundation.md`: 1.4 (`cargo insta test --check --unreferenced reject` — new breakage with `verify.sh:22` in `F1`; Unverified #4 settled in `F1`, #8 settled in `F5`), 1.6 (drop `--all-features`), 1.7 (`cargo shear` for dev-deps), 1.8 (`cargo public-api`).
- `tests-xtask-metrics-session.md`: F[03] (`metadata.resolve == None`, `EFFECTS`), F[04] (7 helper self-tests, `MetricsError::Ignore`, `walked` `parents(true)`), F[05] (`Object<Manifest>` in `xtask`).
- `dangling.md`: 10.01 (`deny.toml` worker wrappers), 10.03–10.04 (nextest groups, 180s unit timeout, `proptest` `handle-panics`, `insta.yaml`), 10.06 (`bytesize` `std`).
- `open-rows-7.md` section 03: `[graph] targets` in `deny.toml` ahead of `russh`/`sqlx`.

---

## 1. Findings (Ranked by What Each Removes)

### `F1` — `fault` / `structure` / `tooling` — `tests/src/metrics.rs:272-285`, `Cargo.toml:145`, `tests/Cargo.toml:10-22,39-40`, `.claude/tools/verify.sh:22`, `.claude/tools/check.sh:45`
Keeping the workspace census as an `insta` test inside `zirbana-tests` forces `verify.sh:22` to run `INSTA_UPDATE=always mise run gate` (silently accepting all future snapshots and **breaking** open row `[156]`'s `cargo insta test --check`), forces `check.sh:45` to filter it out, pulls 4 crates (`insta`, `syn`, `proc-macro2`, `ignore`) into `tests/Cargo.toml` for one test, and mixes test files and `dev-dependencies` into production crate counts (`zirbana-codegen` reports 3,724 lines when `src/` is 1,557 and `tests/builders.rs` is 2,167; `zirbana-cli` 1,063/1,056; `zirbana-worker` 387/908; `xtask` 177/277).
**Evidence**: `git grep -n '\binsta\b' fcb727a` returns only `Cargo.toml:145`, `tests/Cargo.toml:13`, and `tests/src/metrics.rs:283` (`syn` and `proc-macro2` likewise appear solely in `tests/src/metrics.rs`). Scratch run of `INSTA_UPDATE=always cargo insta test --test-runner nextest --check --unreferenced reject` exited `1` without writing snapshots (`error: test run failed / done: no snapshots to review`), proving `--check` overrides `INSTA_UPDATE=always` and will break `verify.sh:22` on every metric change. Second scratch run settled `foundation.md` Unverified #4: `cargo insta test --workspace --test-runner nextest --check` honors `.config/nextest.toml`'s `default-filter`, **but** invokes `cargo test --doc` across every workspace crate (including excluded ones) unless `--disable-nextest-doctest` is passed.
**Precedents**: `oxidecomputer/omicron@0d3e93096828` (`dev-tools/xtask/src/{check_workspace_deps.rs,verify_libraries.rs}`) and `biomejs/biome@caaa90bc8307` (`xtask/{codegen,rules_check}`, `justfile`) put all committed generated files and workspace invariants under `xtask` (`write` + `check`), keeping `nextest` strictly for behavioral tests; `astral-sh/ruff@96c09ab6e37c` (`.github/workflows/ci.yaml:475`) passes `--disable-nextest-doctest` to `cargo insta test`.
**Change**: Move `Counts` and `walked` (counting `src/` alone for production crates and separating normal `dependencies` from `dev_dependencies`) into `xtask/src/metrics.rs`, adding `tests/metrics.json` to `wanted` in `xtask/src/lib.rs:97` so `cargo xtask write` writes it and `cargo xtask check` verifies it byte-for-byte. Delete `tests/src/snapshots/metrics.snap`, `insta` from `Cargo.toml:145` & `tests/Cargo.toml:13` (re-entering when real snapshot tests arrive), and `syn`, `proc-macro2`, `ignore`, `[package.metadata.cargo-shear]` from `tests/Cargo.toml` (moving `syn`, `proc-macro2`, `cargo_metadata`, and the shear ignore row to `xtask/Cargo.toml`). Remove `INSTA_UPDATE=always` from `.claude/tools/verify.sh:22` and `-E 'not test(metrics_match_their_snapshot)'` from `.claude/tools/check.sh:45`.
**Cost**: 1 module moved (`tests/src/metrics.rs` → `xtask/src/metrics.rs`), 1 snapshot replaced (`tests/src/snapshots/metrics.snap` → `tests/metrics.json`), 3 manifests + 2 scripts + `docs/STANDARD.md:26,34-37` & `docs/ARCHITECTURE.md:539` edited; removes `insta` completely and drops 4 dev-deps from `zirbana-tests`, cutting its compile/link time.

### `F2` — `fault` / `depth` — `tests/src/metrics.rs:119-159`, `clippy.toml:61-215`, `deny.toml:21-25`
Purity rule `[07]` (`docs/STANDARD.md:52`) and workspace dependency rule (`docs/STANDARD.md:116`) have three unchecked holes: `tests/src/metrics.rs:146-151` walks unfiltered `metadata.resolve.nodes` (which includes unactivated weak optional deps like `serde_with -> chrono` and `serde_with -> time`, even under `--filter-platform`, where `cargo tree -i chrono` prints nothing) against a drifted blocklist; `clippy.toml` leaves `std::net::*`, `std::os::unix::net::*`, and `std::process::Command` completely unbanned; and `deny.toml` omits `workspace-default-features = "deny"` and `workspace-dependencies.duplicates = "deny"`.
**Evidence**: Scratch crate calling `std::net::TcpStream::connect("127.0.0.1:80")` and `std::process::Command::new("true").status()` compiled with `exit=0` under `fcb727a:clippy.toml`. `git grep` at `fcb727a` found zero production calls to `std::net`, `std::os::unix::net`, or `std::process::Command::{status,output,spawn}` (`crates/drivers/src/docker/install.rs:53` constructs a `Command` solely for `CommandExt::exec` in `cli`). Scratch run of `cargo deny --offline check bans` with `workspace-default-features = "deny"` and `workspace-dependencies = { unused = "allow", duplicates = "deny", include-path-dependencies = true }` exited `0` (`bans ok`).
**Precedents**: `astral-sh/uv@e3e7c1eacb98` (`scripts/check-cargo-bans.py:21-75`, `.cargo/deny.toml:10-17`) enforces `default-features = false` over `cargo metadata` because `cargo-deny`'s `external-default-features = "deny"` rejects transitive crates; `zed-industries/zed@2664a0aa1eae` (`clippy.toml:9-12`) bans `std::process::Command::{spawn,output,status}`; `oxidecomputer/omicron@0d3e93096828` (`dev-tools/xtask/src/check_workspace_deps.rs`) checks workspace inheritance and `[lints] workspace = true` in `xtask`.
**Change**:
```toml
# clippy.toml — append to disallowed-methods and disallowed-types:
{ path = "std::process::Command::spawn", reason = "Use `tokio::process::Command` in drivers and commands; pure crates run no subprocess" },
{ path = "std::process::Command::output", reason = "Use `tokio::process::Command` in drivers and commands; pure crates run no subprocess" },
{ path = "std::process::Command::status", reason = "Use `tokio::process::Command` in drivers and commands; pure crates run no subprocess" },
# in disallowed-types:
{ path = "std::net::TcpStream", reason = "Use `tokio::net::TcpStream` in drivers; pure crates open no socket" },
{ path = "std::net::TcpListener", reason = "Use `tokio::net::TcpListener` in drivers; pure crates open no socket" },
{ path = "std::net::UdpSocket", reason = "Use `tokio::net::UdpSocket` in drivers; pure crates open no socket" },
{ path = "std::os::unix::net::UnixStream", reason = "Use `tokio::net::UnixStream` in drivers; pure crates open no socket" },
{ path = "std::os::unix::net::UnixListener", reason = "Use `tokio::net::UnixListener` in drivers; pure crates open no socket" },
{ path = "std::os::unix::net::UnixDatagram", reason = "Use `tokio::net::UnixDatagram` in drivers; pure crates open no socket" },
```
```toml
# deny.toml — add [graph] and tighten [bans]:
[graph]
targets = ["aarch64-apple-darwin", "x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]
# under [bans]:
workspace-default-features = "deny"
workspace-dependencies     = { unused = "allow", duplicates = "deny", include-path-dependencies = true }
```
Replace `tests/src/metrics.rs:119-159`'s `EFFECTS` blocklist with a check in `xtask` (`cargo xtask check`) that (a) runs `cargo tree --locked -e normal,build --prefix none -p <pure>` (which excludes weak unactivated optional deps) against a committed allowlist of pure transitive crates, and (b) verifies `default-features = false` on every external `[workspace.dependencies]` row (mirroring `uv`'s `check-cargo-bans.py`). Migrate `crates/cli/tests/session.rs:13` to `tokio::net` (or add `#[expect]`), and annotate test harnesses calling `std::process::Command::output`.

### `F3` — `cost` / `tooling` — `mise.toml:35`, `packages/python/zirbana/pyproject.toml:20-21`, `packages/python/zirbana/python/zirbana/_kernel.py:12`, `crates/cli/tests/emit.rs:41`
`mise.toml:35` (`uv run --directory packages/python/zirbana pytest`) compiles the entire 8 MB `zirbana` Rust binary via `maturin` into `.venv/bin/zirbana` (`8,027,344` bytes) on every fresh export or `Cargo.toml` edit solely so `_kernel.py:12` can call `importlib.metadata.version("zirbana")`, though neither `test_fixtures.py` nor `crates/cli/tests/emit.rs` ever executes `.venv/bin/zirbana`.
**Evidence**: `ls -la .venv/bin/zirbana` confirms an 8.0 MB Rust binary installed editable via `maturin` (`direct_url.json`), keyed on `../../../Cargo.toml` (`pyproject.toml:21`). In a cold scratch export of `fcb727a` with `_kernel.py:12` reading a plain `VERSION` string, `PYTHONPATH=<repo>/packages/python/zirbana/python uv run --locked --only-group dev --directory packages/python/zirbana pytest` created `.venv` (`Installed 6 packages in 57ms`) and passed all 22 `pytest` + `ty` tests in **3.54s total** (`22 passed in 2.31s`, `exit=0`) with zero `maturin` or Cargo invocation.
**Precedents**: `astral-sh/ruff@96c09ab6e37c` (`pyproject.toml:1-46` uses `maturin` `bindings = "bin"`, `.github/workflows/ci.yaml:53,475` runs `uv sync --locked --only-dev` / `uv run --locked --only-dev`) and `astral-sh/uv@e3e7c1eacb98` (`pyproject.toml:1-51` uses `maturin` `bindings = "bin"`, `.github/workflows/check-lint.yml:34,47` runs `uv run --only-group check`) both decouple Python lint/test runs from building the `maturin` Rust wheel.
**Change**: Have `xtask` emit `packages/python/zirbana/python/zirbana/_generated/_version.py` (`VERSION = "<VERSION>"`, checked byte-for-byte beside `package.json`), read `version = VERSION` in `_kernel.py:12` (dropping `importlib.metadata` and `[tool.uv] cache-keys` from `packages/python/zirbana/pyproject.toml:20-21`), add `[tool.pytest.ini_options]\npythonpath = ["python"]` to `packages/python/zirbana/pyproject.toml`, pass `PYTHONPATH` in `test_fixtures.py:21` and `crates/cli/tests/emit.rs:41` (removing `emit.rs`'s `.venv/bin` requirement, which also unbreaks `check.sh -p zirbana-cli` on clean exports), and change `mise.toml:35` to `uv run --locked --only-group dev --directory packages/python/zirbana pytest`.

### `F4` — `cost` / `tooling` — `.cargo/config.toml:4-14`, `.claude/tools/check.sh:41-46`, `mise.toml:36`
Every agent's `.claude/tools/check.sh` clones `verify/target` (built with `--workspace`) and then immediately invalidates and recompiles `serde_core`, `serde_json`, `proc-macro2`, `syn`, and downstream crates because Cargo unifies per-package features differently from `--workspace`; `.cargo/config.toml:5` still uses deprecated `-Zthreads=0` instead of jobserver-aware `--jobs-frontend=0`; and `check.sh:41-46` invokes `cargo` `4 * N` times in a `for p` loop instead of passing all `-p` flags once per tool.
**Evidence**: `diff` of `cargo tree -p zirbana-planner -f '{p} {f}'` without vs with `[resolver] feature-unification = "workspace"` showed feature mismatches on `serde_core`, `proc-macro2`, `syn`, and `serde_json`; across all 7 pure crates, normal+build crate closures had an **empty diff** (`0` new crates). `rustc 1.102` (`compiler/rustc_session/src/options.rs:3032`) states `threads: "use --jobs-frontend instead"`, and `--jobs-frontend=0` passed (`exit=0`) in scratch exports outside the repo (nested `.claude/worktrees/` is no longer used). `[unstable] git = "shallow-deps"` also passed on nightly (`exit=0`) and was silently ignored on stable (`exit=0`).
**Precedents**: `oxidecomputer/omicron@0d3e93096828` (`.github/workflows/hakari.yml`, `Cargo.toml`) maintains a `workspace-hack` crate to prevent `-p` vs `--workspace` feature drift — Cargo 1.102's `[resolver] feature-unification = "workspace"` replaces `cargo-hakari` natively; `Rasm/.cargo/config.toml:5,46-55` already runs `["-Zunstable-options", "--jobs-frontend=0"]`, `[resolver] feature-unification = "workspace"`, and `git = "shallow-deps"` on `nightly-2026-11-23`.
**Change**:
```toml
# .cargo/config.toml
[alias]
xtask = "run --package xtask --"

[build]
rustflags   = ["-Zunstable-options", "--jobs-frontend=0"]
fingerprint = "content"

[env]
DYLINT_RUSTFLAGS = "-Zflatten-format-args=no"

[resolver]
feature-unification = "workspace"

[unstable]
checksum-freshness  = true
feature-unification = true
fine-grain-locking  = true
gc                  = true
git                 = "shallow-deps"
```
Add `--config 'resolver.feature-unification="package"'` to `mise.toml:36` (silencing stable 1.100's warning on the unstable key; verified `exit=0`). In `.claude/tools/check.sh:41-46`, collect `flags=(); for p in "${packages[@]}"; do flags+=(-p "$p"); done` and run `clippy`, `dylint`, `doc`, and `nextest` once each with `"${flags[@]}"`.

### `F5` — `tooling` / `cost` — `mise.toml:1-38`, `deny.toml:23-39,65`, `.claude/tools/check.sh:48`
`mise.toml` runs all 11 gate steps serially in one array, pins none of the Cargo gate CLIs (`cargo-deny` is stale at `0.21.0` vs `0.22.1` released 2026-11-24), masks 20 `cargo-deny` warnings with `-A unused-wrapper -A license-not-encountered`, and leaves `deny.toml:24` (`std-replacements = {}`) inert because `ignore-rust-version` defaults to `"none"` while no crate sets `rust-version`.
**Evidence**: Running `cargo deny --offline check` without `-A` on `fcb727a` emitted 2 `license-not-encountered` warnings (`BSD-2-Clause`, `Zlib`) and **18** `unused-wrapper` warnings across 7 rows (`deny.toml:27,28,29,34,36,37,38`, not only row 37's 3 phantom worker crates). `mise registry` natively lists `cargo-deny`, `cargo-nextest`, `cargo-insta`. Scratch `mise run gate` using `depends = ["gate:a", "gate:b"]` ran two 300 ms tasks in 338 ms in parallel; `MISE_TASK_SOURCE_FRESHNESS_HASH_CONTENTS=1` skipped re-execution after `touch input.txt` (`sources up-to-date, skipping`, settling `foundation.md` Unverified #8). `cargo-deny` 0.22.1 (`EmbarkStudios/cargo-deny@adb895020813`) adds `advisories.patched`, `advisory-withdrawn`, and fixes multi-version `unsound` skipping (PR #929).
**Precedents**: `jdx/mise@fd93df2cac78` (`mise.toml:13-17`, `tasks.toml:7-24`) pins `cargo-deny`, `cargo-insta`, and `aqua:nextest-rs/nextest/cargo-nextest` in `[tools]` and structures `[ci]`/`[lint]` as parallel `depends = [...]` DAGs; `oxc-project/oxc@b54b83c555a9` (`justfile:17-19,36-46`) pins dev tool versions and splits checks into composable recipes.
**Change**: Add `cargo-deny = "0.22.1"` and `cargo-nextest = "0.9.152"` to `mise.toml [tools]` (and `cargo-shear = "1.14.1"` / `cargo-mutants` once adopted); split `[tasks.gate]` into `[tasks."gate:fmt"]`, `"gate:clippy"`, `"gate:dylint"`, `"gate:doc"`, `"gate:deny"`, `"gate:xtask"`, `"gate:ts"`, `"gate:py"`, `"gate:stable"`, `"gate:test"` joined by `[tasks.gate] depends = [...]` (using `wait_for` only where `ts` builds `dist/` before `test`). In `deny.toml`, prune the 18 currently unused wrappers and `BSD-2-Clause`/`Zlib` from `licenses.allow`, set `std-replacements = { scope = "workspace", ignore-rust-version = "workspace" }` (verified `bans ok`), and drop `-A unused-wrapper -A license-not-encountered` from `mise.toml:31` and `.claude/tools/check.sh:48`.

### `F6` — `fault` / `tooling` — `.claude/tools/check.sh:21-50`, `.claude/tools/land.sh:12,17`
`.claude/tools/check.sh` omits the stable `zirbana-worker` gate check when `-p zirbana-worker` is passed, omits `node_modules/` and `packages/javascript/zirbana/dist/` so `check.sh -p zirbana-cli` fails `crates/cli/tests/emit.rs` on every clean export, and `.claude/tools/land.sh:12,17` word-splits unquoted `$written` from `git status --porcelain` when checking out generated files in the shared workspace.
**Evidence**: `check.sh:40-49` contains zero `+stable` check and copies only `target` (`:26-29`), while `crates/cli/tests/emit.rs:41,58-70` requires both `packages/javascript/zirbana/dist` (gitignored at `.gitignore:8`) and Python's `zirbana` package. `land.sh:12,17` runs `for f in $written; do git checkout -q -- "$f" ...` without NUL separation.
**Precedents**: `oxidecomputer/omicron@0d3e93096828` (`.github/buildomat/jobs/`) and `astral-sh/uv@e3e7c1eacb98` (`.github/workflows/ci.yml`) keep local and CI check scripts identical so package-scoped checks match the merge gate.
**Change**: In `.claude/tools/check.sh`:
```bash
case " ${packages[*]} " in *" zirbana-worker "*)
  ran env RUSTFLAGS= cargo +stable nextest run -p zirbana-worker --config 'build.fingerprint="mtime"' --config 'resolver.feature-unification="package"' ;; esac
case " ${packages[*]} " in *" zirbana-cli "*)
  [ -d "$R/node_modules" ] && ln -sfn "$R/node_modules" "$C/node_modules"
  [ -d "$R/packages/javascript/zirbana/dist" ] && cp -c -R "$R/packages/javascript/zirbana/dist" "$C/packages/javascript/zirbana/dist" ;; esac
```
In `.claude/tools/land.sh:12,17`, replace `written=...` / `for f in $written` with NUL-delimited iteration over `(cd "$V" && git diff --name-only -z laid)` plus untracked files (`git ls-files --others --exclude-standard -z`).

### `F7` — `fault` / `decision` — `crates/worker/Cargo.toml:1-26`, `clippy.toml:119`, `mise.toml:36`, `docs/BRIEF.md:302`
`zirbana-worker` fails `cargo +stable clippy` with `E0602` (`unknown lint: clippy::deprecated_attributes_without_note`) and warns on `clippy.toml:119`, only runs `cargo +stable check` (never executing tests on stable), declares no `rust-version`, and `docs/BRIEF.md:302` decision `[63]` directly contradicts `docs/DESIGN.md:1735` decision `[504]`.
**Evidence**: Scratch run on `fcb727a`: `RUSTFLAGS= cargo +stable clippy -p zirbana-worker --tests --config 'build.fingerprint="mtime"'` failed with `error[E0602]: unknown lint: clippy::deprecated_attributes_without_note` and `warning: std::fs::rename_noreplace does not refer to a reachable function` (`clippy.toml:119`). `RUSTFLAGS= cargo +stable nextest run -p zirbana-worker --config 'build.fingerprint="mtime"'` compiled and passed all 170 worker tests in **0.492s** (`exit=0`). Also verified: removing `#[cfg_attr(all(test, dylint_lib = "rasm_lints"), expect(single_reader, ...))]` from `crates/worker/src/decisions.rs:163,173` fails `cargo dylint --all -p zirbana-worker -- --all-targets` because `--all-targets` compiles `zirbana-worker (lib test)` despite `[lib] test = false`, triggering Rasm's `single_reader` bug (open row `[113]`).
**Precedents**: `tokio-rs/tokio@854013a8cb7d` (`.github/workflows/ci.yml:18,33,89`) and `astral-sh/uv@e3e7c1eacb98` (`Cargo.toml`) declare `rust-version` on published crates and execute `nextest` on the target stable toolchain.
**Change**: Add `rust-version = "1.100.0"` to `crates/worker/Cargo.toml`; add `allow-invalid = true` to `clippy.toml:119` (`std::fs::rename_noreplace`); change `mise.toml:36` from `cargo +stable check -p zirbana-worker --tests` to `cargo +stable nextest run -p zirbana-worker` (keeping `RUSTFLAGS=` and `--config` overrides); amend `docs/BRIEF.md:302` decision `[63]` as stated in the trailer. Caveat: `cargo +stable clippy` stays blocked until `deprecated_attributes_without_note` reaches stable or `crates/worker` drops `workspace = true` lint inheritance.

### `F8` — `reduction` / `cost` — `rust-toolchain.toml:4-11`
`rust-toolchain.toml` forces every checkout and CI runner to download `llvm-tools` (unused), `rustc-dev` (needed only when building Rasm's lint crate, which carries its own `rust-toolchain.toml`), and two `linux-gnu` cross targets (`285 MiB`: `142 MiB` x86_64 + `143 MiB` aarch64) that nothing builds before Phase `[W3]` (`live-tests/tests/engine_binary_arrives.rs:52-54` and `ARCHITECTURE.md:288` build static `musl` for Linux).
**Evidence**: `du -sh` on the active toolchain measured `x86_64-unknown-linux-gnu` (142M), `aarch64-unknown-linux-gnu` (143M), and `rustc-src` (42M). In scratch, `cargo dylint --all --fail-on-no-libraries` inside a project whose `rust-toolchain.toml` had only `channel = "1.100.0"` (no `rustc-dev` or `llvm-tools`) automatically built `rasm-lints` using Rasm's `nightly-2026-11-23` toolchain (`exit=0`).
**Precedents**: `zed-industries/zed@2664a0aa1eae` (`rust-toolchain.toml`) lists only `["rustfmt", "clippy", "rust-analyzer", "rust-src"]` and targets currently built; `restatedev/restate@d0c6ad2046cd` (`rust-toolchain.toml`) lists only `["rustfmt", "clippy"]` and zero cross targets.
**Change**:
```toml
[toolchain]
channel    = "nightly-2026-11-23" # Nightly Rasm's dylint library builds on, both repositories move together
profile    = "minimal"
components = ["clippy", "rustfmt", "rust-analyzer", "rust-src"]
targets    = ["aarch64-apple-darwin", "x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]
```
Caveat: on a fresh machine without `rustc-dev` pre-installed in `nightly-2026-11-23`, verify `cargo-dylint` triggers rustup to install `rustc-dev` from Rasm's root `rust-toolchain.toml` (listed under `Unverified:`).

### `F9` — `reduction` / `depth` — `.cargo/config.toml:11-14`, `live-tests/Cargo.toml:21`, `live-tests/tests/{local_runs_unchanged,session_outlives_its_caller,tend_sweeps_this_computer}.rs`
Three live test suites shell out to `cargo build --package zirbana-cli --message-format json-render-diagnostics` and parse `cargo_metadata::Message` solely because `CARGO_BIN_EXE_zirbana` is unavailable outside `crates/cli/tests` (`docs/STANDARD.md:98`), which also blocked unifying `crates/cli/tests` and `xtask/tests` into `tests/` (`guidance-and-repository.md` row 4).
**Evidence**: Scratch workspace on `nightly-2026-11-23` with `[unstable] bindeps = true` and `binpkg = { path = "../binpkg", artifact = "bin:mybin" }` passed `cargo nextest run` (`env!("CARGO_BIN_FILE_BINPKG_mybin")`), `cargo clippy --workspace --all-targets`, `cargo deny check bans`, and `[workspace.lints.cargo] default = "deny"` — all `exit=0`. Caveat: `cargo-shear 1.14.1` flags `artifact` dev-deps as unused (`shear/unused_dependency`), needing one `[package.metadata.cargo-shear] ignored = ["zirbana-cli"]` line if `cargo-shear` runs; cross-compiling cases (`engine_binary_arrives`, `docker_installs_on_linux`, `systemd_keeps_a_unit`) still invoke `cargo build --target ...`.
**Precedents**: `Rasm/.cargo/config.toml:51` enables `[unstable] bindeps = true` on `nightly-2026-11-23`; `nextest-rs/nextest` natively supports Cargo RFC 3028 `CARGO_BIN_FILE_*` env vars.
**Change**: Add `bindeps = true` under `[unstable]` in `.cargo/config.toml`; add `zirbana-cli = { path = "../crates/cli", artifact = "bin:zirbana" }` to `live-tests/Cargo.toml` `[dev-dependencies]`; replace the `cargo build` + `cargo_metadata::Message` helpers in `local_runs_unchanged.rs:79`, `session_outlives_its_caller.rs:74`, and `tend_sweeps_this_computer.rs:148` with `env!("CARGO_BIN_FILE_ZIRBANA_CLI_zirbana")`.

### `F10` — `depth` / `tooling` — `mise.toml`, `crates/*/Cargo.toml`, `xtask/Cargo.toml`, `tests/Cargo.toml`
Settles `guidance-and-repository.md` row 17 and completes row 5 (`[lib] test = false`) with an automated gate check: Cargo 1.100 stabilized `[lints.cargo]` with `cargo::unused_dependencies` enabled in `default = "deny"` for normal `[dependencies]` and `[workspace.dependencies]`, but not `[dev-dependencies]`; meanwhile `cargo-shear 1.14.1` natively enforces **both** unused `[dev-dependencies]` and `[lib] test = false` / `doctest = false` via `--check-test-targets`.
**Evidence**: Scratch runs proved `cargo::unused_dependencies` rejects an unused normal dep (`exit=101`) and passes an unused dev-dep (`exit=0`). Running `cargo shear --check-test-targets` on `fcb727a` flagged **24** targets: 10 lib crates with `test = true` and zero unit tests, 13 lib crates with `doctest = true` and zero doctests, and 1 false positive on `zirbana_worker` caused by `#[cfg_attr(all(test, ...))]` (`crates/worker/src/decisions.rs:163,173`).
**Precedents**: `oxc-project/oxc@b54b83c555a9` (`justfile:67`) runs `cargo shear --check-test-targets` as part of its standard check pipeline; `astral-sh/ruff@96c09ab6e37c` (`.github/workflows/ci.yaml:475`) separates doctests from nextest so empty doctest harnesses add zero overhead.
**Change**: Set `[lib] test = false` and `doctest = false` on the 10 lib crates without unit/doc tests (`doctest = false` on `xtask`, `zirbana-tests`, `zirbana-worker`), and add `cargo shear --check-test-targets --deny-warnings` to `mise.toml` (excluding `zirbana-worker` from `--check-test-targets` until Rasm's open row `[113]` removes `decisions.rs:163,173`).

### Refused Alternatives (With Facts)
- **`R1` (`refused`) — Switching engine crates from `nightly-2026-11-23` to stable `1.100.0`** (as `uv`, `ruff`, `zed`, `restate` do): Although `cargo dylint` runs its own nightly independently on a stable workspace (verified `exit=0`), 15 engine/test files use 10 nightly `#![feature(...)]` gates, `rustfmt.toml` uses nightly `style_edition = "2027"`/`group_imports`/`imports_granularity`, and `BRIEF.md` section 09 + `DESIGN.md` `[504]` explicitly keep the engine on newest nightly.
- **`R2` (`refused`) — Enforcing Rule `[07]` purity via `#![no_std]` + `extern crate alloc`**: `types`, `catalog`, `providers`, and `resolver` only import `std::collections`, but `document`, `codegen`, and `planner` use `std::path`, `std::ffi::OsStr`, `std::io`, and `std::time::Instant`, and 6 workspace deps (`thiserror`, `serde`, `serde_json`, `bytesize`, `jiff`, `shlex`) enable `std`.
- **`R3` (`refused`) — Dropping `build.fingerprint = "content"` to remove `mise.toml:36`'s override**: Proved in scratch that `[unstable] checksum-freshness = true` alone still rebuilds after `touch src/lib.rs` (`Dirty fp`); both keys are required for content freshness across `git archive | tar -x` exports.
- **`R4` (`refused`) — Replacing `pure_crates_reach_no_crate_that_does_io` with `cargo-deny` `wrappers` alone**: Proved in scratch that `wrappers` permits transitive reachability through any listed wrapper (`pure -> mid -> io` passes `bans ok` when `wrappers = ["mid"]`) and misses unlisted new I/O crates.
- **`R5` (`refused`) — Setting `external-default-features = "deny"` in `deny.toml`**: Proved in scratch on `fcb727a` that it fails on third-party transitive defaults (`globset -> aho-corasick/default`, `clap_builder -> anstyle/default`, `bollard -> base64/default`), confirming `astral-sh/uv@e3e7c1eacb98:.cargo/deny.toml:10-17`.
- **`R6` (`refused`) — Replacing census `pub` counts with `cargo-public-api`**: `cargo-public-api` last released `v0.52.0` (2026-05-25) and lags nightly rustdoc JSON v61 (`foundation.md` 1.8); native `cargo rustdoc -- -Z unstable-options --output-format json` works (`exit=0`), but moving the existing `syn` census to `xtask` (`F1`) is smaller and format-stable today.
- **`R7` (`refused`) — Replacing `git archive` + APFS CoW in `verify.sh`/`check.sh` with `git worktree` + shared `build.build-dir`**: `verify.sh`/`check.sh` overlay specific dirty paths from one checkout onto `HEAD`, which `git worktree` cannot isolate cleanly without still rsyncing overlays and pruning worktrees; `F4`'s `feature-unification = "workspace"` eliminates the actual cache-miss cost.

---

## 2. Findings Grouped by Consumer Set

1. **Census, Purity & `xtask` (`xtask`, `tests`, `Cargo.toml`, `clippy.toml`, `deny.toml`, `.claude/tools/{verify.sh,check.sh}`)**: `F1`, `F2`
2. **Cargo Toolchain, Feature Unification, Bindeps & Worker Stable Build (`.cargo/config.toml`, `rust-toolchain.toml`, `crates/worker/Cargo.toml`, `clippy.toml`, `mise.toml`, `live-tests`, `docs/BRIEF.md`)**: `F4`, `F7`, `F8`, `F9`
3. **Mise Gate DAG, Tool Pinning, `deny.toml` Cleanup & `cargo-shear` (`mise.toml`, `deny.toml`, `crates/*/Cargo.toml`, `.claude/tools/{check.sh,land.sh}`)**: `F5`, `F6`, `F10`
4. **Python Gate & `emit` Decoupling (`packages/python/zirbana`, `xtask`/`codegen`, `mise.toml`, `crates/cli/tests/emit.rs`)**: `F3`

---

## Closing Summary

- **What changed**: Read-only investigation at `fcb727a`; no repository file was edited. Refused alternatives `R1`–`R7` are documented with scratch runs and source citations above.
- **Breaks before and after**: None (read-only investigation brief).
- **Decisions amended**:
  - `docs/BRIEF.md:302` decision `[63]` → `The engine's crates build on one pinned nightly, the date Rasm's lint library builds on, while published consumer-facing crates (`zirbana-worker` and the Rust development package `zirbana`) build on Rust's newest stable release (amended by `DESIGN.md` decision [504]).`
  - `docs/DESIGN.md:1735` decision `[504]` → append `--config 'resolver.feature-unification="package"'` alongside `--config 'build.fingerprint="mtime"'` when `F4` lands, and change `cargo +stable check -p zirbana-worker --tests` to `cargo +stable nextest run -p zirbana-worker` when `F7` lands.
- **Open rows of `docs/STANDARD.md` section 08 closed or changed**:
  - Row `[156]`: Remove `cargo insta test --workspace --test-runner nextest --check --unreferenced reject` if `F1` lands (moving metrics to `xtask` and deleting `insta`); otherwise add `--disable-nextest-doctest` and fix `.claude/tools/verify.sh:22` (`INSTA_UPDATE=always` is overridden by `--check` and fails on every metric change). Update `cargo shear` note to `cargo shear --check-test-targets` (`F10`).
  - Row `[166]`: Add that `crates/worker/src/decisions.rs:163,173` (`cfg_attr(all(test, ...))`) triggers a false `test_disabled_with_tests` warning in `cargo shear --check-test-targets`, and `Cargo.toml:215` (`clippy::deprecated_attributes_without_note`) fails `cargo +stable clippy -p zirbana-worker` with `E0602` (`F7`).
- **Spec lines contradicted at `fcb727a`**:
  - `docs/BRIEF.md:302` (decision `[63]` says worker builds on nightly; code and `DESIGN.md:1735` build it on stable).
  - `Cargo.toml:145` (comment says `insta` holds "Golden documents", contradicting `docs/ARCHITECTURE.md:539`: "Golden documents are plain JSON a person wrote, never a snapshot a run produced").
  - `docs/STANDARD.md:33,52,116` (rules with no active check: `std::net`/`std::process::Command` in pure crates, `[workspace.dependencies]` `default-features = false`, and workspace inheritance `duplicates = "deny"`).
  - `docs/ARCHITECTURE.md:451` vs `docs/STANDARD.md:46` (`rust-toolchain.toml` carries `linux-gnu` targets ahead of Phase `[W3]`).
- **`Unverified:`**:
  - `Unverified:` Whether `cargo dylint --all` on a fresh machine without `rustc-dev` pre-installed in `nightly-2026-11-23` installs `rustc-dev` automatically from Rasm's root `rust-toolchain.toml` (`F8`). Settle with: `rustup component remove --toolchain nightly-2026-11-23 rustc-dev && cargo dylint --all -p zirbana-types --fail-on-no-libraries` (then restore `rustc-dev` if needed).
  - `Unverified:` End-to-end wall-clock speedup of splitting `mise.toml` `[tasks.gate]` into parallel `depends` tasks (`F5`) under `fine-grain-locking = true` on the full workspace. Settle with: `time mise run gate` before and after splitting `[tasks.gate]` in an export of `fcb727a`.
  - `Unverified:` Whether `cargo dylint --all --workspace --fail-on-no-libraries -- --all-targets` succeeds with `[unstable] bindeps = true` and `artifact = "bin:zirbana"` in `live-tests/Cargo.toml` (`F9`). Settle with: `cargo dylint --all -p zirbana-live-tests --fail-on-no-libraries -- --all-targets` in an export with `F9` applied.

