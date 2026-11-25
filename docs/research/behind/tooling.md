BASE: fcb727a

## Standing `docs/research/behind/` Tooling Findings

Landed since `b9c39e9`/`926d78e`: `guidance-and-repository.md` row 1 tools half (`suite.sh` and `land-tree.sh` removed, `sol.sh` takes `<brief>`, `land.sh` applies exact tree via `git apply --cached --allow-empty`, `check.sh` added); `foundation.md` 1.6 partial (`CargoOpt::AllFeatures` removed from `tests/src/metrics.rs`); `foundation.md` 1.7 partial (`[package.metadata.cargo-shear]` in `tests/Cargo.toml:40-41`); `dangling.md` 10.03 partial (`image`, `sweep`, `lima` groups in `.config/nextest.toml:51-54`).

Unlanded at `fcb727a` (prose not repeated; settled or extended where named): `guidance-and-repository.md` row 2 (`dylint --all-targets`, drop `--all-features`, `cargo shear`, `cargo insta test` — extended in `F1`, `F7`), row 3 (`deny.toml` wrappers — extended in `F2`), row 5 (`[lib] test = false` — extended in `F7`), row 7 (`[profile.live]` + Colima comment — extended in `F11`), row 14 (`.claude/settings.json` unused plugins — extended in `F4`), row 15 (`metrics.rs` `EFFECTS` drift — extended in `F10`), row 16 (`clippy.toml` `plist` bans — settled/extended in `F5`), row 17 (`[workspace.lints.cargo]` — settled in `R1`), row 18 (`exactOptionalPropertyTypes`), row 19 (newest-only check / `hk` — extended in `F13`), row 22 (metrics apart from invariants); `foundation.md` 1.4 (`cargo insta test` — settled Unverified #4 and collision in `F1`), 1.6 (`--all-features` at `mise.toml:28-30`), 1.7 (`cargo shear` in gate — extended in `F7`), 1.8 (`cargo public-api`); `dangling.md` 10.01 (`deny.toml` — extended in `F2`), 10.02/10.05/10.06 (`derive_more`/`nutype`/`bytesize` features — settled by run in `F6`), 10.03 (`.config/nextest.toml` — extended in `F11`), 10.04 (`proptest/handle-panics`, 180s timeout, `.config/insta.yaml`).

Peers read at HEAD commits on 2026-11-24: `astral-sh/uv @ e3e7c1eacb`, `oxc-project/oxc @ b54b83c555`, `biomejs/biome @ caaa90bc83`.

---

## 1. Findings (Ranked by What Each Removes or Completes)

### `F1` (`fault`, `tooling`) — `.claude/tools/verify.sh:22`, `mise.toml:37`
`verify.sh:22` runs `INSTA_UPDATE=always mise run gate`, silently mutating `metrics.snap` on every gate run today and breaking every metrics-changing commit once `STANDARD.md` row [156] lands `cargo insta test --check`: `mitsuhiko/insta@1.49.0` `cargo-insta/src/cli.rs:1363-1370` unconditionally overwrites `INSTA_UPDATE` to `"no"` under `--check` (verified in scratch export with mutated `metrics.snap`: `INSTA_UPDATE=always cargo insta test -p zirbana-tests --test-runner nextest --check --unreferenced reject -- metrics_match_their_snapshot` kept `"files": 999` and failed with `error: test run failed`), and omitting `--disable-nextest-doctest` triggers a redundant `cargo test --doc` pass (`cli.rs:1013-1018`). Also settles `foundation.md` Unverified #4: `cli.rs:1281-1284` spawns `cargo nextest run` with no filter override, and `cargo nextest list --workspace` returned `0` `zirbana-live-tests` tests.

```toml
# mise.toml:37 (replacing `cargo nextest run --workspace`)
    "cargo insta test --workspace --test-runner nextest --check --unreferenced reject --require-full-match --disable-nextest-doctest -- --locked",
```
```bash
# .claude/tools/verify.sh:21-24 (opt-in METRICS=1 updates snapshot before strict gate; propagate gate exit)
if [ -n "${WRITE:-}" ]; then cargo xtask write > write.log 2>&1 || { tail -20 write.log; echo "gate exit=write-failed"; exit 1; }; fi
if [ -n "${METRICS:-}" ]; then INSTA_UPDATE=always cargo nextest run -p zirbana-tests -E 'test(metrics_match_their_snapshot)' > metrics.log 2>&1 || { tail -20 metrics.log; echo "gate exit=metrics-failed"; exit 1; }; fi
mise run gate > gate.log 2>&1; code=$?
rg -n '^\[gate\]|^error|^warning: unused|FAIL|Summary|panicked' gate.log | tail -30
echo "gate exit=$code"; git status --short | head -40
exit "$code"
```

### `F2` (`reduction`, `tooling`) — `deny.toml:1-66`, `mise.toml:31`, `.claude/tools/check.sh:48`, `tests/src/metrics.rs`
`mise.toml:31` and `check.sh:48` pass `-A unused-wrapper -A license-not-encountered`, hiding **17** unmatched wrappers across `deny.toml:27-38` (`zirbana-types`: `zirbana-codegen`, `zirbana-executor`, `xtask`; `zirbana-catalog`: `zirbana-cli`, `xtask`; `zirbana-providers`: `zirbana-cli`, `zirbana-resolver`, `xtask`; `zirbana-store`: `zirbana-cli`, `zirbana-drivers`; `zirbana-codegen`: `zirbana-cli`, `zirbana-tests`; `zirbana-worker`: all 4 wrappers including `zirbana-tests`; `xtask`: `xtask`), **2** unmatched licenses in `deny.toml:65` (`"BSD-2-Clause"`, `"MPL-2.0"` — `"Zlib"` is used), and omitting `[graph] targets` needed by `STANDARD.md` row [23]; meanwhile `cargo-deny` `0.22.1` (2026-11-24; installed `0.21.0`) changed `advisories.unmaintained` default from `"all"` to `"workspace"` (PR#924 in `0.22.0`) and added `advisories.patched` (PR#934 in `0.22.1`). Moving `xtask`/`zirbana-worker` zero-dependent checks to `tests/src/metrics.rs` (since `wrappers = []` in `deny.toml:38` fails with `error[banned]: crate 'xtask = 0.0.0'`), removing those 17 wrappers and 2 licenses, and running strict `cargo deny check -D warnings` exited `0` (`advisories ok, bans ok, licenses ok, sources ok`), as did adding `[graph] targets` matching `rust-toolchain.toml:5-11`.

```toml
# deny.toml top + [advisories] + [bans.deny] DIRECTIONS + [licenses]
[graph]
targets = ["aarch64-apple-darwin", "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]

[advisories]
unmaintained = "all"
unsound      = "all"
yanked       = "deny"
patched      = "deny" # Requires cargo-deny >= 0.22.1 (see F7)

# In [bans] deny (replaces lines 27-38; xtask & zirbana-worker isolation enforced in tests/src/metrics.rs per F10):
    { crate = "zirbana-types", wrappers = ["zirbana-cli", "zirbana-catalog", "zirbana-document", "zirbana-drivers", "zirbana-planner", "zirbana-providers", "zirbana-resolver", "zirbana-store", "zirbana-tests", "zirbana-live-tests"] },
    { crate = "zirbana-catalog", wrappers = ["zirbana-document", "zirbana-planner", "zirbana-resolver", "zirbana-tests", "zirbana-live-tests"] },
    { crate = "zirbana-providers", wrappers = ["zirbana-document", "zirbana-tests"] },
    { crate = "zirbana-document", wrappers = ["zirbana-cli", "zirbana-drivers", "zirbana-planner", "zirbana-resolver", "zirbana-tests", "zirbana-live-tests", "xtask"] },
    { crate = "zirbana-resolver", wrappers = ["zirbana-cli", "zirbana-drivers", "zirbana-planner", "zirbana-tests", "zirbana-live-tests"] },
    { crate = "zirbana-planner", wrappers = ["zirbana-cli", "zirbana-drivers", "zirbana-executor", "zirbana-tests", "zirbana-live-tests"] },
    { crate = "zirbana-executor", wrappers = ["zirbana-cli", "zirbana-tests", "zirbana-live-tests"] },
    { crate = "zirbana-store", wrappers = ["zirbana-tests", "zirbana-live-tests"] },
    { crate = "zirbana-drivers", wrappers = ["zirbana-cli", "zirbana-live-tests"] },
    { crate = "zirbana-codegen", wrappers = ["xtask"] },

[licenses]
allow                  = ["0BSD", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-3-Clause", "BSL-1.0", "CC0-1.0", "ISC", "MIT", "MIT-0", "Unicode-3.0", "Zlib"]
unused-allowed-license = "deny"
private                = { ignore = true }
```
Drop `-A unused-wrapper -A license-not-encountered` from `mise.toml:31` and `.claude/tools/check.sh:48` (use `cargo deny check -- --locked`). *Caveat*: `patched = "deny"` requires bumping `cargo-deny` from `0.21.0` to `0.22.1` (`F7`).

### `F3` (`fault`, `tooling`) — `.claude/tools/verify.sh:16, 19`, `.claude/tools/check.sh:24, 30, 41-48`, `.claude/tools/land.sh:12, 17`, `.claude/tools/sol.sh:6-7, 16, 28`, `.claude/tools/agy.sh:19-20`, `.claude/tools/align.py:10, 17`
Every helper script under `.claude/tools/` carries a verified defect or drift from the gate:
1. `verify.sh:16` and `check.sh:24`: passing a directory with trailing `/` makes `rsync -a --delete "$R/crates/types/" "$V/crates/"` delete sibling crates in `$V/crates/`, and `[ -e "$R/$p" ]` drops broken symlinks (valid fixtures in `xtask/tests/check.rs`).
2. `verify.sh:19`, `check.sh:30`, `sol.sh:16`: `mise trust -q .` permanently pollutes `~/.local/state/mise/trusted-configs/` for every ephemeral scratch path.
3. `land.sh:12, 17`: `git status --porcelain -uall | cut -c4-` plus unquoted `for f in $written` word-splits/glob-expands paths and breaks on quoted or renamed paths.
4. `check.sh:41-48`: never runs `cargo +stable check -p zirbana-worker --tests` when `zirbana-worker` is checked (gate row [12]), misses `Cargo.lock` in line 48's `case`, and omits `cargo shear`.
5. `sol.sh:6-7, 28`: lacks `set -e` and `cd "$R" || exit` (`shellcheck` `SC2164`), launching a 90-minute `codex exec` even if `git archive`/`cp` fails; omits `--ephemeral` and `--strict-config` (`codex exec --help` confirms both).
6. `agy.sh:19-20`: `--settings '{"permissions":{"deny":["write_file(*)"]}}'` blocks `write_file` even in `--add-dir "$D"` (`antigravity.google/docs/permissions.md`: Deny > Allow, `*` matches all paths), breaking `common.md:57` ("written to `SCRATCH/agents/NAME/report.md`"), and `|| true` hides crashes before `jq -r .response`.
7. `align.py:10, 17`: 1-char columns produce invalid GFM separator `| :: | : |` (verified: `align(["| a | b |", "| :-: | :- |", "| 1 | 2 |"])` -> `['| a | b |', '| :: | : |', '| 1 | 2 |']`).

```bash
# verify.sh:15-19 and check.sh:23-30 (strip trailing slash, preserve symlinks, avoid host trust pollution):
for raw in "${paths[@]}"; do # (in verify.sh: for raw in "$@"; do)
  p=${raw%/}
  if [ -e "$R/$p" ] || [ -L "$R/$p" ]; then mkdir -p "$V/$(dirname "$p")"; rsync -a --delete "$R/$p" "$V/$(dirname "$p")/"; else rm -rf "${V:?}/$p"; fi
done
export MISE_TRUSTED_CONFIG_PATHS="$V" # (in check.sh: "$C"; in sol.sh: "$D/copy")

# land.sh:12-17:
mapfile -d '' -t written < <(cd "$V" && git status --porcelain -z -uall)
git reset -q
(cd "$V" && git add -A && git diff --cached --binary base) | git apply --cached --allow-empty -
git diff --cached --stat | tail -1
git commit -q -F "$2"
for entry in "${written[@]}"; do
  f=${entry:3}
  git checkout -q -- "$f" 2>/dev/null || rm -f "$f"
done

# check.sh:46-48 (add stable worker check + Cargo.lock + shear):
  [ "$p" = zirbana-worker ] && ran env RUSTFLAGS= cargo +stable check -p zirbana-worker --tests --config 'build.fingerprint="mtime"'
done
case " ${paths[*]:-} " in *Cargo.toml*|*Cargo.lock*|*deny.toml*) ran cargo deny check -- --locked; ran cargo shear --locked ;; esac

# sol.sh:6-7, 28:
set -euo pipefail
R=$(git -C "$(dirname "$0")" rev-parse --show-toplevel); cd "$R" || exit 1
...
timeout 90m codex exec --ephemeral --strict-config "${where[@]}" -m gpt-6.2-sol -c model_reasoning_effort='"xhigh"' -c service_tier='"default"' -o "$D/report.md" "$prompt" </dev/null > "$D/run.log" 2>&1 || rc=$?

# agy.sh:19-21:
agy -p "$prompt" --disable-slash-commands --add-dir "$D" --model gemini-4-neon --effort xhigh --settings "{\"permissions\":{\"deny\":[\"write_file($R)\"]}}" --output-format json --print-timeout 60m > "$D/run.json" 2> "$D/run.err" || rc=$?
[ -s "$D/run.json" ] && jq -er '.response // empty' "$D/run.json" > "$D/report.md"
jq -r '"status \(.status) \(.finished_reason // "")"' "$D/run.json" 2>/dev/null || echo "agy exit=${rc:-0}"; wc -c "$D/report.md" 2>/dev/null || true
```
```python
# .claude/tools/align.py:10 (clamp column width so centered >= 3, left >= 2):
    w = [max(3 if sep[i].startswith(":") and sep[i].endswith(":") else 2, *(len(r[i]) for j, r in enumerate(rows) if j != 1)) for i in range(n)]
```

### `F4` (`reduction`, `tooling`) — `.claude/settings.json:9-18, 24-42, 56-63`, `.codex/config.toml:9-29`
Extends `guidance-and-repository.md` row 14: beyond the 7 unused `@rasm` plugins (`blender`, `msbuild`, `uxp`, `rhino`, `media`, `cpp`, `swift`) in `.claude/settings.json`, `.codex/config.toml:9-26` enables the same 7 unused plugins plus `orchestration@rasm` (which lives under `Rasm/plugins/codex`, not `.agents/plugins`, while omitting `delegate@rasm`), `.claude/settings.json:9-18` keeps 5 dead `permissions.deny` rules for those unused plugins (`rhino`, `blender`, `msbuild`) and 3 for `dotnet` (no workspace `.sln` yet), `:24` + `:56-61` hardcode a disabled machine-local path (`/Users/bardiasamiee/Developer/Rasm/plugins/claude`), `:63` `"effortLevel": "high"` explicitly downgrades Opus 4.7 from its `"xhigh"` default (SchemaStore `claude-code-settings.json`, v2.1.111+), and `.codex/config.toml:29` leaves `auto_update = false` (unlike `.claude/settings.json:54`).

```json
// .claude/settings.json: remove permissions.deny for rhino/blender/msbuild/dotnet, remove rasm-local & function-hooks@rasm-local, trim enabledPlugins to active stack, raise effortLevel
  "enabledPlugins": {
    "dotnet@rasm": true,
    "typescript@rasm": true,
    "chrome@rasm": true,
    "web@rasm": true,
    "rust@rasm": true,
    "search@rasm": true,
    "tool@rasm": true,
    "python@rasm": true,
    "delegate@rasm": true,
    "code@rasm": true,
    "writing@rasm": true
  },
  "extraKnownMarketplaces": {
    "rasm": {
      "source": { "source": "github", "repo": "bsamiee/Rasm", "sparsePaths": [".claude-plugin", "plugins"] },
      "autoUpdate": true
    }
  },
  "effortLevel": "xhigh",
```
```toml
# .codex/config.toml:8-29
[plugins]
"dotnet@rasm"        = { enabled = true }
"python@rasm"        = { enabled = true }
"search@rasm"        = { enabled = true }
"typescript@rasm"    = { enabled = true }
"chrome@rasm"        = { enabled = true }
"web@rasm"           = { enabled = true }
"rust@rasm"          = { enabled = true }
"tool@rasm"          = { enabled = true }
"code@rasm"          = { enabled = true }
"writing@rasm"       = { enabled = true }

[marketplaces]
rasm = { source_type = "git", source = "https://github.com/bsamiee/Rasm.git", ref = "main", sparse_paths = [".agents/plugins", "plugins"], auto_update = true }
```

### `F5` (`reduction`, `tooling`) — `clippy.toml:167, 170-182`, `deny.toml:41-59`
`clippy.toml:170-176` holds 7 dead `plist::*` entries (`Cargo.lock` has zero `plist` rows — owed by `STANDARD.md` row [200]), `clippy.toml:167` carries a redundant `allow-invalid = true` on `serde_json::from_reader` (`Cargo.toml:52` always enables `serde_json/std`), `clippy.toml:178-182` misses 5 `bollard 0.21.1` constructors (`bollard-0.21.1/src/docker.rs:444, 757, 1100, 1178, 1204`: `connect_with_ssl_defaults`, `connect_with_socket_defaults`, `connect_with_named_pipe_defaults` reading `DOCKER_HOST`, plus `connect_with_ssh_defaults` and `connect_with_ssh` spawning system `ssh`, refused by `ARCHITECTURE.md:114`), and `deny.toml:41-59` omits crates explicitly refused in `STANDARD.md` §03 against `STANDARD.md:117` (`plist`, `ring`, `native-tls`, `pgmq`, `testcontainers`, `object_store`, `opendal`, `reqsign`, `aws-sigv4`, `minio`, `rust-s3`, `s3s`, `pg_escape`, `tracing-appender`, `camino`, `rustls-graviola`, `async-std`, `smol`). Scratch run with the 7 `plist` lines deleted, `serde_json::from_reader` sans `allow-invalid`, and the 5 `bollard` bans added exited `0` (`clippy2_exit=0`).

```toml
# clippy.toml:167 (drop allow-invalid), delete lines 170-176 (all 7 plist::* rows), append after line 182:
    { path = "serde_json::from_reader", replacement = "serde_path_to_error::deserialize", reason = "Decode errors name no field path" },
    ...
    { path = "bollard::Docker::connect_with_ssl_defaults", allow-invalid = true, reason = "Reads `DOCKER_HOST`, where the engine derives its Docker from this computer alone, use `zirbana_drivers::docker::reached`" },
    { path = "bollard::Docker::connect_with_socket_defaults", allow-invalid = true, reason = "Reads `DOCKER_HOST`, where the engine derives its Docker from this computer alone, use `zirbana_drivers::docker::reached`" },
    { path = "bollard::Docker::connect_with_named_pipe_defaults", allow-invalid = true, reason = "Reads `DOCKER_HOST`, where the engine derives its Docker from this computer alone, use `zirbana_drivers::docker::reached`" },
    { path = "bollard::Docker::connect_with_ssh_defaults", allow-invalid = true, reason = "Starts the system `ssh` program and reads `DOCKER_HOST`, where the engine drives its own `russh` transport" },
    { path = "bollard::Docker::connect_with_ssh", allow-invalid = true, reason = "Starts the system `ssh` program, where the engine drives its own `russh` transport" },
```
```toml
# deny.toml: append to [bans] deny # --- [REFUSED]
    { crate = "plist", reason = "quick-xml holds property lists, and plist pulls time" },
    { crate = "ring", reason = "aws-lc-rs is the one rustls provider, and ring pulls a second windows-sys" },
    { crate = "native-tls", reason = "rustls is the one TLS stack" },
    { crate = "rustls-graviola", reason = "graviola panics on x86_64 CPUs lacking adx/aes/avx2/bmi1/pclmulqdq" },
    { crate = "testcontainers", reason = "Turns on bollard's time feature" },
    { crate = "pgmq", reason = "Requires chrono and an excluded license; the engine runs pgmq as a PostgreSQL extension" },
    { crate = "object_store", reason = "rusty-s3 over hyper holds S3; object_store pulls chrono and reqwest" },
    { crate = "opendal", reason = "rusty-s3 over hyper holds S3" },
    { crate = "reqsign", reason = "rusty-s3 signs S3 and IAM requests" },
    { crate = "aws-sigv4", reason = "rusty-s3 signs S3 and IAM requests" },
    { crate = "minio", reason = "rusty-s3 over hyper holds S3" },
    { crate = "rust-s3", reason = "rusty-s3 over hyper holds S3" },
    { crate = "s3s", reason = "rusty-s3 over hyper holds S3" },
    { crate = "pg_escape", reason = "PostgreSQL format('%I'/'%L') quotes identifiers; pg_escape pulls a second rand" },
    { crate = "tracing-appender", reason = "Requires time" },
    { crate = "camino", reason = "No site writes non-UTF-8 paths into files" },
    { crate = "async-std", reason = "tokio is the one async runtime" },
    { crate = "smol", reason = "tokio is the one async runtime" },
```

### `F6` (`reduction`, `tooling`) — `Cargo.toml:42, 54, 63, 69, 73`, `crates/types/Cargo.toml:10`, `crates/{catalog,document,providers,types}/Cargo.toml`
Settles `dangling.md` 10.02, 10.05, 10.06 by scratch run (`cargo clippy --all-targets`, `clippy_exit=0` and `clippy2_exit=0`): `nutype` `"serde"` (`Cargo.toml:63`) and `bytesize` `"std"` (`Cargo.toml:73`) are completely unused, and `derive_more` `"from_str"` (`Cargo.toml:42`) is read by `zirbana-types` alone (`crates/types/src/identity.rs:86`), violating `STANDARD.md:116`. Two more workspace features violate `STANDARD.md:116`: `schemars` `features = ["derive"]` (`Cargo.toml:54`, where `xtask` only calls `schema_for!`), and `nonempty-collections` `features = ["serde"]` (`Cargo.toml:69`, where `executor`, `resolver`, `drivers`, `cli` never serialize `NEVec`).

```toml
# Cargo.toml:42, 54, 63, 69, 73
derive_more          = { version = "2.1.1", default-features = false, features = ["display"] }
schemars             = { version = "1.2.3", default-features = false }
nutype               = { version = "0.8.0", default-features = false, features = ["derive_unchecked"] }
nonempty-collections = { version = "1.4.0", default-features = false }
bytesize             = { version = "2.7.0", default-features = false }

# crates/types/Cargo.toml:10 (and add features = ["derive"] on schemars in catalog/document/providers/types, features = ["serde"] on nonempty-collections in catalog/document/store/types)
derive_more = { workspace = true, features = ["as_ref", "from_str"] }
```

### `F7` (`tooling`, `depth`) — `mise.toml:1-38`, 13 member `Cargo.toml`s
Four tooling gaps in `mise.toml`: (a) `mise.toml:1-7` pins runtimes only and pins none of the Cargo gate tools (`cargo-deny` drifted to `0.21.0` locally vs `0.22.1` on 2026-11-24; `cargo-mutants` `27.1.0` is absent, blocking `mutation.md` per `STANDARD.md` row [200]); (b) `uv = "0.13.9"` (`mise.toml:5`) lags `0.13.10` (2026-11-24, `GHSA-vjvj-3m3f-fgmm`, stronger `--locked` validation); (c) `mise.toml:28-37` enforces `pnpm-lock.yaml` (`--frozen-lockfile`) but never passes `--locked` to `cargo` or `uv run` (`astral-sh/uv @ e3e7c1eacb` sets `UV_LOCKED: 1` globally, `oxc-project/oxc @ b54b83c555` passes `--locked` in `.cargo/config.toml`); (d) running `cargo shear --check-test-targets --deny-warnings --locked` (as `oxc-project/oxc @ b54b83c555` `justfile:59` does) surfaced 24 warnings: 10 library crates lacking `[lib] test = false`, 13 lacking `doctest = false`, plus 1 false positive on `zirbana-worker` caused by `#[cfg_attr(all(test, dylint_lib = "rasm_lints"), ...)]` at `crates/worker/src/decisions.rs:163, 173`. Note: `cargo-mutants` v27.1.0 ships no `aarch64-apple-darwin` GitHub asset (`gh api repos/sourcefrog/cargo-mutants/releases/latest`), so it pins via `cargo:` while `cargo-deny`, `cargo-nextest`, `cargo-insta` use `mise`'s built-in `aqua:` registry (`mise registry` verified).

```toml
# mise.toml:1-15
[tools]
node                       = "26.13.1"
pnpm                       = "12.23.0"
python                     = "3.15.2"
uv                         = "0.13.10"
dotnet                     = "11.0.100"
zig                        = "0.17.1"
cargo-deny                 = "0.22.1"
cargo-nextest              = "0.9.152"
cargo-insta                = "1.49.0"
"github:Boshen/cargo-shear" = "1.14.1"
"cargo:cargo-dylint"       = "6.4.0"
"cargo:dylint-link"        = "6.4.0"
"cargo:cargo-mutants"      = "27.1.0"
```
Add `test = false` and `doctest = false` under `[lib]` in `crates/{catalog,codegen,document,drivers,executor,planner,providers,resolver,store,types}/Cargo.toml`, `doctest = false` in `xtask/Cargo.toml`, `tests/Cargo.toml`, and `crates/worker/Cargo.toml`, pass `--locked` on every `cargo` and `uv` gate command, and split `[tasks.gate]` into parallel `depends = ["gate:fmt", "gate:clippy", "gate:dylint", "gate:doc", "gate:deny", "gate:shear", "gate:xtask", "gate:ts", "gate:py", "gate:stable", "gate:test"]`. *Caveat*: `cargo-shear 1.14.1` misreads `cfg_attr(all(test, ...))` in `crates/worker/src/decisions.rs`, so omit `--check-test-targets` on `-p zirbana-worker` (or pass `--exclude zirbana-worker` to the `--check-test-targets` pass) until upstream fixes it.

### `F8` (`fault`, `tooling`) — `packages/python/zirbana/pyproject.toml`, `packages/python/zirbana/tests/test_fixtures.py:38, 71`, `mise.toml:35`
`test_fixtures.py:71` runs `ty` only on `PACKAGE / "python"` and `tests/fixtures/*/backend.py`, skipping `test_fixtures.py` itself — running `ty check --error-on-warning tests/test_fixtures.py` fails immediately at `tests/test_fixtures.py:38:29: error[not-subscriptable] Cannot subscript object of type 'object'`. Meanwhile `ruff` (`0.17.6` newest; `0.17.5` installed) never runs in the gate (`definition.py:21` fails `BLE001`, generated `_generated/*.py` fail `I001` + `PLR0402`, `.claude/tools/align.py` fails 40+ rules), and `pyproject.toml` lacks pytest 9.2.0's native `[tool.pytest] strict = true` and `[tool.ty]` config (`astral-sh/uv @ e3e7c1eacb` `check-lint.yml` runs `ruff check .` and `uv check`).

```toml
# packages/python/zirbana/pyproject.toml
[dependency-groups]
dev = ["pytest>=9.2.0", "ruff>=0.17.6", "ty>=0.0.109"]

[tool.pytest]
strict = true

[tool.ruff]
line-length = 200
target-version = "py315"
exclude = ["python/zirbana/_generated"]
```
Run `uv check --locked --directory packages/python/zirbana` (covers `python/` and `tests/test_fixtures.py` after typing `_defined`'s JSON return in `test_fixtures.py:19`), `uv run --locked --directory packages/python/zirbana ruff check .`, and `uv run --locked --directory packages/python/zirbana pytest`.

### `F9` (`fault`, `tooling`) — `packages/javascript/zirbana/tsconfig.json`, `tests/fixtures/tsconfig.json`, `packages/javascript/zirbana/src/definition.ts:45`
`packages/javascript/zirbana/tsconfig.json` lacks TypeScript 7.1 strictness flags that either catch real bugs or enable TS 7 parallel `.d.ts` emit: running `tsc 7.1.0-beta --noEmit --noUncheckedIndexedAccess` fails with 2 errors at `definition.ts:45` (`definition: string | undefined` passed unchecked to `resolve()`), while `--isolatedDeclarations`, `--noImplicitOverride`, `--noPropertyAccessFromIndexSignature`, and `--noFallthroughCasesInSwitch` all pass today with `0` errors. Also zero JS/TS linter/formatter runs in the gate (compare `oxc-project/oxc @ b54b83c555` running `oxlint`/`oxfmt` and `biomejs/biome @ caaa90bc83` running `biome`).

```json
// packages/javascript/zirbana/tsconfig.json: add under compilerOptions (plus exactOptionalPropertyTypes once row [156]'s generator fix lands)
    "isolatedDeclarations": true,
    "noUncheckedIndexedAccess": true,
    "noImplicitOverride": true,
    "noPropertyAccessFromIndexSignature": true,
    "noFallthroughCasesInSwitch": true
```
```ts
// packages/javascript/zirbana/src/definition.ts:38-45 (guard undefined argv element)
const definition = process.argv.at(-1);
if (definition === undefined) { failed('no definition path passed'); } else try { ... }
```

### `F10` (`tooling`, `depth`) — `tests/src/metrics.rs:119-165`
Against `STANDARD.md:33` ("A rule with no check is no rule"), five stated rules have no check at `fcb727a`:
1. `STANDARD.md:116` (`default-features = false` on every `[workspace.dependencies]` row): unchecked (`cargo-deny`'s `external-default-features` fails on transitive crates — see `R3`).
2. `STANDARD.md:52` (rule [07]): `pure_crates_reach_no_crate_that_does_io` inspects crate edges only (with drifted `EFFECTS` from `guidance-and-repository.md` row 15), so any pure crate can call `jiff::Timestamp::now()`, `std::net::*`, or `std::process::Command` unchecked (`crates/types` through `crates/planner` all link `jiff` and `std`).
3. `STANDARD.md:57` (rule [12]): files past 400 lines are uncounted in `Counts` (`metrics.rs:17-30` tracks `wide_lines` >150 and `long_functions` >60 only).
4. `ARCHITECTURE.md:537` (`build.rs` only for `napi-build` and C header) and `ARCHITECTURE.md:217, 538` (generated dirs marked `linguist-generated` in `.gitattributes`): unchecked.
5. `ARCHITECTURE.md:464-511`: removing dead wrappers from `deny.toml:37-38` (`F2`) requires asserting in `tests/src/metrics.rs` that no workspace crate depends on `xtask` and no engine crate reaches `zirbana-worker` (or vice versa).

Add three targeted tests in `tests/src/metrics.rs`: `workspace_dependencies_disable_default_features` (parsing root `Cargo.toml` `[workspace.dependencies]`), `pure_crates_call_no_clock_network_or_process` (extending `syn::Visit` over pure crates' `src/` to reject `Timestamp::now`, `std::net`, `std::process`, `std::io::stdin/stdout/stderr`), and `workspace_graph_isolates_xtask_and_worker_and_forbids_build_scripts` (using `cargo_metadata` already linked by `zirbana-tests`), plus `long_files: usize` (>400 lines) in `Counts`.

### `F11` (`fault`, `tooling`) — `.config/nextest.toml:1-54`
Extends `guidance-and-repository.md` row 7 and `dangling.md` 10.03: `live-tests/tests/local_runs_unchanged.rs` starts a Lima guest (`lima` + `launchctl`) yet `.config/nextest.toml:30-33` omits `test-group = "lima"` (racing with `guest_starts_under_its_home` and `lima_alone_runs_docker`) and still comments Colima; `live-tests/tests/systemd_limits_hold.rs` builds two Dockerfiles (`apt.Dockerfile`, `dnf.Dockerfile`, identical to `systemd_keeps_a_unit.rs`) yet has no override (capped at 180s default instead of 20m). Adding `[profile.live]` (as `astral-sh/uv @ e3e7c1eacb` layers `[profile.ci]` over `[profile.default]`) eliminates 6 repeated `slow-timeout`/`success-output` lines and drops `--ignore-default-filter`.

```toml
# .config/nextest.toml: replace lines 10-50 with [profile.live] + 3 minimal overrides
[profile.live]
default-filter = "package(zirbana-live-tests)"
slow-timeout   = { period = "120s", terminate-after = 10 }
success-output = "immediate"

[[profile.live.overrides]]
filter     = "binary_id(zirbana-live-tests::guest_starts_under_its_home) | binary_id(zirbana-live-tests::lima_alone_runs_docker) | binary_id(zirbana-live-tests::local_runs_unchanged)"
test-group = "lima"

[[profile.live.overrides]]
filter     = "binary_id(zirbana-live-tests::tend_sweeps_this_computer) | binary_id(zirbana-live-tests::session_outlives_its_caller)"
test-group = "sweep"

[[profile.live.overrides]]
filter     = "binary_id(zirbana-live-tests::postgres_image_holds_its_extensions) | binary_id(zirbana-live-tests::member_image_reaches_one_digest)"
test-group = "image"
```

### `F12` (`tooling`, `depth`) — `Cargo.toml:181-311`
`Cargo.toml` omits three Clippy `0.1.102` restriction lints (`clippy-driver -W help`) matching stated rules (and enabled in `oxc-project/oxc @ b54b83c555` `Cargo.toml`): `filetype_is_file` (same symlink hazard as `clippy.toml:136` `Path::is_file`), `unnecessary_safety_comment` (pairs with `Cargo.toml:197` `undocumented_unsafe_blocks`), and `rest_pattern_accessible_field` (Clippy's built-in counterpart to Rasm's `rest_pattern_workspace_field`).

```toml
# Cargo.toml under [workspace.lints.clippy]
filetype_is_file              = "deny" # `FileType::is_file` returns false for symlinks to files
rest_pattern_accessible_field = "deny" # `..` skipping accessible fields hides new fields added to structs
unnecessary_safety_comment    = "deny" # `// SAFETY:` comments on safe code stay aligned with `undocumented_unsafe_blocks`
```
*Caveat*: clean pass across workspace unverified (see `Unverified:` below).

### `F13` (`tooling`, `depth`) — `mise.toml` (installed tools never run: `shellcheck`, `shfmt`, `tombi`, `hk`)
`shellcheck`, `shfmt 3.14.1`, `tombi 1.11.3` (used by `biomejs/biome @ caaa90bc83`), and `hk 2.13.0` (`2.14.0` newest, adding `recheck_after_fix` and `keep_sorted`) are already installed on this machine and never run by the gate: `shellcheck -s bash -S style` caught `SC2164` at `.claude/tools/sol.sh:7` (compare `astral-sh/uv @ e3e7c1eacb` `check-lint.yml` `shellcheck` job), and `tombi lint` caught table-ordering warnings at `tests/Cargo.toml:1, 40` plus template-file noise at `live-tests/tests/engine_binary_arrives/uv/pyproject.toml:7`. Pin `shellcheck`, `shfmt`, `tombi`, `hk` in `mise.toml` (`mise registry` verified all 4) and add `shellcheck -s bash -S style .claude/tools/*.sh` and `tombi lint` (with a 2-line `tombi.toml` excluding `live-tests/tests/engine_binary_arrives/uv/pyproject.toml`) to the gate.

---

### Refused Candidates

| ID | Candidate | Fact Against |
| :-: | :-- | :-- |
| `R1` | Adding `unused_dependencies` / `unused_workspace_dependencies` explicitly to `[workspace.lints.cargo]` (`guidance-and-repository.md` row 17) | `rust-lang/cargo` `doc/book/src/reference/lints.md`: both are warn-by-default members of `cargo::default`, already denied by `Cargo.toml:329`. |
| `R2` | Changing `deny.toml:24` `std-replacements = {}` to set `ignore-rust-version = "workspace"` | Scratch crate (`once_cell 1.21.4`, edition 2024, no `rust-version`): `std-replacements = {}` already rejected it (`error[replaced-in-std]`, exit 2). |
| `R3` | Setting `external-default-features = "deny"` in `deny.toml` to hold `STANDARD.md:116` | Scratch run on `fcb727a`: applies to all transitive external crates (`aho-corasick`, `anstyle`, `base64`, `bytes`, `zeroize`, …), failing `bans FAILED`. |
| `R4` | Replacing `-Zthreads=0` with `--jobs-frontend=0` in `.cargo/config.toml:5` | `rustc 1.102.0-nightly --jobs-frontend=0 --version` failed (`error: the -Z unstable-options flag must also be passed to enable the flag jobs-frontend`); `-Zthreads=0` emits no warning. |
| `R5` | Removing `DYLINT_RUSTFLAGS` (`.cargo/config.toml:9`) or `build.fingerprint`/`[unstable]` (`.cargo/config.toml:6, 11-14`) | `Rasm/tools/dylint/lib.rs:463, 573, 584-585, 615` (`FormatArgsCollector`) requires `-Zflatten-format-args=no`; `rust-lang/cargo` `doc/book/src/reference/unstable.md:619-641` requires both keys; `cargo +stable` emits 25 warnings without `mise.toml:36`'s override (verified). |
| `R6` | Removing `tsconfig.json:8` `resolveJsonModule` or `pnpm-workspace.yaml:3-4` `minimumReleaseAgeExclude` | `packages/javascript/zirbana/src/kernel.ts:3` imports `../package.json`; `@types/node@26.6.7` published `2026-11-24T19:34:51.845Z` (within pnpm 12's 24h `minimumReleaseAge`). |
| `R7` | Adding `[registry] global-min-publish-age` (`biomejs/biome`) or moving `typescript` to `7.1.0-dev.*` | `global-min-publish-age` contradicts `BRIEF.md` §09 ("newest only"); `7.1.0-beta` is the pinned prerelease (`ARCHITECTURE.md:560`), whereas `7.1.0-dev.*` churns daily. |
| `R8` | Removing deprecated keys from `rustfmt.toml`, `clippy.toml`, `[workspace.lints.rust]`, or fixing `check.sh:45` `-E` | Verified all 17 `rustfmt.toml` keys (`rustfmt --unstable-features --help=config`), 19 `clippy.toml` keys (`rust-clippy/clippy_config/src/conf.rs` + `clippy-driver -W help`), and 23 `rustc` lints (`rustc -W help`): zero renamed/removed; `cargo nextest list -p zirbana-live-tests -E 'not test(metrics_match_their_snapshot)'` returned `0` (nextest intersects `-E` with `default-filter`). |

---

## 2. Grouped by Consumer Set

1. **Gate, bans, and workspace manifests (`mise.toml`, `deny.toml`, `clippy.toml`, `Cargo.toml`, member `Cargo.toml`s, `tests/src/metrics.rs`)**: `F1` (`mise.toml`), `F2`, `F5`, `F6`, `F7`, `F10`, `F12`, `F13` — one workspace check + `cargo deny check -D warnings` + `cargo shear --locked` + `cargo insta test` rebuilds and verifies the entire group.
2. **Agent scripts and IDE/CLI configs (`.claude/tools/*`, `.claude/settings.json`, `.codex/config.toml`)**: `F1` (`verify.sh`), `F3`, `F4` — zero Cargo rebuild; verified by `shellcheck -s bash -S style .claude/tools/*.sh`, `codex exec --strict-config`, and one `verify.sh` dry run.
3. **Live-test runner (`.config/nextest.toml`)**: `F11` — verified by `cargo nextest list -P live` and `cargo nextest list --workspace`.
4. **Language packages (`packages/python/zirbana/*`, `packages/javascript/zirbana/*`, `tests/fixtures/tsconfig.json`)**: `F8`, `F9` — verified by `pnpm exec tsc --build tests/fixtures`, `uv check --locked`, `ruff check`, and `pytest`.

---

## Closing Summary

- **What changed and why**: Read-only investigation at `fcb727a`; no repository file was edited. Alternatives tried and refused (`R1`–`R8`) failed on upstream source semantics, transitive dependency graphs, unstable flag constraints, or `BRIEF.md` §09.
- **Breaks before and after**: None (read-only audit; scratch verification runs only).
- **Decisions and `docs/STANDARD.md` section 08 rows changed or closed**:
  - No `docs/DESIGN.md` decision amended.
  - Closes `docs/STANDARD.md` row `[171]` (superseded by `F2` + `F10` removing dead wrappers and enforcing `zirbana-worker`/`xtask` isolation in `tests/src/metrics.rs`).
  - Updates `docs/STANDARD.md` row `[156]` (append to its gate sentence): `cargo insta test --workspace --test-runner nextest --check --unreferenced reject --require-full-match --disable-nextest-doctest -- --locked` (removing `INSTA_UPDATE=always` from `.claude/tools/verify.sh:22`, which `--check` overrides), `cargo shear --locked` (and `--check-test-targets` excluding `zirbana-worker`), `--locked` on `uv run` and `cargo`, and dropping `--all-features`.
  - Updates `docs/STANDARD.md` row `[200]`: the `tooling` facet report (`investigate-tooling` at `fcb727a`) found the seven `plist` bans (`F5`) and pinned `cargo-mutants` `27.1.0` via `"cargo:cargo-mutants"` in `mise.toml` (`F7`).
- **Spec lines contradicted**:
  - `docs/STANDARD.md:33` ("A rule with no check is no rule") vs unchecked rules `STANDARD.md:52, 57, 116, 117` and `ARCHITECTURE.md:217, 537` (`F5`, `F6`, `F10`).
  - `docs/STANDARD.md:34, 37` ("a review reads the change as a number"; "never apart from it") vs `.claude/tools/verify.sh:22` unconditionally running `INSTA_UPDATE=always` (`F1`).
  - `docs/STANDARD.md:116` ("a member states on its own row a feature it alone reads") vs `Cargo.toml:42, 54, 63, 69, 73` (`F6`).
  - `docs/STANDARD.md:117` ("refused in `deny.toml` when its first owner enters") vs missing refused crates in `deny.toml:41-59` (`F5`).
  - `docs/ARCHITECTURE.md:459` (committed lockfiles checked) vs `mise.toml:28-37` omitting `--locked` on `cargo` and `uv` (`F7`).
- **Unverified:**
  - `Unverified:` whether adding `filetype_is_file`, `rest_pattern_accessible_field`, and `unnecessary_safety_comment` (`F12`) fires on existing code at `fcb727a`, settled by adding those three lines to `Cargo.toml` in a scratch export and running `cargo clippy --workspace --all-targets`.
  - `Unverified:` whether removing `"derive"` from workspace `schemars` (`Cargo.toml:54`) and `"serde"` from workspace `nonempty-collections` (`Cargo.toml:69`) (`F6`, moving each to the listed members) compiles cleanly across every member and `live-tests`, settled by applying those edits in a scratch export and running `cargo check --workspace --all-targets`.
  - `Unverified:` whether `mise install` resolves `"github:Boshen/cargo-shear" = "1.14.1"` and `"cargo:cargo-mutants" = "27.1.0"` (`F7`) cleanly on macOS arm64 and Linux x86_64/arm64, settled by `mise install` in a scratch folder holding that `mise.toml`.
  - `Unverified:` whether `codex exec --strict-config` accepts `.codex/config.toml` after `F4` with zero unrecognized-field errors on `codex-cli 0.171.0-alpha.13.2`, settled by `codex exec --ephemeral --strict-config --cd <scratch> --sandbox read-only "reply ok"`.

