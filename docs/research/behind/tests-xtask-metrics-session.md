# [TESTS_XTASK_METRICS_SESSION]

An audit of four test files by `agy` under `.claude/briefs/tests.md` on 2026-11-24, read at `55176ca` and never landed: `xtask/tests/check.rs`, `tests/src/metrics.rs`, `tests/src/session.rs`, and `tests/src/colima.rs`, the last since replaced by `tests/src/guest.rs` for Lima alone, so its findings are held against that file. A report for `.claude/briefs/land.md`, each finding checked with `git diff 55176ca HEAD -- <path>` first, and the file leaves when its last finding is landed.

All paths and line numbers below read commit `55176ca` via `git show 55176ca:<path>`. Counts are test functions (`#[test]`, `#[rstest]`, or `#[test]` inside `proptest!`).

---

## 1. Per-file summary

- [xtask/tests/check.rs](xtask/tests/check.rs): `change` — 7 kept, 6 changed, 1 deleted, 3 added
- [tests/src/metrics.rs](tests/src/metrics.rs): `change` — 0 kept, 2 changed, 7 deleted, 3 added
- [tests/src/session.rs](tests/src/session.rs): `change` — 1 kept, 4 changed, 0 deleted, 1 added
- [tests/src/colima.rs](tests/src/colima.rs): `change` — 0 kept, 1 changed, 13 deleted, 9 added (whole-file rebuild as `tests/src/guest.rs` for Lima alone)

---

## 2. Table of every test

### [xtask/tests/check.rs](xtask/tests/check.rs) (14 test functions / 34 instances)

| Test | Behavior & spec | Expected-value source | Production break turning it red | Verdict |
| :--- | :--- | :--- | :--- | :--- |
| `write_writes_the_description_schemars_derives_from_the_document_and_the_root_builder_of_each_package` (`:57`) | `Command::Write` writes `zirbana.schema.json` and TS/Python builders (`docs/ARCHITECTURE.md:203-208,223`, `docs/STANDARD.md:17`) | Schema: **code's own formula** (`schemars::schema_for!(Document)` decoded to `Value`). Builders: spec-derived substring (`backend`) | Breaking `to_string_pretty` to `to_string`, dropping trailing `\n` (`xtask/src/lib.rs:96-97`), or dropping all vendor modules (`hetzner`, `cloudflare`, …) leaves it **green** | **change** |
| `tree_write_produced_passes_check_beside_hand_written_files` (`:66`, 2 cases) | Fresh tree and tree with hand-written files outside generated dirs pass `Command::Check` (`docs/STANDARD.md:17`, `docs/ARCHITECTURE.md:208`) | Spec literal (`Ok(())`) | Walking outside generated dirs (`xtask/src/lib.rs:87` `filter_entry` removed) turns `beside_hand_written_files` red; deleting hand-written files during `Command::Write` leaves it **green** | **change** |
| `orphan_an_ignore_file_above_the_tree_names_fails_check_until_write_removes_it` (`:79`) | Ancestor `../.gitignore` does not mask an orphan inside a generated dir; `Write` removes it (`xtask/src/lib.rs:68-69`, no higher spec line) | Hand-constructed fixture + exact path | Changing `standard_filters(false)` to `true` (`xtask/src/lib.rs:84`) | **keep** |
| `file_an_ignore_file_of_the_tree_names_stays_through_write_and_passes_check` (`:88`, 2 cases) | In-tree `.gitignore`/`.ignore` keeps `__pycache__` through `Write` and `Check` (`xtask/src/lib.rs:68-69`, no higher spec line) | Hand-constructed fixture + exact bytes | Dropping `.add_custom_ignore_filename(".gitignore")` or `".ignore"` (`xtask/src/lib.rs:85-86`) | **keep** |
| `stale_files_fail_check_naming_each_until_write_runs_again` (`:99`, 11 cases) | Edited/missing/non-UTF-8 generated files, hidden/dangling orphans fail `Check` naming exact paths without mutating files, and `Write` heals (`docs/STANDARD.md:17`, `docs/ARCHITECTURE.md:208`) | Hand-constructed edits (`edits` paths & pre-check byte/link snapshot) | Skipping `walked` in `stale` (`xtask/src/lib.rs:123`), mutating files during `Check`, or ignoring hidden/symlink entries (`:91`) — misses `ExitCode::DataErr` check for `Stale` | **change** |
| `generated_folder_removed_fails_check_naming_each_file_write_put_there_until_write_runs_again` (`:131`) | Removing the entire Python `_generated` folder fails `Check` naming every missing file, leaves folder absent, and `Write` recreates it (`docs/STANDARD.md:17`) | Pre-removal walk of `Write`'s output (guarded by `!want.is_empty()`) | Removing `NotFound => Some(Ok(path))` (`xtask/src/lib.rs:120`) or creating dirs during `Check` | **keep** |
| `package_version_apart_from_the_workspace_fails_check_naming_its_manifest` (`:150`, 4 cases) | Mismatched `package.json` version fails `XtaskError::Version` with `ExitCode::DataErr` (`docs/STANDARD.md:17`, `docs/ARCHITECTURE.md:303`) | Spec literal (`VERSION`, `MANIFEST`, `ExitCode::DataErr`) | Removing version comparison (`xtask/src/lib.rs:115`) or mapping `Version` to `Software` (`:55`) | **change** |
| `manifest_with_no_version_alone_fails_check_naming_it_and_the_field` (`:164`, 4 cases) | Malformed/trailing/missing/non-string `version` in `package.json` fails `XtaskError::Manifest` at exact field path with `ExitCode::DataErr` (`docs/STANDARD.md:17,61`, `docs/DESIGN.md:1672`) | Spec literal + `serde_path_to_error` field path | Dropping `json.end()` (`xtask/src/lib.rs:113`) fails `trailing`; **missing `["0.0.0"]` array case** leaves real `Object<Manifest>` omission (`xtask/src/lib.rs:112`) green | **change** |
| `walk_check_cannot_finish_fails_naming_where_it_stopped` (`:182`, 2 cases) | Bad `.gitignore` glob (`ExitCode::Software`) and unreadable generated dir (`ExitCode::NoPerm`) fail `XtaskError::Walk` naming location (`xtask/src/lib.rs:53,90-93`, no higher spec line) | Hand-constructed error fixtures + `sysexits` codes | Silently dropping `entry.error()` (`xtask/src/lib.rs:90`) or `Err(source)` (`:93`) | **delete** (split & rebuild as 2 tests) |
| `file_check_cannot_read_fails_it_by_its_io_error` (`:228`, 2 cases) | Missing manifest (`NoInput`/`NotFound`) and directory at schema path (`IoErr`/`IsADirectory`) fail `XtaskError::Io` (`xtask/src/lib.rs:52,110,118`, no higher spec line) | POSIX `io::ErrorKind` + `sysexits` mapping | Treating `IsADirectory` as stale (`xtask/src/lib.rs:121`) or mapping `Io` to `DataErr` | **keep** |
| `binary_answers_help_on_stdout_naming_each_command` (`:240`) | `xtask --help` exits `Ok`, empty stderr, lists `write` and `check` on stdout (`xtask/src/main.rs:15-18`) | Spec literal (`write`, `check`, `ExitCode::Ok`) | Removing `Command::Write` or `Command::Check` (`xtask/src/lib.rs:23-28`) or printing help to stderr | **keep** |
| `binary_answers_a_word_no_command_holds_on_stderr_naming_it` (`:253`) | Unknown subcommand exits `Usage`, empty stdout, names word on stderr (`xtask/src/main.rs:17`) | Spec literal (`ExitCode::Usage`, `"frobnicate"`) | Mapping `use_stderr()` errors to `ExitCode::Ok` (`xtask/src/main.rs:17`) | **keep** |
| `reader_that_closed_stdout_ends_help_as_success` (`:262`) | `xtask --help` with closed stdout pipe exits `Ok`, empty stderr (`xtask/src/main.rs:18`, SIGPIPE convention) | Spec literal (`ExitCode::Ok`) | Removing `ErrorKind::BrokenPipe` handling (`xtask/src/main.rs:18`) | **change** |
| `reader_that_closed_stderr_ends_a_usage_error_by_its_io_error` (`:271`) | Unknown subcommand with closed stderr pipe exits `TempFail` (`EPIPE` -> `TempFail`), empty stdout (`xtask/src/main.rs:17,22`) | `sysexits::ExitCode::from(io::Error)` for `BrokenPipe` | Swallowing `BrokenPipe` on `use_stderr()` branch (`xtask/src/main.rs:17`) | **keep** |

### [tests/src/metrics.rs](tests/src/metrics.rs) (9 test functions / 12 instances)

| Test | Behavior & spec | Expected-value source | Production break turning it red | Verdict |
| :--- | :--- | :--- | :--- | :--- |
| `pure_crates_reach_no_crate_that_does_io` (`:119`) | None of the 7 pure crates reaches an I/O or non-pure workspace crate via normal/build edges (`docs/STANDARD.md:46`, `docs/ARCHITECTURE.md:80,514`) | Spec literal (`PURE` 7 crates, empty leak list) + blocklist `EFFECTS` | Adding `tokio`/`fs-err` to `crates/planner/Cargo.toml` turns it red — **but** `metadata.resolve == None` passes vacuously (`:147`), and adding `tar`/`hyper-rustls`/`rand`/`tracing-subscriber` passes green | **change** |
| `walk_reaches_each_crate_linked_from_its_root` (`:161`, 3 cases) | Private test helper `reached()` graph BFS (`metrics.rs:107`; no spec line) | Hand calculation | **None** in production (`crates/*`, `xtask/*`) | **delete** |
| `counted_file_adds_its_hand_count_to_what_its_crate_holds` (`:172`, 3 cases) | Private test helper `counted()` AST item/visibility counting (`docs/STANDARD.md:21,28`) | Hand calculation offset by `const HELD` | **None** in `crates/*`/`xtask/*` (checks Gate `[11]` test code only; `const HELD` hides raw counts) | **delete** (rebuild cleanly) |
| `counted_file_adds_its_lines_past_150_columns_and_its_functions_past_60_lines` (`:205`) | Private test helper `counted()`/`long()` 150-col and 60-line thresholds (`docs/STANDARD.md:21,29,52`) | Hand calculation offset by `const HELD` (8 mixed cases mashed into `(14, 16)`) | **None** in `crates/*`/`xtask/*` (checks Gate `[11]` test code only) | **delete** (rebuild cleanly) |
| `unparsable_file_is_refused_in_place_of_counted` (`:229`) | Private test helper `counted()` propagates `syn::parse_file` error (`metrics.rs:88`; no spec line) | `syn` behavior | **None** in `crates/*`/`xtask/*`; tests `syn` directly and duplicates `walk_names_the_file_it_cannot_parse` | **delete** |
| `walk_counts_the_rust_files_its_ignore_files_keep_with_no_git_folder` (`:235`) | Private test helper `walked()` wraps `ignore::WalkBuilder` (no spec line) | Hand-constructed tempdir | **None** in `crates/*`/`xtask/*`; tests `ignore` crate defaults | **delete** |
| `walk_refuses_an_ignore_file_it_cannot_read` (`:252`) | Private test helper `walked()` returns `MetricsError::Ignore` on bad `.gitignore` (no spec line) | `ignore` crate behavior | **None** in `crates/*`/`xtask/*`; tests `MetricsError::Ignore` (which itself duplicates `Walk`) | **delete** |
| `walk_names_the_file_it_cannot_parse` (`:262`) | Private test helper `walked()` wraps `syn::Error` with path (no spec line) | Hand-constructed tempdir | **None** in `crates/*`/`xtask/*` | **delete** |
| `metrics_match_their_snapshot` (`:272`) | Workspace crate census matches committed `tests/src/snapshots/metrics.snap` (`docs/STANDARD.md:21,28-31`) | Committed `insta` snapshot | Adding/removing a `pub`, type, variant, function, or dependency in any workspace crate | **change** |

### [tests/src/session.rs](tests/src/session.rs) (5 test functions / 62 instances)

| Test | Behavior & spec | Expected-value source | Production break turning it red | Verdict |
| :--- | :--- | :--- | :--- | :--- |
| `caller_label_is_the_sha256_of_its_process_id_and_start_in_decimal` (`:58`, 6 cases) | `label(pid, start)` is lowercase hex SHA-256 of `<pid>:<start>` (`docs/DESIGN.md:1476` `[246]`) | Independent reference (`shasum -a 256` & `openssl dgst -sha256`, all 6 verified) | Changing separator, uppercase hex, truncating to `i32`/`i64`, or dropping `start` (`crates/planner/src/session.rs:36`) | **keep** |
| `labels_due_follow_the_count_of_each_its_last_close_and_its_removal` (`:74`, 21 cases) | `Counts::due` returns labels closed >= 10s with count 0 and not currently removing, once each (`docs/DESIGN.md:1477,1591-1592,1666-1668` `[247],[361],[362],[436]-[438]`) | Spec literals (10s, exact `>=`, independent labels, single due) | Changing `<=` to `<` (`crates/planner/src/session.rs:70`), omitting `removing.extend` (`:72`), or resetting close time on extra close (`:58-61`) | **change** |
| `hold_of_a_label_whose_removal_runs_waits_for_its_end` (`:164`, 8 cases) | `Counts::removing` is true while removal runs (even if re-held) and false before due or after `removed` (`docs/DESIGN.md:1667` `[437]`) | Spec literals | Clearing `removing` inside `held` (`crates/planner/src/session.rs:45-51`) or never removing in `removed` (`:83`) — case `due_and_not_yet_read` (`:172`) is misnamed (calls `due(10_000)` before due at 11s) | **change** |
| `serve_next_wakes_when_a_label_falls_due_or_the_process_falls_idle` (`:180`, 11 cases) | `Counts::next` returns earliest due or idle instant, or `None` while all labels are held/removing (`docs/DESIGN.md:1477,1669` `[247],[439]`) | Spec literals (10s / 60s) | Dropping `quiet()` or returning `Some` while held — **but** mutating `.min()` to `.last()` (`crates/planner/src/session.rs:91`) stays **green** because `TOOLS > RUNNER` and `TOOLS` closes earlier | **change** |
| `process_is_idle_a_minute_after_it_holds_no_label_and_runs_no_removal` (`:205`, 16 cases) | `Counts::idle` is true >= 60s after start or last `removed` when holding no label and running no removal (`docs/DESIGN.md:1477` `[247]`) | Spec literals (60s) | Ignoring `labels.is_empty()` or `removing.is_empty()` (`crates/planner/src/session.rs:99`) — **but** mutating `at <= now` to `at == now` (`:96`) leaves all 62 tests **green** because every `true` case probes at exact `free + 60_000 ms` | **change** |

### [tests/src/colima.rs](tests/src/colima.rs) (14 test functions / 67 instances)

| Test | Behavior & spec | Expected-value source | Production break turning it red | Verdict |
| :--- | :--- | :--- | :--- | :--- |
| `guest_takes_its_stated_size_or_its_macs` (`:118`, 14 cases) | `colima start` CLI flags (`--profile`, `--activate=false`, `--memory` GiB decimal) — **superseded by Lima alone** (`docs/DESIGN.md:504-509,1437,1656-1657` `[207],[426],[427]`; `docs/STANDARD.md:214` `[128]`) | Superseded Colima spec literals + hand long-division | Breaking `--cpus`/`--memory` formatting in superseded `colima::start`; misses `mac < 2 MiB` clamp (`mac = 3 MiB` floors to 1 without exercising `.max(1)`), and `a_mac_of_128_gibibytes` duplicates `nothing_stated` | **delete** (rebuild for Lima) |
| `colima_keeps_its_home_and_docker_its_configuration_under_the_engines_folder` (`:147`, 2 cases) | `COLIMA_HOME` and `DOCKER_CONFIG` — **contradicts current spec** (`docs/DESIGN.md:505,508,1435-1436` `[205],[206]`: `LIMA_HOME` alone, no `DOCKER_CONFIG`, refuse Mac home > 55 bytes) | Superseded Colima spec literals | Changing env paths in superseded `colima::start`; also over-specifies env var array order | **delete** (rebuild for Lima) |
| `guest_that_does_not_run_is_started` (`:158`, 2 cases) | `Observed::Stopped -> Guest::Start` — **superseded** (`docs/DESIGN.md:1440` `[210]`: Lima lists stopped guest's sizes too) | Superseded Colima spec literal | Returning `Unchanged` for `Observed::Stopped` | **delete** (rebuild for Lima) |
| `guest_whose_docker_refuses_the_engines_version_is_replaced` (`:166`, 2 cases) | `Observed::Outdated -> Guest::Replace` — **explicitly removed by spec** (`docs/DESIGN.md:1659` `[429]`, `docs/STANDARD.md:214` `[128]`) | Superseded Colima spec literal | Returning `Restart` for `Observed::Outdated` | **delete** (no replacement; merged into Lima restart on release drift) |
| `running_guest_is_restarted_for_each_stated_size_it_lacks` (`:175`, 18 cases) | `colima status --json` running-only comparison — **superseded by `limactl list --json zirbana` running or stopped + release check** (`docs/DESIGN.md:1440,1659` `[210],[429]`) | Superseded Colima probe JSON + byte math | Ignoring `cpus` or rounding reported memory in `colima::guest`; omits `1024 -> Restart` half of `memory_below_a_mebibyte` | **delete** (rebuild for Lima) |
| `status_the_planner_cannot_read_fails_at_its_path` (`:207`, 10 cases) | Rejects malformed `colima status --json` — **superseded** (`limactl list --json` replaces it) | `serde_json` / `Object` rules | Dropping `Object::<Reported>` (`crates/planner/src/colima.rs:89`) — never passes `Docker::default()`, so short-circuiting before decode stays **green** | **delete** (rebuild for Lima) |
| `each_guest_is_carried_out_by_its_steps_then_the_engines_start` (`:227`, 3 cases) | `colima stop` / `colima delete --force` + `start` — **contradicts current spec** (`docs/DESIGN.md:1670` `[440]`: `limactl stop`, `limactl edit`, `limactl start`; no `delete`) | Superseded Colima spec literals | Dropping `stop` or `delete --force` — passes `started(...).unwrap_or_default()` and normalizes forwarded `start` through `read()`, hiding flag mutation | **delete** (rebuild for Lima) |
| `status_is_read_as_one_json_object_of_the_engines_profile` (`:247`) | `STATUS == ["status", "--json", "--profile", "zirbana"]` — **superseded** (`limactl list --json zirbana`, `docs/DESIGN.md:1440`) | Superseded Colima spec literal | Changing `colima::STATUS` | **delete** (rebuild for Lima) |
| `guest_that_runs_at_its_size_takes_no_step` (`:253`) | `steps(Guest::Unchanged, start)` empty — **superseded** (uses `started(...).unwrap_or_default()`) | Spec literal (`vec![]`) | Returning `[start]` for `Unchanged` | **delete** (rebuild for Lima) |
| `pin_names_the_file_of_each_architecture_it_lists` (`:268`, 5 cases) | `pinned(pin, arch)` parses 3-word rows and rejects 4-word/prefix/unlisted (`docs/DESIGN.md:1643` `[413]`) | Hand-constructed fixture `PIN` | Dropping `words.next()` (`crates/planner/src/colima.rs:118`) or prefix-matching `arch` — missing empty pin, 1-/2-word rows, blank line before match, `\r\n`/tabs | **change** |
| `each_program_is_pinned_at_its_release_for_each_mac` (`:280`, 6 cases) | Checks committed `colima.pin`, `lima.pin`, `docker.pin` URLs + SHA-256 hex — **4 of 6 rows contradict spec** (`docs/DESIGN.md:1433,1643` `[203],[413]`: `colima.pin`/`docker.pin` removed, Docker is `29.10.1` not `29.10.0`; `docs/ARCHITECTURE.md:571`: Apple silicon alone) | Hardcoded release URLs (change detector on version bump) | Corrupting a pin hash or deleting an arch row | **delete** (rebuild for `lima.pin` alone) |
| `every_guest_takes_each_stated_size_or_its_macs` (`:302`) | Property on `colima::start` GiB decimal formatting — **superseded** (Lima takes whole-MiB bytes, `docs/DESIGN.md:1656`) | Long-division property | Breaking `mebibytes` formula — uniform `1_u64..` has probability $2^{-44}$ of hitting `< 1 MiB` (`.max(1)` clamp unreached) or whole GiB | **delete** (rebuild for Lima) |
| `every_guest_reporting_its_stated_size_runs_on` (`:321`) | Property on `colima::guest` matching sizes — **superseded** (`limactl list --json`) | Property | Comparing raw bytes instead of rounded MiB — uniform `1_u64..` never hits `< 1 MiB` | **delete** (rebuild for Lima) |
| `every_guest_reporting_another_size_is_restarted` (`:334`) | Property on `colima::guest` mismatch -> `Restart` — **superseded** | Property | Returning `Unchanged` on mismatch — uses `prop_assume!(cpu != cpus && bytes != given)` over uniform draws, never hits `±1` / `±MIB` boundaries or single-field `Some`/`None` | **delete** (rebuild for Lima) |

---

## 3. Ranked findings

### [01] [tests/src/colima.rs:1-340](tests/src/colima.rs) — Junk to delete whole and rebuild: 13 of 14 test functions and all 7 helpers test Colima behavior superseded by Lima alone, and contain structural defects even against current `colima.rs`

At commit `55176ca`, `docs/DESIGN.md` has already replaced Colima with Lima alone (`limactl`, `LIMA_HOME` at `~/.zirbana/lima`, no `COLIMA_HOME`/`DOCKER_CONFIG`, no `colima.pin`/`docker.pin`, Docker `29.10.1` installed via `data`/`system` provision from the guest file, `memory` in whole-MiB bytes instead of GiB float, Rosetta off, Debian 13 `genericcloud` pinned by digest, `limactl list --json zirbana` running or stopped, `limactl stop`/`edit`/`start` replacing `Guest::Replace`/`Observed::Outdated`/`colima delete --force`, `plan` naming containers restarted by a guest restart, and Mac home > 55 bytes refused at planning), tracked for landing by `docs/STANDARD.md:214,223-224,246`. Even apart from the spec replacement, the 13 deleted tests carry defects a rewrite must not inherit: `docker()` (`:68`) silently coerces `Some(0)` to `None`; `started()` (`:71`) returns `Option` causing `.unwrap_or_default()` (`:237,255`) and `Option == Option` comparisons (`:144,316`); `steps` (`:243`) normalizes its forwarded `start` argument through `read()`, hiding flag mutation; `status_the_planner_cannot_read` (`:221`) never passes `Docker::default()` (allowing short-circuit before decode) and uses `assert!(matches!(...))` with `error.path().to_string()` instead of `assert_matches!` + `error.path().iter().map(ToString::to_string)`; `colima_keeps_its_home...` (`:153`) asserts ordered array equality on env vars; `a_mac_of_128_gibibytes` (`:122`) duplicates `nothing_stated`; `a_mac_of_three_mebibytes` (`:124`) never triggers `.max(1)` (`3 MiB / 2 = 1.5 MiB` floors to `1 MiB`); `memory_below_a_mebibyte` (`:201`) omits the `1024 -> Restart` side; `each_program_is_pinned...` (`:282-289`) hardcodes `29.10.0` against `DESIGN [203]`'s `29.10.1` and hand-writes a hex check; and all three `proptest!` properties (`:302-339`) draw uniformly from `1_u64..` (missing `< 1 MiB` and whole-GiB boundaries) and filter with `prop_assume!(cpu != cpus && bytes != given)` (`:336`).

Delete [tests/src/colima.rs](tests/src/colima.rs) whole (and replace `mod colima;` in [tests/src/lib.rs:8](tests/src/lib.rs) with `mod guest;`) when open row `[128]` lands, replacing it with `tests/src/guest.rs` below (note: `pin_names_the_file_of_each_architecture_it_lists` is carried over with its missing partitions added; the remaining 9 tests are rebuilt whole from `DESIGN.md` at `55176ca`):

```rust
//! The pure half of Lima on a Mac: the guest file `limactl` runs for the engine's Docker, `LIMA_HOME` and the 55-byte Mac home limit, what a
//! guest needs from `limactl list --json zirbana` (running or stopped) beside running containers, the `limactl` steps carrying that out, and
//! `lima.pin`.

use core::assert_matches;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use proptest::prelude::{Just, Strategy as _, any, prop, prop_assert_eq, prop_oneof, proptest};
use proptest::test_runner::{Config, FileFailurePersistence};
use rstest::rstest;
use serde_json::error::Category;
use zirbana_document::{Docker, DockerStart};
use zirbana_planner::guest::{Guest, GuestPlanError, LIST, Observed, guest, pinned, plan_file, steps};
use zirbana_types::Size;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const PINNED_DOCKER: &str = "29.10.1";

fn non_zero_u16(value: u16) -> NonZero<u16> { NonZero::new(value).unwrap_or(NonZero::<u16>::MIN) }
fn non_zero_usize(value: usize) -> NonZero<usize> { NonZero::new(value).unwrap_or(NonZero::<usize>::MIN) }
fn non_zero_u64(value: u64) -> NonZero<u64> { NonZero::new(value).unwrap_or(NonZero::<u64>::MIN) }

fn listing(status: &str, cpus: u16, memory: u64, release: &str) -> Vec<u8> {
    format!(
        concat!(
            r#"{{"name":"zirbana","status":"{status}","dir":"/Users/dev/.zirbana/lima/zirbana","arch":"aarch64","#,
            r#""vmType":"vz","cpus":{cpus},"memory":{memory},"disk":107374182400,"#,
            r#""config":{{"param":{{"release":"{release}"}}}}}}"#,
            "\n"
        ),
    )
    .into_bytes()
}

fn boundary_bytes() -> impl proptest::strategy::Strategy<Value = u64> {
    prop_oneof![
        1 => 1_u64..MIB,
        1 => (MIB..2 * MIB),
        2 => (1_u64..=1024).prop_map(|count| count * MIB),
        2 => (1_u64..=256).prop_map(|count| count * GIB),
        2 => 1_u64..,
    ]
}

// --- [FILE_AND_ENVIRONMENT]

#[rstest]
// DESIGN [207], [426], [427], [516], SHAPE 03.4: defaults (all CPUs, half memory in whole MiB >= 1 MiB), stated overrides, and Rosetta off.
#[case::nothing_stated(_, _, None, 14, 36 * GIB, 14, 18 * GIB)]
#[case::odd_mac_gib(_, _, None, 8, 9 * GIB, 8, 4 * GIB + 512 * MIB)]
#[case::mac_below_two_mib_clamps_to_one_mib(_, _, None, 1, 2 * MIB - 1, 1, MIB)]
#[case::mac_one_byte_clamps_to_one_mib(_, _, None, 1, 1, 1, MIB)]
#[case::cpus_alone("4", _, None, 14, 36 * GIB, 4, 18 * GIB)]
#[case::memory_alone(_, "8GiB", None, 14, 36 * GIB, 14, 8 * GIB)]
#[case::both("4", "8GiB", None, 14, 36 * GIB, 4, 8 * GIB)]
#[case::decimal_6gb_floors_to_5722_mib(_, "6GB", None, 14, 36 * GIB, 14, 5722 * MIB)]
#[case::fraction_of_mib_floors(_, "6442451000B", None, 14, 36 * GIB, 14, 6 * GIB)]
#[case::below_one_mib_clamps_to_one_mib(_, "1KiB", None, 14, 36 * GIB, 14, MIB)]
#[case::one_byte_clamps_to_one_mib(_, "1B", None, 14, 36 * GIB, 14, MIB)]
#[case::past_mac_passed_as_stated("32", "64GiB", None, 4, 8 * GIB, 32, 64 * GIB)]
#[case::start_at_login_leaves_file_unchanged(_, _, Some(DockerStart::Login), 14, 36 * GIB, 14, 18 * GIB)]
fn guest_file_takes_stated_sizes_or_mac_defaults_with_pinned_docker_and_rosetta_off(
    #[case(opt)] cpus: Option<NonZero<u16>>,
    #[case(opt)] memory: Option<Size>,
    #[case] start: Option<DockerStart>,
    #[case] processors: usize,
    #[case] mac_memory: u64,
    #[case] want_cpus: usize,
    #[case] want_memory_bytes: u64,
) -> Result<(), GuestPlanError> {
    let docker = Docker { cpus, memory, start };
    let spec = plan_file(&docker, non_zero_usize(processors), non_zero_u64(mac_memory), Path::new("/Users/dev"))?;
    let parsed: serde_json::Value = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&spec.config_json))?;
    assert_eq!(parsed["cpus"], serde_json::json!(want_cpus), "DESIGN [207]: cpus for {docker:?}");
    assert_eq!(parsed["memory"], serde_json::json!(want_memory_bytes.to_string()), "DESIGN [207],[426]: memory in whole-MiB bytes for {docker:?}");
    assert_eq!(parsed["disk"], serde_json::json!("100GiB"), "DESIGN [207]: 100 GiB disk");
    assert_eq!(parsed["vmType"], serde_json::json!("vz"), "DESIGN [207]: Apple Virtualization.framework");
    assert_eq!(parsed["vmOpts"]["vz"]["rosetta"]["enabled"], serde_json::json!(false), "DESIGN [516]: Rosetta stays off");
    assert_eq!(parsed["mounts"], serde_json::json!([]), "DESIGN [207]: no host mounts");
    assert_eq!(parsed["containerd"], serde_json::json!({"system": false, "user": false}), "DESIGN [207]: no containerd");
    assert_eq!(parsed["param"]["release"], serde_json::json!(PINNED_DOCKER), "DESIGN [203]: pinned Docker release");
    assert!(parsed["images"].as_array().is_some_and(|images| !images.is_empty() && images.iter().all(|image| image["digest"].as_str().is_some_and(|digest| digest.starts_with("sha512:")))), "DESIGN [207],[413]: Debian 13 image pinned by digest");
    assert!(parsed["portForwards"].as_array().is_some_and(|forwards| forwards.iter().any(|forward| forward["guestSocket"].as_str() == Some("/var/run/docker.sock"))), "DESIGN [207]: docker.sock forwarded");
    Ok(())
}

#[rstest]
// DESIGN [205], [206]: LIMA_HOME is `<home>/.zirbana/lima`; resolved home of 55 bytes passes, 56 bytes is refused naming path and byte count.
#[case::typical_home("/Users/dev", Ok("/Users/dev/.zirbana/lima"))]
#[case::exact_55_bytes(&format!("/Users/{}", "a".repeat(48)), Ok(&format!("/Users/{}/.zirbana/lima", "a".repeat(48))))]
#[case::past_55_bytes_at_56(&format!("/Users/{}", "a".repeat(49)), Err(56_usize))]
fn guest_environment_sets_lima_home_and_refuses_home_past_55_bytes(#[case] home: &str, #[case] expected: Result<&str, usize>) {
    let result = plan_file(&Docker::default(), non_zero_usize(4), non_zero_u64(8 * GIB), Path::new(home));
    match expected {
        Ok(lima_home) => assert_matches!(result, Ok(spec) if spec.environment.into_iter().collect::<BTreeMap<_, _>>() == BTreeMap::from([("LIMA_HOME", PathBuf::from(lima_home))]), "home {home}"),
        Err(bytes) => assert_matches!(result, Err(GuestPlanError::HomeTooLong { path, length }) if path == Path::new(home) && length == bytes, "home {home} ({bytes} bytes)"),
    }
}

// --- [GUEST_DECISION]

#[rstest]
// DESIGN [208], [210], [426], [429], [515]: absent starts; running or stopped matching stays unchanged (stopped starts); cpus, byte-exact memory, or release drift restarts.
#[case::absent_nothing_stated(_, _, Observed::Absent, &[], Guest::Start)]
#[case::absent_sized("4", "8GiB", Observed::Absent, &[], Guest::Start)]
#[case::running_nothing_stated(_, _, Observed::Listed(listing("Running", 4, 6 * GIB, PINNED_DOCKER)), &[], Guest::Unchanged)]
#[case::running_both_match("4", "6GiB", Observed::Listed(listing("Running", 4, 6 * GIB, PINNED_DOCKER)), &[], Guest::Unchanged)]
#[case::running_6gb_matches_5722_mib(_, "6GB", Observed::Listed(listing("Running", 4, 5722 * MIB, PINNED_DOCKER)), &[], Guest::Unchanged)]
#[case::running_6gb_raw_bytes_restarts(_, "6GB", Observed::Listed(listing("Running", 4, 6_000_000_000, PINNED_DOCKER)), &["web"], Guest::Restart { containers: vec!["web".to_owned()] })]
#[case::running_below_mib_matches_one_mib(_, "1KiB", Observed::Listed(listing("Running", 4, MIB, PINNED_DOCKER)), &[], Guest::Unchanged)]
#[case::running_below_mib_raw_1024_restarts(_, "1KiB", Observed::Listed(listing("Running", 4, 1024, PINNED_DOCKER)), &[], Guest::Restart { containers: vec![] })]
#[case::running_memory_byte_short(_, "6GiB", Observed::Listed(listing("Running", 4, 6 * GIB - 1, PINNED_DOCKER)), &[], Guest::Restart { containers: vec![] })]
#[case::running_memory_byte_over(_, "6GiB", Observed::Listed(listing("Running", 4, 6 * GIB + 1, PINNED_DOCKER)), &[], Guest::Restart { containers: vec![] })]
#[case::running_cpus_differ("6", "6GiB", Observed::Listed(listing("Running", 4, 6 * GIB, PINNED_DOCKER)), &["api", "db"], Guest::Restart { containers: vec!["api".to_owned(), "db".to_owned()] })]
#[case::running_release_differs(_, _, Observed::Listed(listing("Running", 4, 6 * GIB, "29.9.3")), &["api"], Guest::Restart { containers: vec!["api".to_owned()] })]
#[case::stopped_matching_sizes_starts("4", "6GiB", Observed::Listed(listing("Stopped", 4, 6 * GIB, PINNED_DOCKER)), &[], Guest::Start)]
#[case::stopped_differing_memory_restarts("4", "8GiB", Observed::Listed(listing("Stopped", 4, 6 * GIB, PINNED_DOCKER)), &[], Guest::Restart { containers: vec![] })]
#[case::stopped_differing_release_restarts(_, _, Observed::Listed(listing("Stopped", 4, 6 * GIB, "29.9.3")), &[], Guest::Restart { containers: vec![] })]
fn absent_or_unstarted_guest_starts_and_running_or_stopped_drift_restarts(
    #[case(opt)] cpus: Option<NonZero<u16>>,
    #[case(opt)] memory: Option<Size>,
    #[case] observed: Observed,
    #[case] running_containers: &[&str],
    #[case] want: Guest,
) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let docker = Docker { cpus, memory, start: None };
    let containers = running_containers.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
    assert_eq!(guest(&docker, &observed, &containers)?, want, "docker: {docker:?}, observed: {observed:?}");
    Ok(())
}

#[rstest]
// DESIGN [210], STANDARD.md:61: malformed `limactl list --json` fails at its field path even when `Docker::default()` states no size.
#[case::empty("", &[], Category::Eof)]
#[case::no_fields("{}", &[], Category::Data)]
#[case::list("[4,6442450944]", &[], Category::Data)]
#[case::cpus_negative(r#"{"status":"Running","cpus":-1,"memory":6442450944,"config":{"param":{"release":"29.10.1"}}}"#, &["cpus"], Category::Data)]
#[case::cpus_overflow(r#"{"status":"Running","cpus":65536,"memory":6442450944,"config":{"param":{"release":"29.10.1"}}}"#, &["cpus"], Category::Data)]
#[case::memory_float(r#"{"status":"Running","cpus":4,"memory":6.5,"config":{"param":{"release":"29.10.1"}}}"#, &["memory"], Category::Data)]
#[case::trailing_object(&format!("{}{}", String::from_utf8_lossy(&listing("Running", 4, 6 * GIB, PINNED_DOCKER)), r#"{"name":"other"}"#), &[], Category::Syntax)]
#[case::invalid_utf8_via_bytes("\u{0000}", &[], Category::Syntax)]
fn unreadable_lima_listing_fails_at_its_path(
    #[values(Docker::default(), Docker { cpus: Some(non_zero_u16(4)), memory: Some(Size(non_zero_u64(6 * GIB))), start: None })] docker: Docker,
    #[case] raw: &str,
    #[case] path: &[&str],
    #[case] category: Category,
) {
    let refused = guest(&docker, &Observed::Listed(raw.as_bytes().to_vec()), &[]);
    assert_matches!(
        refused,
        Err(error) if error.path().iter().map(ToString::to_string).eq(path.iter().copied()) && error.inner().classify() == category,
        "docker: {docker:?}, raw: {raw:?}, refused: {refused:?}"
    );
}

// --- [STEPS]

#[rstest]
// DESIGN [208], [210], [440]: Unchanged takes no step; Start starts `zirbana`; Restart stops, edits, then starts, forwarding edit args verbatim.
#[case::unchanged(Guest::Unchanged, vec![])]
#[case::start(Guest::Start, vec![vec!["start", "--tty=false", "zirbana"]])]
#[case::restart(
    Guest::Restart { containers: vec!["api".to_owned()] },
    vec![
        vec!["stop", "zirbana"],
        vec!["edit", "--tty=false", "--sentinel-arg", "zirbana"],
        vec!["start", "--tty=false", "zirbana"],
    ]
)]
fn guest_steps_carry_out_start_restart_and_unchanged(#[case] decision: Guest, #[case] expected: Vec<Vec<&str>>) {
    let edit_sentinel = vec!["edit".to_owned(), "--tty=false".to_owned(), "--sentinel-arg".to_owned(), "zirbana".to_owned()];
    assert_eq!(steps(&decision, edit_sentinel), expected.into_iter().map(|step| step.into_iter().map(str::to_owned).collect::<Vec<_>>()).collect::<Vec<_>>());
    assert_eq!(LIST, ["list", "--json", "zirbana"], "DESIGN [210]: list command");
}

// --- [PINS]

const PIN: &str = concat!(
    "\n",
    "malformed_one_word\n",
    "malformed_two https://example.com/short\n",
    "x86_64 https://example.com/v1.2.3/tool-x86_64 1111111111111111111111111111111111111111111111111111111111111111\n",
    "aarch64\thttps://example.com/v1.2.3/tool-arm64\t2222222222222222222222222222222222222222222222222222222222222222\r\n",
    "arm64 https://example.com/v1.2.3/tool-arm64 3333333333333333333333333333333333333333333333333333333333333333 signed\n",
);

#[rstest]
#[case::first_valid_after_short_and_blank(PIN, "x86_64", Some(("https://example.com/v1.2.3/tool-x86_64", "1111111111111111111111111111111111111111111111111111111111111111")))]
#[case::tab_and_crlf_row(PIN, "aarch64", Some(("https://example.com/v1.2.3/tool-arm64", "2222222222222222222222222222222222222222222222222222222222222222")))]
#[case::unlisted(PIN, "riscv64", None)]
#[case::prefix_of_listed(PIN, "x86", None)]
#[case::one_word_row(PIN, "malformed_one_word", None)]
#[case::two_word_row(PIN, "malformed_two", None)]
#[case::four_word_row(PIN, "arm64", None)]
#[case::empty_pin("", "aarch64", None)]
fn pin_names_the_file_of_each_architecture_it_lists(#[case] pin: &str, #[case] arch: &str, #[case] want: Option<(&str, &str)>) {
    assert_eq!(pinned(pin, arch), want, "DESIGN [413]: arch `{arch}`");
}

#[test]
fn lima_pin_holds_release_archive_and_lowercase_sha256() {
    // DESIGN [413] + ARCHITECTURE.md:571 (Apple silicon alone).
    const LIMA_PIN: &str = include_str!("../../crates/drivers/src/docker/lima.pin");
    let found = pinned(LIMA_PIN, "aarch64");
    assert_matches!(
        found,
        Some((url, sha256)) if url.starts_with("https://github.com/lima-vm/lima/releases/download/")
            && url.ends_with("-Darwin-arm64.tar.gz")
            && sha256.len() == 64
            && sha256.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
        "DESIGN [413]: aarch64 entry of lima.pin: {found:?}"
    );
}

// --- [PROPERTIES]

proptest! {
    #![proptest_config(Config { failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))), ..Config::default() })]

    #[test]
    fn every_guest_file_rounds_memory_to_whole_mebibytes_with_floor_one(
        cpus in prop::option::of(1_u16..),
        memory in prop::option::of(boundary_bytes()),
        processors in 1_usize..,
        mac in boundary_bytes(),
    ) {
        let docker = Docker { cpus: cpus.map(non_zero_u16), memory: memory.map(|bytes| Size(non_zero_u64(bytes))), start: None };
        let spec = plan_file(&docker, non_zero_usize(processors), non_zero_u64(mac), Path::new("/Users/dev"))?;
        let parsed: serde_json::Value = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&spec.config_json))?;
        let want_bytes = (memory.unwrap_or(mac / 2) / MIB).max(1) * MIB;
        prop_assert_eq!(parsed["cpus"].as_u64(), Some(cpus.map_or(processors as u64, u64::from)));
        prop_assert_eq!(parsed["memory"].as_str(), Some(want_bytes.to_string().as_str()));
    }

    #[test]
    fn every_guest_matching_its_stated_sizes_and_release_stays_unchanged(
        cpus in prop::option::of(1_u16..),
        memory in prop::option::of(boundary_bytes()),
        reported_cpu in any::<u16>(),
        reported_memory in boundary_bytes(),
    ) {
        let docker = Docker { cpus: cpus.map(non_zero_u16), memory: memory.map(|bytes| Size(non_zero_u64(bytes))), start: None };
        let bytes = memory.map_or(reported_memory, |stated| (stated / MIB).max(1) * MIB);
        let observed = Observed::Listed(listing("Running", cpus.unwrap_or(reported_cpu), bytes, PINNED_DOCKER));
        prop_assert_eq!(guest(&docker, &observed, &[])?, Guest::Unchanged);
    }

    #[test]
    fn every_guest_differing_in_any_stated_size_or_release_restarts(
        (cpus, memory, bad_cpu, bad_bytes) in (1_u16.., boundary_bytes()).prop_flat_map(|(cpus, memory)| {
            let given = (memory / MIB).max(1) * MIB;
            let cpu_other = prop_oneof![Just(cpus.wrapping_sub(1)), Just(cpus.wrapping_add(1)), any::<u16>().prop_filter("differs", move |value| *value != cpus)];
            let mem_other = prop_oneof![Just(given.saturating_sub(1)), Just(given.saturating_add(1)), Just(given.saturating_sub(MIB)), Just(given.saturating_add(MIB))];
            (Just(cpus), Just(memory), cpu_other, mem_other)
        })
    ) {
        let given = (memory / MIB).max(1) * MIB;
        let cpu_only = Docker { cpus: Some(non_zero_u16(cpus)), memory: None, start: None };
        let mem_only = Docker { cpus: None, memory: Some(Size(non_zero_u64(memory))), start: None };
        prop_assert_eq!(guest(&cpu_only, &Observed::Listed(listing("Running", bad_cpu, given, PINNED_DOCKER)), &[])?, Guest::Restart { containers: vec![] });
        prop_assert_eq!(guest(&mem_only, &Observed::Listed(listing("Running", cpus, bad_bytes, PINNED_DOCKER)), &[])?, Guest::Restart { containers: vec![] });
    }
}
```
Specs: [docs/DESIGN.md:504-511](docs/DESIGN.md), [docs/DESIGN.md:1433-1440](docs/DESIGN.md), [docs/DESIGN.md:1643-1670](docs/DESIGN.md), [docs/DESIGN.md:1745-1746](docs/DESIGN.md), [docs/ARCHITECTURE.md:167,174,571](docs/ARCHITECTURE.md), [docs/STANDARD.md:214,223-224](docs/STANDARD.md).

---

### [02] [tests/src/session.rs:205-238](tests/src/session.rs) and [:180-201](tests/src/session.rs) — Two missing partitions let boundary/ordering mutations in `Counts::idle` and `Counts::next` pass all 62 tests green

Every `true` case in `process_is_idle_a_minute_after_it_holds_no_label_and_runs_no_removal` (`:208,209,210,218,219,226`) checks `idle` at exact `free + 60_000 ms`, so mutating `at <= now` to `at == now` in [crates/planner/src/session.rs:96](crates/planner/src/session.rs) leaves all 62 tests green; similarly, `the_earlier_of_two_closes` (`:186-189`) closes `TOOLS` (which sorts *after* `RUNNER` in `BTreeMap`) earlier than `RUNNER`, so mutating `.min()` to `.last()` in [crates/planner/src/session.rs:91](crates/planner/src/session.rs) leaves all 62 tests green. Additionally, `:172` (`due_and_not_yet_read`) calls `.due(after(10_000))` 1s *before* `RUNNER` falls due at 11s, `:217` tests 1 ms instead of 1 ns before the minute after `removed`, `removing()` (`:53`) hides inputs and produces non-monotonic timelines in `:152,193,221,232`, `static STARTED` (`:40-41`) forces `#[expect(clippy::disallowed_methods)]` where `rstest::Context::start` (`rstest-0.29.0/src/context.rs:13`) supplies a per-test `Instant` cleanly, and there is no stateful property test over `Counts` (`skills/test/references/generated.md:51-79`).

Replace lines `31-54` and `72-238` of [tests/src/session.rs](tests/src/session.rs) (keeping `caller_label_is_the_sha256_of_its_process_id_and_start_in_decimal` at `:58-70` untouched):

```rust
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use proptest::prelude::{Strategy as _, prop, prop_assert, prop_assert_eq, prop_oneof, proptest};
use proptest::test_runner::{Config, FileFailurePersistence};
use rstest::{Context, rstest};
use zirbana_planner::session::{Counts, label};

const RUNNER: &str = "8368f8b86037745d32d78f86ec1cc98e008cbf6f03f2e6dcac3e8ce20df3b01c";
const TOOLS: &str = "tools.local";

#[derive(Debug, Clone, Copy)]
enum Step {
    Held(&'static str),
    Closed(&'static str, u64),
    Due(u64),
    Removed(&'static str, u64),
}

fn replay(started: Instant, steps: &[Step]) -> Counts {
    steps.iter().fold(Counts::new(started), |counts, step| match *step {
        Step::Held(label) => counts.held(label),
        Step::Closed(label, millis) => counts.closed(label, started + Duration::from_millis(millis)),
        Step::Due(millis) => counts.due(started + Duration::from_millis(millis)).0,
        Step::Removed(label, millis) => counts.removed(label, started + Duration::from_millis(millis)),
    })
}

// --- [DUE]

#[rstest]
#[case::a_nanosecond_before_ten_seconds(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000)], Duration::new(10, 999_999_999), &[])]
#[case::at_ten_seconds(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000)], Duration::from_millis(11_000), &[RUNNER])]
#[case::a_minute_on(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000)], Duration::from_millis(61_000), &[RUNNER])]
#[case::two_holds_one_close(&[Step::Held(RUNNER), Step::Held(RUNNER), Step::Closed(RUNNER, 1_000)], Duration::from_millis(60_000), &[])]
#[case::three_holds_two_closes(&[Step::Held(RUNNER), Step::Held(RUNNER), Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Closed(RUNNER, 2_000)], Duration::from_millis(60_000), &[])]
#[case::two_holds_two_closes_before_the_last_wait(&[Step::Held(RUNNER), Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Closed(RUNNER, 6_000)], Duration::new(15, 999_999_999), &[])]
#[case::two_holds_two_closes_after_the_last_wait(&[Step::Held(RUNNER), Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Closed(RUNNER, 6_000)], Duration::from_millis(16_000), &[RUNNER])]
#[case::a_close_of_a_closed_label(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Closed(RUNNER, 9_000)], Duration::from_millis(11_000), &[RUNNER])]
#[case::held_again_inside_the_wait(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Held(RUNNER)], Duration::from_millis(60_000), &[])]
#[case::held_again_then_closed_again(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Held(RUNNER), Step::Closed(RUNNER, 8_000)], Duration::new(17, 999_999_999), &[])]
#[case::held_again_then_closed_again_past_its_wait(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Held(RUNNER), Step::Closed(RUNNER, 8_000)], Duration::from_millis(18_000), &[RUNNER])]
#[case::two_labels_one_closed(&[Step::Held(RUNNER), Step::Held(TOOLS), Step::Closed(RUNNER, 1_000)], Duration::from_millis(60_000), &[RUNNER])]
#[case::two_labels_closed_one_due(&[Step::Held(RUNNER), Step::Held(TOOLS), Step::Closed(TOOLS, 1_000), Step::Closed(RUNNER, 2_000)], Duration::from_millis(11_999), &[TOOLS])]
#[case::two_labels_closed_both_due(&[Step::Held(RUNNER), Step::Held(TOOLS), Step::Closed(RUNNER, 1_000), Step::Closed(TOOLS, 2_000)], Duration::from_millis(12_000), &[RUNNER, TOOLS])]
#[case::due_once(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000)], Duration::from_millis(12_000), &[])]
#[case::closed_while_removing_with_no_hold(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Closed(RUNNER, 12_000), Step::Removed(RUNNER, 13_000)], Duration::from_millis(60_000), &[])]
#[case::removed(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Removed(RUNNER, 11_500)], Duration::from_millis(60_000), &[])]
#[case::removed_then_held_and_closed_again(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Removed(RUNNER, 11_500), Step::Held(RUNNER), Step::Closed(RUNNER, 20_000)], Duration::from_millis(30_000), &[RUNNER])]
#[case::held_and_closed_again_while_removing(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER), Step::Closed(RUNNER, 12_000)], Duration::from_millis(30_000), &[])]
#[case::held_and_closed_again_while_removing_then_removed_before_wait(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER), Step::Closed(RUNNER, 12_000), Step::Removed(RUNNER, 15_000)], Duration::new(21, 999_999_999), &[])]
#[case::held_and_closed_again_while_removing_then_removed_at_wait(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER), Step::Closed(RUNNER, 12_000), Step::Removed(RUNNER, 15_000)], Duration::from_millis(22_000), &[RUNNER])]
#[case::held_and_closed_again_while_removing_then_removed_past_wait(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER), Step::Closed(RUNNER, 12_000), Step::Removed(RUNNER, 31_000)], Duration::from_millis(31_000), &[RUNNER])]
#[case::held_while_removing_then_removed(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER), Step::Removed(RUNNER, 11_500)], Duration::from_millis(60_000), &[])]
#[case::held_while_removing_removed_then_closed(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER), Step::Removed(RUNNER, 11_500), Step::Closed(RUNNER, 20_000)], Duration::from_millis(30_000), &[RUNNER])]
#[case::one_label_removing_and_another_due(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(TOOLS), Step::Closed(TOOLS, 12_000)], Duration::from_millis(22_000), &[TOOLS])]
#[case::closed_never_held(&[Step::Closed(RUNNER, 1_000)], Duration::from_millis(60_000), &[])]
#[case::never_held(&[], Duration::from_millis(60_000), &[])]
fn labels_due_follow_the_count_of_each_its_last_close_and_its_removal(#[context] ctx: Context, #[case] steps: &[Step], #[case] read_at: Duration, #[case] want: &[&str]) {
    let (counts, due) = replay(ctx.start, steps).due(ctx.start + read_at);
    let want = want.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<_>>();
    assert_eq!(due, want, "DESIGN [247], [436]: steps {steps:?}, read at {read_at:?}, counts then {counts:?}");
}

// --- [REMOVING]

#[rstest]
#[case::its_removal_runs(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000)], RUNNER, true)]
#[case::held_again_while_its_removal_runs(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER)], RUNNER, true)]
#[case::its_removal_ended(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Removed(RUNNER, 11_500)], RUNNER, false)]
#[case::held_again_and_its_removal_ended(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER), Step::Removed(RUNNER, 11_500)], RUNNER, false)]
#[case::another_labels_removal_runs(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000)], TOOLS, false)]
#[case::closed_and_not_yet_due(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000)], RUNNER, false)]
#[case::due_called_before_ten_seconds(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(10_000)], RUNNER, false)]
#[case::never_held(&[], RUNNER, false)]
fn hold_of_a_label_whose_removal_runs_waits_for_its_end(#[context] ctx: Context, #[case] steps: &[Step], #[case] target: &str, #[case] want: bool) {
    let counts = replay(ctx.start, steps);
    assert_eq!(counts.removing(target), want, "DESIGN [437]: steps {steps:?}, label {target}, counts {counts:?}");
}

// --- [NEXT]

#[rstest]
#[case::never_held(&[], 60_000)]
#[case::closed_never_held(&[Step::Closed(RUNNER, 1_000)], 60_000)]
#[case::removed_never_held(&[Step::Removed(RUNNER, 10_000)], 60_000)]
#[case::held(&[Step::Held(RUNNER)], _)]
#[case::two_holds_one_close(&[Step::Held(RUNNER), Step::Held(RUNNER), Step::Closed(RUNNER, 1_000)], _)]
#[case::held_again_inside_the_wait(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Held(RUNNER)], _)]
#[case::closed(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000)], 11_000)]
// Both map orders so `.min()` vs `.first()` / `.last()` each fail.
#[case::earlier_of_two_closes_second_key(&[Step::Held(RUNNER), Step::Held(TOOLS), Step::Closed(TOOLS, 1_000), Step::Closed(RUNNER, 2_000)], 11_000)]
#[case::earlier_of_two_closes_first_key(&[Step::Held(RUNNER), Step::Held(TOOLS), Step::Closed(RUNNER, 1_000), Step::Closed(TOOLS, 2_000)], 11_000)]
#[case::one_held_one_closed(&[Step::Held(RUNNER), Step::Held(TOOLS), Step::Closed(TOOLS, 3_000)], 13_000)]
#[case::removing_alone(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000)], _)]
#[case::held_and_closed_again_while_removing(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER), Step::Closed(RUNNER, 12_000)], _)]
#[case::removing_reclosed_earlier_than_other_closed(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER), Step::Closed(RUNNER, 12_000), Step::Held(TOOLS), Step::Closed(TOOLS, 15_000)], 25_000)]
#[case::removing_and_another_closed(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(TOOLS), Step::Closed(TOOLS, 14_000)], 24_000)]
#[case::removed(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Removed(RUNNER, 11_500)], 71_500)]
#[case::one_label_removed_and_another_held(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(TOOLS), Step::Removed(RUNNER, 11_500)], _)]
#[case::held_and_closed_again_while_removing_then_removed(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER), Step::Closed(RUNNER, 12_000), Step::Removed(RUNNER, 15_000)], 22_000)]
fn serve_next_wakes_when_a_label_falls_due_or_the_process_falls_idle(#[context] ctx: Context, #[case] steps: &[Step], #[case(opt)] want_millis: Option<u64>) {
    let counts = replay(ctx.start, steps);
    let want = want_millis.map(|millis| ctx.start + Duration::from_millis(millis));
    assert_eq!(counts.next(), want, "DESIGN [439]: steps {steps:?}, counts {counts:?}, want {want_millis:?} ms");
}

// --- [IDLE]

#[rstest]
#[case::never_held_a_nanosecond_before_a_minute(&[], Duration::new(59, 999_999_999), false)]
#[case::never_held_at_a_minute(&[], Duration::from_millis(60_000), true)]
#[case::never_held_past_a_minute(&[], Duration::from_millis(61_000), true)]
#[case::closed_never_held_at_a_minute(&[Step::Closed(RUNNER, 1_000)], Duration::from_millis(60_000), true)]
#[case::removed_never_held(&[Step::Removed(RUNNER, 10_000)], Duration::from_millis(60_000), true)]
#[case::holding_a_label(&[Step::Held(RUNNER)], Duration::from_millis(3_600_000), false)]
#[case::waiting_on_a_removal(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000)], Duration::from_millis(3_600_000), false)]
#[case::its_removal_running(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000)], Duration::from_millis(3_600_000), false)]
#[case::held_while_its_removal_runs(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(RUNNER), Step::Removed(RUNNER, 11_500)], Duration::from_millis(3_600_000), false)]
#[case::removed_a_nanosecond_before_a_minute_since(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Removed(RUNNER, 11_500)], Duration::new(71, 499_999_999), false)]
#[case::removed_a_minute_since(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Removed(RUNNER, 11_500)], Duration::from_millis(71_500), true)]
#[case::removed_past_a_minute_since(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Removed(RUNNER, 11_500)], Duration::from_millis(120_000), true)]
#[case::removed_twice(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Removed(RUNNER, 11_500), Step::Removed(RUNNER, 30_000)], Duration::from_millis(71_500), true)]
#[case::two_removals_before_a_minute_since_the_last(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(TOOLS), Step::Closed(TOOLS, 12_000), Step::Removed(RUNNER, 13_000), Step::Due(22_000), Step::Removed(TOOLS, 25_000)], Duration::new(84, 999_999_999), false)]
#[case::two_removals_a_minute_since_the_last(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(TOOLS), Step::Closed(TOOLS, 12_000), Step::Removed(RUNNER, 13_000), Step::Due(22_000), Step::Removed(TOOLS, 25_000)], Duration::from_millis(85_000), true)]
#[case::one_label_removed_and_another_held(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(TOOLS), Step::Removed(RUNNER, 11_500)], Duration::from_millis(3_600_000), false)]
#[case::one_label_removed_and_another_waiting(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(TOOLS), Step::Closed(TOOLS, 12_000), Step::Removed(RUNNER, 13_000)], Duration::from_millis(3_600_000), false)]
#[case::one_label_removed_and_another_still_removing(&[Step::Held(RUNNER), Step::Closed(RUNNER, 1_000), Step::Due(11_000), Step::Held(TOOLS), Step::Closed(TOOLS, 12_000), Step::Due(22_000), Step::Removed(RUNNER, 23_000)], Duration::from_millis(3_600_000), false)]
fn process_is_idle_a_minute_after_it_holds_no_label_and_runs_no_removal(#[context] ctx: Context, #[case] steps: &[Step], #[case] read_at: Duration, #[case] want: bool) {
    let counts = replay(ctx.start, steps);
    assert_eq!(counts.idle(ctx.start + read_at), want, "DESIGN [247]: steps {steps:?}, read at {read_at:?}, counts {counts:?}");
}

// --- [PROPERTIES]

#[derive(Debug, Clone, Copy)]
enum Command {
    Hold(usize),
    Close(usize, u64),
    Due(u64),
    Remove(usize, u64),
}

fn command_strategy() -> impl proptest::strategy::Strategy<Value = Command> {
    let delta = prop_oneof![Just(0_u64), Just(1_000), Just(9_999), Just(10_000), Just(60_000), 0_u64..15_000];
    prop_oneof![
        3 => (0_usize..3).prop_map(Command::Hold),
        3 => (0_usize..3, delta.clone()).prop_map(|(slot, millis)| Command::Close(slot, millis)),
        2 => delta.clone().prop_map(Command::Due),
        2 => (0_usize..3, delta).prop_map(|(slot, millis)| Command::Remove(slot, millis)),
    ]
}

proptest! {
    #![proptest_config(Config { failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))), ..Config::default() })]

    /// Every monotonic sequence of operations matches a plain reference map, and `next()` names the exact earliest instant `idle` or `due` fires (DESIGN [247], [436]-[439]).
    #[test]
    fn counts_matches_reference_model_and_next_predicts_every_wakeup(commands in prop::collection::vec(command_strategy(), 0..40)) {
        const LABELS: [&str; 3] = [RUNNER, TOOLS, "zeta.local"];
        let origin = Context::new(module_path!(), "counts_matches_reference_model_and_next_predicts_every_wakeup", None, None).start;
        let mut now = origin;
        let mut counts = Counts::new(origin);
        let mut open = BTreeMap::<&str, usize>::new();
        let mut closed_at = BTreeMap::<&str, Instant>::new();
        let mut removing = BTreeSet::<&str>::new();
        let mut free_since = origin;

        for command in commands {
            match command {
                Command::Hold(slot) => {
                    let target = LABELS.get(slot).copied().unwrap_or(RUNNER);
                    counts = counts.held(target);
                    *open.entry(target).or_insert(0) += 1;
                    closed_at.remove(target);
                }
                Command::Close(slot, delta) => {
                    let target = LABELS.get(slot).copied().unwrap_or(RUNNER);
                    now += Duration::from_millis(delta);
                    counts = counts.closed(target, now);
                    if let Some(held) = open.get_mut(target) {
                        *held -= 1;
                        if *held == 0 {
                            open.remove(target);
                            closed_at.insert(target, now);
                        }
                    }
                }
                Command::Due(delta) => {
                    now += Duration::from_millis(delta);
                    let (updated, got) = counts.due(now);
                    counts = updated;
                    let want = closed_at
                        .iter()
                        .filter(|&(target, at)| !removing.contains(target) && *at + Duration::from_secs(10) <= now)
                        .map(|(&target, _)| target)
                        .collect::<BTreeSet<_>>();
                    for target in &want {
                        closed_at.remove(target);
                        removing.insert(target);
                    }
                    prop_assert_eq!(got, want.iter().map(|target| (*target).to_owned()).collect::<BTreeSet<_>>());
                }
                Command::Remove(slot, delta) => {
                    let target = LABELS.get(slot).copied().unwrap_or(RUNNER);
                    now += Duration::from_millis(delta);
                    counts = counts.removed(target, now);
                    if removing.remove(target) {
                        free_since = now;
                    }
                }
            }

            for target in LABELS {
                prop_assert_eq!(counts.removing(target), removing.contains(target));
            }
            let model_next = if open.is_empty() && closed_at.is_empty() && removing.is_empty() {
                Some(free_since + Duration::from_mins(1))
            } else {
                closed_at.iter().filter(|&(target, _)| !removing.contains(target)).map(|(_, at)| *at + Duration::from_secs(10)).min()
            };
            prop_assert_eq!(counts.next(), model_next);
            let model_idle = open.is_empty() && closed_at.is_empty() && removing.is_empty() && free_since + Duration::from_mins(1) <= now;
            prop_assert_eq!(counts.idle(now), model_idle);
            if let Some(wake) = counts.next() {
                let before = wake.checked_sub(Duration::from_nanos(1)).unwrap_or(wake);
                if before < wake {
                    prop_assert!(!counts.idle(before));
                }
            }
        }
    }
}
```
Specs: [docs/DESIGN.md:1477](docs/DESIGN.md), [docs/DESIGN.md:1666-1669](docs/DESIGN.md).

---

### [03] [tests/src/metrics.rs:119-159](tests/src/metrics.rs) — Vacuous pass when `metadata.resolve` is `None`, incomplete `EFFECTS` blocklist missing I/O crates already in `Cargo.toml` / `STANDARD.md`, and single-reader top-level helper `reached`

`metadata.resolve.iter().flat_map(...)` (`:146-149`) silently turns `None` into an empty graph and passes with zero leaks; `EFFECTS` (`:122-144`) omits `tar` (`Cargo.toml:94`), `hyper-rustls` (`Cargo.toml:89`), `rand` (`STANDARD.md:101`), `age` (`STANDARD.md:84`), `opendal` (`STANDARD.md:83`), and `tracing-subscriber` (`STANDARD.md` ledger), so a pure crate adding `tar` or `hyper-rustls` passes green; and `reached` (`:107-116`) has only one real reader once its self-test is deleted (`skills/coding/SKILL.md:50`, `STANDARD.md:30`).

Delete `reached` (`:107-116`) at top level and replace `pure_crates_reach_no_crate_that_does_io` (`:119-159`) with:

```rust
#[test]
fn pure_crates_reach_no_crate_that_does_io() -> Result<(), cargo_metadata::Error> {
    const PURE: [&str; 7] = ["zirbana-types", "zirbana-document", "zirbana-resolver", "zirbana-planner", "zirbana-catalog", "zirbana-providers", "zirbana-codegen"];
    // Every ledger or banned crate whose work is I/O (STANDARD.md section 03, Cargo.toml), beside every non-pure workspace crate.
    const EFFECTS: [&str; 29] = [
        "age",
        "assert_cmd",
        "bollard",
        "cargo_metadata",
        "clap",
        "fs-err",
        "git2",
        "gix",
        "hyper",
        "hyper-rustls",
        "hyper-util",
        "ignore",
        "kube",
        "object_store",
        "opendal",
        "rand",
        "redis",
        "reqwest",
        "rmcp",
        "russh",
        "russh-sftp",
        "rustix",
        "service-manager",
        "sqlx",
        "sysinfo",
        "tar",
        "tempfile",
        "tokio",
        "tokio-util",
    ];
    let metadata = MetadataCommand::new().exec()?;
    let Some(resolve) = metadata.resolve.as_ref() else {
        assert_matches!(metadata.resolve, Some(_), "cargo metadata returned no dependency resolve graph");
        return Ok(());
    };
    let linked = resolve
        .nodes
        .iter()
        .map(|node| (&node.id, node.deps.iter().filter(|dep| dep.dep_kinds.iter().any(|info| info.kind != DependencyKind::Development)).map(|dep| &dep.pkg).collect::<Vec<_>>()))
        .collect::<BTreeMap<_, _>>();
    let effecting = |package: &&Package| EFFECTS.contains(&package.name.as_str()) || (metadata.workspace_members.contains(&package.id) && !PURE.contains(&package.name.as_str()));
    let effects = metadata.packages.iter().filter(effecting).map(|package| (&package.id, package.name.as_str())).collect::<BTreeMap<_, _>>();
    let pure = metadata.workspace_packages().into_iter().filter(|package| PURE.contains(&package.name.as_str())).collect::<Vec<_>>();
    assert_eq!(pure.iter().map(|package| package.name.as_str()).collect::<BTreeSet<_>>(), BTreeSet::from(PURE), "each pure crate the specs name is a workspace member");
    let reached = |root| {
        let (mut seen, mut pending) = (BTreeSet::new(), vec![root]);
        while let Some(id) = pending.pop() {
            if seen.insert(id) {
                pending.extend(linked.get(&id).into_iter().flatten().copied());
            }
        }
        seen
    };
    let leaks = pure.iter().flat_map(|package| reached(&package.id).into_iter().filter_map(|id| effects.get(id)).map(|effect| (package.name.as_str(), *effect))).collect::<Vec<_>>();
    assert_eq!(leaks, Vec::<(&str, &str)>::new(), "a pure crate links, through any normal or build edge, a crate whose work is I/O");
    Ok(())
}
```
Specs: [docs/STANDARD.md:46,83-101](docs/STANDARD.md), [docs/ARCHITECTURE.md:80,514](docs/ARCHITECTURE.md).

---

### [04] [tests/src/metrics.rs:71-116,161-285](tests/src/metrics.rs) — Junk to delete whole and rebuild: 7 helper self-tests with no production break, `const HELD` hidden offsets, redundant `MetricsError::Ignore`, and ancestor `.gitignore` leak in `walked`

Five test functions (`walk_reaches_each_crate_linked_from_its_root` `:161`, `unparsable_file_is_refused_in_place_of_counted` `:229`, `walk_counts_the_rust_files_its_ignore_files_keep_with_no_git_folder` `:235`, `walk_refuses_an_ignore_file_it_cannot_read` `:252`, `walk_names_the_file_it_cannot_parse` `:262`) test private helpers or `syn`/`ignore` wrappers with zero production break; two more (`:172-226`) hide every expected number behind `const HELD` offsets (`:170`) and mash 8 width/length cases into one `(14, 16)` tuple; `MetricsError::Ignore { entry }` (`:77-78`) duplicates `MetricsError::Walk(#[from] ignore::Error)` (`xtask/src/lib.rs:90` uses `source.clone()` directly); and `walked` (`:94`) leaves `WalkBuilder::parents(true)` enabled, so an ancestor `.gitignore` outside the repo silently drops `.rs` files from Gate `[11]`.

Delete `:77-78`, `:107-116`, `:161-269` whole; replace `MetricsError` (`:71-83`) and `walked` (`:93-105`), and rebuild only the non-trivial census threshold/AST rules cleanly from `Counts::default()` (note: these 3 census-rule tests remain self-checks of Gate `[11]` unless the census logic moves into `xtask`):

```rust
#[derive(Debug, thiserror::Error)]
enum MetricsError {
    #[error(transparent)]
    Workspace(#[from] cargo_metadata::Error),
    #[error(transparent)]
    Walk(#[from] ignore::Error),
    #[error(transparent)]
    Read(#[from] io::Error),
    #[error("unparsable: {}", path.display())]
    Parse { path: PathBuf, source: syn::Error },
}

fn walked(root: impl AsRef<Path>, held: Counts) -> Result<Counts, MetricsError> {
    WalkBuilder::new(root)
        .standard_filters(false)
        .add_custom_ignore_filename(".gitignore")
        .add_custom_ignore_filename(".ignore")
        .types(TypesBuilder::new().add_defaults().select("rust").build()?)
        .build()
        .try_fold(held, |counts, entry| match entry? {
            entry if let Some(source) = entry.error() => Err(MetricsError::Walk(source.clone())),
            entry if !entry.file_type().is_some_and(|kind| kind.is_file()) => Ok(counts),
            entry => {
                let path = entry.into_path();
                counted(counts, &fs_err::read_to_string(&path)?).map_err(|source| MetricsError::Parse { path, source })
            }
        })
}

#[rstest]
#[case::empty("", Counts { files: 1, ..Counts::default() })]
#[case::items_and_visibility(
    concat!(
        "pub use core::fmt::Debug;\n",
        "pub struct Held { pub name: u8 }\n",
        "enum Empty {}\n",
        "enum Quarter { First, Second, Third, Fourth }\n",
        "trait Named { fn name(&self) -> u8; fn plain() {} }\n",
        "pub trait Labelled = Named;\n",
        "type Short = u8;\n",
        "pub fn stated() { let closure = |value: u8| value; let _ = closure(1); }\n",
        "impl Held { pub fn inner(&self) {} }\n",
        "mod nested { pub(crate) struct Deep; pub(super) type Narrow = u8; fn body() { enum Local { Only } } }\n",
    ),
    Counts { files: 1, lines: 10, structs: 2, enums: 3, variants: 5, traits: 1, aliases: 3, functions: 5, public: 6, ..Counts::default() },
)]
#[case::tuple_impl_and_foreign(
    concat!(
        "pub struct Pair(pub u8, u8);\n",
        "trait Named { fn name(&self) -> u8; }\n",
        "impl Named for Pair { fn name(&self) -> u8 { self.0 } }\n",
        "unsafe extern \"C\" { pub fn ffi_call(); }\n",
    ),
    Counts { files: 1, lines: 4, structs: 1, traits: 1, functions: 3, public: 3, ..Counts::default() },
)]
fn counts_items_and_public_visibility_from_syntax(#[case] source: &str, #[case] expected: Counts) -> Result<(), syn::Error> {
    assert_eq!(counted(Counts::default(), source)?, expected, "STANDARD.md:21 census counts for:\n{source}");
    Ok(())
}

#[rstest]
#[case::ascii_at_150(&format!("// {}\n", "e".repeat(147)), 0)]
#[case::multibyte_at_150_chars(&format!("// {}\n", "é".repeat(147)), 0)]
#[case::ascii_at_151(&format!("// {}\n", "e".repeat(148)), 1)]
#[case::multibyte_at_151_chars(&format!("// {}\n", "é".repeat(148)), 1)]
fn counts_lines_past_150_characters(#[case] source: &str, #[case] want_wide: usize) -> Result<(), syn::Error> {
    assert_eq!(counted(Counts::default(), source)?.wide_lines, want_wide, "STANDARD.md:29 150-column threshold");
    Ok(())
}

#[rstest]
#[case::free_fn_60_lines(&format!("fn sixty() {{\n{}}}\n", "    step();\n".repeat(58)), 0)]
#[case::free_fn_60_lines_below_attributes(&format!("/// doc\n#[inline]\nfn sixty() {{\n{}}}\n", "    step();\n".repeat(58)), 0)]
#[case::free_fn_61_lines(&format!("fn sixty_one() {{\n{}}}\n", "    step();\n".repeat(59)), 1)]
#[case::impl_fn_61_lines(&format!("struct S;\nimpl S {{\n    fn sixty_one() {{\n{}    }}\n}}\n", "    step();\n".repeat(59)), 1)]
#[case::trait_default_61_lines(&format!("trait T {{\n    fn sixty_one() {{\n{}    }}\n    fn declared();\n}}\n", "    step();\n".repeat(59)), 1)]
fn counts_functions_spanning_past_60_lines(#[case] source: &str, #[case] want_long: usize) -> Result<(), syn::Error> {
    assert_eq!(counted(Counts::default(), source)?.long_functions, want_long, "STANDARD.md:52 60-line threshold");
    Ok(())
}
```
Specs: [docs/STANDARD.md:21,28-31,52](docs/STANDARD.md), `skills/coding/SKILL.md:50`.

---

### [05] [xtask/tests/check.rs:164-180](xtask/tests/check.rs) — Missing JSON-array manifest case hides a real `xtask/src/lib.rs:112` bug (`["0.0.0"]` passes `Command::Check`), and empty-path cases omit `Category`

`xtask/src/lib.rs:112` decodes `Manifest` through derived `Manifest::deserialize` instead of `zirbana_types::Object<Manifest>`, so `["0.0.0"]` passes `Command::Check` in violation of `docs/STANDARD.md:61` (`serde`'s derive accepts a JSON list for a struct; every engine record refuses a list). Meanwhile `:165-167` assert only an empty field path without `source.inner().classify()` (any root error satisfies all three rows), and `:151-156,165-171` use a `"VERSION"` string sentinel instead of Rust expressions in `#[case]`.

Add `#[rstest::fixture]` for untouched trees and update lines `150-180` of [xtask/tests/check.rs](xtask/tests/check.rs) (note: the `json_list_for_object` case will stay red until `xtask/src/lib.rs:112` wraps `Manifest` in `zirbana_types::Object`):

```rust
#[rstest::fixture]
fn fresh_tree() -> Result<(TempDir, PathBuf), XtaskError> { written(&[]) }

#[rstest]
#[case::package("9.9.9".to_owned())]
#[case::prerelease(format!("{VERSION}-rc.1"))]
#[case::surrounding_space(format!(" {VERSION} "))]
#[case::empty(String::new())]
fn package_version_apart_from_the_workspace_fails_check_naming_its_manifest(fresh_tree: Result<(TempDir, PathBuf), XtaskError>, #[case] version: String) -> Result<(), XtaskError> {
    let (_folder, root) = fresh_tree?;
    fs_err::write(root.join(MANIFEST), format!("{{ \"version\": \"{version}\" }}\n"))?;
    let checked = xtask::run(Command::Check, &root);
    assert_matches!(&checked, Err(XtaskError::Version { path, found }) if path == Path::new(MANIFEST) && *found == version, "`{MANIFEST}` stating `{version}`, named in the refusal");
    assert_eq!(checked.map_err(ExitCode::from), Err(ExitCode::DataErr), "status of the refusal of `{MANIFEST}`");
    Ok(())
}

#[rstest]
#[case::empty(String::new(), &[], serde_json::error::Category::Eof)]
#[case::trailing(format!("{{ \"version\": \"{VERSION}\" }} {{}}\n"), &[], serde_json::error::Category::Syntax)]
#[case::no_version("{ \"name\": \"zirbana\" }\n".to_owned(), &[], serde_json::error::Category::Data)]
#[case::version_null("{ \"version\": null }\n".to_owned(), &["version"], serde_json::error::Category::Data)]
#[case::version_no_text("{ \"version\": 1 }\n".to_owned(), &["version"], serde_json::error::Category::Data)]
#[case::json_list_for_object(format!("[\"{VERSION}\"]\n"), &[], serde_json::error::Category::Data)]
fn manifest_with_no_version_alone_fails_check_naming_it_and_the_field(
    fresh_tree: Result<(TempDir, PathBuf), XtaskError>,
    #[case] text: String,
    #[case] field: &[&str],
    #[case] category: serde_json::error::Category,
) -> Result<(), XtaskError> {
    let (_folder, root) = fresh_tree?;
    fs_err::write(root.join(MANIFEST), &text)?;
    let checked = xtask::run(Command::Check, &root);
    assert_matches!(
        &checked,
        Err(XtaskError::Manifest { path, source }) if path == Path::new(MANIFEST)
            && source.path().iter().map(ToString::to_string).eq(field.iter().copied())
            && source.inner().classify() == category,
        "`{MANIFEST}` holding {text:?}, at {field:?} ({category:?}), named in the refusal"
    );
    assert_eq!(checked.map_err(ExitCode::from), Err(ExitCode::DataErr), "status of the refusal of `{MANIFEST}`");
    Ok(())
}
```
Specs: [docs/STANDARD.md:17,61](docs/STANDARD.md), [docs/DESIGN.md:1672](docs/DESIGN.md).

---

### [06] [xtask/tests/check.rs:57-76](xtask/tests/check.rs) — Tautological + weak oracle in `write_writes...` and unchecked `Command::Write` preservation of hand-written files

Line `60` recomputes expected schema with production's exact `schemars::schema_for!(zirbana_document::Document)` and decodes to `Value`, discarding pretty-print formatting and the trailing `\n` (`xtask/src/lib.rs:96-97`), while lines `61-62` only check `.contains("export function backend(")` / `.contains("def backend(")` and never check that vendor modules exist. In `:66-76`, `written(edits)` runs `Command::Write` *before* writing `kernel.ts`/`_kernel.py`, so no test verifies `Command::Write` leaves pre-existing hand-written files intact. Also in `:119-128` (`stale_files_fail_check...`), `ExitCode::DataErr` is never asserted for `XtaskError::Stale`.

Replace lines `56-76` and `119-128` of [xtask/tests/check.rs](xtask/tests/check.rs):

```rust
#[rstest]
fn write_writes_the_description_schemars_derives_from_the_document_and_the_root_builder_of_each_package(fresh_tree: Result<(TempDir, PathBuf), XtaskError>) -> Result<(), Box<dyn core::error::Error>> {
    let (_folder, root) = fresh_tree?;
    let raw_schema = fs_err::read_to_string(root.join(DESCRIPTION))?;
    assert!(raw_schema.ends_with('\n') && raw_schema.contains("\n  \""), "`{DESCRIPTION}` is pretty-printed JSON ending in a newline");
    let description = serde_path_to_error::deserialize::<_, serde_json::Value>(&mut serde_json::Deserializer::from_str(&raw_schema))?;
    assert_eq!(description["title"], serde_json::json!("Document"), "`{DESCRIPTION}` describes `Document`");
    assert!(description["$defs"].as_object().is_some_and(|defs| !defs.is_empty()), "`{DESCRIPTION}` carries document definitions");
    for (file, needle) in [
        (BUILDERS, "export function backend("),
        ("packages/javascript/zirbana/src/generated/zirbana/hetzner.ts", "export const hetzner"),
        (PYTHON, "def backend("),
        ("packages/python/zirbana/python/zirbana/_generated/hetzner.py", "def "),
    ] {
        let text = fs_err::read_to_string(root.join(file))?;
        assert!(text.contains(needle), "`{file}` contains `{needle}`");
    }
    Ok(())
}

#[rstest]
#[case::fresh(&[])]
#[case::beside_hand_written_files(&[
    ("packages/javascript/zirbana/src/kernel.ts", Edit::Bytes(b"export const kernel = 1;\n")),
    ("packages/python/zirbana/python/zirbana/_kernel.py", Edit::Bytes(b"kernel = 1\n")),
])]
fn tree_write_produced_passes_check_and_keeps_hand_written_files_through_write(#[case] edits: &[(&str, Edit)]) -> Result<(), XtaskError> {
    let (_folder, root) = written(edits)?;
    xtask::run(Command::Write, &root)?;
    for (path, edit) in edits {
        if let Edit::Bytes(expected) = edit {
            assert_eq!(fs_err::read(root.join(path))?.as_slice(), *expected, "`write` keeps hand-written `{path}` intact");
        }
    }
    assert_matches!(xtask::run(Command::Check, &root), Ok(()), "every file as `write` left it and the workspace's version, beside: {edits:?}");
    Ok(())
}
```

And in `stale_files_fail_check_naming_each_until_write_runs_again` (`:119-124`), capture `let checked = xtask::run(Command::Check, &root);`, assert `assert_matches!(&checked, Err(XtaskError::Stale { paths }) if ...)`, and add `assert_eq!(checked.map_err(ExitCode::from), Err(ExitCode::DataErr), "status of stale files: {edits:?}");`.
Specs: [docs/ARCHITECTURE.md:203-208,223](docs/ARCHITECTURE.md), [docs/STANDARD.md:17](docs/STANDARD.md).

---

### [07] [xtask/tests/check.rs:28-54,182-226,240-277](xtask/tests/check.rs) — Junk to delete and split: mode-column walk table with leaking `Edit::Locked` permissions, plus missing no-arg binary case and inconsistent stderr assertion

`walk_check_cannot_finish_fails_naming_where_it_stopped` (`:182-226`) mixes two unrelated error kinds via `Option` mode columns (`kind: Option<io::ErrorKind>`, `glob: Option<&str>`, `skills/test/SKILL.md:144`), locks a directory via `Edit::Locked` (`:50`) while ignoring the filename `"gone.ts"`, unlocks on `:217` even for `malformed_ignore_file` and leaks a `0o000` directory in `CARGO_TARGET_TMPDIR` if `run` panics (violating RAII cleanup, `skills/coding/SKILL.md`), and fails under `root` (`CAP_DAC_OVERRIDE`). Also, `:266` uses `String::from_utf8_lossy` + `"".into()` instead of `b"".as_slice()` (`:243,256,275`), and no binary test covers running `xtask` with no subcommand.

Remove `Edit::Locked` from `Edit` (`:33,50`), delete `walk_check_cannot_finish_fails_naming_where_it_stopped` (`:182-226`), update `:266` to `assert_eq!((ExitCode::try_from(output.status), output.stderr.as_slice()), (Ok(ExitCode::Ok), b"".as_slice()), "status, and an empty stderr");`, and add:

```rust
struct LockedDir(PathBuf);

impl LockedDir {
    fn lock(path: PathBuf) -> io::Result<Self> {
        fs_err::create_dir_all(&path)?;
        fs_err::set_permissions(&path, Permissions::from_mode(0o000))?;
        Ok(Self(path))
    }
}

impl Drop for LockedDir {
    fn drop(&mut self) {
        let _restored: io::Result<()> = fs_err::set_permissions(&self.0, Permissions::from_mode(0o755));
    }
}

fn walk_stops(error: &ignore::Error) -> Vec<(Option<&Path>, Option<&str>)> {
    match error {
        ignore::Error::Partial(errors) => errors.iter().flat_map(walk_stops).collect(),
        ignore::Error::WithLineNumber { line: _, err } | ignore::Error::WithDepth { depth: _, err } => walk_stops(err),
        ignore::Error::WithPath { path, err } => walk_stops(err).into_iter().map(|(_, glob)| (Some(path.as_path()), glob)).collect(),
        ignore::Error::Glob { glob, err: _ } => vec![(None, glob.as_deref())],
        ignore::Error::Io(_) => vec![(None, None)],
        ignore::Error::Loop { ancestor: _, child: _ } | ignore::Error::UnrecognizedFileType(_) | ignore::Error::InvalidDefinition => Vec::new(),
    }
}

#[test]
fn malformed_ignore_file_fails_check_naming_file_and_glob() -> Result<(), XtaskError> {
    let (_folder, root) = written(&[("packages/javascript/zirbana/src/generated/sub/.gitignore", Edit::Bytes(b"a[z-a]\n"))])?;
    let checked = xtask::run(Command::Check, &root);
    assert_matches!(
        &checked,
        Err(XtaskError::Walk(source)) if source.io_error().is_none()
            && walk_stops(source).iter().any(|(at, glob)| at.is_some_and(|at| at.ends_with("generated/sub/.gitignore")) && *glob == Some("a[z-a]")),
        "malformed glob names its ignore file and pattern"
    );
    assert_eq!(checked.map_err(ExitCode::from), Err(ExitCode::Software), "status of a malformed ignore file");
    Ok(())
}

#[test]
fn unreadable_generated_folder_fails_check_naming_it_with_no_perm() -> Result<(), XtaskError> {
    let (_folder, root) = written(&[])?;
    let _locked = LockedDir::lock(root.join("packages/javascript/zirbana/src/generated/locked"))?;
    let checked = xtask::run(Command::Check, &root);
    assert_matches!(
        &checked,
        Err(XtaskError::Walk(source)) if source.io_error().map(io::Error::kind) == Some(io::ErrorKind::PermissionDenied)
            && walk_stops(source).iter().any(|(at, glob)| at.is_some_and(|at| at.ends_with("generated/locked")) && glob.is_none()),
        "unreadable folder fails with PermissionDenied naming generated/locked"
    );
    assert_eq!(checked.map_err(ExitCode::from), Err(ExitCode::NoPerm), "status of an unreadable folder");
    Ok(())
}

#[test]
fn binary_with_no_command_exits_usage_on_stderr() -> io::Result<()> {
    let output = process::Command::new(env!("CARGO_BIN_EXE_xtask")).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Usage), b"".as_slice()), "status, and an empty stdout");
    assert!(stderr.contains("Usage:"), "stderr prints usage: {stderr}");
    Ok(())
}
```
Specs: [xtask/src/lib.rs:53,90-93](xtask/src/lib.rs), [xtask/src/main.rs:17](xtask/src/main.rs), `skills/test/SKILL.md:144`.

---

### [08] [.config/nextest.toml:1-51](.config/nextest.toml), [Cargo.toml:126-128](Cargo.toml), [mise.toml:36](mise.toml) — Runner and test crate features restated by hand or missing

Audit of `cargo-nextest 0.9.152` (official `repo-config.json` schema + docs), `rstest 0.29.0`, `proptest 1.12.0`, and `insta 1.49.0` at pinned sources under `~/.cargo/registry/src/`:

1. **`cargo-nextest 0.9.152` (`.config/nextest.toml`)**:
   - **No `[profile.live]` or `[profile.ci]`**: live tests require `--ignore-default-filter` boilerplate (`:6`); CI lacks `flaky-result = "fail"`, `junit`, and `final-status-level = "slow"`.
   - **Loose `default` `slow-timeout` (`60s` × 3 = 3m)**: unit tests should warn at `10s`, terminate at `30s`, with `global-timeout = "5m"`; heavy default binaries (`zirbana-codegen::builders`, `zirbana::emit`, `xtask::check`, `zirbana-tests::metrics`) lack `priority = 10`.
   - **Missing `slow-timeout` override** for `zirbana-live-tests::systemd_limits_hold` (present in `live-tests/tests/systemd_limits_hold.rs`, builds Dockerfiles like `systemd_keeps_a_unit`).
   - **Incomplete `test-groups` & missing `threads-required = "num-test-threads"`**: only `lima_alone_runs_docker` is in `lima`, leaving `colima_starts_under_its_home`, `colima_under_launchd`, `local_runs_unchanged`, and `docker_installs_on_linux` free to spawn VMs concurrently; `tend_sweeps_this_computer` sweeps the whole host Docker while sharing `sweep` only with `session_outlives_its_caller`, racing with `apply_brings_docker_to_local`, `plan_sees_a_hand_change`, `ready_holds_until_the_probe_passes`, and `traffic_renews_a_deadline` — give `tend_sweeps_this_computer` `threads-required = "num-test-threads"`.
   - **Setup scripts restated by hand**: `live-tests/tests/{session_outlives_its_caller,tend_sweeps_this_computer,local_runs_unchanged}.rs` each duplicate `cargo build --package zirbana --message-format json-render-diagnostics` + `cargo_metadata` parsing; a `setup-scripts` entry builds `zirbana` once and exports `ZIRBANA_BIN` via `$NEXTEST_ENV`. Similarly, `pnpm exec tsc --build tests/fixtures` scoped to `binary_id(zirbana::emit)` makes standalone `cargo nextest run` self-contained.
   - **Retries & leaks**: `retries = 0` on `default` is right (`skills/test/SKILL.md:124`); add `flaky-result = "fail"` so CLI `--retries` never masks flakes. `leak-timeout = { period = "200ms", result = "fail" }` is right; also set it on setup scripts (default `100ms`/`pass`).
   - **Archives**: per `repo-config.json`, `archive.include` supports `relative-to = "target"` only; adding `debug/zirbana` (`on-missing = "ignore"`) preserves the built engine binary if archiving `live-tests`.

Paste-ready [.config/nextest.toml](.config/nextest.toml):

```toml
nextest-version = { required = "0.9.152" }
experimental    = ["setup-scripts"]

[test-groups]
sweep = { max-threads = 1 }
vm    = { max-threads = 1 }

[scripts.setup.build-engine]
command      = ["sh", "-c", "bin=$(cargo build --package zirbana --message-format=json | jq -r 'select(.reason==\"compiler-artifact\" and .target.name==\"zirbana\") | .executable // empty' | tail -n1) && printf 'ZIRBANA_BIN=%s\\n' \"$bin\" >> \"$NEXTEST_ENV\""]
slow-timeout = { period = "60s", terminate-after = 10 }
leak-timeout = { period = "200ms", result = "fail" }

[scripts.setup.build-ts-fixtures]
command      = ["pnpm", "exec", "tsc", "--build", "tests/fixtures"]
slow-timeout = { period = "30s", terminate-after = 4 }
leak-timeout = { period = "200ms", result = "fail" }

[profile.default]
fail-fast          = false
failure-output     = "immediate-final"
final-status-level = "slow"
default-filter     = "not package(zirbana-live-tests)"
retries            = 0
flaky-result       = "fail"
leak-timeout       = { period = "200ms", result = "fail" }
slow-timeout       = { period = "10s", terminate-after = 3 }
global-timeout     = "5m"

[[profile.default.overrides]]
filter   = "binary_id(zirbana-codegen::builders) | binary_id(zirbana::emit) | binary_id(xtask::check) | binary_id(zirbana-tests::metrics)"
priority = 10

[[profile.default.scripts]]
filter = "binary_id(zirbana::emit)"
setup  = "build-ts-fixtures"

[profile.ci]
inherits     = "default"
status-level = "pass"
junit        = { path = "junit.xml" }

[profile.live]
inherits       = "default"
default-filter = "package(zirbana-live-tests)"
slow-timeout   = { period = "60s", terminate-after = 3 }
global-timeout = "45m"

[profile.live.archive]
include = [{ path = "debug/zirbana", relative-to = "target", on-missing = "ignore" }]

[[profile.live.scripts]]
filter = "binary_id(zirbana-live-tests::session_outlives_its_caller) | binary_id(zirbana-live-tests::tend_sweeps_this_computer) | binary_id(zirbana-live-tests::local_runs_unchanged)"
setup  = "build-engine"

[[profile.live.overrides]]
filter         = "binary_id(zirbana-live-tests::engine_binary_arrives)"
slow-timeout   = { period = "120s", terminate-after = 10 }
success-output = "immediate"

[[profile.live.overrides]]
filter         = "binary_id(zirbana-live-tests::docker_installs_on_linux) | binary_id(zirbana-live-tests::lima_alone_runs_docker)"
slow-timeout   = { period = "120s", terminate-after = 10 }
success-output = "immediate"
test-group     = "vm"

[[profile.live.overrides]]
filter         = "binary_id(zirbana-live-tests::colima_starts_under_its_home) | binary_id(zirbana-live-tests::colima_under_launchd) | binary_id(zirbana-live-tests::local_runs_unchanged)"
platform       = "cfg(target_os = \"macos\")"
slow-timeout   = { period = "120s", terminate-after = 5 }
success-output = "immediate"
test-group     = "vm"

[[profile.live.overrides]]
filter         = "binary_id(zirbana-live-tests::systemd_keeps_a_unit) | binary_id(zirbana-live-tests::systemd_limits_hold)"
slow-timeout   = { period = "120s", terminate-after = 10 }
success-output = "immediate"

[[profile.live.overrides]]
filter           = "binary_id(zirbana-live-tests::tend_sweeps_this_computer)"
threads-required = "num-test-threads"

[[profile.live.overrides]]
filter     = "binary_id(zirbana-live-tests::session_outlives_its_caller)"
test-group = "sweep"
```

2. **`insta 1.49.0` (`.config/insta.yaml` + `mise.toml:36`)**:
   - Missing `.config/insta.yaml` (`insta-1.49.0/src/env.rs:159,284-332`) and `mise.toml:36` invokes `cargo nextest run --workspace` directly, so unreferenced/pending `.snap` files are not rejected (`docs/STANDARD.md:31,220` row `[156]`). Add `.config/insta.yaml` and update [mise.toml:36](mise.toml):
   ```yaml
   # .config/insta.yaml
   test:
     runner: nextest
     runner_fallback: false
     unreferenced: reject
     disable_nextest_doctest: true
   ```
   ```toml
   # mise.toml:36
       "cargo insta test --workspace --test-runner nextest --check --unreferenced reject",
   ```

3. **`rstest 0.29.0`**:
   - Unused `#[fixture]` (restated by `written(&[])` in `xtask/tests/check.rs`), `#[context]` (`rstest-0.29.0/src/context.rs:13`, restated by `static STARTED` + `#[expect]` in `tests/src/session.rs:40-41`), `#[case(opt)]` + `FromStr` magic conversion (`rstest-0.29.0/src/lib.rs:899-939`, `magic_conversion.rs:7-15`, restated by `fn docker` in `tests/src/colima.rs:68` and `Some(...)`/`None` in `tests/src/session.rs:182-198`), `#[values(...)]` (`tests/src/colima.rs:158-173,207-223`), and `#[files("...")]` (`rstest-0.29.0/src/lib.rs:1055-1143`, restated by `fs_err::read_dir` loop in `crates/zirbana/tests/emit.rs:36-54`).
   - Do **not** enable `#[trace]`: `rstest_macros-0.29.0/src/render/mod.rs:404-416` expands it to `println!`, colliding with `clippy::print_stdout = "deny"` (`Cargo.toml:188`).

4. **`proptest 1.12.0` (`Cargo.toml:127`)**:
   - `Cargo.toml:127` omits `attr-macro` (`proptest-macro 0.6.0` depends only on `convert_case 0.11`, `proc-macro2 1.0`, `quote 1.0`, `syn 3.0`, all already locked in `Cargo.lock`). Because `proptest! { ... }` is a function-like macro, `rustfmt` skips it and `tests/src/metrics.rs`'s `syn::Visit` counts **zero** functions or `long_functions` inside every `proptest!` block in the workspace. Switching `Cargo.toml:127` to `proptest = { version = "1.12.0", default-features = false, features = ["std", "attr-macro"] }` enables `#[proptest::property_test(config = ...)]` (see `Unverified:` below regarding `clippy::panic` / `unused_trait_names` on its expansion).
   - `tests/src/colima.rs:298` omits `FileFailurePersistence::WithSource("proptest-regressions")` (`proptest-1.12.0/src/test_runner/config.rs`), inconsistent with `worker` and `codegen` property tests.

---

### [09] Rust coding-rule audit across the four target files (`skills/coding/SKILL.md`)

- **Functions past ~60 lines**: **None** across all four target files (longest function bodies: `pure_crates_reach_no_crate_that_does_io` at 41 lines in `tests/src/metrics.rs:119-159`, `walk_check_cannot_finish_fails_naming_where_it_stopped` at 24 lines in `xtask/tests/check.rs:203-226`; `#[case]` attribute stacks on `tests/src/session.rs:74-160` do not inflate `fn` span).
- **Single-reader helpers**: `reached` (`tests/src/metrics.rs:107-116`, inlined in Finding `[03]`); `stopped` (`xtask/tests/check.rs:205-220`) was rightly nested inside one test, now promoted to `walk_stops` shared by the 2 split walk tests in Finding `[07]`; `removing()` (`tests/src/session.rs:53`) removed in Finding `[02]`.
- **Strings standing for a kind / sentinels**: `"VERSION"` placeholder + `.replace("VERSION", VERSION)` in `xtask/tests/check.rs:152-156,166-171` (replaced with `format!` expressions in Finding `[05]`); raw string slice `"aarch64"` / `"x86_64"` in `tests/src/colima.rs` is a wire token of `std::env::consts::ARCH` and stays `&str`.
- **Unneeded types / variants / helpers**: `MetricsError::Ignore { entry }` (`tests/src/metrics.rs:77-78`, removed in Finding `[04]`); `Edit::Locked` (`xtask/tests/check.rs:33,50`, replaced by RAII `LockedDir` in Finding `[07]`); `const HELD` (`tests/src/metrics.rs:170`, deleted in Finding `[04]`); `static STARTED` (`tests/src/session.rs:40-41`, replaced by `rstest::Context::start` in Finding `[02]`); all 7 Colima helpers (`tests/src/colima.rs:59-114`, deleted in Finding `[01]`).
- **Hand-written code a crate member provides**: lowercase hex check (`tests/src/colima.rs:292`) replaced by `byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()` (or `hex::decode`); `String::from_utf8_lossy(&output.stderr) == "".into()` (`xtask/tests/check.rs:266`) replaced by `output.stderr.as_slice() == b"".as_slice()`.
- **What stays as it is**: `caller_label_is_the_sha256_of_its_process_id_and_start_in_decimal` (`tests/src/session.rs:58-70`) and the 7 `keep` tests in `xtask/tests/check.rs` (`:79,88,131,228,240,253,271`) are well-scoped, readable, non-vacuous, and free of lint workarounds.

---

## 4. `Unverified:` lines

- `Unverified:` **Fault-injection runs of every named break at commit `55176ca`** (audit was read-only and the checkout holds other agents' uncommitted edits; e.g. confirming `at <= now` -> `at == now` in `crates/planner/src/session.rs:96`, `.min()` -> `.last()` in `crates/planner/src/session.rs:91`, and `["0.0.0"]` passing `xtask/src/lib.rs:112`). Settle with:
  `tmp=$(mktemp -d) && git archive 55176ca | tar -x -C "$tmp" && (cd "$tmp" && cargo nextest run -p zirbana-tests -p xtask)`
- `Unverified:` **Whether `#[proptest::property_test]` (`proptest-macro 0.6.0`) passes `[workspace.lints.clippy]` (`panic = "deny"`, `min_ident_chars = "deny"`, `unused_trait_names = "deny"`)**, because `proptest-macro-0.6.0/src/property_test/codegen/arbitrary.rs:48` and `snapshots/*.snap` emit `use ::proptest::strategy::Strategy;` and `Err(e) => panic!("{}", e)`. Settle with:
  `cargo clippy --workspace --all-targets` after adding `"attr-macro"` to `proptest` in `Cargo.toml:127` and converting one property test to `#[proptest::property_test]`.
- `Unverified:` **Whether `cargo dylint --all --workspace --fail-on-no-libraries -- --all-targets` (`docs/STANDARD.md:218` open row `[153]`) passes cleanly on every pasted snippet above** (specifically `stringified_error`, `single_reader`, and `discarded_error` on `LockedDir::drop` and `assert_matches!` closures). Settle with:
  `cargo dylint --all --workspace --fail-on-no-libraries -- --all-targets` after landing the edits.
- `Unverified:` **Exact public types and signatures of the upcoming `zirbana_planner::guest` module (`plan_file`, `GuestPlanError`, `Observed::Listed`, `Guest::Restart { containers }`, `LIST`)** in Finding `[01]`, because `crates/planner/src/colima.rs` has not yet been rewritten to `guest.rs` at `55176ca` (`docs/STANDARD.md:214,246`); the rebuilt `tests/src/guest.rs` derives every behavior from `docs/DESIGN.md` at `55176ca` and its signature names must match the landed `planner::guest` module. Settle with:
  `cargo nextest run -p zirbana-tests guest` after open row `[128]` lands.
- `Unverified:` **Validity of the proposed `.config/nextest.toml` setup scripts and `.config/insta.yaml` against installed `cargo-nextest 0.9.152` and `cargo-insta 1.49.0`**. Settle with:
  `cargo nextest show-config test-groups && cargo insta test --workspace --test-runner nextest --check --unreferenced reject`
- `Unverified:` **Exact `metrics.snap` delta** after modifying `tests/src/metrics.rs` and `xtask/tests/check.rs` (snapshot must be updated in the landing commit per `docs/STANDARD.md:31`). Settle with:
  `INSTA_UPDATE=always cargo nextest run -p zirbana-tests metrics_match_their_snapshot && git diff tests/src/snapshots/metrics.snap`
