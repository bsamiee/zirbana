# [DEFINITION_RUN_ROWS]

Rows of `STANDARD.md` that change in the commit that lands the slice of `research/definition-run.md` section 15.

Section 01, gate row [09], as it reads once the slice of `research/definition-run.md` section 15 lands:

| [09] | `uv run --directory packages/python/zirbana pytest` | Every Python definition, run by `python3 -m zirbana.definition` with a temporary `ZIRBANA_OUTDIR`, writes its golden document, and `ty` passes the package and each definition | `packages/python/zirbana/tests` |

Section 03, ledger row [33], the `tempfile` half moving to a dependency of the binary (it is already a normal dependency of `drivers`; the slice moves it from `[dev-dependencies]` to `[dependencies]` of `crates/zirbana/Cargo.toml`):

| [33] | Temporary folders, and running the built binary in tests | `tempfile`, `assert_cmd` | In use: `tempfile` 3.27.0 with no feature, writing a file by rename through `NamedTempFile::persist` in `drivers`, and a dependency of the binary, whose `TempDir` is the folder each run names in `ZIRBANA_OUTDIR` (decision [517]). `assert_cmd` does not enter: Cargo sets `CARGO_BIN_EXE_<name>` for tests of the binary's own package alone, and its `Command` holds no process group, so a live case builds the engine with `cargo build --message-format json-render-diagnostics` and reads its path through `cargo_metadata` (row [05]) |
