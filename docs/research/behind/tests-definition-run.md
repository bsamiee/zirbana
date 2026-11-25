BASE: cfe6a82

## 1. File verdicts

- `crates/cli/tests/emit.rs`: `change` — 36 kept, 35 changed (`each_fixture_definition_prints_its_golden_document_alone` -> 48 `#[files]` tests, `python_failing_after_a_document_it_refuses`, `report_into_a_file_past_its_size_limit_exits_io_err::refusal`, ordered log-before-error checks, and splitting the 34-row mega-table), 1 deleted (`throwing_after_writes_through_its_own_handle_on_stderr`), 11 added (exclusive-create `document.json` TS & Python, absent/corrupt `written.json`, stdin EOF, non-`NotFound` `document.json` read, TS `part.ts` cross-module site, TS `vm` non-path frame, TS & Python `app` source refusal through `keyed`, Python duplicate same-name backend, Python plain-dict backend, TS unset `ZIRBANA_OUTDIR`).
- `packages/python/zirbana/tests/test_fixtures.py`: `change` — 1 kept (`test_runner_writes_the_one_backend_two_module_level_names_hold`), 20 changed (`test_runner_writes_where_each_record...`, `test_runner_writes_any_sequence_and_mapping...`, `test_definition_that_throws...` 4 cases on merged stream, `test_package_and_every_definition_pass_ty` via direct `ty`, `test_ty_refuses...` 13 cases without alpha rule slugs), 1 deleted (`test_app_on_files_and_each_lifetime_word_write_what_a_writer_states`), 6 added (`sys.excepthook`, buffered `print` before throw on merged stream, `app(..., node(...))` site through `keyed`, `backend/` package shadow, unset `ZIRBANA_OUTDIR`, non-JSON `NaN` refusal).

## 2. Test table

Markers: **(obs)** = observed in isolated `BASE` check copy; **(pred)** = predicted from source reading.

### `crates/cli/tests/emit.rs` (72 cases)

| Test | Behavior & spec | Expected value source | Production change turning it red | Verdict |
| :--- | :--- | :--- | :--- | :--- |
| `each_fixture_definition_prints_its_golden_document_alone` (`:55`) | 24 fixtures emit golden JSON in TS & Python (`ARCHITECTURE.md:225`, `[518]`) | Hand-written `document.json` | Break any builder or runner write **(pred)** | **change** (F11: `#[files]`) |
| `definition_prints_its_document_alone_...::typescript` (`:78`) | Raw stdout unchanged; definition prints/warnings to stderr (`ARCHITECTURE.md:242,244`, `[518]` amend) | Spec literal + key order | Drop `.stdout(io::stderr())` or re-serialize `Document` **(pred)** | **keep** |
| `::python` (`:90`) | Same for Python (`ARCHITECTURE.md:242,244`, `[523]`) | Spec literal + key order | Drop `.stdout(io::stderr())` or re-serialize **(pred)** | **keep** |
| `definition_changed_between_two_runs_...::typescript` (`:115`) | Same-length edit prints new doc (`[517]`) | Spec literal | Cache document across runs **(pred)** | **keep** |
| `::python` (`:116`) | Same-length edit in Python prints new doc (`[520]` amend, no `.pyc`) | Spec literal | Delete `sys.dont_write_bytecode = True` **(pred)** | **keep** |
| `caller_setting_...::typescript_with_type_stripping_off` (`:130`) | `NODE_OPTIONS` removed (`[518]` amend) | Spec literal | Drop `.env_remove(setting)` in `emit.rs:40` **(pred)** | **keep** |
| `::python_with_its_folder_off_the_module_path` (`:137`) | `PYTHONSAFEPATH` removed (`[518]` amend) | Spec literal | Drop `.env_remove(setting)` in `emit.rs:40` **(pred)** | **keep** |
| `document_past_the_pipe_buffer_prints_whole` (`:151`) | >64 KiB document prints whole (`[517]`, `ARCHITECTURE.md:242`) | Hand-constructed 200 KB literal | Truncate `printed()` write **(pred)** | **keep** |
| `definition_runs_as_a_module_...::typescript` (`:165`) | `import.meta.main` is `false` (`[520]`) | Spec literal | Start `node backend.ts` directly **(pred)** | **keep** |
| `::python` (`:166`) | `__name__ == "backend"` (`[520]`) | Spec literal | Run via `runpy(..., run_name="__main__")` **(pred)** | **keep** |
| `definition_at_fault_...::failing` (`:178`) | TS throw exits 78 naming error (`[520]`, `[523]`) | Spec status 78 + literal | Map `Failed` to `DataErr` **(pred)** | **change** (F12: split) |
| `::failing_beside_a_timer_it_left_running` (`:179`) | Throw exits 78 despite `setInterval` (`[520]`) | Spec status 78 + literal | Omit `process.exit(1)` in `definition.ts:42` **(pred)** | **change** (F12, F14) |
| `::failing_with_an_error_past_the_pipe_buffer` (`:184`) | >64 KiB TS error drains stderr (`[520]`) | Spec literal | Drop `process.stderr.write` drain at `definition.ts:42` **(obs: T05b)** | **change** (F12) |
| `::failing_after_logs_past_the_pipe_buffer` (`:185`) | 1 MiB stdout drains before TS throw (`[520]`) | Spec literal | Drop `process.stdout.write` drain at `definition.ts:40` **(obs: T05a)** | **change** (F7: order, F12) |
| `::failing_after_a_document_it_refuses` (`:190`) | Non-zero exit beats written refused doc (`[517]`) | Spec status 78 (`Config` != 65) | Read `document.json` before `exit_ok()` **(obs: R05)** | **change** (F12) |
| `::killed_by_a_signal` (`:195`) | SIGKILL in TS exits 78 (`[523]`) | Spec status 78 | Ignore signal exit **(pred)** | **change** (F12) |
| `::ending_before_its_document` (`:196`) | `process.exit(0)` without write exits 78 (`[523]`) | Spec status 78 + sentence | Map `Unwritten` to `NoInput` **(pred)** | **change** (F12) |
| `::throwing_from_a_timer_after_its_module_evaluated` (`:204`) | Post-write timer throw exits 78, never 0 (`[517]`, `STANDARD.md:219`) | Spec status 78 | Read `document.json` before `exit_ok()` **(obs: R05)** | **change** (F12) |
| `::throwing_after_writes_through_its_own_handle_on_stderr` (`:209`) | Weak duplicate of `failing` (`STANDARD.md:219`) | Subset of `failing` | None uniquely — asserts strictly less than `failing` **(pred)** | **delete** (F10) |
| `::empty_under_a_typeless_package` (`:214`) | Empty CJS `backend.ts` refused as no backend (`[523]`) | Spec status 78 | Drop `module.exports` guard in `definition.ts:47` **(pred)** | **change** (F12) |
| `::logged_without_default_export` (`:215`) | Printed JSON without default export exits 78 (`[517]`) | Spec status 78 | Read document from child stdout **(pred)** | **change** (F12) |
| `::default_export_json_cannot_hold` (`:220`) | `export default () => {}` exits 78 (`[523]`) | Spec status 78 | Check `declared.default === undefined` instead of `document === undefined` **(pred)** | **change** (F12) |
| `::default_export_json_throws_on` (`:221`) | `BigInt` throw in `JSON.stringify` exits 78 (`[520]`) | Spec status 78 + `BigInt` | Move `JSON.stringify` outside `try` **(pred)** | **change** (F12) |
| `::exports_of_a_typeless_package_not_a_number` (`:222`) | CJS `module.exports = NaN` refused (`[523]`) | Spec status 78 | Replace `Object.is` with `===` at `definition.ts:47` **(pred)** | **change** (F12) |
| `::default_export_null` (`:223`) | `export default null` reaches decode -> 65 (`[523]`) | Spec status 65 | Reject falsy `declared.default` as undeclared **(pred)** | **change** (F12) |
| `::field_of_no_record_a_builder_returned` (`:224`) | Raw object refusal names no source line (`[451]`) | Spec status 65 + no line | Synthesize fallback site when `sites` empty **(pred)** | **change** (F12) |
| `::field_of_the_record_of_its_backend` (`:225`) | `backend("Tools")` names `backend.ts:2` (`[451]`, `[522]`) | Hand-counted line 2 | Drop `!startsWith(own)` at `definition.ts:33` **(pred)** | **change** (F12) |
| `::field_of_a_record_a_builder_returned` (`:230`) | `daemons[1]` names `backend.ts:3` (`[451]`) | Hand-counted line 3 | `max_by_key` -> `min_by_key` at `emit.rs:71` **(pred)** | **change** (F12) |
| `::field_the_writer_passed_beside_records_of_builders` (`:238`) | Raw sibling daemon falls back to `backend(...)` line 3 (`[451]`) | Hand-counted line 3 | Drop `refused.starts_with(path)` filter **(obs: R10)** | **change** (F12) |
| `::field_of_a_record_its_writer_logged` (`:246`) | `console.log(first)` keeps stack frames intact (`[522]` amend) | Hand-counted line 2 | Store `new Error()` bare instead of `() => stack` at `kernel.ts:24` **(pred)** | **change** (F12) |
| `::rule_across_records_of_builders` (`:254`) | Cross-record duplicate exits 65, no line (`[451]`) | Spec status 65 | Map `DocumentError::Rules` to `Config` **(pred)** | **change** (F12) |
| `::folder_holding_both_definitions` (`:262`) | Both `backend.ts` and `backend.py` exits 78 naming both (`[521]`) | Spec status 78 + names | Prefer `backend.ts` when both exist **(pred)** | **change** (F12) |
| `::python_failing` (`:267`) | Python throw exits 78 naming error (`[520]`, `[523]`) | Spec status 78 + literal | Map Python `Failed` to `DataErr` **(pred)** | **change** (F12) |
| `::python_failing_after_logs_past_the_pipe_buffer` (`:268`) | 1 MiB Python print + throw delivers both (`[520]`) | Spec literal | Drop `.stdout(io::stderr())` **(pred)** | **change** (F7: order, F12) |
| `::python_failing_after_a_document_it_refuses` (`:273`) | Claims non-zero exit beats written refused doc (`[517]`) | Spec status 78 | **UNREACHED**: `raise SystemExit(3)` writes no file; **survived R05 (obs)** | **change** (F1: `atexit(os._exit, 3)`) |
| `::python_killed_by_a_signal` (`:278`) | SIGKILL in Python exits 78 (`[523]`) | Spec status 78 | Ignore signal exit **(pred)** | **change** (F12) |
| `::python_ending_before_its_document` (`:279`) | `sys.exit(0)` without write exits 78 (`[523]`) | Spec status 78 + sentence | Map `Unwritten` to `Ok` **(pred)** | **change** (F12) |
| `::python_declaring_no_backend` (`:284`) | Zero `Declared` values exits 78 (`[519]`, `[523]`) | Spec status 78 + sentence | Accept `_Written` (`daemon`) as backend **(pred)** | **change** (F12) |
| `::python_declaring_two_backends` (`:289`) | Two `Declared` values exits 78 naming both (`[519]`, `[523]`) | Spec status 78 + names | Pick first `Declared` value **(pred)** | **change** (F12) |
| `::python_field_of_the_record_of_its_backend` (`:294`) | `backend("Tools")` names `backend.py:3` (`[451]`) | Hand-counted line 3 | Drop `not startswith(_own)` at `_kernel.py:40` **(pred)** | **change** (F12) |
| `::python_field_of_a_record_a_builder_returned` (`:299`) | `daemons[1]` names `backend.py:3` (`[451]`) | Hand-counted line 3 | `max_by_key` -> `min_by_key` at `emit.rs:71` **(pred)** | **change** (F12) |
| `::python_field_the_writer_passed_beside_records_of_builders` (`:307`) | Raw sibling daemon falls back to `backend` line 3 (`[451]`) | Hand-counted line 3 | Drop `refused.starts_with(path)` filter **(obs: R10)** | **change** (F12) |
| `::python_field_of_a_record_built_in_another_module_of_the_writer` (`:315`) | Imported builder refusal names `part.py:2` (`[451]`) | Hand-counted `part.py:2` | Hardcode `backend.py` at `_kernel.py:81` **(pred)** | **change** (F12) |
| `::python_rule_across_records_of_builders` (`:323`) | Python duplicate exits 65, no line (`[451]`) | Spec status 65 | Attach `backend.py` line to `Rules` **(pred)** | **change** (F12) |
| `run_leaves_no_file_behind::document` (`:340`) | `ZIRBANA_OUTDIR` removed after TS ok (`[517]` amend) | Spec empty dir | Call `folder.keep()` at `emit.rs:38` **(pred)** | **keep** |
| `::python_document_from_a_module_of_its_own` (`:341`) | No `__pycache__` or temp dir after Python import (`[517]`, `[520]` amend) | Spec empty dir | Drop `sys.dont_write_bytecode = True` **(pred)** | **keep** |
| `::refused` (`:345`) | Temp dir removed after `DataErr` (`[517]` amend) | Spec empty dir | Leak `TempDir` on refusal **(pred)** | **keep** |
| `::killed_after_writing_into_its_folder` (`:346`) | Temp dir + extra file removed after TS SIGKILL (`[517]` amend) | Spec empty dir | Leak `TempDir` on failure **(pred)** | **keep** |
| `::python_killed_after_writing_into_its_folder` (`:350`) | Temp dir + extra file removed after Python SIGKILL (`[517]` amend) | Spec empty dir | Leak `TempDir` on failure **(pred)** | **keep** |
| `definition_the_engine_cannot_read_...::missing` (`:368`) | No definition exits 66 naming both (`ARCHITECTURE.md:242`) | Spec status 66 | Map `Definitions([false, false])` to `Config` **(pred)** | **keep** |
| `::unreadable` (`:369`) | `0o000` `backend.ts` exits 77 (`ARCHITECTURE.md:242`) | Spec status 77 | Skip `File::open` pre-check at `emit.rs:37` **(pred)** | **keep** |
| `::python_unreadable` (`:374`) | `0o000` `backend.py` exits 77 (`ARCHITECTURE.md:242`) | Spec status 77 | Pre-check TS alone **(pred)** | **keep** |
| `::directory` (`:379`) | Directory `backend.ts` exits 74 (`ARCHITECTURE.md:242`) | Spec status 74 | Skip `.read(&mut [0])` at `emit.rs:37` **(pred)** | **keep** |
| `runtime_that_cannot_start_...::node_absent_from_path` (`:391`) | Missing `node` exits 69 naming `node` (`[523]`) | Spec status 69 | Map `Start` `NotFound` -> 66 **(pred)** | **keep** |
| `::node_not_executable` (`:392`) | Non-exec `node` exits 69 naming `node` (`[523]`) | Spec status 69 | Map `Start` `PermissionDenied` -> 77 **(pred)** | **keep** |
| `::python_absent_from_path` (`:393`) | Missing `python3` exits 69 naming `python3` (`[523]`) | Spec status 69 | Map `Start` `NotFound` -> 66 **(pred)** | **keep** |
| `::python_not_executable` (`:394`) | Non-exec `python3` exits 69 naming `python3` (`[523]`) | Spec status 69 | Map `Start` `PermissionDenied` -> 77 **(pred)** | **keep** |
| `reader_that_closed_stdout_...::document` (`:405`) | Closed stdout on short doc exits 0 (`ARCHITECTURE.md:243`) | Spec status 0 | Drop `BrokenPipe` swallow at `main.rs:268` **(pred)** | **keep** |
| `::document_past_the_stdout_buffer` (`:406`) | Closed stdout on 200 KB doc exits 0 (`ARCHITECTURE.md:243`) | Spec status 0 | Swallow `BrokenPipe` on `flush` alone **(pred)** | **keep** |
| `::help` (`:407`) | Closed stdout on `--help` exits 0 (`ARCHITECTURE.md:243`) | Spec status 0 | Omit `unread()` at `main.rs:297` **(pred)** | **keep** |
| `reader_that_closed_stderr_...::usage` (`:418`) | Closed stderr on usage exits `TempFail` (`ARCHITECTURE.md:243`) | `sysexits` `BrokenPipe` | Wrap `main.rs:296` in `unread()` **(pred)** | **keep** |
| `::definition` (`:419`) | Closed stderr on error exits `TempFail` (`ARCHITECTURE.md:243`) | `sysexits` `BrokenPipe` | Wrap `main.rs:299` in `unread()` **(pred)** | **keep** |
| `stdout_the_engine_cannot_write_...::document` (`:430`) | Unwritable stdout on short doc exits 74 (`ARCHITECTURE.md:243`) | Spec status 74 | Delete `stdout.flush()?` at `main.rs:281` **(obs: R06)** | **keep** |
| `::document_past_the_stdout_buffer` (`:431`) | Unwritable stdout on 200 KB doc exits 74 (`ARCHITECTURE.md:243`) | Spec status 74 | Ignore `write_all` error **(pred)** | **keep** |
| `report_into_a_file_past_its_size_limit_...::help` (`:442`) | `EFBIG` on `--help` exits 74 (`ARCHITECTURE.md:243`) | Spec status 74 | Swallow all `io::Error` in `unread()` **(pred)** | **keep** |
| `::usage` (`:443`) | `EFBIG` on usage exits 74 (`ARCHITECTURE.md:243`) | Spec status 74 | Drop `.unwrap_or_else(ExitCode::from)` at `main.rs:301` **(pred)** | **keep** |
| `::refusal` (`:444`) | Claims `EFBIG` printing `Refused` exits 74 (`ARCHITECTURE.md:243`) | Spec status 74 | **UNREACHED** for `Refused`: `ulimit -f 0` kills Node `EFBIG` first; **survived R07b (obs)** | **change** (F2: `&[]`) |
| `arguments_outside_a_command_...::no_command` (`:457`) | No subcommand exits 64 (`Usage`) | `sysexits` + clap | Map clap stderr error to `Config` **(pred)** | **keep** |
| `::mistyped_command` (`:458`) | `emti` suggests `emit` (`crates/cli/Cargo.toml:20`) | `clap` `suggestions` | Drop `"suggestions"` feature **(pred)** | **keep** |
| `::argument_past_the_command` (`:459`) | Extra arg to `emit` exits 64 | `Command::Emit` unit variant | Add positional arg to `Emit` **(pred)** | **keep** |
| `help_and_version_...::help` (`:469`) | `--help` prints usage + `emit` on stdout, exits 0 | `main.rs:34,49` | Drop `#[command(name)]` or `Emit` **(pred)** | **keep** |
| `::version` (`:470`) | `--version` prints `zirbana <version>` on stdout, exits 0 | `Cargo.toml` version | Drop `version` at `main.rs:34` **(pred)** | **keep** |

### `packages/python/zirbana/tests/test_fixtures.py` (22 cases)

| Test | Behavior & spec | Expected value source | Production change turning it red | Verdict |
| :--- | :--- | :--- | :--- | :--- |
| `test_runner_writes_where_each_record_...` (`:29`) | Runner writes `written.json` paths + lines (`[451]`, `STANDARD.md:19`) | Hand-counted lines 2, 3, 4 | Break `_kernel.written` or `_kernel.placed` **(pred)** | **change** (F6, F10) |
| `test_runner_writes_the_one_backend_two_module_level_names_hold` (`:47`) | Alias of same `Declared` object writes one doc (`[519]`) | Spec literal | Drop `id(value)` dedup at `definition.py:27` **(pred)** | **keep** |
| `test_definition_that_throws_...::throw_in_a_function_...` (`:55`) | Function throw stderr equals `python backend.py` (`[520]` amend) | Reference (`python backend.py`) | Keep runner frame (`error.__traceback__`) **(pred)** | **change** (F7: merged) |
| `::throw_in_another_module` (`:56`) | Imported module throw equals `python backend.py` (`[520]` amend) | Reference | Strip >1 traceback frame **(pred)** | **change** (F7) |
| `::import_of_a_name_the_package_lacks` (`:57`) | `ImportError` equals `python backend.py` (`[520]` amend) | Reference | Keep runner frame **(pred)** | **change** (F7) |
| `::syntax_error` (`:58`) | `SyntaxError` equals `python backend.py` (`[520]` amend) | Reference | mishandle `tb_next is None` **(pred)** | **change** (F7) |
| `test_package_and_every_definition_pass_ty` (`:69`) | `ty` passes package + 24 `backend.py` (`STANDARD.md:19`) | Zero warnings/errors | Break any generated Python type **(pred)** | **change** (F13: direct `ty`) |
| `test_runner_writes_any_sequence_and_mapping_...` (`:75`) | `stated` accepts `UserList`/`MappingProxyType`, drops `None` alone (`STANDARD.md:19`) | Hand-worked JSON | Change `if item is not None` to `if item` or `dict`/`list` in `stated` **(pred)** | **change** (F6: assert `sites`) |
| `test_app_on_files_and_each_lifetime_word_...` (`:101`) | `files`, `bucket`, `ephemeral`, `stable` serialize | Hand-worked literal | Break `ephemeral()` **(obs: P11)**; rest duplicated by fixtures | **delete** (F10) |
| `test_ty_refuses_...::reference_of_another_kind` (`:125`) | `daemon.after` refuses `Container` (`SHAPE.md:670`, `STANDARD.md:19`) | Spec schema (`Daemon` ref) | Type `after: Sequence[object]` **(pred)** | **change** (F13) |
| `::reference_as_text` (`:126`) | `daemon.after` refuses `str` (`STANDARD.md:19`) | Spec schema | Accept `str` in `after` **(pred)** | **change** (F13) |
| `::word_outside_its_set` (`:127`) | `keep.restart` refuses unknown word (`SHAPE.md:670`) | Spec closed set | Emit `type Restart = str` **(pred)** | **change** (F13) |
| `::keyword_by_position` (`:128`) | `container(..., *, image)` refuses positional `image` (`STANDARD.md:19`) | Spec signature | Drop `*` separator in codegen **(pred)** | **change** (F13) |
| `::positional_by_keyword` (`:129`) | `backend(backend, /)` refuses kwarg (`STANDARD.md:19`) | Spec signature | Drop `/` separator in codegen **(pred)** | **change** (F13) |
| `::key_of_no_field` (`:130`) | `Keep` `TypedDict` refuses unknown key (`STANDARD.md:19`) | Spec closed record | Emit `Mapping[str, object]` **(pred)** | **change** (F13) |
| `::required_positional_left_out` (`:131`) | `daemon` requires `name` (`STANDARD.md:19`) | Spec required field | Default `name: str = ""` **(pred)** | **change** (F13) |
| `::required_keyword_left_out` (`:132`) | `container` requires `image` (`STANDARD.md:19`) | Spec required field | Default `image: str \| None = None` **(pred)** | **change** (F13) |
| `::keyword_of_no_field` (`:133`) | `container` refuses extra kwarg (`STANDARD.md:19`) | Spec signature | Add `**kwargs` to builder **(pred)** | **change** (F13) |
| `::required_key_of_a_record_left_out` (`:134`) | `Files` requires `"folder"` (`STANDARD.md:19`) | Spec required field | Wrap `"folder"` in `NotRequired` **(pred)** | **change** (F13) |
| `::key_python_spells_not_of_the_wrong_type` (`:135`) | Functional `TypedDict` types `"from"` as `Base \| None` (`STANDARD.md:19`) | Spec field type | Emit `object` for keyword-keyed field **(pred)** | **change** (F13) |
| `::identity_as_text` (`:136`) | `Container["id"]` refuses raw `str` (`STANDARD.md:19`) | Spec `NewType` | Emit `type ContainerId = str` **(pred)** | **change** (F13) |
| `::identity_of_another_kind` (`:137`) | `Container["id"]` refuses `DaemonId` (`STANDARD.md:19`) | Spec distinct `NewType` | Share one `Id = NewType("Id", str)` **(pred)** | **change** (F13) |

## 3. Findings (ranked)

### F1 — `fault` — `crates/cli/tests/emit.rs:273-277` (`docs/DESIGN.md:1748` `[517]`)
`python_failing_after_a_document_it_refuses` is **unreached**: `raise SystemExit(3)` exits during `__import__("backend")` before `definition.py:31` writes `document.json`, and under break `R05` (reading `document.json` before `exit_ok()`) both TypeScript cases failed while `case_25_python_failing_after_a_document_it_refuses` passed (`3 tests run: 1 passed, 2 failed`).

```rust
#[case::python_failing_after_a_document_it_refuses(
    &[("backend.py", "import atexit, os\nfrom zirbana import backend\n\ntools = backend(\"Tools\")\natexit.register(os._exit, 3)\n")],
    ExitCode::Config,
    &[FAILED_PYTHON, "exit status: 3"],
)]
```

### F2 — `fault` — `crates/cli/tests/emit.rs:444` (`docs/ARCHITECTURE.md:243`)
`report_into_a_file_past_its_size_limit_exits_io_err::refusal` is **unreached** for `EngineError::Refused` and wastes a Node spawn: `ulimit -f 0` causes Node's `writeFileSync(document.json)` to fail `EFBIG` before decoding, and under break `R07b` (`EngineError::Refused => std::process::exit(42)`) all 3 cases passed (`3 tests run: 3 passed`).

```rust
#[case::report(r#"exec "$0" emit 2> out"#, &[])]
```

### F3 — `fault` — `crates/cli/tests/emit.rs:177-335` (`docs/DESIGN.md:1748` `[517]`)
Neither suite tests exclusive file creation (`{ flag: 'wx' }` at `definition.ts:52-53`, `.open("x")` at `definition.py:31`): breaks `T01` (`'wx'` -> `'w'`) and `P01` (`"x"` -> `"w"`) both survived (`72 passed`, `22 passed`).

```rust
#[case::document_already_in_output_folder(
    &[("backend.ts", concat!(
        r#"import { writeFileSync } from "node:fs"; writeFileSync(`${process.env.ZIRBANA_OUTDIR}/document.json`, "{}"); "#,
        r#"export default { schema: "<version>", backend: "tools" };"#,
    ))],
    ExitCode::Config,
    &["EEXIST", FAILED],
)]
#[case::python_document_already_in_output_folder(
    &[("backend.py", "import os\nfrom pathlib import Path\nfrom zirbana import backend\n\n(Path(os.environ[\"ZIRBANA_OUTDIR\"]) / \"document.json\").write_text(\"{}\")\ntools = backend(\"tools\")\n")],
    ExitCode::Config,
    &["FileExistsError", FAILED_PYTHON],
)]
```

### F4 — `fault` — `crates/cli/tests/emit.rs:224` (`docs/ARCHITECTURE.md:239`, `docs/DESIGN.md:1682` `[451]`)
No test omits or corrupts `written.json` because `field_of_no_record_a_builder_returned` still lets `definition.ts` write valid `[]`: break `R03` (returning `EngineError::Encode(unread)` on `written.json` read/parse error at `crates/cli/src/commands/emit.rs:65-70`) survived all 72 tests (`72 passed`).

```rust
#[rstest]
#[case::absent("#!/bin/sh\nprintf '%s' '{\"schema\":\"<version>\",\"backend\":\"Tools\"}' > \"$ZIRBANA_OUTDIR/document.json\"\n")]
#[case::corrupt("#!/bin/sh\nprintf '%s' '{\"schema\":\"<version>\",\"backend\":\"Tools\"}' > \"$ZIRBANA_OUTDIR/document.json\"\nprintf '%s' '{bad' > \"$ZIRBANA_OUTDIR/written.json\"\n")]
fn refused_document_without_a_valid_position_map_prints_its_sentence_alone(#[case] script: &str) -> io::Result<()> {
    let root = folder(&[("backend.ts", DOCUMENT), ("node", script)])?;
    fs_err::set_permissions(root.path().join("node"), Permissions::from_mode(0o755))?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(root.path()).env("PATH", ".").output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::DataErr), b"".as_slice()), "status and empty stdout: {stderr}");
    assert_mentions_in_order(&stderr, &["this engine refuses: ", "backend: `Tools`"]);
    Ok(())
}
```

### F5 — `fault` — `crates/cli/tests/emit.rs` (`docs/ARCHITECTURE.md:242`, `crates/cli/src/commands/emit.rs:19,44,50`)
Break `R01` (`.stdin(Stdio::null())` -> `.stdin(Stdio::inherit())`) and break `R04` (mapping non-`NotFound` errors reading `document.json` to `EngineError::Unwritten` instead of `source.into()`) both survived all 72 tests (`72 passed`).

```rust
#[test]
fn definition_reading_stdin_sees_eof_at_once() -> io::Result<()> {
    let root = folder(&[("backend.ts", r#"import { readFileSync } from "node:fs"; export default { schema: "<version>", backend: readFileSync(0).length === 0 ? "tools" : "held" };"#)])?;
    let (reader, _writer) = io::pipe()?;
    let output = engine(root.path(), &["emit"])?.stdin(reader).output()?;
    assert_eq!(printed(&output), (Ok(ExitCode::Ok), String::new(), Some(serde_json::json!({ "schema": VERSION, "backend": "tools" }))), "definition must see null stdin");
    Ok(())
}

#[test]
fn unreadable_document_file_exits_by_its_io_error() -> io::Result<()> {
    let root = folder(&[("backend.ts", r#"import { mkdirSync } from "node:fs"; mkdirSync(`${process.env.ZIRBANA_OUTDIR}/document.json`); process.exit(0);"#)])?;
    let output = engine(root.path(), &["emit"])?.output()?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::IoErr), b"".as_slice()), "directory document.json exits IoErr: {}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}
```

### F6 — `fault` — `packages/python/zirbana/tests/test_fixtures.py:75-98` & `crates/cli/tests/emit.rs` (`docs/DESIGN.md:1682` `[451]`, `docs/SHAPE.md:674`)
`test_runner_writes_any_sequence_and_mapping_and_leaves_out_none_alone` slices `_defined(...)[:4]` and discards `written.json`, so break `P03` (`placed` matching `dict()`/`list()` instead of `Mapping()`/`[*items]` at `_kernel.py:83,86`) survived (`22 passed`, `72 passed`); and no test checks `written.json` on an app source passed through `keyed`, hiding Production Fault #1 (`_kernel.py:70-71`).

```python
# In test_runner_writes_any_sequence_and_mapping_and_leaves_out_none_alone:
status, stdout, stderr, document, sites = _defined(tmp_path)
assert (status, stdout, stderr, document) == (0, "", "", { ... })
assert sites == [[[], "backend.py", 7], [["local", "containers", 0], "backend.py", 6], [["local", "daemons", 0], "backend.py", 4], [["local", "daemons", 1], "backend.py", 7]]


def test_runner_keeps_source_position_of_an_app_source_through_keyed(tmp_path: Path) -> None:
    definition = [
        "from zirbana import app, backend, files, node, setting",
        'mode = setting("batch")',
        'src = node("./apps/web", env={"MODE": mode})',
        'static = files("dist", src)',
        'web = app("web", static, settings={"mode": mode})',
        'tools = backend("tools", apps=[web])',
    ]
    (tmp_path / "backend.py").write_text("\n".join(definition) + "\n")
    status, stdout, stderr, _, sites = _defined(tmp_path)
    assert (status, stdout, stderr) == (0, "", "")
    assert [["apps", 0, "source"], "backend.py", 4] in sites and [["apps", 0, "source", "files", "from"], "backend.py", 3] in sites
```
Add matching `app("web", node("./apps/web", build=[]))` refusal cases in `crates/cli/tests/emit.rs` for both TypeScript and Python asserting `refuses, written at backend.{ts,py}:2: apps[0].source.node.build: `.

### F7 — `fault` — `packages/python/zirbana/tests/test_fixtures.py:52-66` & `crates/cli/tests/emit.rs:185-189,268-272` (`docs/DESIGN.md:1751` `[520]`, `docs/research/behind/decisions-to-write.md:61`)
Break `P02` (`sys.excepthook` -> `traceback.print_exception` at `definition.py:25`) survived (`22 passed`, `72 passed`), and `capture_output=True` (split pipes) plus `emit.rs`'s unordered `stderr.contains` hid Production Fault #2 (traceback printed before buffered `sys.stdout` flushes).

```python
# In test_definition_that_throws_reports_as_python_running_the_file_reports_it:
pytest.param({"backend.py": 'print("before throw")\nraise RuntimeError("broke")\n'}, id="buffered_stdout_before_throw"),
# Merge stdout+stderr as emit.rs:45 does:
ran, alone = [subprocess.run((sys.executable, *command), cwd=tmp_path, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, check=False) for command in commands]
assert (alone.returncode, ran.returncode, ran.stdout) == (1, 1, alone.stdout)


def test_runner_reports_throw_through_sys_excepthook(tmp_path: Path) -> None:
    (tmp_path / "backend.py").write_text('import sys\nsys.excepthook = lambda kind, err, tb: print(f"hook:{kind.__name__}:{err}", file=sys.stderr)\nraise RuntimeError("broke")\n')
    ran = subprocess.run((sys.executable, "-m", "zirbana.definition", "backend.py"), cwd=tmp_path, capture_output=True, text=True, check=False)
    assert (ran.returncode, ran.stdout, ran.stderr) == (1, "", "hook:RuntimeError:broke\n")
```
In `crates/cli/tests/emit.rs`, check log-before-error order via `assert_mentions_in_order` (`F12`).

### F8 — `fault` — `packages/python/zirbana/tests/test_fixtures.py:47-49` & `crates/cli/tests/emit.rs:284-293` (`docs/DESIGN.md:1750` `[519]`)
Breaks `P04` (`id(value)` -> `value["backend"]` at `definition.py:27`) and `P05` (`isinstance(value, _kernel.Declared)` -> `isinstance(value, dict) and "backend" in value`) both survived (`22 passed`, `72 passed`), and no test checks a sibling `backend/__init__.py` directory shadowing `backend.py` (Production Fault #3).

```rust
#[case::python_declaring_two_backends_with_one_name(
    &[("backend.py", "from zirbana import backend\n\nfirst = backend(\"tools\")\nsecond = backend(\"tools\")\n")],
    ExitCode::Config,
    &["`backend.py` declares 2 backends", "`first`", "`second`", FAILED_PYTHON],
)]
#[case::python_declaring_plain_dict_without_builder(
    &[("backend.py", "tools = {\"schema\": \"<version>\", \"backend\": \"tools\"}\n")],
    ExitCode::Config,
    &["`backend.py` declares no backend", FAILED_PYTHON],
)]
```
In `test_fixtures.py`, add a case creating both `backend.py` (`tools = backend("tools")`) and `backend/__init__.py` (`x = 1`), asserting `_defined(tmp_path)[:4] == (0, "", "", {"schema": RELEASE, "backend": "tools"})`.

### F9 — `fault` — `crates/cli/tests/emit.rs:225-260` & `packages/javascript/zirbana/src/definition.ts:33,50` (`docs/DESIGN.md:1753` `[522]`, `docs/research/behind/decisions-to-write.md:62`)
Breaks `T03` (dropping `isAbsolute(held[0])` at `definition.ts:33`), `T04` (dropping unset `ZIRBANA_OUTDIR` check at `definition.ts:50`), `T02` (replacing `!held[0].startsWith(own)` with fixed `.drop(2)`), and `R02` (dropping `Segment::Enum` at `crates/cli/src/commands/emit.rs:55`) all survived (`72 passed`), and TypeScript lacks a cross-module `part.ts` refusal case.
*Caveats*: (a) `T02` cannot be separated from `.drop(2)` in Node because every generated TS builder calls `_kernel.written` at depth 2 (only Bun tail-call elimination or a multi-frame package helper diverges); (b) `R02` (`Segment::Enum`) is unreachable by any current `written.json` site because no `#[derive(Deserialize)]` enum in `crates/document` (`Base`, `Capacity`, `Repository`, `Zone`, `Secrets`, `Bucket`) contains a child builder record.

```rust
#[case::field_of_a_record_built_in_another_module_of_the_writer(
    &[
        ("part.ts", "import { daemon } from \"zirbana\";\nexport const second = daemon(\"Second\", { command: [\"second\"] });\n"),
        ("backend.ts", "import { backend } from \"zirbana\";\nimport { second } from \"./part.ts\";\nexport default backend(\"tools\", { local: { daemons: [second] } });\n"),
    ],
    ExitCode::DataErr,
    &["refuses, written at part.ts:2: local.daemons[0].id: "],
)]
#[case::field_of_a_record_built_through_a_non_path_frame(
    &[("backend.ts", "import vm from \"node:vm\";\nimport { backend } from \"zirbana\";\nexport default vm.runInNewContext('backend(\"Tools\")', { backend }, { filename: \"virtual.ts\" });\n")],
    ExitCode::DataErr,
    &["refuses, written at backend.ts:3: backend: "],
)]
```
Add direct runner tests invoking `zirbana/definition` (in `emit.rs`) and `python3 -m zirbana.definition` (in `test_fixtures.py`) with `ZIRBANA_OUTDIR` removed, asserting exit 1 and `"ZIRBANA_OUTDIR names no folder"`, plus a Python `float("nan")` case asserting non-zero exit (exposes Production Fault #4).

### F10 — `reduction` — `crates/cli/tests/emit.rs:209-213` & `packages/python/zirbana/tests/test_fixtures.py:101-119` (`docs/STANDARD.md:19,219`)
Delete `throwing_after_writes_through_its_own_handle_on_stderr` (asserts strictly less than `failing` and fails to pin row `[156]`) and delete `test_app_on_files_and_each_lifetime_word_write_what_a_writer_states` (duplicates `tests/fixtures/{sources,environment-fleet,portfolio}` except `ephemeral()` — observed by `P11` — which `test_fixtures.py:33` already constructs without asserting). Assert full `stdout == ""` and full `document` (including `"lifetime": "ephemeral"`) at `test_fixtures.py:37-38`:

```python
status, stdout, stderr, document, sites = _defined(tmp_path)
assert (status, stdout, stderr, document) == (
    0,
    "",
    "",
    {
        "schema": RELEASE,
        "backend": "tools",
        "local": {
            "containers": [{"id": "container:cache", "image": "<image>", "lifetime": "ephemeral"}],
            "daemons": [{"id": "daemon:first", "command": ["first"]}, {"id": "daemon:second", "command": ["second"], "after": ["daemon:first"]}],
        },
    },
)
```

### F11 — `tooling` — `crates/cli/tests/emit.rs:55-75` (`rstest-0.29.0/src/lib.rs:1052-1143`)
`each_fixture_definition_prints_its_golden_document_alone` hand-writes a serial 48-subprocess `read_dir` loop taking `8.389s` of `9.342s` (90% of wall time), dumps all 48 tuples on failure, and hides per-fixture counts (`code:test` `[05]` row `[09]`). Using `rstest` `#[files]` (already used at `tests/src/supervisor.rs:161,169`) with `serde_path_to_error::deserialize` verified cleanly (`clippy rc: 0`, `Summary [1.252s] 119 tests run: 119 passed, 0 skipped` — 7.5× faster), dropping `#![feature(iterator_try_collect)]` and `#[expect(clippy::disallowed_methods)]` (`:56`). Pair with `crates/cli/build.rs` (`rstest-0.29.0/src/lib.rs:1098-1105`).

```rust
// crates/cli/tests/emit.rs
#[rstest]
fn each_fixture_definition_prints_its_golden_document_alone(
    #[base_dir = "../../tests/fixtures"]
    #[files("*/backend.ts")]
    #[files("*/backend.py")]
    definition: PathBuf,
) -> io::Result<()> {
    let file = definition.file_name().and_then(OsStr::to_str).ok_or_else(|| io::Error::other("fixture file name"))?;
    let root = folder(&[(file, &fs_err::read_to_string(&definition)?)])?;
    let golden = serde_path_to_error::deserialize::<_, Value>(&mut serde_json::Deserializer::from_str(&fs_err::read_to_string(definition.with_file_name("document.json"))?.replace("<version>", VERSION)))
        .map_err(io::Error::other)?;
    assert_eq!(printed(&engine(root.path(), &["emit"])?.output()?), (Ok(ExitCode::Ok), String::new(), Some(golden)), "golden for {}", definition.display());
    Ok(())
}
```
```rust
// crates/cli/build.rs
//! Recompiles `tests/emit.rs` when fixture definitions enter or leave `tests/fixtures`.
fn main() { println!("cargo::rerun-if-changed=../../tests/fixtures"); }
```

### F12 — `structure` — `crates/cli/tests/emit.rs:50-53,110,177-335,386,397,464` (`code:test` `[06]`)
`definition_at_fault_exits_its_status_and_names_the_fault` packs 34 rows (159 lines) across 5 unrelated behaviors; the unordered substring assertion is duplicated 4 times; `printed` (`:50-53`) suppresses parse errors with `.ok()` under `#[expect(clippy::disallowed_methods)]`; and `runtime_that_cannot_start_exits_unavailable` (`:397`) calls `engine(...)` only to overwrite `PATH`. Split into four tables (`definition_run_failures`, `undeclared_or_ambiguous_definitions`, `refused_document_names_source_line`, `refused_document_without_source_line`), use `serde_path_to_error::deserialize` in `printed`, call `Command::new(env!("CARGO_BIN_EXE_zirbana"))` directly at `:397`, and extract one ordered-subsequence assertion helper:

```rust
#[track_caller]
fn assert_mentions_in_order(stream: &str, parts: &[&str]) {
    let mut rest = stream;
    let found: Vec<&str> = parts
        .iter()
        .copied()
        .filter(|part| {
            rest.split_once(part).is_some_and(|(_, tail)| {
                rest = tail;
                true
            })
        })
        .collect();
    assert_eq!(found, parts, "missing or out-of-order parts in:\n{stream}");
}
```

### F13 — `cost` — `packages/python/zirbana/tests/test_fixtures.py:16,19-26,70,122-145` (`code:test` `[01]`, `[06]`)
`_checked` runs `(sys.executable, "-m", "ty", ...)` (observed `0.149s` vs `0.038s` for direct `Path(sys.executable).with_name("ty")` — 4× slower across 14 calls, wasting ~1.5s); `_defined(folder, written)` takes a redundant second argument and every caller passes `(tmp_path, tmp_path)` (polluting `folder` with `document.json`/`written.json`); `FOLDERS` (`:16`) checks `is_dir()` while `:70` claims `holding document.json`; and `test_ty_refuses_...` pins alpha `ty 0.0.109` internal rule slugs (`code:test` `[01]` "another tool's wording").

```python
FOLDERS = sorted(folder for folder in FIXTURES.iterdir() if (folder / "document.json").is_file())


def _defined(folder: Path, /) -> tuple[int, str, str, object, object]:
    out = folder / ".out"
    out.mkdir(exist_ok=True)
    run = subprocess.run((sys.executable, "-m", "zirbana.definition", "backend.py"), cwd=folder, capture_output=True, text=True, env={**os.environ, "ZIRBANA_OUTDIR": str(out)}, check=False)
    return run.returncode, run.stdout, run.stderr, json.loads((out / "document.json").read_text()), json.loads((out / "written.json").read_text())


def _checked(*paths: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run((str(Path(sys.executable).with_name("ty")), "check", "--error-on-warning", "--output-format", "concise", *map(str, paths)), cwd=PACKAGE, capture_output=True, text=True, check=False)
```
In `test_ty_refuses_a_declaration_the_shapes_refuse`, drop `rule` and assert `(checked.returncode, checked.stderr, {line for line, _ in rules}, all(not slug.startswith("unresolved-") for _, slug in rules)) == (1, "", {"2"}, True)`.

### F14 — `tooling` — `.config/nextest.toml:8` (`cargo-nextest 0.9.152`)
`zirbana-cli::emit` inherits `slow-timeout = { period = "60s", terminate-after = 3 }` (180s), so a hung timer in `failing_beside_a_timer_it_left_running` stalls 3 minutes even though every test finishes in `<0.7s` after `F11`. Insert in `.config/nextest.toml`:

```toml
[[profile.default.overrides]]
filter       = "binary_id(zirbana-cli::emit)"
slow-timeout = { period = "10s", terminate-after = 2 } # Every emit test finishes under 1 s; a hung Node timer fails in 20 s instead of 180 s
```
(`setup-scripts` / `NEXTEST_ENV` remains `experimental` in `cargo-nextest 0.9.152` and breaks `cargo test`, so `.venv/bin` `PATH` setup stays in `emit.rs`.)

## 4. Faults of production code

1. **`packages/python/zirbana/python/zirbana/_kernel.py:70-71`** (`keyed` erases `_Written` from every app source): `return {**held, step: at(held[step], rest)}` returns a plain `dict`, stripping `_Written.site` from `node(...)`, `python(...)`, `dotnet(...)`, `rust(...)`, and `files(...)` inside `app(...)` even when `settings=None`. **Observed break**: `src = node("./apps/web"); web = app("web", src); tools = backend("tools", apps=[web])` wrote `written.json` = `[[[], "backend.py", 4], [["apps", 0], "backend.py", 3]]` (missing `["apps", 0, "source"]` at line 2), whereas TypeScript `kernel.ts:49,51` keeps `[called]` (`[[[],"backend.ts",3],[["apps",0],"backend.ts",3],[["apps",0,"source"],"part.ts",2]]`). Contradicts `docs/DESIGN.md:1682` (`[451]`) and `docs/SHAPE.md:674`.
2. **`packages/python/zirbana/python/zirbana/definition.py:24-26`** (traceback printed before buffered stdout flushes): catching `Exception` and calling `sys.excepthook(...)` omits `sys.stdout.flush()`, so under a merged pipe (`emit.rs:45` `.stdout(io::stderr())`) buffered prints flush at `sys.exit(1)` after the traceback. **Observed break**: `print("before throw")\nraise RuntimeError("boom")\n` with `stderr=STDOUT` printed `Traceback...\nRuntimeError: boom\nbefore throw\n` under `zirbana.definition` vs `before throw\nTraceback...\nRuntimeError: boom\n` under `python backend.py`. Contradicts `docs/DESIGN.md:1751` (`[520]`) and `docs/research/behind/decisions-to-write.md:61`.
3. **`packages/python/zirbana/python/zirbana/definition.py:20`** (`__import__(definition.stem)` shadowed by `backend/` package): a `backend/__init__.py` directory beside `backend.py` causes `__import__("backend")` to import the package instead of `backend.py`. **Observed break**: exited 1 with `` `backend.py` declares no backend: no module-level value is one `backend(...)` returned ``. Contradicts `docs/DESIGN.md:1749-1750` (`[518]`, `[519]`) and `docs/ARCHITECTURE.md:234`.
4. **`packages/python/zirbana/python/zirbana/definition.py:30-33`** (unset `ZIRBANA_OUTDIR` raw traceback & `allow_nan=True`): unset `ZIRBANA_OUTDIR` raises an unhandled `KeyError` traceback (unlike `definition.ts:50`), and default `json.dump(..., allow_nan=True)` exits 0 writing non-RFC-8259 `NaN`/`Infinity`. **Observed breaks**: unset `ZIRBANA_OUTDIR` printed a `KeyError` traceback with `<frozen runpy>` frames; `attempts=float("nan")` exited 0 writing `{"attempts": NaN}`.

---

- **What changed**: read-only review; zero repository files changed (writing `SCRATCH/agents/tests-definition-run/report.md` was denied by the harness write rule).
- **Breaks observed at `BASE` (`cfe6a82`)**:
  - Survived: `P01` (`definition.py:31` `"x"`->`"w"`), `P02` (`definition.py:25` `excepthook`->`print_exception`), `P03` (`_kernel.py:83,86` `dict`/`list`), `P04` (`definition.py:27` dedup by name), `P05` (`definition.py:27` plain dict), `T01` (`definition.ts:52-53` `'wx'`->`'w'`), `T02` (`definition.ts:33` `.drop(2)`), `T03` (`definition.ts:33` drop `isAbsolute`), `T04` (`definition.ts:50` drop unset `ZIRBANA_OUTDIR`), `R01` (`emit.rs:44` `Stdio::inherit()`), `R02` (`emit.rs:55` drop `Segment::Enum`), `R03` (`emit.rs:65-70` error on absent `written.json`), `R04` (`emit.rs:50` map all read errors to `Unwritten`), `R07b` (`main.rs:241` `Refused => exit(42)` under `case_3_refusal`).
  - Caught: `P11` (`ephemeral()` -> `"broken"` caught only by `test_app_on_files_...`), `T05a` (`stdout` drain), `T05b` (`stderr` drain), `R05` (caught by 2 TS cases, missed by `case_25_python_failing_after_a_document_it_refuses`), `R06` (`main.rs:281` drop `flush()`), `R10` (`emit.rs:71` drop `starts_with` filter).
- **Decisions & `docs/STANDARD.md` section 08**: no decision amended (the 4 production faults contradict existing `[451]`, `[518]`, `[519]`, `[520]`, and `decisions-to-write.md:61`). `docs/STANDARD.md:219` row `[156]` stays open; `mise.toml:35` comment still claims `pytest` checks goldens where `docs/STANDARD.md:19` moved that to `emit.rs`.
- **Spec lines contradicted**: `docs/DESIGN.md:1682` & `docs/SHAPE.md:674` (`_kernel.py:70-71`); `docs/DESIGN.md:1751` & `docs/research/behind/decisions-to-write.md:61` (`definition.py:24-26`); `docs/DESIGN.md:1749-1750` & `docs/ARCHITECTURE.md:234` (`definition.py:20`).
- **Unverified**:
  - `Unverified:` each `(pred)` row's red run in Section 2; settled by applying its named break in `.claude/tools/check.sh <name> --prepare --` and running `cargo nextest run -p zirbana-cli --test emit` / `uv run --directory packages/python/zirbana pytest`.
  - `Unverified:` `T02` (`.drop(2)` vs `!startsWith(own)`) under Bun tail-call elimination; settled by running `ZIRBANA_OUTDIR=<dir> bun --eval 'await import("zirbana/definition")' backend.ts` on `backend("Tools")` and inspecting `written.json`.

