BASE: `0d2c786`

# Approach Audit: Phases [01] and [02] (Envelope, Decode, Refusals, Description, Definition Run, Generators)

Audit of `MODE: approach` over phases `[01]` and `[02]` of `docs/STANDARD.md` section 06 at `0d2c786`, read via `git show 0d2c786:<path>`, crate sources under `~/.cargo/registry/src`, and named peer projects at their newest commits. No repository file was modified; every trial ran in isolated scratch folders and was cleaned up afterward.

## Standing `docs/research/behind/` Findings

- `docs/research/behind/foundation.md` (read at `b9c39e9`): findings 1.1 (account slots), 1.3 (Python `ZIRBANA_OUTDIR`), 1.5 (source positions for shape errors via `written.json`), and 1.9 (control-char check in `description.rs:222-224`) landed. Unlanded at `0d2c786`: 1.1's `Lifetime` carryover (`keep.rs:255-301`, superseded by `F1`), 1.2 (data-driven kernel builders, whose Python `Protocol.__call__` blocker `F2` resolves via PEP 484 `.pyi` stubs), 1.4 (`cargo insta test` in `mise.toml:37`), 1.6 (`--all-features` in `mise.toml:28-30`, `metrics.rs:145`), 1.7 (`cargo shear`), and 1.8 (`cargo public-api`).
- `docs/research/behind/crates-and-language.md` (read at `b9c39e9`): D1, D2, and D3 landed; C1 (`derive_more::TryUnwrap` on `description.rs` projections) stands unlanded.
- `docs/research/behind/dangling.md` (read at `eb5b547`): 5.08 (`NEBTreeSet`) landed; 2.09, 2.10, 5.05, 5.09, 5.16, 8.01, and 8.03 stand unlanded.
- `docs/research/behind/structure.md` (read at `0d2c786`): F3 (`typescript.rs`/`python.rs`), F4 (`document::read` to `types`), and F12 (splitting `description.rs`) stand unlanded.

---

## 1. Findings (Ranked by What Each Removes)

### F1 (`reduction`, `structure`) — Deserializer-level `Strict<D>` replaces `Object<T>`, `Word<T>`, `#[serde_as]` strictness annotations, `providers`' `serde_with`, and three hand-written `Tagged` decoders

- **Bears on:** `crates/types/src/tagged.rs:61-132`, `crates/types/src/keep.rs:25-47,75-83,263-301`, `crates/document/src/{document,account,app,environment,local}.rs`, `crates/catalog/src/{bases,relational_database/postgres}.rs`, `crates/providers/src/github.rs`, `crates/providers/Cargo.toml:11`, and `docs/STANDARD.md` open row `[113]`.
- **What is wrong:** Rejecting JSON arrays for structs (`Object<T>`) and `{"<word>": null}` for unit variants (`Word<T>`) is repeated across dozens of fields in four crates, forcing three hand-written `Tagged` decoders (`Lifetime`, `Setting`, `Binary`; open row `[113]`), pulling `serde_with` into `providers`, and leaving any future unannotated struct or enum open to silent misdecoding (`serde_json-1.0.154/src/de.rs:1837,1881`).
- **Named projects:** `biomejs/biome@caaa90bc83` (`crates/biome_deserialize/src/json.rs:96-163`, `src/lib.rs:6-20`) enforces strict JSON structural typing once in the format deserializer rather than per field; `dtolnay/path-to-error` (`serde_path_to_error-0.1.20/src/de.rs:405-435`) wraps the `Deserializer` at the single decode entry point.
- **Trial:** Applied in a scratch export of `0d2c786` with `Strict<D>` (`crates/document/src/strict.rs`, ~115 lines) wired inside `document::read` as `serde_path_to_error::Deserializer::new(Strict(&mut json), &mut track)`, deleting `Object`, `Word`, `Expiring`, `SettingTag`, `Upload`, and `impl Tagged` for `Lifetime`, `Setting`, and `Binary`, keeping `MapPreventDuplicates` and a direct 15-line `Deserialize` for `Attempts`, and adding `#[serde(default)]` on `Postgres::structure`. Results:
  - `cargo xtask check` exited `0` (`zirbana.schema.json` and all generated TS/Python files byte-for-byte unchanged).
  - `cargo test -p zirbana-tests --lib` ran `2208 passed; 25 failed` (zero invalid inputs accepted; `case_23_expiring_as_a_list` passed). The 24 non-metrics deltas are 23 tagged-word/bare-newtype expectations gaining the `Segment::Enum { variant }` segment (matching `foundation.md` 1.1 on `account.rs`) and `tests/src/apps.rs:547` expecting `Setting::EXPECTED` for a second key.
  - Metrics delta: `zirbana-types` lines `977 -> 874`, structs `23 -> 21`, functions `40 -> 34`, public `71 -> 69`; `zirbana-providers` deps `4 -> 3` (`serde_with` removed), lines `117 -> 112`; `zirbana-catalog` lines `494 -> 501`; `zirbana-document` lines `1310 -> 1344` (`strict.rs` adds 115 lines while five files shed 81 lines of boilerplate).
- **Structural cost:** Adds `crates/document/src/strict.rs`, edits 11 files across `types`, `providers`, `catalog`, `document`, and `tests/src/{apps,environments,local,vendors}.rs`; rebuilds `types` and dependents (~10s incremental).
- **Change:**
```rust
// crates/document/src/strict.rs (core dispatch; forward_visit! forwards the 20 scalar Visitor methods)
pub(crate) struct Strict<D>(pub(crate) D);
impl<'de, D> Deserializer<'de> for Strict<D>
where D: Deserializer<'de> {
    type Error = D::Error;
    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
        unit unit_struct seq tuple tuple_struct identifier
    }
    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error> where V: Visitor<'de> { self.0.deserialize_any(StrictVisitor(visitor)) }
    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, Self::Error> where V: Visitor<'de> { self.0.deserialize_option(StrictVisitor(visitor)) }
    fn deserialize_newtype_struct<V>(self, name: &'static str, visitor: V) -> Result<V::Value, Self::Error> where V: Visitor<'de> { self.0.deserialize_newtype_struct(name, StrictVisitor(visitor)) }
    fn deserialize_ignored_any<V>(self, visitor: V) -> Result<V::Value, Self::Error> where V: Visitor<'de> { self.0.deserialize_ignored_any(StrictVisitor(visitor)) }
    fn deserialize_map<V>(self, visitor: V) -> Result<V::Value, Self::Error> where V: Visitor<'de> { self.0.deserialize_map(StrictVisitor(visitor)) }
    fn deserialize_struct<V>(self, _name: &'static str, _fields: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error> where V: Visitor<'de> { self.0.deserialize_map(StrictVisitor(visitor)) }
    fn deserialize_enum<V>(self, _name: &'static str, _variants: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error> where V: Visitor<'de> { self.0.deserialize_any(StrictEnum(visitor)) }
    fn is_human_readable(&self) -> bool { self.0.is_human_readable() }
}
// StrictEnum::visit_map wraps MapAccess in StrictMapEnum whose VariantAccess::unit_variant returns
// Err(A::Error::invalid_type(Unexpected::Map, &"a bare word")), struct_variant decodes via StrictStruct
// (calling Strict(de).deserialize_map), and trailing keys fail with invalid_length(2, &"a single tagged form").
```
In `crates/document/src/document.rs:87`: `let value = T::deserialize(serde_path_to_error::Deserializer::new(Strict(&mut json), &mut track))?;`. Derive `Deserialize` directly on `Lifetime`, `Setting`, and `Binary`; implement `Deserialize` via `ExternallyTagged::deserialize` directly on `Ready`, `Source`, `Request`, `Serve`, `Target`, and `Structure`; drop `Object`, `Word`, and `serde_with` from `crates/providers/Cargo.toml`.

### F2 (`reduction`, `structure`) — PEP 484 `.pyi` stubs and TS `.d.ts` declarations over one data-driven kernel builder resolve `foundation.md` 1.2's Python hover blocker and `exactOptionalPropertyTypes`

- **Bears on:** `crates/codegen/src/python/builders.rs:304-418`, `crates/codegen/src/typescript/builders.rs:162-264`, `packages/python/zirbana/python/zirbana/_kernel.py`, `packages/javascript/zirbana/src/kernel.ts`, `packages/python/zirbana/python/zirbana/_generated/*.py`, `packages/javascript/zirbana/src/generated/**/*.ts`, and `docs/STANDARD.md` open rows `[156]` and `[196]`.
- **What is wrong:** Both generators emit per-builder runtime projection bodies (`cast`, `isinstance`, `===` chains, `keyed`, `attach`, spread objects); `foundation.md` 1.2 stayed blocked because Python `Protocol.__call__` degraded hover and `ty` errors to `R2.__call__`, and generated TS bodies fail `tsc --exactOptionalPropertyTypes` with `TS2375`/`TS2322` on `zirbana.ts:690,722,780,803,932,981` by assigning `undefined` to optional keys.
- **Named projects:** `dotnet/aspire@8e5d6a8a0d` (`src/Aspire.Hosting.CodeGeneration.TypeScript/AtsTypeScriptCodeGenerator.cs:27,1187-1277`, `AtsPythonCodeGenerator.cs:34-37`) emits thin typed facades over one runtime kernel call (`invokeCapability`); `prisma/prisma@a45cb3f953` (`packages/1-framework/...`) separates generated declarative type surfaces from a single runtime kernel.
- **Trial:** Verified with `.venv/bin/ty` (0.0.109) and Python `3.15.2`: a PEP 484 `__init__.pyi` declaring `@overload def r2() -> Literal["cloudflare.r2"]` and `def r2(bucket: str, /) -> BucketCloudflareR2` beside a 10-line data-driven `__init__.py` produced `error[invalid-argument-type]: Argument to function r2 is incorrect` and `error[no-matching-overload]: No overload of function r2 matches arguments` — exact `def r2` identity with zero `Protocol.__call__` noise, while runtime printed `cloudflare.r2 {'cloudflare.r2': {'bucket': 'my-bucket'}}`. Also confirmed `tsc --exactOptionalPropertyTypes` at `0d2c786` fails with `TS2375`/`TS2322` on six builders in `zirbana.ts`.
- **Structural cost:** Moves runtime projection out of `crates/codegen/src/{python,typescript}/builders.rs` into ~35-line `builder(row)` functions in `_kernel.py` and `kernel.ts`, emits `.pyi` + compact data `.py` in Python and `.d.ts` + compact data `.js`/`.ts` in TypeScript (removing ~170 lines of Rust body-generation code and ~1,000 lines of generated bodies; `xtask`'s `WalkBuilder` already tracks all files under generated folders). Also eliminates the `exactOptionalPropertyTypes` bug of row `[156]` (by omitting `undefined` keys in the kernel) and the tagged-union runtime bugs of row `[196]`.
- **Change:** In `crates/codegen/src/description.rs`, serialize one `Row` per builder (`name`, `tag`, `word`, `positional`, `identity`, `fill`, `refs`, `uncalled`, `keyed`, `attach`, `declared`). In `python/builders.rs`, emit `<module>.pyi` (types, docstrings, `@overload`, `def ...: ...`) and a data-driven `<module>.py`:
```python
from zirbana import _kernel
__all__ = [...]
_SPEC = {"r2": {"tag": "cloudflare.r2", "pos": ["bucket"], "word": True}, ...}
globals().update(_kernel.builders(_SPEC))
```
Apply the matching `.d.ts` (`export declare function ...`) + `_kernel.builder(spec)` split in `typescript/builders.rs`, omitting `undefined` entries at runtime so `exactOptionalPropertyTypes: true` passes.

### F3 (`fault`, `depth`) — `emit.rs:58` drops `written.json` for all `DocumentError::Rules` refusals and `emitted()` drops it before `resolver` runs

- **Bears on:** `crates/cli/src/commands/emit.rs:41-75`, `crates/cli/src/commands/plan.rs:44-50`, `crates/cli/src/commands/apply.rs:34-38`, `crates/cli/src/main.rs:156-157`, `crates/cli/tests/emit.rs:254-261`, `docs/SHAPE.md:674`, and `docs/DESIGN.md:1682` (decision `[451]`).
- **What is wrong:** Both runners capture stacks on every builder and write `written.json`, yet `emit.rs:58` returns `written: None` for `DocumentError::Rules(_)` and `emitted()` drops `TempDir` before `resolver::resolved` or `placed` runs, so every cross-field and resolution refusal — the errors a type-checked TS/Python writer actually hits — omits `file:line`, directly contradicting `docs/SHAPE.md:674` ("Every refusal also names the file and line of the writer's TypeScript or Python source that wrote its value") and decision `[451]`.
- **Named projects:** `pulumi/pulumi@783a006018` (`pkg/resource/deploy/step_generator.go:374,917,1268`) carries `SourcePosition` from SDK registration through step generation and planning diagnostics; `opentofu/opentofu@bfd092bc69` (`internal/tfdiags/source_range.go:14-52`) propagates `SourceRange` on every decoded block into semantic validation and plan errors.
- **Change:** Have `emitted()` read `written.json` into `Sites(Vec<(Vec<Value>, PathBuf, NonZero<u32>)>)` (returning `Vec::new()` only on `ErrorKind::NotFound`, replacing the `Category` wildcard swallow at `emit.rs:67-69`) and return `(Vec<u8>, Document, Sites)`. Map each `Refusal`'s `Subject` to its JSON path in `Document`:
```rust
fn subject_path(doc: &Document, subject: &Subject) -> Option<Vec<Value>> {
    match subject {
        Subject::Backend => Some(vec![]),
        Subject::Local => Some(vec!["local".into()]),
        Subject::Account => Some(vec!["account".into()]),
        Subject::Thing { kind: Kind::App, name } => doc.apps.iter().position(|a| a.id.name == *name).map(|i| vec!["apps".into(), i.into()]),
        Subject::Thing { kind: Kind::Environment, name } => doc.environments.iter().position(|e| e.id.name == *name).map(|i| vec!["environments".into(), i.into()]),
        Subject::Thing { kind: Kind::Container, name } => local_or_env_index(doc, |c| &c.containers, |c| &c.id.name == name, "containers"),
        Subject::Thing { kind: Kind::Daemon, name } => local_or_env_index(doc, |e| &e.daemons, |d| &d.id.name == name, "daemons"),
        Subject::Thing { kind: Kind::Machine, name } => env_item(doc, |e| &e.machines, |m| &m.id.name == name, "machines"),
        Subject::Thing { kind: Kind::Instance, name } => env_item(doc, |e| &e.instances, |x| &x.id.name == name, "instances"),
        Subject::Zone(id) => doc.account.as_ref()?.zones.iter().position(|Zone::Cloudflare(z)| z.id == *id).map(|i| vec!["account".into(), "zones".into(), i.into()]),
        Subject::Owner(Owner::App { app, key }) => doc.apps.iter().position(|a| a.id == *app).map(|i| {
            let map = if doc.apps[i].needs.contains_key(key) { "needs" } else { "settings" };
            vec!["apps".into(), i.into(), map.into(), key.as_ref().into()]
        }),
        Subject::Row(row) => match row.as_ref() {
            Row::Route { zone, subdomain, path } => env_item(doc, |e| &e.routes, |r| &r.zone == zone && &r.subdomain == subdomain && &r.path == path, "routes"),
            Row::Place { process, machine } => env_item(doc, |e| &e.place, |p| &p.process == process && &p.machine == machine, "place"),
            Row::Set { app } => env_item(doc, |e| &e.settings, |s| &s.app == app, "settings"),
        },
        Subject::Owner(Owner::Backend { .. }) | Subject::Variable { .. } | Subject::Process(_) | Subject::Port(_) => None,
    }
}
```
Format each refusal in `DocumentError::Rules` and `plan.rs`/`apply.rs`'s `refused` with `sites.nearest(&path)` (for `Duplicate`, use `rposition` to point at the offending repeat). Update `crates/cli/tests/emit.rs:254-261` to assert `written at backend.ts:2`.

### F4 (`fault`) — Python runner uses `__import__(definition.stem)` instead of `importlib.util.spec_from_file_location`, shadowing `backend.py` under any `backend/` package directory

- **Bears on:** `packages/python/zirbana/python/zirbana/definition.py:16-37`, `crates/cli/src/commands/emit.rs:30`, and `docs/DESIGN.md:1749-1751` (decisions `[518]`, `[520]`).
- **What is wrong:** `__import__(definition.stem)` (`definition.py:20`) resolves packages ahead of `.py` files, so any repository holding `backend/__init__.py` beside `backend.py` silently imports the package and fails (`BACKEND_DIR_TEST: 1 '\`backend.py\` declares no backend...'` on Python 3.15.2); running `python3 -m` without `-B` also writes `__pycache__` for `zirbana.definition` before line 18 runs, forces `emit.rs:30` to strip `PYTHONSAFEPATH`, and leaves `os.environ["ZIRBANA_OUTDIR"]` and `json.dump` outside `try:` (`KeyError` traceback vs `definition.ts:50`).
- **Named projects:** `dagster-io/dagster@c2ba210912` (`python_modules/dagster/dagster/_core/code_pointer.py:63-87`) and `PrefectHQ/prefect@bda190753d` (`src/prefect/utilities/importtools.py:80-120`) both load a Python file explicitly via `importlib.util.spec_from_file_location` + `module_from_spec` + `exec_module`.
- **Trial:** Verified on Python 3.15.2 with `backend/__init__.py` beside `backend.py` importing a sibling `helper.py` under `python3 -B -P`: `SPEC_WITH_BACKEND_DIR: 0 'OK: backend tools\n'` and writer-only traceback on runtime failure.
- **Change:** In `crates/cli/src/commands/emit.rs:30`, pass `"-B"` before `"-m"` (`&["-B", "-m", "zirbana.definition"]`) and drop the `PYTHONSAFEPATH` removal. Replace `packages/python/zirbana/python/zirbana/definition.py:16-37` with:
```python
import importlib.util, json, os, sys
from pathlib import Path
from zirbana import _kernel

if __name__ == "__main__":
    definition = Path(sys.argv[1]).resolve()
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(definition.parent))
    spec = importlib.util.spec_from_file_location(definition.stem, definition)
    if spec is None or spec.loader is None:
        sys.exit(f"could not load `{sys.argv[1]}` as a Python module")
    module = importlib.util.module_from_spec(spec)
    sys.modules[definition.stem] = module
    try:
        spec.loader.exec_module(module)
    except Exception as error:
        writers = error.__traceback__
        while writers is not None and writers.tb_frame.f_code.co_filename != str(definition):
            writers = writers.tb_next
        sys.excepthook(type(error), error.with_traceback(writers), writers)
        sys.exit(1)
    declared = {id(value): (name, value) for name, value in vars(module).items() if isinstance(value, _kernel.Declared)}
    folder = os.environ.get("ZIRBANA_OUTDIR")
    match tuple(declared.values()):
        case ((_, document),) if folder is None:
            sys.exit("ZIRBANA_OUTDIR names no folder: the engine starts this runner and names the folder it reads")
        case ((_, document),):
            out = Path(folder)
            with (out / "document.json").open("x") as stated, (out / "written.json").open("x") as placed:
                json.dump(_kernel.stated(document), stated, allow_nan=False)
                json.dump(tuple(_kernel.placed(document)), placed, allow_nan=False)
        case ():
            sys.exit(f"`{sys.argv[1]}` declares no backend: no module-level value is one `backend(...)` returned")
        case held:
            sys.exit(f"`{sys.argv[1]}` declares {len(held)} backends, {', '.join(f'`{name}`' for name, _ in held)}, where a definition declares one")
```

### F5 (`fault`) — Python `_kernel.py:71` (`keyed`) drops `_Written` and `.site`, losing source positions for every app `source` builder

- **Bears on:** `packages/python/zirbana/python/zirbana/_kernel.py:54-75` and `docs/SHAPE.md:674`.
- **What is wrong:** `keyed`'s `at()` copies dicts with `{**held, step: at(held[step], rest)}` (`_kernel.py:71`), turning `_Written` into a plain `dict` and dropping `.site`; in a live Python 3.15.2 run over `src = node("./api", env={"URL": url}); app("api", src, settings={"url": url})`, `written.json` omitted `["apps", 0, "source"]` while Node's `{ ...held }` preserved `[["apps",0,"source"],"backend.ts",4]`.
- **Change:** In `packages/python/zirbana/python/zirbana/_kernel.py:70-71`:
```python
case [step, *rest] if step in held:
    updated = {**held, step: at(held[step], rest)}
    if isinstance(held, _Written):
        kept = _Written.__new__(type(held))
        dict.__init__(kept, updated)
        kept.site = held.site
        return kept
    return updated
```

### F6 (`fault`, `depth`) — TypeScript runner `await import("zirbana/definition")` fails outside ancestor `node_modules` (`npx`, `pnpm dlx`, and `live-tests` open row `[195]`)

- **Bears on:** `crates/cli/src/commands/emit.rs:29,39-44`, `packages/javascript/zirbana/package.json`, `docs/STANDARD.md` open row `[195]`, and `docs/DESIGN.md:1749` (decision `[518]`).
- **What is wrong:** `node --eval 'await import("zirbana/definition")'` resolves strictly from `cwd/node_modules` upward, failing with `ERR_MODULE_NOT_FOUND` under `npx`/`pnpm dlx` caches, detached subdirs, and `live-tests/tests/local_runs_unchanged.rs` (broken since `b07b63f` per row `[195]`; masked in `crates/cli/tests/emit.rs:32` because `CARGO_TARGET_TMPDIR` sits inside the repo tree).
- **Named projects:** `pulumi/pulumi@783a006018` (`sdk/nodejs/cmd/pulumi-language-nodejs/main.go:98,202-222,848-862`) supports `PULUMI_LANGUAGE_NODEJS_RUN_PATH` beside `require.resolve`; `biomejs/biome@caaa90bc83` (`packages/@biomejs/biome/bin/biome:43-55`) resolves its sibling package path inside the npm `bin` launcher before spawning the native binary.
- **Change:** In `crates/cli/src/commands/emit.rs:29`, read an optional `ZIRBANA_RUNNER` override when set, defaulting to `"zirbana/definition"`:
```rust
("backend.ts", "node", &["--input-type=module", "--eval", r#"await import(process.env.ZIRBANA_RUNNER ?? "zirbana/definition")"#], "NODE_OPTIONS"),
```
The npm `bin` launcher sets `ZIRBANA_RUNNER` to `new URL('../dist/definition.js', import.meta.url).href`, and `live-tests` sets it to `packages/javascript/zirbana/dist/definition.js`, unblocking `local_runs_unchanged.rs` in row `[195]`.

### F7 (`structure`, `reduction`) — `crates/types/src/refusal.rs` centralizes catalog-member and option variants in the workspace root crate, contradicting `ARCHITECTURE.md` 06.4[03]

- **Bears on:** `crates/types/src/refusal.rs:88-241`, `docs/ARCHITECTURE.md:516`, and `docs/STANDARD.md` open row `[192]`.
- **What is wrong:** `By::Postgres` and `Field::Extension` hardcode a catalog member and its option inside `crates/types`, the workspace root crate, and open row `[192]` adds five more option variants there (`public`, `cors`, `expire`, `versions`, `replicas`), contradicting `ARCHITECTURE.md` 06.4[03] ("Adding a member or vendor edits its own files and one list, and owns its option types"). `git grep` confirms zero production crates match on `Field`, `By`, or `Rule` variants.
- **Named projects:** `biomejs/biome@caaa90bc83` (`crates/biome_deserialize/src/diagnostics.rs`) and `opentofu/opentofu@bfd092bc69` (`internal/tfdiags/diagnostic.go`) carry open diagnostic field/form names on structured errors instead of one root enum of every member's attributes.
- **Structural cost:** Edits `crates/types/src/refusal.rs`, `crates/resolver/src/parts.rs`, and `tests/src/{catalog,resolver,placement}.rs`; prevents every future member/vendor slice from rebuilding the full workspace.
- **Change:** In `crates/types/src/refusal.rs`, replace `By::Postgres` with `By::Member(&'static str)` (`#[display("which {_0} cannot install")]`) and `By::Form(&'static str)` (`#[display("which `{_0}` cannot honor")]`, serving decision `[531]`), and add `Field::Option(&'static str)` (`#[display("a `{_0}`")]`) so member-owned options (`public`, `cors`, `expire`, `versions`, `replicas`) require no `crates/types` edit.

### F8 (`depth`) — `zirbana.schema.json` omits `minProperties: 1` on `Queue` and regex patterns on validated string types

- **Bears on:** `crates/document/src/app.rs:140-148`, `crates/types/src/identity.rs:19,38,76,121,141`, and `zirbana.schema.json`.
- **What is wrong:** `Draft202012Validator` validates all 24 golden documents against `zirbana.schema.json`, yet `Queue` omits `"minProperties": 1` (accepting `{}` that `Queue::deserialize` rejects) and `Name`/`Key`/`Id_*`/`ZoneId` emit bare `"type": "string"` with no `"pattern"`.
- **Named projects:** `astral-sh/uv@e3e7c1eacb` (`crates/uv-settings/src/settings.rs` + `uv.schema.json`) and `biomejs/biome@caaa90bc83` (`biome.schema.json`) emit full Draft 2020-12 constraints from Rust types so editor/CI schema validators match engine decode.
- **Change:** Add `#[schemars(extend("minProperties" = 1))]` on `Queue` (`crates/document/src/app.rs:141`) and `#[schemars(regex(pattern = ...))]` on `Name`, `Key`, `ZoneId`, and `Id<KIND>` (do not add `"const"` to `Document.schema` without guarding `description.rs:230`, which maps `"const"` to `Shape::Word`). `description.rs` ignores `minProperties` and `pattern`, leaving generated builders unchanged.

### Refused Alternatives

- **R1 (`refused`) — Fault-tolerant AST deserializer (`biome_deserialize`) for multi-error shape decode:** `biomejs/biome@caaa90bc83` (`crates/biome_deserialize/src/lib.rs:7-9`) avoids serde's fail-fast behavior via a custom JSON AST, but pulls 15+ crates failing `deny.toml` bans and duplicates `serde` across `schemars`/`bollard`/`serde_jcs`/`worker`, while `tsc`/`ty` already accumulate structural errors and `DocumentError::Rules` accumulates cross-field refusals.
- **R2 (`refused`) — Enforcing unique map keys inside `Strict<D>` instead of `MapPreventDuplicates`:** Tried live in scratch export of `0d2c786`: added 150 lines, three wrapper structs, and a `BTreeSet<String>` per JSON object, and broke all 10 duplicate-key path tests because `serde_path_to_error-0.1.20/src/de.rs` wraps `next_key_seed` in `Chain::Map { key: None }` (`Unknown`).
- **R3 (`refused`) — `--strip-types` instead of `env_remove("NODE_OPTIONS")`, or `python3 -I`:** Probed live on Node `26.13.1`: `NODE_OPTIONS="--no-experimental-strip-types" node --strip-types ...` still fails `SyntaxError`. `python3 -I` implies `-s` (breaking `pip install --user`) and `-E` (breaking monorepo `PYTHONPATH`); `-B` + `spec_from_file_location` (`F4`) avoids both.
- **R4 (`refused`) — `toml::Spanned`-style source spans inside `Document`:** `document.json` is minified generated JSON; source positions live in user `.ts`/`.py` files via `written.json` (decision `[451]`).
- **R5 (`refused`) — `Word<T>::visit_u64` accepting integers for unit enums:** Probed live against all word enums; `U64Deserializer::deserialize_enum` rejects integers before `FieldVisitor::visit_u64` runs. `Word<T>` leaves under `F1` for redundancy alone.
- **R6 (`refused`) — Lexer crates for JS reserved words (`description.rs:585-637`) and Python keywords (`python/builders.rs:16-55`):** `dotnet/aspire@8e5d6a8a0d` (`AtsPythonCodeGenerator.cs:74`) uses the same static keyword list; lexer crates add build/ban cost for fixed keywords.
- **R7 (`refused`) — Two-pass run to skip `written.json` on valid definitions:** `definition-run.md` section 10 measured ~3 ms per 1,000 builders vs ~66–96 ms to re-spawn Python/Node.
- **R8 (`refused`) — Proc-macro metadata carrier (`astral-sh/uv@e3e7c1eacb:crates/uv-macros/src/options_metadata.rs`) replacing `zirbana.schema.json`:** Refused in `behind/foundation.md` refusal `[01]` and contradicts decision `[56]`.

---

## 2. Findings Grouped by Consumer Set

1. **Envelope, decode, and refusals (`crates/types`, `crates/document`, `crates/catalog`, `crates/providers`, `tests/src`):** `F1`, `F7`, `F8`.
2. **Codegen and declaring package kernels (`crates/codegen`, `packages/javascript/zirbana`, `packages/python/zirbana`, `xtask`):** `F2`, `F5`.
3. **Definition runner and refusal sites (`crates/cli`, `packages/javascript/zirbana/src/definition.ts`, `packages/python/zirbana/python/zirbana/definition.py`):** `F3`, `F4`, `F6`.

---

## Closing Summary

- **What changed and why:** Read-only audit (`MODE: approach`); no repository files were modified (`write_file` to `SCRATCH/agents/investigate-approach-01/report.md` was denied by harness policy, so this message carries the report whole). Proposed public shape changes and readers:
  - Remove `zirbana_types::{Object, Word}` (`F1`, readers: `crates/types`, `crates/providers`, `crates/catalog`, `crates/document`), change `ExternallyTagged` to a `deserialize` helper, derive `Deserialize` on `Lifetime`, `Setting`, `Binary`.
  - Replace `zirbana_types::By::Postgres` with `By::Member(&'static str)` and add `By::Form(&'static str)` / `Field::Option(&'static str)` (`F7`, readers: `crates/resolver/src/parts.rs`, `tests/src/{catalog,resolver,placement}.rs`).
  - Extend `crates/cli/src/commands/emit.rs::emitted` to return `Sites` alongside `(Vec<u8>, Document)` (`F3`, readers: `crates/cli/src/commands/{emit,plan,apply}.rs`).
  - Alternatives tried and refused: `R1`–`R8` above.
- **Breaks before and after:** None (read-only audit).
- **Decisions and `docs/STANDARD.md` section 08 rows amended or closed:**
  - `docs/DESIGN.md:1749` decision `[518]` (`F4`, `F6`): amend to `"The engine starts a TypeScript definition as node --input-type=module --eval 'await import(process.env.ZIRBANA_RUNNER ?? \"zirbana/definition\")' backend.ts and a Python one as python3 -B -m zirbana.definition backend.py, each in the definition's folder, the runtime found on PATH, with NODE_OPTIONS removed for Node, and Node's warnings reaching stderr as node backend.ts prints them"`.
  - `docs/DESIGN.md:1751` decision `[520]` (`F4`): append `"the Python runner loads the file by path through importlib.util.spec_from_file_location so a sibling package directory of the same stem cannot shadow it"`.
  - `docs/STANDARD.md:67` ledger row `[02]` (`F1`): replace `"so the engine's records refuse a list through Object of types"` with `"so document::read refuses lists for structs and map-wrapped unit variants once through Strict<D>"`.
  - `docs/STANDARD.md:214` open row `[113]` (`F1`): close the four hand-written tagged decoders sentence once `F1` lands (keeping only the Rasm `single_reader` lint note).
  - `docs/STANDARD.md:221,246` open rows `[156]` and `[196]` (`F2`): close `exactOptionalPropertyTypes` and the tagged-union runtime bugs when `F2` lands.
  - `docs/STANDARD.md:242` open row `[192]` (`F7`): close by `Field::Option(&'static str)` and `By::Form(&'static str)` instead of adding five variants to `crates/types`.
  - `docs/STANDARD.md:245` open row `[195]` (`F6`): remove the `ERR_MODULE_NOT_FOUND` sentence once `ZIRBANA_RUNNER` lands.
- **Spec lines contradicted (`path:line`):**
  - `docs/SHAPE.md:674` and `docs/DESIGN.md:1682` (decision `[451]`): contradicted by `crates/cli/src/commands/emit.rs:58`, `crates/cli/src/commands/plan.rs:44-50`, `crates/cli/src/commands/apply.rs:34-38` (`F3`), and `packages/python/zirbana/python/zirbana/_kernel.py:71` (`F5`).
  - `docs/ARCHITECTURE.md:516` (rule `[03]`): contradicted by `crates/types/src/refusal.rs:113,164` (`F7`).
  - `docs/research/definition-run.md:225`: contradicted by `packages/python/zirbana/python/zirbana/definition.py:20` (`__import__` instead of `importlib.util.spec_from_file_location`, `F4`).
- **`Unverified:`**
  - `Unverified:` whether `F1`'s `crates/document/src/strict.rs` passes Rasm's dylint library — settled by `cargo dylint --all --workspace --fail-on-no-libraries -- --all-targets` after applying `F1` in a check export.
  - `Unverified:` full `.pyi` + `.d.ts` data-driven builder round-trip across all 24 golden fixtures (`F2` was proved on `r2` under `ty 0.0.109` and Python `3.15.2`, not all 24 fixtures or `tsc --exactOptionalPropertyTypes` over `.d.ts`) — settled by `cargo xtask write && pnpm exec tsc --build tests/fixtures && uv run --directory packages/python/zirbana pytest && cargo nextest run -p zirbana-codegen` after applying `F2`.
  - `Unverified:` `F3`'s `subject_path` output on every `DocumentError::Rules` and `resolver` refusal variant — settled by `cargo nextest run -p zirbana-cli --test emit` with rule-refusal and `plan`-refusal cases after applying `F3`.
  - `Unverified:` `F6`'s `ZIRBANA_RUNNER` under `npx` and `pnpm dlx` from an empty directory — settled by packing `packages/javascript/zirbana` and running `npx --yes --package ./zirbana-*.tgz zirbana emit` in a fresh `/tmp` folder once the npm `bin` launcher lands in phase `[08]`.

