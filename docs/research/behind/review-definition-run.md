BASE: cfe6a82

## 1. Target Files (`3e99f52^..3e99f52`, read whole at `cfe6a82`)

- [crates/cli/src/commands/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs): runs the directory's TypeScript or Python definition, reads `document.json` and `written.json`, and returns bytes with decoded `Document` — `change`
- [crates/cli/tests/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/emit.rs): end-to-end binary tests of `zirbana emit` across TypeScript and Python — `change`
- [crates/codegen/src/description.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/codegen/src/description.rs): decodes `zirbana.schema.json` into shapes, builders, identities, keys, and attachments — `keep` (serves both generators with field-path decode errors; counterfactuals: merging `Root`+`Node` via `#[serde(flatten)]` at lines 682–683 loses `serde_path_to_error` paths per `rust:coding` `boundaries.md:60`, and helper splits are blocked by Rasm's `single_reader`/`discarded_error` lints per open row `[156]`; `3e99f52` edited doc line 472 alone)
- [crates/codegen/src/python/builders.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/codegen/src/python/builders.rs): generates Python `TypedDict`s, `NewType`s, and builder functions from `Description` — `change`
- [packages/javascript/zirbana/src/definition.ts](file:///Users/bardiasamiee/Developer/zirbana/packages/javascript/zirbana/src/definition.ts): Node/Bun/Deno runner importing `backend.ts` and writing `document.json` and `written.json` — `change`
- [packages/javascript/zirbana/src/kernel.ts](file:///Users/bardiasamiee/Developer/zirbana/packages/javascript/zirbana/src/kernel.ts): hand-written TypeScript kernel (`version`, `reference`, `called`, `written`, `attach`, `keyed`) — `change`
- [packages/python/zirbana/python/zirbana/_generated/__init__.py](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/_generated/__init__.py): generated Python root module from `cargo xtask write` — `keep` (matches `python/builders.rs` and `zirbana.schema.json`; counterfactual: direct edit breaks `cargo xtask check`, and F6 alters generated output only once a union holds a tagged `Kind`)
- [packages/python/zirbana/python/zirbana/_kernel.py](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/_kernel.py): hand-written Python kernel (`Declared`, `Row`, `keyed`, `placed`, `stated`, `version`, `written`) — `change`
- [packages/python/zirbana/python/zirbana/definition.py](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/definition.py): Python runner loading `backend.py`, locating its one `Declared` backend, and writing `document.json` and `written.json` — `change`
- [packages/python/zirbana/tests/test_fixtures.py](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/tests/test_fixtures.py): pytest suite for the Python runner, positions, collections, throws, and `ty` — `change`
- [docs/STANDARD.md](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md): gate checks, rules, ledger, phase status, and open rows — `change`
- [docs/research/behind/decisions-to-write.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/decisions-to-write.md): drafted amendments to `docs/DESIGN.md` — `change`
- [tests/src/snapshots/metrics.snap](file:///Users/bardiasamiee/Developer/zirbana/tests/src/snapshots/metrics.snap): `insta` metrics snapshot — `keep` (matches `cfe6a82`; counterfactual: editing alone breaks `cargo nextest`, updates only with code edits under `INSTA_UPDATE=always` per `docs/STANDARD.md:32`)

## 2. Findings

### Depth by Decision

| Decision / Spec | Status | Gaps at `cfe6a82` |
| :-- | :-- | :-- |
| `[451]`, [docs/SHAPE.md:674](file:///Users/bardiasamiee/Developer/zirbana/docs/SHAPE.md#L674), [docs/ARCHITECTURE.md:239](file:///Users/bardiasamiee/Developer/zirbana/docs/ARCHITECTURE.md#L239) | Partial | Python `keyed` strips `_Written`/`.site` from every `app(..., source)` and nested `files(..., from)` (F2); Python `Row` drops `_Written` on attached builder rows (F2); `DocumentError::Rules` and resolver refusals emit `written: None` (F7); TS crashes on `undefined` `getFileName()` (F3); `line <= 0` poisons all of `written.json` (F3, F10); `written.json` errors are silently swallowed without `tracing::debug!` (F8) |
| `[517]`, [docs/research/behind/decisions-to-write.md:59](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/decisions-to-write.md#L59) | Partial | SIGINT/SIGTERM still leaks `TempDir` (open row `[156]`); `definition.py` crashes with raw `KeyError` when `ZIRBANA_OUTDIR` is unset and opens both output files before encoding JSON (F4) |
| `[518]`, [docs/research/behind/decisions-to-write.md:60](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/decisions-to-write.md#L60) | Partial | `PYTHONINSPECT=1` prints double tracebacks plus `<frozen runpy>` `SystemExit: 1`; `PYTHON_LAZY_IMPORTS=all` hides re-exported backends (F5); missing runner arg hangs Node importing its own binary and crashes Python with `IndexError` (F3, F4) |
| `[519]` | Partial | Shadowed by any `backend/__init__.py` directory beside `backend.py` (F1); misses backends imported via Python 3.15 `lazy from` or `PYTHON_LAZY_IMPORTS=all` (F4) |
| `[520]`, [docs/research/behind/decisions-to-write.md:61](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/decisions-to-write.md#L61) | Partial | `__import__(definition.stem)` reads pre-existing stale `.pyc` despite `sys.dont_write_bytecode = True` and ignores directory paths (F1); `sys.exit(1)` inside `except` chains `SystemExit.__context__` (F4); Node timer throws and raw `Socket({ fd: 2 })` writes remain in open row `[156]` |
| `[521]` | Whole | Both-present and both-absent exit 78/66 naming both files |
| `[522]`, [docs/research/behind/decisions-to-write.md:62](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/decisions-to-write.md#L62) | Partial | `new Function`/`eval` frames crash `isAbsolute(undefined)` in Node 26 and Deno 2.9; `Error.prepareStackTrace` swaps per object without `try/finally`; `line <= 0` unguarded (F3) |
| `[523]` | Whole | Start failure 69, failed/unwritten definition 78, refused document 65, definition stdout to engine stderr |
| `BRIEF.md` `[69]`–`[72]`, [docs/research/shape-whole.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/shape-whole.md) | Partial | Multi-file Python repos with a `backend/` app package fail outright (F1); Python `app(..., node/files)` loses source lines today and `route(api.needs.payments)` (`shape-whole.md:55`) loses sites through `Row` (F2); tagged `Kind` inside unions breaks in both generators (F6) |

---

**F1** `fault` — [packages/python/zirbana/python/zirbana/definition.py:17-26](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/definition.py#L17-L26) (and [crates/cli/tests/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/emit.rs), [packages/python/zirbana/tests/test_fixtures.py](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/tests/test_fixtures.py))
`__import__(definition.stem)` silently imports a sibling `backend/__init__.py` package instead of `backend.py`, reads pre-existing stale `__pycache__/backend.cpython-315.pyc` despite `sys.dont_write_bytecode = True`, and ignores any directory component in `sys.argv[1]`.
Proof (CPython 3.15.2, `.venv/bin/python3 -m zirbana.definition backend.py` in a folder holding `backend/__init__.py` beside `backend.py`, and after `py_compile.compile` followed by a same-length edit `"tools"` -> `"shops"`):
- `backend/__init__.py` shadow: exit `1`, stderr `` `backend.py` declares no backend: no module-level value is one `backend(...)` returned ``
- Pre-existing stale `.pyc`: wrote `{"backend": "tools", "schema": "0.0.0"}` instead of `"shops"`
- Verified replacement (`compile(definition.read_bytes(), str(definition), "exec")` into `types.ModuleType(definition.stem)`): matched `python3 backend.py` byte-for-byte on all 9 cases (`fn_throw`, `part_throw`, `missing_name`, `syntax_err`, `missing_mod`, `nested_syntax`, `chained`, `shadow_dir` including `from backend import VALUE`, `dataclass(slots=True)` + `from __future__ import annotations`), and printed `'new\n'` past a stale `.pyc`.
Removes `__import__(definition.stem)` lookup hazards; adds exact-file source loading without `importlib` traceback frames. (Combined paste with F4 below.)

---

**F2** `fault` — [packages/python/zirbana/python/zirbana/_kernel.py:19-28](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/_kernel.py#L19-L28), [packages/python/zirbana/python/zirbana/_kernel.py:31-41](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/_kernel.py#L31-L41), [packages/python/zirbana/python/zirbana/_kernel.py:64-75](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/_kernel.py#L64-L75) (and [crates/cli/tests/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/emit.rs), [packages/python/zirbana/tests/test_fixtures.py](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/tests/test_fixtures.py))
`keyed` constructs `{**held, step: at(held[step], rest)}`, returning a plain `dict` that strips `_Written` and `.site` from every `source` passed to `app(...)` (`node`, `python`, `dotnet`, `rust`, `files`) and nested `files(..., from)`, and `Row` inherits from `dict` rather than preserving `_Written.site` when wrapping builder-returned rows.
Proof (`.venv/bin/python3 -m zirbana.definition backend.py` on `s = secret(); n = node("./apps/web", env={"K": s}); src = files("dist", n); web = app("web", src, settings={"K": s}); tools = backend("tools", apps=[web])`):
- Python `written.json`: `[[[], "backend.py", 6], [["apps", 0], "backend.py", 5]]` — both `["apps", 0, "source"]` (line 4) and `["apps", 0, "source", "files", "from"]` (line 3) vanished.
- TypeScript `written.json` on the identical definition: `[[[],"backend.ts",6],[["apps",0],"backend.ts",5],[["apps",0,"source"],"backend.ts",4],[["apps",0,"source","files","from"],"backend.ts",3]]`.
Removes site loss in Python `keyed` and `Row` (and skips copying when a path step did not change); adds full TypeScript/Python parity for `app` sources and future `attach`ed builder rows (`shape-whole.md:55`).
Change (`packages/python/zirbana/python/zirbana/_kernel.py:19-76`, combined with F10's guard):
```python
class _Written(dict[str, object]):
    """A record a builder returned, holding the file and line of the writer's call that built it, which the document the runner writes leaves out."""

    __slots__ = ("site",)
    site: tuple[str, int] | None

    def __init__(self, record: Mapping[str, object], /, site: tuple[str, int] | None = None) -> None:
        """Copies `record` with `site` or the file and line of the first frame on the stack outside this package."""
        super().__init__(record)
        self.site = (
            site
            if site is not None
            else next(
                ((frame.f_code.co_filename, line) for frame, line in traceback.walk_stack(None) if line is not None and line > 0 and not frame.f_code.co_filename.startswith(_own)),
                None,
            )
        )


class Row[R](_Written):
    """A row a builder returned with the reference it attached, preserving any `_Written` site while inventing none for plain mappings."""

    __slots__ = ("reference",)
    reference: R

    def __init__(self, row: Mapping[str, object], reference: R, /) -> None:
        """Copies `row`, keeping its site where a builder returned it, and attaches `reference`."""
        dict.__init__(self, row)
        self.site = row.site if isinstance(row, _Written) else None
        self.reference = reference
```
And inside `keyed` (`_kernel.py:64-75`):
```python
    def at(held: object, path: Sequence[str]) -> object:
        if not isinstance(held, Mapping):
            return held
        match path:
            case []:
                return {key: named(item) for key, item in held.items()}
            case [step, *rest] if step in held:
                child = at(held[step], rest)
                if child is held[step]:
                    return held
                updated = {**held, step: child}
                return type(held)(updated, held.site) if isinstance(held, _Written) else updated
            case _:
                return held
```

---

**F3** `fault` — [packages/javascript/zirbana/src/definition.ts:22-57](file:///Users/bardiasamiee/Developer/zirbana/packages/javascript/zirbana/src/definition.ts#L22-L57) (and [crates/cli/tests/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/emit.rs))
`frame.getFileName()` returns `undefined` (not `null`, despite `@types/node` 26.6.7 `globals.d.ts:81` typing `string | null`) on `new Function`/`eval`/`vm` frames in Node 26.13.1 and Deno 2.9.8, crashing `isAbsolute(undefined)`; `line <= 0` is unguarded (breaking `emit.rs:63`'s `NonZero<u32>` decode of the entire `written.json`); `Error.prepareStackTrace` is mutated per object without `try/finally`; and `process.argv.slice(-1)` passes the `node` binary itself to `import()` when no definition arg is given.
Proof (compiled from `git archive cfe6a82 -- packages/javascript/zirbana`):
- `new Function("daemon", "return daemon('a', { command: ['x'] });")`: Node 26 and Deno 2.9 both exit `1` with `TypeError [ERR_INVALID_ARG_TYPE]: The "path" argument must be of type string. Received undefined at isAbsolute`.
- `node --input-type=module --eval 'await import("zirbana/definition")'` (no arg): hung past 5 s timeout importing `/.../bin/node`.
Removes per-node `Error.prepareStackTrace` churn and `undefined`/zero-line/no-arg crashes; adds `try/finally` around one global swap and skips `undefined` entries during `placed`.
Change (`packages/javascript/zirbana/src/definition.ts:22-57`):
```ts
const placed = (value: unknown, path: ReadonlyArray<string | number>): ReadonlyArray<readonly [ReadonlyArray<string | number>, string, number]> => {
    if (typeof value !== 'object' || value === null) return [];
    const { [called]: stack }: { readonly [called]?: () => Error } = value;
    const frames: unknown = stack?.().stack;
    const site = (Array.isArray(frames) ? frames : [])
        .values()
        .map((frame: NodeJS.CallSite) => [frame.getFileName(), frame.getLineNumber()] as const)
        .map(([name, line]) => [typeof name === 'string' && name.startsWith('file:') ? fileURLToPath(name) : name, line] as const)
        .find((held): held is readonly [string, number] => typeof held[0] === 'string' && typeof held[1] === 'number' && held[1] > 0 && isAbsolute(held[0]) && !held[0].startsWith(own));
    const children = Object.entries(value).flatMap(([key, item]) => (item === undefined ? [] : placed(item, [...path, Array.isArray(value) ? Number(key) : key])));
    return site === undefined ? children : [[path, relative('.', site[0]), site[1]], ...children];
};

const definition = process.argv.length > 1 ? process.argv.at(-1) : undefined;
const failed = (report: unknown) =>
    process.stdout.write('', () => {
        console.error(report);
        process.stderr.write('', () => process.exit(1));
    });
try {
    if (definition === undefined) failed('expected one definition file');
    else {
        const declared: { readonly default?: unknown; readonly 'module.exports'?: unknown } = await import(pathToFileURL(resolve(definition)).href);
        // A module Node read as CommonJS holds its `module.exports` as its default export, which is no backend a definition exports.
        const document = Object.is(declared['module.exports'], declared.default) ? undefined : JSON.stringify(declared.default);
        const { ZIRBANA_OUTDIR: folder } = process.env;
        if (document === undefined) failed(`\`${definition}\` declares no backend: it has no default export, or one JSON cannot hold`);
        else if (folder === undefined) failed('ZIRBANA_OUTDIR names no folder: the engine starts this runner and names the folder it reads');
        else {
            const kept = Error.prepareStackTrace;
            Error.prepareStackTrace = (_, frames) => frames;
            let sites: ReadonlyArray<readonly [ReadonlyArray<string | number>, string, number]>;
            try {
                sites = placed(declared.default, []);
            } finally {
                Error.prepareStackTrace = kept;
            }
            writeFileSync(join(folder, 'document.json'), document, { flag: 'wx' });
            writeFileSync(join(folder, 'written.json'), JSON.stringify(sites), { flag: 'wx' });
        }
    }
} catch (error) {
    failed(error);
}
```

---

**F4** `fault` — [packages/python/zirbana/python/zirbana/definition.py:16-37](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/definition.py#L16-L37)
`vars(module).items()` returns un-reified `types.LazyImportType` proxies under Python 3.15's `lazy from part import tools` or `PYTHON_LAZY_IMPORTS=all` so `isinstance(value, _kernel.Declared)` is `False`; missing `ZIRBANA_OUTDIR`, missing `sys.argv[1]`, or non-JSON values (`set`, cycle, `NaN`) crash with raw `<frozen runpy>` tracebacks (after creating output files and writing RFC-8259-invalid `NaN`); and `sys.exit(1)` inside `except` chains `SystemExit.__context__`.
Proof (CPython 3.15.2):
- `lazy from part import tools` and `PYTHON_LAZY_IMPORTS=all`: exit `1`, `` `backend.py` declares no backend ``
- Unset `ZIRBANA_OUTDIR`: exit `1`, `KeyError: 'ZIRBANA_OUTDIR'` with `<frozen runpy>` frames
- `containers=[{1, 2}]`: exit `1`, 15-frame `json/encoder.py` traceback naming internal `frozendict`
- `containers=[float("nan")]`: exit `0`, wrote invalid JSON `NaN`
Removes raw runner crashes and lazy-import blind spot; adds clean `sys.exit` messages, `allow_nan=False`, serialize-before-open, and `getattr` reification.
Caveat: reifying module globals via `getattr(module, name)` evaluates any `lazy import` bound at top level of `backend.py` (intentional for a definition entry module).
Change (`packages/python/zirbana/python/zirbana/definition.py:9-37`, combining F1 and F4):
```python
import json
import os
import sys
import types
from pathlib import Path

from zirbana import _kernel

if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("expected one definition file")
    given = sys.argv[1]
    definition = Path(given).resolve()
    sys.dont_write_bytecode = True
    module = types.ModuleType(definition.stem)
    module.__file__ = str(definition)
    try:
        exec(compile(definition.read_bytes(), str(definition), "exec"), module.__dict__)
        declared = {id(value): (name, value) for name in tuple(vars(module)) if isinstance(value := getattr(module, name), _kernel.Declared)}
    except Exception as error:
        writers = error.__traceback__ and error.__traceback__.tb_next
        sys.excepthook(type(error), error.with_traceback(writers), writers)
        raise SystemExit(1) from None
    match tuple(declared.values()):
        case ((_, document),):
            folder = os.environ.get("ZIRBANA_OUTDIR")
            if folder is None:
                sys.exit("ZIRBANA_OUTDIR names no folder: the engine starts this runner and names the folder it reads")
            try:
                body = json.dumps(_kernel.stated(document), allow_nan=False)
            except (TypeError, ValueError, RecursionError) as error:
                sys.exit(f"`{given}` declared a backend JSON cannot hold: {error}")
            sites = json.dumps(tuple(_kernel.placed(document)))
            with (Path(folder) / "document.json").open("x") as stated, (Path(folder) / "written.json").open("x") as placed:
                stated.write(body)
                placed.write(sites)
        case ():
            sys.exit(f"`{given}` declares no backend: no module-level value is one `backend(...)` returned")
        case held:
            sys.exit(f"`{given}` declares {len(held)} backends, {', '.join(f'`{name}`' for name, _ in held)}, where a definition declares one")
```

---

**F5** `fault` / `decision` — [crates/cli/src/commands/emit.rs:28-31](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs#L28-L31), [crates/cli/src/commands/emit.rs:40](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs#L40), and [docs/research/behind/decisions-to-write.md:60](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/decisions-to-write.md#L60)
`LANGUAGES` strips only one setting per runtime (`PYTHONSAFEPATH`), leaving `PYTHONINSPECT=1` (which prints the traceback twice plus `<frozen runpy>` and `SystemExit: 1` on a failing Python definition) and `PYTHON_LAZY_IMPORTS=all` (which breaks `vars(module)` discovery) active, refuting `decisions-to-write.md:60`'s claim that `PYTHONSAFEPATH` is "the one setting" of Python.
Proof (`PYTHONINSPECT=1` with `stdin=DEVNULL` on `raise RuntimeError("boom")`): `python3 backend.py` printed `RuntimeError: boom` once; `python3 -m zirbana.definition backend.py` printed `RuntimeError: boom` twice followed by `During handling of the above exception... <frozen runpy> ... SystemExit: 1`.
Removes single-variable limit in `LANGUAGES`; adds `&[&str]` of stripped settings.
Change (`crates/cli/src/commands/emit.rs:28-46`):
```rust
    const LANGUAGES: [(&str, &str, &[&str], &[&str]); 2] = [
        ("backend.ts", "node", &["--input-type=module", "--eval", r#"await import("zirbana/definition")"#], &["NODE_OPTIONS"]),
        ("backend.py", "python3", &["-m", "zirbana.definition"], &["PYTHONSAFEPATH", "PYTHONINSPECT", "PYTHON_LAZY_IMPORTS"]),
    ];
    let [typescript, python] = LANGUAGES.map(|language| fs_err::exists(language.0).map(|held| (language, held)));
    let (file, program, arguments, settings) = match [typescript?, python?] {
        [(language, true), (_, false)] | [(_, false), (language, true)] => language,
        held @ ([(_, false), (_, false)] | [(_, true), (_, true)]) => return Err(EngineError::Definitions(held.map(|((file, _, _, _), held)| (file, held)))),
    };
    fs_err::File::open(file).and_then(|mut opened| opened.read(&mut [0])).map_err(|source| EngineError::Io { operation: Operation::Read, source })?;
    let folder = TempDir::with_prefix("zirbana-")?;
    let mut command = Command::new(program);
    settings.iter().for_each(|setting| {
        command.env_remove(setting);
    });
    command
        .env("ZIRBANA_OUTDIR", folder.path())
        .args(arguments)
        .arg(file)
        .stdin(Stdio::null())
        .stdout(io::stderr())
        .status()
```
Decision `[518]` amended text:
> The engine starts a TypeScript definition as `node --input-type=module --eval 'await import("zirbana/definition")' backend.ts` and a Python one as `python3 -m zirbana.definition backend.py`, each in the definition's folder, the runtime found on `PATH`, with `NODE_OPTIONS` removed for Node and `PYTHONSAFEPATH`, `PYTHONINSPECT`, and `PYTHON_LAZY_IMPORTS` removed for Python, and Node's warnings reaching stderr as `node backend.ts` prints them.

---

**F6** `fault` — [crates/codegen/src/python/builders.rs:343](file:///Users/bardiasamiee/Developer/zirbana/crates/codegen/src/python/builders.rs#L343) (twin: [crates/codegen/src/typescript/builders.rs:184-187](file:///Users/bardiasamiee/Developer/zirbana/crates/codegen/src/typescript/builders.rs#L184-L187))
In `Held::Among`, `Stand::Thing` ignores `tagged` (`tagged: _`) and tests `key in $item`, which is always `False` when `tagged == true` (e.g., `cloudflare.zone` is `{"cloudflare.zone": {"id": "zone:..."}}` where `"id"` sits inside the inner mapping), making `project`'s `tagged: true` arm unreachable inside unions and emitting the whole tagged record instead of its identity.
Removes the `tagged: _` wildcard bug; adds the nested-value check for `tagged: true` (and `!== null` guard in the TS twin).
Change (`crates/codegen/src/python/builders.rs:342-345`):
```rust
                let test = match stand {
                    Stand::Thing(Kind { word: _, shape: _, field: key, tagged: false }) => quote!(isinstance($item, $(python::import("collections.abc", "Mapping"))) and $(quoted(*key)) in $item),
                    Stand::Thing(Kind { word: _, shape: _, field: key, tagged: true }) =>
                        quote!(isinstance($item, $(python::import("collections.abc", "Mapping"))) and len($item) == 1 and isinstance(next(iter($item.values())), $(python::import("collections.abc", "Mapping"))) and $(quoted(*key)) in next(iter($item.values()))),
                    Stand::Row(_) => quote!(isinstance($item, $(kernel("Row")))),
                };
```
(Twin in `crates/codegen/src/typescript/builders.rs:183-187`: match `tagged: false` vs `tagged: true` checking `$item !== null` and `typeof Object.values($item)[0] === "object" && Object.values($item)[0] !== null && $(quoted(*field)) in Object.values($item)[0]`.)

---

**F7** `depth` — [crates/cli/src/commands/emit.rs:24](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs#L24), [crates/cli/src/commands/emit.rs:51-74](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs#L51-L74), [crates/cli/src/commands/plan.rs:44](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs#L44), [crates/cli/src/commands/plan.rs:104](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs#L104), [crates/cli/src/commands/apply.rs:34](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs#L34)
`DocumentError::Rules(_)` always sets `written: None` (`emit.rs:58`) and `emitted()` drops `TempDir` before `resolver` runs (`plan.rs:44, 104`, `apply.rs:34`), so no cross-field document refusal or resolver refusal (`Duplicate`, `Unresolved`, `Unhonored`, `Cycle`) ever names the writer's file and line — contradicting [docs/SHAPE.md:674](file:///Users/bardiasamiee/Developer/zirbana/docs/SHAPE.md#L674) ("Every refusal also names the file and line...") and `docs/DESIGN.md` decision `[451]`.
See Bounded Change Plan 3.1 below.

---

**F8** `structure` — [crates/cli/src/commands/emit.rs:61-70](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs#L61-L70)
Reading `written.json` wraps `io::Error` into `serde_json::Error::io`, runs `serde_path_to_error::deserialize` only to discard the path via `.into_inner()`, and matches all four `Category` variants to `Vec::new()` solely to bypass Rasm's `discarded_error` lint (`Rasm/tools/dylint/errors/discarded_error.rs:284-287`), silencing corrupt or unreadable maps with no `tracing::debug!` (`rust:coding` `references/async.md:199`) and masking runner bugs like zero lines.
Removes `Category` import, `serde_json::Error::io` wrapping, and silent swallowing of non-`NotFound` errors; adds explicit `ErrorKind::NotFound` absence handling and `tracing::debug!` on unexpected read/decode failures.
Change (`crates/cli/src/commands/emit.rs:61-70`, importing `std::error::Report`):
```rust
        // A runtime that writes no map leaves no `written.json`; any other failure keeps the document refusal and logs the map's error.
        let sites = match fs_err::read(folder.path().join("written.json")) {
            Ok(bytes) => match serde_path_to_error::deserialize::<_, Vec<(Vec<Value>, PathBuf, NonZero<u32>)>>(&mut serde_json::Deserializer::from_slice(&bytes)) {
                Ok(sites) => sites,
                Err(error) => {
                    tracing::debug!(error = %Report::new(&error), "ignored unreadable `written.json`");
                    Vec::new()
                }
            },
            Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                tracing::debug!(error = %Report::new(&error), "ignored unreadable `written.json`");
                Vec::new()
            }
        };
```
(Remove `use serde_json::error::Category;` at line 9.)

---

**F9** `cost` — [packages/javascript/zirbana/src/kernel.ts:47-53](file:///Users/bardiasamiee/Developer/zirbana/packages/javascript/zirbana/src/kernel.ts#L47-L53)
`keyed`'s `at` clones `{ ...held }` into `entries` unconditionally before testing `step in entries` (7 wasted clones per `app(...)` across its 8 paths) and clones a second time via `{ ...entries, [step]: ... }` on matched steps even when `at` returned `held[step]` unchanged.
Removes 7–8 object allocations per `app(...)`; adds identity short-circuit when the child did not change.
Change (`packages/javascript/zirbana/src/kernel.ts:47-53`):
```ts
    const at = (held: unknown, [step, ...rest]: ReadonlyArray<string>): unknown => {
        if (typeof held !== 'object' || held === null) return held;
        if (step === undefined) return Object.fromEntries(Object.entries(held).map(([key, item]) => [key, named(item)]));
        if (!(step in held)) return held;
        const current = (held as { readonly [key: string]: unknown })[step];
        const next = at(current, rest);
        return next === current ? held : { ...held, [step]: next };
    };
```

---

**F10** `cost` — [packages/python/zirbana/python/zirbana/_kernel.py:78-101](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/_kernel.py#L78-L101)
Both `placed` and `stated` match `case [*items]:`, allocating a fresh `list` copy of every sequence (`list`, `tuple`, `UserList`) during both passes; `placed` also recurses into every `None` optional field (12 per `daemon`), and `_Written.__init__` raises `StopIteration` if no frame lies outside `_own`.
Removes intermediate list copies and `None` recursion; adds `site is not None` check (paired with F2's `_Written`).
Change (`packages/python/zirbana/python/zirbana/_kernel.py:78-101`):
```python
def placed(value: object, path: tuple[str | int, ...] = (), /) -> Iterator[tuple[tuple[str | int, ...], str, int]]:
    """Each record of `value` a builder returned, by its path of keys and indexes, with the file, relative to the working folder, and the line of the writer's call that built it."""
    if isinstance(value, _Written) and value.site is not None:
        yield (path, os.path.relpath(value.site[0]), value.site[1])
    match value:
        case Mapping():
            for key, item in value.items():
                if item is not None:
                    yield from placed(item, (*path, key))
        case Sequence() if not isinstance(value, (str, bytes, bytearray)):
            for index, item in enumerate(value):
                yield from placed(item, (*path, index))
        case _:
            pass


def stated(value: object, /) -> object:
    """`value` as its document holds it, each field a builder holds as `None`, since its writer did not state it, left out."""
    match value:
        case Mapping():
            return frozendict((key, stated(item)) for key, item in value.items() if item is not None)
        case Sequence() if not isinstance(value, (str, bytes, bytearray)):
            return tuple(stated(item) for item in items_or_value)
        case _:
            return value
```
(Replace `items_or_value` with `value`: `return tuple(stated(item) for item in value)`.)

## 3. Bounded Change Plans

### 3.1 Plan for F7: Source Positions on Cross-Field Document and Resolver Refusals
1. [crates/cli/src/commands/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs): read `written.json` through F8 before `TempDir` drops and return `(Vec<u8>, Document, Vec<(Vec<Value>, PathBuf, NonZero<u32>)>)` from `emitted()`.
2. [crates/cli/src/commands/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs): map a `(&Document, &Refusal)` primary `Subject` (`Thing { kind, name }`, `Zone`, `Local`, `Account`, `Backend`, `Row`) to its JSON path inside `Document` (e.g., `["local", "daemons", i]`, `["apps", i]`, `["environments", i, "machines", j]`) and resolve the longest prefix in `sites`.
3. [crates/cli/src/commands/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs) & [crates/cli/src/commands/apply.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs): pass `(&document, &sites)` into `refused(...)` so `resolver::resolved` and `resolver::placed` refusals carry their writer's file and line.
4. [crates/cli/src/main.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/main.rs): keep the first refusal's site on `EngineError::Refused` (or per-refusal sites when an `NEVec<Refusal>` spans multiple files).
5. [crates/cli/tests/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/emit.rs) & [crates/cli/tests/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/plan.rs): update `rule_across_records_of_builders` and `python_rule_across_records_of_builders` (plus a resolver refusal case) to assert `written at <file>:<line>`.
6. Check distinguishing new from old: `ZIRBANA_SCRATCH=$SCRATCH .claude/tools/check.sh <name> -p zirbana-cli -- crates/cli/src/commands/emit.rs crates/cli/src/commands/plan.rs crates/cli/src/commands/apply.rs crates/cli/tests/emit.rs` fails on old code (stderr prints `this engine refuses:` with no `written at`) and passes on new code (`written at backend.ts:2` / `backend.py:1`).

## 4. Consumer Sets & Decisions

- **Consumer set A — Python runner & kernel (F1, F2, F4, F10)**: [packages/python/zirbana/python/zirbana/definition.py](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/definition.py), [packages/python/zirbana/python/zirbana/_kernel.py](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/_kernel.py), [packages/python/zirbana/tests/test_fixtures.py](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/tests/test_fixtures.py), [crates/cli/tests/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/emit.rs).
- **Consumer set B — TypeScript runner & kernel (F3, F9)**: [packages/javascript/zirbana/src/definition.ts](file:///Users/bardiasamiee/Developer/zirbana/packages/javascript/zirbana/src/definition.ts), [packages/javascript/zirbana/src/kernel.ts](file:///Users/bardiasamiee/Developer/zirbana/packages/javascript/zirbana/src/kernel.ts), [crates/cli/tests/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/emit.rs).
- **Consumer set C — Engine `emit` & refusal sites (F5, F7, F8)**: [crates/cli/src/commands/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs), [crates/cli/src/commands/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs), [crates/cli/src/commands/apply.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs), [crates/cli/tests/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/emit.rs), [crates/cli/tests/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/plan.rs), [docs/STANDARD.md](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md), [docs/research/behind/decisions-to-write.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/decisions-to-write.md).
- **Consumer set D — Codegen union projection (F6)**: [crates/codegen/src/python/builders.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/codegen/src/python/builders.rs), [crates/codegen/src/typescript/builders.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/codegen/src/typescript/builders.rs), [crates/codegen/tests/builders.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/codegen/tests/builders.rs).

## Closing

- **What changed and why**: Read-only review; no repository file was altered. Alternatives evaluated and rejected for `keep` files: flattening `Root`+`Node` in [crates/codegen/src/description.rs:682-683](file:///Users/bardiasamiee/Developer/zirbana/crates/codegen/src/description.rs#L682-L683) (loses `serde_path_to_error` paths), splitting helpers in `description.rs` (blocked by Rasm's `single_reader`), hand-editing [packages/python/zirbana/python/zirbana/_generated/__init__.py](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/_generated/__init__.py) (fails `cargo xtask check`), and editing [tests/src/snapshots/metrics.snap](file:///Users/bardiasamiee/Developer/zirbana/tests/src/snapshots/metrics.snap) outside a code change (fails `cargo nextest`).
- **Breaks before and after**: None run (read-only brief); every fault was reproduced directly against `cfe6a82` with Node 26.13.1, Bun 1.4.5, Deno 2.9.8, and CPython 3.15.2.
- **Decisions amended & open rows updated**:
  - Amend `docs/DESIGN.md` decision `[518]` (replacing `docs/research/behind/decisions-to-write.md:60`): strip `PYTHONSAFEPATH`, `PYTHONINSPECT`, and `PYTHON_LAZY_IMPORTS` for Python alongside `NODE_OPTIONS` for Node (exact text in F5).
  - Amend `docs/DESIGN.md` decision `[520]` (replacing `docs/research/behind/decisions-to-write.md:61`): Python runner loads the named file directly from source bytes via `compile` and `exec` into a `types.ModuleType(definition.stem)` with `sys.dont_write_bytecode = True`, avoiding `backend/` package shadowing and pre-existing stale `.pyc` reads, reifying module-level lazy imports, serializing JSON with `allow_nan=False` before opening output files, and raising `SystemExit(1) from None` after `sys.excepthook`.
  - Amend `docs/DESIGN.md` decision `[522]` (extending `docs/research/behind/decisions-to-write.md:62`): ignore frames whose `getFileName()` is not a string (`null` or `undefined`) or whose `getLineNumber()` is not a positive integer, and preserve record sites across `keyed` and `Row` in Python as spread does in TypeScript.
  - Update [docs/STANDARD.md:219](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L219) open row `[156]`: note that cross-field `DocumentError::Rules` and `resolver` refusals emit `written: None` until F7 lands.
- **Spec contradictions**:
  - [docs/SHAPE.md:674](file:///Users/bardiasamiee/Developer/zirbana/docs/SHAPE.md#L674) & [docs/DESIGN.md:1682](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1682) (decision `[451]`): contradicted by [crates/cli/src/commands/emit.rs:58](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs#L58) and [crates/cli/src/commands/plan.rs:104](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs#L104) (`written: None` on every `DocumentError::Rules` and resolver refusal) and by [packages/python/zirbana/python/zirbana/_kernel.py:71](file:///Users/bardiasamiee/Developer/zirbana/packages/python/zirbana/python/zirbana/_kernel.py#L71) (strips `_Written` from every `app` source).
  - [docs/research/behind/decisions-to-write.md:60](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/decisions-to-write.md#L60): claims `PYTHONSAFEPATH` is "the one setting" of Python breaking the runner, contradicted by `PYTHON_LAZY_IMPORTS=all` and `PYTHONINSPECT=1`.
  - [docs/research/behind/decisions-to-write.md:61](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/decisions-to-write.md#L61): claims Python runner reports throws as `python backend.py` and ignores stale bytecode, contradicted under `PYTHONINSPECT=1`, `backend/__init__.py` shadowing, and pre-existing `.pyc` files.
- **Unverified**:
  - `Unverified:` whether `crates/cli/src/commands/emit.rs` with F8's `tracing::debug!` passes Rasm's `discarded_error` dylint under `cargo dylint --all --workspace --fail-on-no-libraries -- --all-features`; settled by `ZIRBANA_SCRATCH=$SCRATCH .claude/tools/check.sh review-f8 -p zirbana-cli -- crates/cli/src/commands/emit.rs`.
  - `Unverified:` whether `packages/javascript/zirbana/src/definition.ts` and `kernel.ts` with F3 and F9 pass `pnpm exec tsc --build tests/fixtures`; settled by running that command in a prepared check folder.
  - `Unverified:` whether `packages/python/zirbana/python/zirbana/_kernel.py` and `definition.py` with F1, F2, F4, and F10 pass `uv run --directory packages/python/zirbana pytest` (`ty` strict check included); settled by running that command in a prepared check folder.

