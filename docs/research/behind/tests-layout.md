BASE: 59572a0

## Standing Unlanded `docs/research/behind/` Findings on `tests`

No prose repeated; these findings in `docs/research/behind/` still stand unlanded at `59572a0`:
- [guidance-and-repository.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/guidance-and-repository.md) rows 2, 4–7, 15–16, 22 & [structure.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/structure.md) F13–F14: gate fixes (`dylint --all-targets`, `cargo insta test --workspace --test-runner nextest --check --unreferenced reject`, `cargo shear`, drop `--all-features`; [STANDARD.md](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L217-L219) rows `[153]`, `[156]`); fold `crates/codegen/tests/builders.rs` and `xtask/tests/check.rs` + `xtask/src/main.rs:27-53` into `tests/src/`; add `[lib] test = false` on 11 lib crates; consolidate 20 `live-tests/tests/*.rs` into 1 binary; prune `lima_alone_runs_docker.rs`; delete `tests/ahead/.ignore`; deduplicate `.config/nextest.toml` overrides & add `[profile.live]`; share `systemd_*/*.Dockerfile`.
- [tests-xtask-metrics-session.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/tests-xtask-metrics-session.md) F01–F08: `metrics.rs` stale `EFFECTS` and helper self-tests, `xtask/tests/check.rs` cleanups, `.config/nextest.toml` `[profile.ci]`/`[profile.live]` + `.config/insta.yaml` + `rstest` `#[files]`/`#[fixture]`.
- [dangling.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/dangling.md) §9–§10 (esp. 9.03 moving 5 non-Docker Unix-socket tests out of `live-tests/tests/docker_answers_at_the_named_version.rs`, 9.18 duplicate `Domain` tests).
- [mutation-store.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/mutation-store.md) (16 survivors in `crates/store`; `updated` untested by `tests/src/store.rs`) & [STANDARD.md](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L249) row `[200]` (`cargo-mutants` not installed).

---

## Ranked Findings

### `F1` — `tooling` — [mise.toml](file:///Users/bardiasamiee/Developer/zirbana/mise.toml#L1-L38), [.claude/tools/verify.sh](file:///Users/bardiasamiee/Developer/zirbana/.claude/tools/verify.sh#L23), [.claude/briefs/common.md](file:///Users/bardiasamiee/Developer/zirbana/.claude/briefs/common.md#L44), [.claude/briefs/mutation.md](file:///Users/bardiasamiee/Developer/zirbana/.claude/briefs/mutation.md#L10-L16)
Hand-kept Rust break lists (`BREAKS`, `breaks.tsv`, and the 64 hand-edited mutants in `mutation-store.md`) survive because `cargo-mutants` (newest stable `27.1.0`, read at `sourcefrog/cargo-mutants@6c720ae82a` `NEWS.md` & `src/config.rs:35-115`: supports `NonZero<T>`, `--in-diff`, `--test-tool nextest`, and `.cargo/mutants.toml`) is absent from `mise.toml` with no `.cargo/mutants.toml`; separately, `.claude/tools/verify.sh:23` sets `INSTA_UPDATE=always mise run gate`, silently overwriting snapshots on every verification run, contradicting [STANDARD.md](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L32) ("written by running the metrics test under `INSTA_UPDATE=always` in the commit that causes it, never apart from it") and defeating `behind` row 2's `--check`.

**Change**:
1. Add `"cargo:cargo-mutants" = "27.1.0"` to [mise.toml](file:///Users/bardiasamiee/Developer/zirbana/mise.toml#L1-L8) `[tools]` and a `[tasks.mutate]` task:
```toml
[tools]
"cargo:cargo-mutants" = "27.1.0"

[tasks.mutate]
description = "Run cargo-mutants against changes since HEAD~1 (or pass --file / --package)"
run = "cargo mutants --in-diff <(git diff HEAD~1)"
```
2. Create `.cargo/mutants.toml`:
```toml
test_tool = "nextest"
test_package = ["zirbana-tests", "zirbana-worker", "zirbana-cli"]
exclude_globs = ["live-tests/**", "tests/**", "xtask/**"]
additional_cargo_test_args = ["-E", "not test(metrics_match_their_snapshot)"]
```
3. In [.claude/tools/verify.sh](file:///Users/bardiasamiee/Developer/zirbana/.claude/tools/verify.sh#L22-L23), remove `INSTA_UPDATE=always` from the default gate line (update snapshots only when `WRITE=1` or explicitly requested):
```bash
if [ -n "${WRITE:-}" ]; then cargo xtask write > write.log 2>&1 || { tail -20 write.log; echo "gate exit=write-failed"; exit 1; }; fi
mise run gate > gate.log 2>&1; code=$?
```
4. Amend `.claude/briefs/common.md:44` and `.claude/briefs/mutation.md:10-16` to run `cargo mutants --in-place --package <p> --file <path>` for Rust crates and restrict manual `BREAKS`/`breaks.tsv` to live-guest, TypeScript, Python, and non-Rust boundaries `cargo-mutants` cannot reach.

---

### `F2` — `fault` — [live-tests/tests/store_keeps_a_record.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/store_keeps_a_record.rs#L76-L160), [live-tests/tests/guest_starts_under_its_home.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/guest_starts_under_its_home.rs#L74-L189), [live-tests/tests/docker_installs_on_linux.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/docker_installs_on_linux.rs#L60-L71), [live-tests/tests/docker_answers_at_the_named_version.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/docker_answers_at_the_named_version.rs#L240-L258)
Sixteen local-filesystem, `flock`, Unix-socket, and shell-stub cases needing no Docker, no Lima, and no network live in `zirbana-live-tests` (skipped by [.config/nextest.toml](file:///Users/bardiasamiee/Developer/zirbana/.config/nextest.toml#L6) `not package(zirbana-live-tests)`), leaving `crates/store/src/file.rs::updated` (the root cause of `mutation-store.md`'s 16 survivors), `crates/drivers/src/docker/guest.rs::{locked,observed,carried}`, and `crates/drivers/src/docker/install.rs::accessed` (`Stopped`) unexecuted by `mise run gate`; additionally, `store_keeps_a_record.rs:141-160` starts Docker solely to pass a volume name string into pure `drawn()`, `:102-138` abuses `#[ignore]` child-re-exec + a 2 s `thread::sleep` to test `flock`, `guest_starts_under_its_home.rs:75-93` sleeps 3.2 s for `flock`, and `docker_answers_at_the_named_version.rs:240-258` sleeps 2 s for a silent-socket timeout.

**Change**:
1. Move `a_record_is_written_at_mode_0600_by_rename_and_read_back`, `a_missing_file_reads_as_the_empty_record`, and a barrier-synchronized in-process `flock` contention test (two `updated()` calls on separate threads/tasks using a `std::sync::Barrier` + `50ms` probe, no `#[ignore]` child re-exec, no 2 s sleep) plus a local-volume refusal case (`drawn` with `BTreeSet::from([VOLUME])` through `updated` proving no file is written on refusal) into [tests/src/store.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/store.rs) (`tests/Cargo.toml` already links `zirbana-store`, `tempfile`, `fs-err`, `rand`), and **delete** `live-tests/tests/store_keeps_a_record.rs` (4 live tests → 0).
2. Create `crates/drivers/tests/local/main.rs` (keeping `deny.toml:35` intact so `zirbana-tests` does not link `bollard`/`hyper`) and move into it:
   - `guest_starts_under_its_home.rs:74-189` (10 cases across 6 functions), replacing `:81`'s `3s` sleep with `50ms` and `:88`'s `200ms` with a readiness channel + `20ms` yield;
   - `docker_installs_on_linux.rs:60-71` (`a_socket_with_no_daemon_names_the_command_that_starts_docker`);
   - `dangling.md` 9.03's 5 local Unix-socket tests from `docker_answers_at_the_named_version.rs`, lowering `:243`'s `.with_timeout(Duration::from_secs(2))` to `Duration::from_millis(50)` (`:247` outer timeout `Duration::from_secs(1)`).
   Add `[dev-dependencies]` (`rstest`, `tempfile`, `tokio = { features = ["macros", "net", "rt", "time"] }`) to `crates/drivers/Cargo.toml`.

*Caveat*: `tests/src/store.rs` calling `updated` requires a runtime only because `crates/store/src/file.rs::updated` is `async fn` using `fs_err::tokio` + `tokio::task::spawn_blocking`. If `F3` removes `tokio` from `tests/Cargo.toml`, place the 4 async `updated` file-IO tests in `crates/store/tests/file.rs` (already has `tokio` in `crates/store/Cargo.toml`), keeping `tests/Cargo.toml` completely `tokio`-free.

---

### `F3` — `reduction` — [tests/Cargo.toml](file:///Users/bardiasamiee/Developer/zirbana/tests/Cargo.toml#L27), [tests/src/executor.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/executor.rs#L35-L139)
`tests/Cargo.toml:27` pulls `tokio` (`features = ["macros", "rt"]`) and `tokio-macros` into `zirbana-tests` solely for 3 `#[tokio::test]` functions (11 cases) in `tests/src/executor.rs` whose only runtime call is `tokio::task::yield_now().await` (`:40`) over pure `futures::stream::buffer_unordered` (`crates/executor/src/lib.rs:16`).

**Change**:
In [tests/Cargo.toml](file:///Users/bardiasamiee/Developer/zirbana/tests/Cargo.toml#L27), replace `tokio = { workspace = true, features = ["macros", "rt"] }` with `futures = { workspace = true, features = ["executor"] }` (`futures-executor 0.3.34` is already in `Cargo.lock` with zero new crates). In [tests/src/executor.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/executor.rs#L35-L58), replace `tokio::task::yield_now().await` and `#[tokio::test]` with a 4-line poll-once future and `futures::executor::block_on`:
```rust
fn yield_once() -> impl Future<Output = ()> {
    let mut yielded = false;
    core::future::poll_fn(move |cx| if core::mem::replace(&mut yielded, true) { Poll::Ready(()) } else { cx.waker().wake_by_ref(); Poll::Pending })
}
```
Call `futures::executor::block_on(applying(...))` from plain `#[rstest]` / `#[test]` functions. (Together with placing `F2`'s async `store::updated` file tests in `crates/store/tests/file.rs`, `zirbana-tests` drops `tokio` completely.)

---

### `F4` — `cost` — [tests/src/access.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/access.rs#L111-L123)
`crates/planner/src/access.rs:98` delegates POSIX shell quoting directly to `shlex::bytes::try_join` (`shlex 2.0.1`), yet `tests/src/access.rs:111-123` executes a 256-case `proptest!` that forks `/bin/sh -c` 256 times on every gate run, testing `shlex`'s own quoting engine while `:78-88` already executes `/bin/sh -c` over quotes, spaces, newlines, `$HOME`, backticks, backslashes, `*`, and empty words.

**Change**:
Delete `tests/src/access.rs:111-123` (`every_word_reaches_its_program_whole_through_the_shell_sg_starts`) and its `proptest` imports, keeping `:78-88` as the single shell-exec smoke test of `regrouped` prepending `exec` under `sg docker -c`.

---

### `F5` — `cost` — [crates/cli/tests/session.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/session.rs#L88-L112), [session.rs:159,294-332,366-403](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/session.rs#L294-L403), [crates/cli/tests/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/plan.rs#L38-L97), [crates/cli/tests/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/emit.rs#L57-L75)
The CLI integration tests repeatedly spawn full daemons, Node processes, and multi-second real-time waits for pure parsing, validation, and independent fixtures:
- `session.rs:88-112` forks 12 `zirbana session serve` daemons + Unix sockets to test pure JSON-RPC 2.0 line parsing (`crates/cli/src/commands/session.rs:143-155`), and `:366-403` forks 6 `attach` processes with a 50 ms polling loop (`:387-393`) to test pure response decoding (`commands/session.rs:257-305`).
- `session.rs:294-332` blocks the gate for **12+ wall-clock seconds** (`10s` hardcoded removal grace + `2s` `read_timeout`), and `:159` sleeps `200ms` unconditionally.
- `plan.rs:38-97` spawns `zirbana` + Node 14 times (`ran()` writes `backend.ts` into 2 `TempDir`s per row), including 4 rows (`:89-92`) rejected in `clap`/`EnvFilter` before `backend.ts` is ever read and 5 rows (`:39-43`) duplicating resolver refusal already covered by `tests/src/resolver.rs`.
- `emit.rs:57-75` runs **48 sequential `zirbana emit` subprocesses** (24 folders × `{node, python3}`) inside one `#[test]`, preventing nextest parallelism across cores and hiding individual fixture failures behind one giant tuple diff.

**Change**:
1. In `crates/cli/tests/session.rs`:
   - Send the 12 JSON-RPC 2.0 lines (`:88-112`) over **one** `served()` process/connection (opening a fresh connection only for the `>1 MiB` frame case), cutting 12 daemon spawns → 1.
   - Add a hidden `--grace <duration>` flag (default `10s`, `#[arg(long, hide = true, default_value = "10s")]`) on `session serve` so `hold_of_a_label_whose_removal_runs_is_answered_once_it_ends` (`:294-332`) runs with `--grace 50ms` and `100ms` `read_timeout` (12 s → ~0.2 s).
   - Keep only 2 `attach` binary cases in `:366-403` (malformed response + close-while-held) and test `decoded()` (`commands/session.rs:257-305`) directly if extracted to a thin `pub(crate)` helper or `zirbana_cli` lib module (or keep 1 stub listener serving all 5 bad-response cases sequentially without sleeping 50 ms per poll).
2. In `crates/cli/tests/plan.rs`: cut `:39-43` to 2 rows (`plan`, `apply`), keep 1 `ZIRBANA_LOG` invalid-filter binary test (`:92`), and drop `:89-91` (pure `clap` parsing, see `F7`).
3. In `crates/cli/tests/emit.rs:57-75`, split the 48-process loop with `rstest` `#[files]` (already used in `tests/src/supervisor.rs:161,169`):
```rust
#[rstest]
fn fixture_definition_prints_its_golden_document(
    #[files("../../tests/fixtures/*/document.json")] golden_path: PathBuf,
    #[values("backend.ts", "backend.py")] file: &str,
) -> io::Result<()> {
    let case = golden_path.parent().ok_or(io::ErrorKind::NotFound)?;
    let root = folder(&[(file, &fs_err::read_to_string(case.join(file))?)])?;
    let golden: Value = serde_json::from_str(&fs_err::read_to_string(&golden_path)?.replace("<version>", VERSION))?;
    assert_eq!(printed(&engine(root.path(), &["emit"])?.output()?), (Ok(ExitCode::Ok), String::new(), Some(golden)), "{} ({file})", case.display());
    Ok(())
}
```
Nextest now runs all 48 fixture executions in parallel across CPU cores and reports each fixture/language failure individually.

---

### `F6` — `cost` — [crates/codegen/tests/builders.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/codegen/tests/builders.rs#L34-L141), [packages/python/zirbana/tests/test_fixtures.py](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/tests/test_fixtures.py#L122-L145)
Every gate run spawns **~78 cold subprocess compiler/typechecker invocations** in `crates/codegen/tests/builders.rs` (~38 `node` + `tsc` and ~40 `uv run python -I` + `python -m ty check`, where `uv run` re-resolves the venv lock on every single call despite `crates/cli/tests/emit.rs:41` invoking `.venv/bin/python3` directly), plus **13 separate `python -m ty check` subprocesses** in `test_fixtures.py:122-145` for 13 two-line negative declarations. Verified locally against `.venv/bin/ty 0.0.109`: passing multiple files to one `ty check --error-on-warning --output-format concise` call emits one `path:line:col: error[rule]` line per offending file and exits 1.

**Change**:
1. In `packages/python/zirbana/tests/test_fixtures.py:122-145`, batch all 13 negative declarations into one module-scoped fixture invoking `_checked(*files)` once (13 `ty` spawns → 1):
```python
@pytest.fixture(scope="module")
def ty_refusals(tmp_path_factory: pytest.TempPathFactory) -> dict[str, set[tuple[str, str]]]:
    root = tmp_path_factory.mktemp("refusals")
    paths = []
    for name, declaration, _ in REFUSED_DECLARATIONS:
        path = root / f"{name}.py"
        path.write_text(declaration)
        paths.append(path)
    checked = _checked(*paths)
    assert (checked.returncode, checked.stderr) == (1, ""), checked.stdout
    by_file: dict[str, set[tuple[str, str]]] = {}
    for line in checked.stdout.splitlines():
        if ": error[" in line:
            file_part, line_no, rest = line.split(":", 2)
            by_file.setdefault(Path(file_part).stem, set()).add((line_no, rest.split("error[", 1)[1].split("]", 1)[0]))
    return by_file
```
2. In `crates/codegen/tests/builders.rs:69-103`:
   - Invoke `concat!(env!("CARGO_MANIFEST_DIR"), "/../../.venv/bin/python3")` directly instead of `uv run python` (eliminating ~40 `uv` lock/env startups, matching `crates/cli/tests/emit.rs:41`);
   - In `TYPESCRIPT` (`:34-67`), pass `tsc` through a single persistent worker or batch per-case `good.ts` + `wrong.ts` into one `tsc --project` run (a valid `good.ts` plus erroring `wrong.ts` reports zero diagnostics on `good.ts` and exact line numbers on `wrong.ts` in one `tsc` invocation, halving `tsc` and `ty` starts from ~78 → ~42 with zero semantic loss).

---

### `F7` — `reduction` — [tests/src/vendors.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/vendors.rs#L214-L359), [vendors.rs:433-450,488-495](file:///Users/bardiasamiee/Developer/zirbana/tests/src/vendors.rs#L433-L495), [tests/src/local.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/local.rs#L240-L324), [tests/src/docker.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/docker.rs#L323-L332), [docker.rs:369-386,1169-1181](file:///Users/bardiasamiee/Developer/zirbana/tests/src/docker.rs#L369-L386), [crates/worker/tests/decisions.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/worker/tests/decisions.rs#L63-L99), [tests/src/environments.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/environments.rs#L1224-L1227), [tests/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/supervisor.rs#L219-L249), [crates/cli/tests/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/emit.rs#L456-L477), [crates/cli/tests/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/plan.rs#L89-L91), [xtask/tests/check.rs](file:///Users/bardiasamiee/Developer/zirbana/xtask/tests/check.rs#L240-L259)
Ten suites directly test third-party crates' own parsers, derives, and serializers rather than Zirbana's rules:
- `tests/src/vendors.rs:433-450` (1,280 full JSON parses) tests `#[derive(Deserialize)]` reading `String` fields unchanged on `hetzner::Server`, `backblaze::B2`, `cloudflare::R2`, `doppler::Project` (`crates/providers/src/{hetzner,backblaze,cloudflare,doppler}.rs`); `:488-495` (512 parses) tests derived enum rejection on `github::{Visibility,Merge}` (`Word<T>` in `crates/types/src/tagged.rs:105-123` only blocks non-string/non-u64 such as `{"public": null}`); `:214-359` repeats ~80 rows of `#[serde(deny_unknown_fields)]`, wrong-type, and casing checks per vendor field.
- `tests/src/local.rs:240-252,270-273` tests `jiff::Span`'s parser grammar (7 accept + 4 reject rows), whereas `crates/types/src/measure.rs:22-30` only enforces `> 0` and no months/years; `:290-306,312-317` tests `bytesize::ByteSize`'s parser grammar (10 accept + 6 reject rows), whereas `measure.rs:69-82` only enforces `> 0` and the `u64::MAX` clamp (`:77`).
- `tests/src/docker.rs:323-332,369-386` explicitly tests `serde_jcs 0.4.0`'s RFC 8785 UTF-16 sorting and `MAX_SAFE_INTEGER` rejection (`serde_jcs-0.4.0/src/lib.rs:180-193,261-268`), and `:1169-1181` runs 256 proptest iterations testing `sha2::Sha256` collision resistance and `hex::encode` lowercase output.
- `crates/worker/tests/decisions.rs:63-99` runs 256 proptest iterations of a hand-written cron calendar evaluator testing `croner 5.0.0`'s cron matching, and `:193-194` tests `croner`'s `IllegalCharacters`/`ComponentError`; `crates/worker/src/decisions.rs:187-208` only adds the 400-year Gregorian shift (`:188-195`, already tested at `:150-179`) and 5-field + year-2000 slotless check (`:203-207`, tested at `:182-190,195`).
- `tests/src/environments.rs:1224-1227` runs 256 proptest iterations of `IpAddr::to_string().parse::<IpAddr>()` (`crates/types/src/identity.rs:47`).
- `tests/src/supervisor.rs:219-220,230,246,249` tests `quick-xml` `&`/`<`/`>` escaping across 5 separate rows.
- `crates/cli/tests/emit.rs:456-477`, `crates/cli/tests/plan.rs:89-91`, and `xtask/tests/check.rs:240-259` spawn binaries to test `clap`'s `--help`, `--version`, typo suggestion (`emti`), `NonZero` parsing, and `clap-verbosity-flag` (`-q -v`) exclusion.

**Change**:
- Delete `tests/src/vendors.rs:433-450` and `:488-495`; trim `:214-359` to 1 `Object<T>`/`Word<T>` refusal + 1 unknown-field refusal per vendor slot (keep `Word<T>`'s `{"public": null}` and `true` contract rows in `tests/src/document.rs` once).
- In `tests/src/local.rs`, collapse `:240-252` to 2 rows (`30s`, `2d` proving 24 h days), `:267-280` to Zirbana's rules (`0s`, `-30s`, `1mo`, `1y`, `1mo 2d`, plus 1 invalid-text row), `:290-306` to 3 rows (`8GiB`, `50 MB`, `18446744073709551615 B`), and `:308-324` to Zirbana's rules (`0`, `0.5 B`, `18446744073709551616 B`, `100 EiB`, `16.5 EiB`, plus 1 invalid-text row).
- Delete `tests/src/docker.rs:323-332,369-386,1169-1181` (keep `:341-367` `trial_of_the_byte_half` as the single end-to-end JCS+SHA256 pin).
- Delete `crates/worker/tests/decisions.rs:63-99` and `:193-194` (keep `:150-179` 400-year shift boundary rows and `:182-190,195`).
- Replace `tests/src/environments.rs:1224-1227` with 2 `rstest` rows (one IPv4, one IPv6).
- Collapse `tests/src/supervisor.rs:220,230,246,249` to 1 row (`:211-217`, keeping `:219` `\r` verbatim check for `plutil` parity).
- Delete `crates/cli/tests/plan.rs:89-91`, `crates/cli/tests/emit.rs:456-477` (keep only `--version` if verifying `Cargo.toml` wiring), and `xtask/tests/check.rs:240-259` (keep `:262` closed-stdout `EPIPE` test).

---

### `F8` — `structure` — [crates/cli/tests/](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests), [crates/worker/tests/](file:///Users/bardiasamiee/Developer/zirbana/crates/worker/tests), [tests/Cargo.toml](file:///Users/bardiasamiee/Developer/zirbana/tests/Cargo.toml#L1-L7), [live-tests/tests/docker_installs_on_linux.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/docker_installs_on_linux.rs#L73-L85), [live-tests/tests/systemd_keeps_a_unit.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/systemd_keeps_a_unit.rs#L135-L341)
Tests currently span **7 distinct layouts across 56 test files** (extending `behind/structure.md` F13): `crates/cli/tests/*.rs` compiles and links **4 separate integration binaries** (`emit`, `plan`, `session`, `tend`) against `zirbana-cli` + all 6 engine crates on every gate run; `crates/worker/tests/*.rs` links **3 separate binaries** (`decisions`, `memory`, `messages`) on both nightly gate and `cargo +stable check`; `tests/Cargo.toml` omits `[lib] doctest = false` (running an empty doctest pass); and 9 of 10 `#[ignore]` functions in `live-tests/tests/` (`docker_installs_on_linux.rs:74`, `store_keeps_a_record.rs:103`, and 7 in `systemd_keeps_a_unit.rs:135-341`) are child-re-exec guest helpers disguised as ignored tests — running `--include-ignored` triggers host-destructive Docker/systemd installation, while only `engine_binary_arrives.rs:414` is genuinely ignored.

**Two-project proof**:
- `astral-sh/uv@e3e7c1eacb` (`crates/uv/tests/it/main.rs` + `crates/uv/Cargo.toml`): puts every CLI integration suite under one directory target `tests/it/main.rs` (`mod auth; mod help; ...`) and sets `[lib] doctest = false`.
- `rust-lang/cargo@df742db364` (`tests/testsuite/main.rs`): links the entire CLI integration suite as one binary (`mod ...;`).
- `nextest-rs/nextest@694af6a3d0` (`integration-tests/Cargo.toml` + `integration-tests/tests/integration/main.rs`): separates subprocess/guest helper binaries as `[[bin]]` targets instead of `#[ignore]` test self-re-exec.

**Cost**:
- Moves 7 files (`crates/cli/tests/{emit,plan,session,tend}.rs` → `crates/cli/tests/it/{main,emit,plan,session,tend}.rs`; `crates/worker/tests/{decisions,memory,messages}.rs` → `crates/worker/tests/it/{main,decisions,memory,messages}.rs`), updates 0 production readers, removes 5 integration binary links per gate run (cli 4→1, worker 3→1) + 1 doctest invocation.
- Moves 8 guest-only `#[ignore]` functions (`docker_installs_on_linux.rs:73-85`, `systemd_keeps_a_unit.rs:135-350`; `store_keeps_a_record.rs:103` deleted by `F2`) into `live-tests/src/bin/{docker_guest,systemd_guest}.rs` (`[[bin]]` targets built only when those 2 live tests invoke `cargo build --package zirbana-live-tests --bin ... --target <musl>`).

**Change**:
1. Add `crates/cli/tests/it/main.rs`:
```rust
mod emit;
mod plan;
mod session;
#[cfg(target_os = "macos")]
mod tend;
```
(Remove `#![cfg(target_os = "macos")]` from `tend.rs:7`, and adjust `CARGO_MANIFEST_DIR` relative paths — unchanged since `CARGO_MANIFEST_DIR` is still `crates/cli`.)
2. Add `crates/worker/tests/it/main.rs`:
```rust
mod decisions;
mod memory;
mod messages;
```
3. In [tests/Cargo.toml](file:///Users/bardiasamiee/Developer/zirbana/tests/Cargo.toml#L6), add:
```toml
[lib]
doctest = false
```
4. Extract `docker_answers_inside_a_guest` and the 7 `systemd_keeps_a_unit` guest functions into `live-tests/src/bin/docker_guest.rs` and `live-tests/src/bin/systemd_guest.rs`, replacing `--test <name>` + `--ignored` with `--bin <name>` and removing all 9 fake `#[ignore]` attributes.

---

### `F9` — `structure` — [tests/fixtures/](file:///Users/bardiasamiee/Developer/zirbana/tests/fixtures), [tests/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/supervisor.rs#L984-L1014), [tests/src/members.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/members.rs#L19-L24), [tests/src/parts.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/parts.rs#L40-L45), [tests/src/docker.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/docker.rs#L175-L183), [live-tests/tests/](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests)
Fixtures and test harnesses are duplicated in 6 incompatible forms:
1. `tests/fixtures/` mixes 24 `<case>/` definition folders with 2 flat JSON files (`store-full.json`, `store-unstarted.json`), contradicting [.claude/briefs/ahead.md](file:///Users/bardiasamiee/Developer/zirbana/.claude/briefs/ahead.md#L16) ("none with no definition inside a folder a test enumerates") and forcing `is_dir()` filters in `crates/cli/tests/emit.rs:59` and `test_fixtures.py:16`.
2. In `tests/src/`: `members.rs:19-24` and `parts.rs:40-45` duplicate verbatim `PASSWORD`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY`, `KEY_ENCRYPTION_KEY`; `docker.rs:175-183` and `parts.rs:141-149` duplicate `fn holding(&Wanted)` verbatim; `supervisor.rs:984-1014` inlines a 30-line `TEND_AGENT` plist string while `daemon-*` plists live as files in `tests/fixtures/`.
3. Across `live-tests/tests/*.rs`: `docker context inspect` socket discovery is copy-pasted **11 times**, the `busybox@sha256:80e38f9a...` pin **9 times**, the `zig cc`/`ar` musl cross-compile wrapper **3 times** (`docker_installs_on_linux.rs:134-147`, `engine_binary_arrives.rs:223-235`, `systemd_keeps_a_unit.rs:439-453`), and `cargo build --package zirbana-cli --message-format json-render-diagnostics` **4 times** (`engine_binary_arrives.rs:240`, `local_runs_unchanged.rs:79`, `session_outlives_its_caller.rs:74`, `tend_sweeps_this_computer.rs:148`).

**Two-project proof**:
- `nextest-rs/nextest@694af6a3d0` (`integration-tests/tests/integration/main.rs` + `mod fixtures; mod temp_project;`): keeps one shared `support` module inside the consolidated integration test binary so helper plumbing is written once.
- `biomejs/biome@caaa90bc83` (`crates/tests_macros/src/lib.rs` + per-category fixture directories): separates fixture trees by format/consumer so directory enumerators read homogenous trees without type filters.

**Cost**: Moves 2 fixture files (`store-full.json`, `store-unstarted.json`), updates 2 `include_str!` paths in `tests/src/store.rs`, adds 1 `live-tests/tests/it/support.rs` module when landing `structure.md` F13's `live-tests` consolidation, and deletes ~380 lines of duplicated harness boilerplate across 16 files; zero build-time regression.

**Change**:
1. Move `tests/fixtures/store-full.json` and `store-unstarted.json` to `tests/fixtures/store/{full,unstarted}.json` (or `tests/fixtures/definitions/<case>/` vs `tests/fixtures/store/`), and update `tests/src/store.rs`'s two `include_str!` paths; move `TEND_AGENT` (`tests/src/supervisor.rs:984-1014`) to `tests/fixtures/tend/launchd.plist` or keep alongside `daemon-*` golden plists.
2. In `tests/src/`, re-export `docker::holding` (already `pub(crate)`-eligible; `parts.rs:36` already imports from `crate::docker`) and move the 4 shared secret constants to `crate::members` imported by `crate::parts`.
3. In the consolidated `live-tests/tests/it/` binary (`behind/structure.md` F13), add `mod support;` providing `docker_socket()`, `BUSYBOX`, `build_musl(target, bin)`, and `build_cli()`, replacing all 11 + 9 + 3 + 4 copies.

---

### `F10` — `tooling` — [.config/nextest.toml](file:///Users/bardiasamiee/Developer/zirbana/.config/nextest.toml#L3-L9), [crates/worker/tests/decisions.proptest-regressions](file:///Users/bardiasamiee/Developer/zirbana/crates/worker/tests/decisions.proptest-regressions#L1-L7), [crates/worker/tests/decisions.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/worker/tests/decisions.rs#L34), [crates/worker/tests/memory.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/worker/tests/memory.rs), [crates/codegen/tests/builders.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/codegen/tests/builders.rs)
`proptest!` failure persistence is split across the repository: 3 of 15 `proptest!` blocks (`worker/tests/{decisions,memory}.rs`, `codegen/tests/builders.rs`) set `FileFailurePersistence::WithSource("proptest-regressions")`, leaving a tracked `crates/worker/tests/decisions.proptest-regressions` file whose sole seed (`[1, 1], cap = 1.000000001s`) is already pinned explicitly at `crates/worker/tests/decisions.rs:22` (`#[case::second_failure_under_a_cap_a_nanosecond_past_a_second]`), while the other 12 `proptest!` blocks in `tests/src/` omit `ProptestConfig` (writing untracked `proptest-regressions/` files on failure under `proptest 1.12.0`'s default `SourceParallel`, `proptest-1.12.0/src/test_runner/config.rs:1-140`), contradicting [.claude/briefs/ahead.md](file:///Users/bardiasamiee/Developer/zirbana/.claude/briefs/ahead.md#L21) ("and no regressions file").

**Change**:
1. Add `PROPTEST_DISABLE_FAILURE_PERSISTENCE = "1"` under `[env]` in `mise.toml` (or pass via `.cargo/config.toml` `[env]`) so no test run ever writes untracked `proptest-regressions/` files.
2. Delete `crates/worker/tests/decisions.proptest-regressions` and remove the 3 `#![proptest_config(ProptestConfig::with_failure_persistence(...))]` lines and `FileFailurePersistence` imports in `crates/worker/tests/{decisions,memory}.rs` and `crates/codegen/tests/builders.rs`.

---

## Refused Alternatives

- **`R1` — `refused` — Move `crates/cli/tests/*` into `tests/src/`**: Cargo sets `CARGO_BIN_EXE_zirbana` only for integration tests inside the package declaring `[[bin]] name = "zirbana"` (`crates/cli`).
- **`R2` — `refused` — Move `crates/worker/tests/*` into `tests/src/`**: `DESIGN.md` [504] and `mise.toml:36` require `cargo +stable check -p zirbana-worker --tests` without compiling nightly engine crates.
- **`R3` — `refused` — Add `assert_cmd` or `snapbox` to `crates/cli/tests`**: [STANDARD.md](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md) ledger row `[33]` explicitly refuses `assert_cmd`; `std::process::Command` suffices with zero new dependencies once `F5` removes redundant spawns.
- **`R4` — `refused` — Add Vitest for TypeScript today**: At `59572a0`, `packages/javascript/zirbana` holds only builders and `definition.ts`, already checked by `tsc --build tests/fixtures` + `emit.rs`; Vitest enters with Phase [06] S12's `zirbana/test` client ([STANDARD.md](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L234) row `[183]`).
- **`R5` — `refused` — Replace `rstest` with `datatest-stable` everywhere**: `rstest 0.29.0` is already in `Cargo.toml` and already supports `#[files("...")]` (`tests/src/supervisor.rs:161,169`), covering `emit.rs`'s 24 fixture folders with zero new dependency.

---

## Findings Grouped by Owning Consumer Set

1. **Gate, Mutation Runner & Config** (`F1`, `F10`): `mise.toml`, `.cargo/mutants.toml`, `.cargo/config.toml`, `.claude/tools/verify.sh`, `.claude/briefs/{common,mutation}.md`, `crates/worker/tests/decisions.proptest-regressions`. Land alongside `behind` rows 2, 4–7.
2. **Workspace Test Suite `tests/` + `crates/store`** (`F2` store part, `F3`, `F4`, `F7` `tests/src/` part, `F8` `tests/Cargo.toml` part, `F9` `tests/` part): `tests/Cargo.toml`, `tests/src/{access,docker,environments,executor,local,members,parts,store,supervisor,vendors}.rs`, `tests/fixtures/store/`, `crates/store/tests/file.rs`.
3. **Drivers & Live-Tests Harness** (`F2` drivers part, `F8` live-tests guest `[[bin]]` part, `F9` `live-tests` support part): `crates/drivers/{Cargo.toml,tests/local/main.rs}`, `live-tests/{Cargo.toml,src/bin/{docker_guest,systemd_guest}.rs,tests/it/{main,support,...}.rs}`, delete `live-tests/tests/store_keeps_a_record.rs`. Land together with `behind/structure.md` F13 (`live-tests` 20→1) and `dangling.md` 9.03.
4. **CLI Integration Suite** (`F5`, `F7` `cli` part, `F8` `cli` 4→1 part): `crates/cli/src/commands/session.rs` (hidden `--grace`), `crates/cli/tests/it/{main,emit,plan,session,tend}.rs`.
5. **Worker Integration Suite** (`F7` `worker` part, `F8` `worker` 3→1 part, `F10` worker part): `crates/worker/tests/it/{main,decisions,memory,messages}.rs`.
6. **Codegen & Python Type-Check Tests** (`F6`, `F7` `xtask` part, `F10` codegen part): `crates/codegen/tests/builders.rs` (or `tests/src/builders.rs` per `structure.md` F13), `packages/python/zirbana/tests/test_fixtures.py`, `xtask/tests/check.rs`.

---

## Closing Summary

- **What changed and why**: Read-only audit at `59572a0`; no repository files modified. Proposed shape changes when landed: `crates/cli/src/commands/session.rs` adds hidden `--grace <duration>` (default `10s`) on `session serve` (reader: `crates/cli/tests/it/session.rs`); `tests/src/docker.rs::holding` and `tests/src/members.rs` secret constants become `pub(crate)` (reader: `tests/src/parts.rs`). Refused alternatives tried and rejected: `R1`–`R5` above.
- **Breaks before and after**: None (read-only audit).
- **Decisions and `docs/STANDARD.md` section 08 rows amended/closed**:
  - Amends [STANDARD.md](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L219) row `[156]` (append to gate changes): `...and drop INSTA_UPDATE=always from .claude/tools/verify.sh:23 so snapshot updates happen only in commits that cause them (section 01)`.
  - Amends [STANDARD.md](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L249) row `[200]` (update `cargo mutants` & store gap): `Add "cargo:cargo-mutants" = "27.1.0" to mise.toml with .cargo/mutants.toml targeting zirbana-tests, zirbana-worker, and zirbana-cli; move store_keeps_a_record.rs's local tests out of live-tests into crates/store/tests/file.rs so gate runs updated and closes mutation-store.md's root gap.`
- **Spec lines contradicted at `59572a0`**:
  - `docs/STANDARD.md:32` vs `.claude/tools/verify.sh:23` (`INSTA_UPDATE=always` on every verify run).
  - `.claude/briefs/ahead.md:16` vs `tests/fixtures/store-full.json` & `tests/fixtures/store-unstarted.json` (non-definition files in the folder `emit.rs:59` and `test_fixtures.py:16` enumerate).
  - `.claude/briefs/ahead.md:21` vs `crates/worker/tests/decisions.proptest-regressions` & `FileFailurePersistence::WithSource` in 3 test files.
- **Unverified**:
  - `F1`: `cargo-mutants 27.1.0` run time and survivor count on `crates/store` once installed — settle with `mise install && cargo mutants --package zirbana-store --file crates/store/src/file.rs`.
  - `F3`: `tests/src/executor.rs` passing all 11 cases under `futures::executor::block_on` with zero `tokio` dep — settle with `cargo nextest run -p zirbana-tests executor`.
  - `F5`: wall-clock speedup of `emit.rs` (`rstest #[files]`) and `session.rs` (`--grace 50ms`) — settle with `cargo nextest run -p zirbana-cli`.
  - `F6`: batching `builders.rs` `good.ts`+`wrong.ts` under one `tsc` call without cascading errors masking `wrong.ts` line numbers — settle with `cargo nextest run -p zirbana-codegen`.
  - `F8`: `zirbana-worker` single-binary integration target passing stable check — settle with `RUSTFLAGS= cargo +stable check -p zirbana-worker --tests --config 'build.fingerprint="mtime"'`.

