# [AUDIT]

Faults two outside readers reported in code the rebuild has not reached, each checked against the code by a third reader. Each line names its file and line when read, the fault with the input that triggers it, its fix, and the read or run that showed it. Claims the check refuted, work a later slice owes, and faults `docs/PLAN.md` already lists are left out.

## [01]-[CODEGEN_XTASK_PROVIDERS]

Faults in `crates/codegen`, `xtask`, and `crates/providers`:

### [01.1]-[MAIN_RS]

`xtask/src/main.rs`:
- xtask/src/main.rs:11 — `execute`, `main`, and `mod tests` sit under no divider, against the CLAUDE.md rule that every declaration sits under a divider and `mod` lines are `[COMPOSITION]`; fix: `[OPERATIONS]` over `execute`, `[COMPOSITION]` over `main`; checked: read of the file, `rg -- '--- \['` finds none.

### [01.2]-[LIB_RS]

`xtask/src/lib.rs`:
- xtask/src/lib.rs:66 — the TypeScript and Python generators are independent, and `try_collect` reports the first failure alone, against the CLAUDE.md rule that independent operations accumulate every error; any description both generators refuse triggers it, none today; fix: run both generators and return every `CodegenError` together (an `XtaskError` variant holding a non-empty list); checked: read of lines 64-69.
- xtask/src/lib.rs:104 — `check` returns `Version` before it compares a single generated file, so a version mismatch hides every stale and orphaned path; triggered by a `package.json` whose version differs while any generated file is stale; fix: the version mismatch and the stale paths join one refusal; checked: read of lines 100-114.
- xtask/src/lib.rs:15 — `VERSION`, `Command`, `XtaskError` with its `From`, `Manifest`, and `run` sit under no divider; fix: `[TYPES]`, `[CONSTANTS]`, `[MODELS]`, `[ERRORS]`, `[OPERATIONS]` in table order; checked: read of the file.

### [01.3]-[XTASK_CARGO_TOML]

`xtask/Cargo.toml`:
- xtask/Cargo.toml:8 — `[lib]` builds its own test harness though `src/lib.rs` holds no test, where every library crate of the workspace states `test = false`; fix: `test = false` with the comment the other manifests carry; checked: `rg '^test = ' crates/*/Cargo.toml xtask/Cargo.toml`.
- xtask/Cargo.toml:12 — dependency rows put `zirbana-*` first and out of order (`document` before `codegen`), where the rebuilt manifests (`codegen`, `providers`, `document`, `planner`, `resolver`) order every row alphabetically with `zirbana-*` last; fix: that order; checked: read of the five manifests.

### [01.4]-[DESCRIPTION_RS]

`crates/codegen/src/description.rs`:
- crates/codegen/src/description.rs:111 — inside a union, `stand` reads no `Shape::List` member, so the kind of a list's items enters `among`'s kinds only when a bare member of that kind sits beside it, and a list of another kind prints each value whole; triggered by a union such as `Id_machine | [Id_container]`, while today's one list in a union (`Place.on`) has a bare `Id_machine` beside it; fix: `stand` of a `Shape::List` member reads its item's stand, since both kernels' `among` already map a list item by item; checked: read of lines 97-122, `packages/javascript/zirbana/src/kernel.ts:64-69`, `_kernel.py:131-139`, `jq` of the schema's unions.
- crates/codegen/src/description.rs:133 — `uncalled` reads the role of the field node alone, so an `uncalled` role on a list's items yields no step and passes the function value through, and `read`'s check (read.rs:381-391) skips list items too; no shape today holds a list of uncalled builders; fix: `read` refuses `Fault::Uncalled` for an `uncalled` role under a list item, as no generator spells it; checked: read of lines 97-142 and read.rs:381-391.
- crates/codegen/src/description.rs:140 — `uncalled` scans every builder of every module for each word, a linear search over keyed data against CLAUDE.md; fix: `Description` holds builders keyed by `(shape, word)` once; checked: read of lines 133-142.
- crates/codegen/src/description.rs:1 — `mod read;` precedes the imports and every declaration sits under no divider, where `mod` lines are `[COMPOSITION]` after the declarations; fix: dividers in table order with `mod read;` under `[COMPOSITION]`; checked: read of the file.

### [01.5]-[CSHARP_RS]

`crates/codegen/src/csharp.rs`:
- crates/codegen/src/csharp.rs:15 — `placed` keeps two dots in a row and a C# keyword segment as written, so `A..B.csproj` gives `namespace A..B;` and `class.csproj` gives `namespace class;`, neither of which compiles; no project of the fixtures has such a name; fix: spell an empty segment `_` and a keyword segment `@<word>`, checked against what `dotnet new console -n` makes of the same names, since docs/DESIGN.md 950 has the namespace follow `dotnet new`; checked: read of lines 15-28.
- crates/codegen/src/csharp.rs:14 — `placed`, `impl Read`, `Computed`, and `written` sit under no divider; fix: `[MODELS]` and `[OPERATIONS]` dividers; checked: read of the file.

### [01.6]-[PYTHON_RS]

`crates/codegen/src/python.rs`:
- crates/codegen/src/python.rs:1 — its three `mod` lines sit under no `[COMPOSITION]` divider; fix: that divider; checked: read of the file.

### [01.7]-[TESTS_CHECK_RS]

`xtask/tests/check.rs`:
- xtask/tests/check.rs:13 — constants, `Edit`, `written`, and the cases sit under no divider, where every file of `tests/src` but four holds them; fix: `[TYPES]`, `[CONSTANTS]`, `[OPERATIONS]` dividers; checked: divider count over `tests/src/*.rs`.

### [01.8]-[REFUSAL_RS]

`crates/codegen/src/refusal.rs`:
- crates/codegen/src/refusal.rs:4 — `CodegenError` and the unit enums `Fault`, `Unbuilt`, `Unmade`, `Named` sit under no divider, and the error leads the file where unit enums are `[TYPES]` ahead of `[ERRORS]`; fix: `[TYPES]` over the four unit enums, then `[ERRORS]`; checked: read of the file.

### [01.9]-[LIB_RS]

`crates/codegen/src/lib.rs`:
- crates/codegen/src/lib.rs:92 — `records` keys each record type by category alone, so two needs of one category with different property lists share the type of whichever comes last; triggered by an app holding `identity({ callback })` and `identity()`, whose lists differ (crates/document/src/app.rs:427-442) and which no rule refuses, and then TypeScript's literal misses or exceeds `interface Identity`, Python's dataclass call raises `TypeError`, C#'s positional `new(...)` fails CS1729, and Rust reads the wrong properties; no fixture holds two identity needs in one app; fix: key each record type by its category and property list, naming the client form apart (`Identity` and `IdentityClient`), since `given` is the one place a list varies within a category; checked: read of lib.rs, document/src/app.rs:423-444 and 446-489, catalog/src/lib.rs:161-178, `tests/fixtures/identity/backend.ts`.
- crates/codegen/src/lib.rs:10 — the `mod` lines and `pub use` precede the models and operations, and nothing sits under a divider; fix: `[TYPES]` (`Read`), `[MODELS]`, `[OPERATIONS]`, `[COMPOSITION]`, `[EXPORTS]` in table order; checked: read of the file.

### [01.10]-[PYTHON_RESOURCES_RS]

`crates/codegen/src/python/resources.rs`:
- crates/codegen/src/python/resources.rs:242 — with `[tool.uv.build-backend] module-root` stated, a package with no `__init__.py` under it (a namespace package, or one not yet made) gets its file at `<folder>/<module>`, outside the module uv builds; triggered by `module-root = "lib"` with `module-name = "api"` before `lib/api/__init__.py` exists; no fixture holds a `pyproject.toml`; fix: where `module-root` or `module-name` is stated, `otherwise` is the stated path itself, and only an unstated layout falls back to the flat one; checked: read of lines 220-251.
- crates/codegen/src/python/resources.rs:220 — `path` runs the reads of `pyproject.toml` and of each `__init__.py` through closures inside a crate that docs/STANDARD.md 81-82 has take what was observed as a value; fix: the CLI hands `path` the config's text and the set of markers that exist among the candidates, which `path` names before any read; checked: read of lines 220-251 and crates/cli/src/resources.rs:51-57.
- crates/codegen/src/python/resources.rs:13 — `written` precedes the manifest models, and nothing sits under a divider; fix: `[MODELS]` then `[OPERATIONS]`; checked: read of the file.

### [01.11]-[PYTHON_BUILDERS_RS]

`crates/codegen/src/python/builders.rs`:
- crates/codegen/src/python/builders.rs:57 — Python checks each parameter's spelling (line 64) and never its builder's, so a builder JavaScript names `_` or `$` snake-cases to an empty `def (`; no builder of today's schema triggers it; fix: refuse `Unbuilt::Unspelled` where `spelled(builder.name)` is not `spoken`; checked: read of lines 57-74 and 96, `heck` snake-casing of `_`.
- crates/codegen/src/python/builders.rs:303 — each overload class (`AppProcesses` today) stays out of `exported`, so `__all__` omits it (generated `__init__.py:12` against `:660`), `from zirbana import AppProcesses` fails, and its name is never checked against the module's other names; fix: add each overload class to `exported`, where `repeated` checks it and `__all__` lists it; checked: read of lines 96-106 and 300-316, generated `_generated/__init__.py`.
- crates/codegen/src/python/builders.rs:43 — the `type _<Name><Key>` aliases of a functional `TypedDict` are checked for no collision, so keys `a-b` and `a_b` of one record each write `type _XAB` and the second replaces the first; no shape today; fix: refuse two keys of one record whose child names are equal, as `Fault::Collides`; checked: read of lines 18-55, generated aliases (`rg '^type _'`).
- crates/codegen/src/python/builders.rs:16 — `modules` and `function` sit under no divider; fix: `[OPERATIONS]`; checked: read of the file.

### [01.12]-[PYTHON_TYPES_RS]

`crates/codegen/src/python/types.rs`:
- crates/codegen/src/python/types.rs:127 — `chunk_by` groups every adjacent word member, one with an `uncalled` role included, so such a word beside another word types as `Literal[...]` where the kernel's `among` takes the builder; today's uncalled word (`Route.target`'s `identity`) has no word beside it; fix: the grouping predicate also requires neither member to hold `Role::Uncalled`; checked: read of lines 122-136, schema roles listing.
- crates/codegen/src/python/types.rs:92 — a module imports another under its last segment alone, so `zirbana/cloud/google` and `zirbana/maps/google` read from one module import as one alias and the second shadows the first; every module of today's schema is `zirbana/<vendor>`; fix: `read` refuses two modules sharing a last segment, since that segment is also the name `__all__` exports (builders.rs:97-99); checked: read of lines 87-98.
- crates/codegen/src/python/types.rs:11 — every function sits under no divider; fix: `[OPERATIONS]`; checked: read of the file.

### [01.13]-[TYPESCRIPT_RS]

`crates/codegen/src/typescript.rs`:
- crates/codegen/src/typescript.rs:1 — its two `mod` lines sit under no `[COMPOSITION]` divider; fix: that divider; checked: read of the file.

### [01.14]-[DESCRIPTION_READ_RS]

`crates/codegen/src/description/read.rs`:
- crates/codegen/src/description/read.rs:20 — `worded` takes a required positional field with options after it, and both generators then give options-only overloads (`queue(options)`-style, typescript/builders.rs:325, python/builders.rs:273) that print a record missing that field; triggered by a tagged record such as `CloudflareR2` gaining an option while `bucket` stays required, and today's two word-and-record builders (`queue`, whose `name` is optional, and `cloudflare.r2`, which holds no option) do not trigger it; fix: `worded` refuses a required positional field once any option follows it, as `Unbuilt::Word`; checked: read of lines 10-24, 197-201, generated `queue` and `r2`.
- crates/codegen/src/description/read.rs:356 — `joined` keeps the record builder's `shape` alone, so `uncalled` (description.rs:140) cannot find the word builder under its own shape (`Form` for `cloudflare.r2`) and `read` refuses as `Fault::Uncalled` a field that takes it uncalled; no field of today's schema takes a `Form` builder uncalled; fix: the joined builder keeps the word builder's shape beside its own, and `uncalled` matches either; checked: read of lines 356-378.
- crates/codegen/src/description/read.rs:348 — two builders attaching one reference shape to rows of different shapes collect into `attached`, a map, whose last row wins; only `App.processes` attaches today; fix: refuse the second as `Fault::Unattached`, as `Rekeyed` refuses two value shapes of one key; checked: read of line 348.
- crates/codegen/src/description/read.rs:343 — a key whose values hold, inline, a field keyed by that same key recurses with no bound in both generators' `typed` (typescript/builders.rs:79-81, python/types.rs:102-104) and overflows the stack; today's two keys (`settings`, `needs`) hold named shapes, which `typed` prints by name; fix: `read` refuses a key whose values reach that key again through no named shape; checked: read of lines 338-346 and both `typed` functions.
- crates/codegen/src/description/read.rs:165 — a word builder returns before its `positional` is read, so a positional field a word lacks goes unrefused, where docs/DESIGN.md 406 refuses a positional field the shape lacks; no word builder of today's schema states one; fix: refuse `Fault::Absent` for the first positional of a word builder; checked: read of lines 165-167.
- crates/codegen/src/description/read.rs:312 — the root is decoded twice, once as `Root` and again as a `Node`, against CLAUDE.md's one pass over an input; fix: one decode giving `title`, `$defs`, and the root node together; checked: read of lines 311-315.
- crates/codegen/src/description/read.rs:301 — `referable` walks the bare-union graph again from every shape, quadratic where one walk with visited and finished sets finds any cycle; fix: one depth-first walk over all shapes; checked: read of lines 300-308.
- crates/codegen/src/description/read.rs:227 — keyed data is found by linear search: `keyed.iter_mut().find` (227), `served.iter().any` inside `find` (340), `held.iter().position` (365), and the reverse scan of `kinds` (211); fix: maps keyed by `(above, by)`, by map, by builder name, and by word; checked: read of the named lines.
- crates/codegen/src/description/read.rs:10 — `worded`, `placed`, `Built`, and the three `impl` blocks sit under no divider; fix: dividers in table order, each `impl` in its type's section; checked: read of the file.

### [01.15]-[SCHEMA_RS]

`crates/codegen/src/schema.rs`:
- crates/codegen/src/schema.rs:135 — a `$ref` becomes `Shape::Named` with every sibling keyword dropped, `required` among them, and `Raw` ignores keywords it does not name, so a narrowing stated beside a reference vanishes in silence; triggered today by `Receive.queue.queue` and `Instance.serves` items (`{ "$ref": "#/$defs/Queue", "required": ["name"] }`, written by crates/document/src/app.rs:316), so `receive(queue({ retention: '1d' }))` and `serves: [queue({ retention: '1d' })]` pass `tsc` and `ty` and are refused only at decode; fix: read a `$ref`'s sibling `required` as a narrowing of that shape, typed `Queue & { readonly name: string }` in TypeScript and a `TypedDict` subclass in Python, with the overload of `queue` that takes `name` returning the same narrowed type, and refuse any other sibling keyword as `CodegenError::Shape`; checked: `jq` for `$ref` nodes with siblings, generated `receive` and `instance` (zirbana.ts:846-857, 1032-1041).
- crates/codegen/src/schema.rs:133 — `null` is dropped from every `type` list and every union, a required field's, a list item's, and a map value's included, so a builder cannot give a `null` that the type behind such a node reads as its own value; no node of today's schema is nullable other than an optional field (`jq` over the 48 nullable nodes); fix: strip `null` from a record field's node only where the field is not required, and keep `Shape::Null` as a union member elsewhere; checked: read of lines 132-153, `jq` of nullable nodes against `required`.
- crates/codegen/src/schema.rs:7 — `Untyped`, `Root`, `Raw`, `Json`, `AdditionalProperties`, `Role`, `Fill`, `Node`, `Shape`, `Field` sit under no divider; fix: `[TYPES]`, `[MODELS]`, `[ERRORS]` dividers with the `TryFrom` beside `Node`; checked: read of the file.

### [01.16]-[RUST_RS]

`crates/codegen/src/rust.rs`:
- crates/codegen/src/rust.rs:172 — each fixture's raw-string delimiter is counted by hand, where genco's `quoted` writes a correct Rust literal of any text; triggers on every fixture constant; fix: `quoted(text)` in place of the `#` count, with the fixture app files rewritten; checked: read of lines 170-177, genco 0.20.1 `src/lang/rust.rs` holds no raw-literal form.
- crates/codegen/src/rust.rs:12 — `Field`, `record`, and `written` sit under no divider; fix: `[MODELS]` and `[OPERATIONS]`; checked: read of the file.

### [01.17]-[TYPESCRIPT_RESOURCES_RS]

`crates/codegen/src/typescript/resources.rs`:
- crates/codegen/src/typescript/resources.rs:184 — `rooted` refuses three `extends` forms `tsc` reads: a package (`@tsconfig/node22`), refused as `CodegenError::Package`; `".."`, refused the same way since it starts with no `./` or `../`; and `"extends": null`, which `OneOrMany` refuses as `CodegenError::Config`; triggered by any app whose tsconfig extends a shared package, the usual form; docs/PLAN.md 542-543 holds the package case as an untried fact, which the probe settles; fix: resolve a bare `extends` as `tsc` does, through `node_modules` up from the config's folder to the named file or that package's `tsconfig.json`, and read `null` as no `extends`; checked: `tsc --showConfig` of TypeScript 7.1.0-beta in scratch projects resolved `"@x/base"` and `"@x/base/tsconfig.json"` from `node_modules`, `".."` to the parent's `tsconfig.json`, and accepted `null`.
- crates/codegen/src/typescript/resources.rs:164 — `path` runs every read of a tsconfig and its `extends` chain through a closure inside a crate that docs/STANDARD.md 81-82 has take observations as values; fix: the CLI walks the chain, and codegen gives the parse of one config (its `extends` and `rootDir`) and the placement over the texts read; checked: read of lines 164-224 and crates/cli/src/resources.rs:44-49.
- crates/codegen/src/typescript/resources.rs:19 — `Field`, `written`, `Config`, `Options`, and `path` sit under no divider, models split by an operation; fix: `[MODELS]` then `[OPERATIONS]`; checked: read of the file.

### [01.18]-[TYPESCRIPT_BUILDERS_RS]

`crates/codegen/src/typescript/builders.rs`:
- crates/codegen/src/typescript/builders.rs:20 — a vendor module's last segment becomes `export const <vendor>` unchecked, so a module `zirbana/do-x` writes invalid TypeScript; no module of today's schema triggers it; fix: `read` refuses a module whose last segment is no identifier, as `Unbuilt::Unspelled` refuses a builder name; checked: read of lines 20-46 and description.rs:144.
- crates/codegen/src/typescript/builders.rs:158 — `builder` imports another module's builder by its bare name, and genco 0.20.1 aliases no clash (`src/lang/js.rs:412-480`), so two vendor modules each holding `server` referenced from one module write two `import { server }`; no module of today's schema imports another's builder; fix: import each under `<vendor>.<name>` through the vendor object the module exports, or refuse two such builders reaching one module; checked: read of lines 144-160, genco source.
- crates/codegen/src/typescript/builders.rs:14 — every function sits under no divider; fix: `[OPERATIONS]`; checked: read of the file.

### [01.19]-[TESTS_BUILDERS_RS]

`crates/codegen/tests/builders.rs`:
- crates/codegen/tests/builders.rs:120 — `ran` keeps each refused line's number in a `BTreeSet`, dropping the diagnostic's code and count, so a wrong call refused for another reason, or one refusal standing in for two, still passes every negative case; fix: keep `(line, code)` pairs in order (`TS2345`, ty's rule name) and compare them whole; checked: read of lines 109-125.
- crates/codegen/tests/builders.rs:1028 — `inspect.getdoc` strips the leading blank line, so the case cannot see the docstring fault docs/PLAN.md 126 states; fix: assert `g.bare.__doc__` exactly; checked: read of lines 1002-1038 and python/builders.rs:240.
- crates/codegen/tests/builders.rs:2425 — no case holds a builder name JavaScript spells and Python cannot (`_`), since no refusal of it exists (see python/builders.rs:57); fix: a Python case beside the TypeScript one, once that refusal lands; checked: read of lines 2400-2441.
- crates/codegen/tests/builders.rs:14 — `Runner`, the runners, `Unran`, `ran`, `rooted`, and the cases sit under no divider; fix: dividers in table order; checked: read of the file's head.

## [02]-[PACKAGES]

Faults in the hand-written files of `packages`:

### [02.1]-[KERNEL_TS]

`packages/javascript/zirbana/src/kernel.ts`:
- packages/javascript/zirbana/src/kernel.ts:24 — `keyed` matches by `===`, which compares primitives by value, so the word `secret()` returns (generated `secret` returns the literal `"secret"`) loses identity: with two `secret()` settings, an env reading one of them prints `"secret"`, and with one declared secret, every inline `secret()` in an env prints that setting's key; at run time with no type checker, a text equal to a settings key also passes as that reference (DESIGN 03.3 says each step refuses at the writer's call a value no builder returned); fix: have the generated `secret` return a fresh carrier per call that prints as `"secret"` (an object whose `toJSON` returns the word), and have `named` match objects alone so a text stays as passed; checked: probe of `app('x', node('.', {env: {X: s.a}}), {settings: {a: secret(), b: secret()}})` printed `{"X":"secret"}`, the inline case printed `{"X":"only"}`, and the text `'v'` printed as key `v`.
- packages/javascript/zirbana/src/kernel.ts:68 — `among` returns any value no kind, row, or word matched, so `place('container:x')` prints `{"thing":"container:x"}` with no builder behind it, and `place({entry: [...]})` prints the plain row, against DESIGN 03.3's "each step refuses at the writer's call a value no builder of its kind returned"; fix: have the generator pass `among` the union's plain members (`Form` words, tagged records such as `{queue}` of `serves`), and have `among` throw `refused` for any other value; checked: probe of the generated `place` printed both values unrefused.
- packages/javascript/zirbana/src/kernel.ts:77 — `some` destructures `[first, ...rest]`, so an empty list passed at run time becomes `[each(undefined)]`: `environment('e', {apps: []})` throws "was given undefined", and `instance(postgres, 'p', {serves: []})` prints `"serves":[null]`, where DESIGN 03.3 says the engine refuses an empty list at its field's path; fix: `return items.map(each)` with the tuple type kept on the signature; checked: probe printed both results.
- packages/javascript/zirbana/src/kernel.ts:19 — `attach` spreads each row, so a `null`, number, or boolean process row becomes `{}`, a valid process that runs its base's entry, and a text row becomes `{"0":…}`; fix: have `attach` throw `refused(builder, 'processes', 'a process row', row)` for a non-object row before spreading; checked: probe of `app('x', node('.'), {processes: {web: null}})` printed `{"web":{}}`.
- packages/javascript/zirbana/src/kernel.ts:30 — a wildcard step reads an array as an object, so `needs: [postgres()]` passed at run time becomes the map `{"0": …}` instead of reaching the document as a list the engine refuses, where Python's `at` leaves a non-`Mapping` as it is (_kernel.py:58); fix: return `held` for `Array.isArray(held)` in the guard at kernel.ts:29; checked: `Object.fromEntries(Object.entries(["x","y"]))` printed `{"0":"x","1":"y"}`.
- packages/javascript/zirbana/src/kernel.ts:24 — `named` filters every entry of `keys` for each leaf it resolves, a linear search per value that CLAUDE.md ("looks keyed data up by key, never a repeated pass or linear search") refuses; fix: build one `Map` from each value to its keys once per `keyed` call (`Map.groupBy(Object.entries(keys ?? {}), ([, kept]) => kept)`) and read it per leaf; checked: read of kernel.ts:22-34.
- packages/javascript/zirbana/src/kernel.ts:39 — `refused` calls `JSON.stringify`, which throws its own `TypeError` for a BigInt or a cyclic value, so the builder's message naming builder and field is lost; fix: describe the value with `inspect` from `node:util`, which also names a function, in place of the `typeof value === 'function'` branch; checked: probe of `thing(10n, …)` threw "Do not know how to serialize a BigInt".
- packages/javascript/zirbana/src/kernel.ts:3 — `export const { version } = manifest` makes the emitted `dist/kernel.d.ts` declare `export declare const { version }: { name: string; version: string; description: string; … }`, publishing the whole manifest's type; fix: `export const version: string = manifest.version`; checked: read of dist/kernel.d.ts:1-5.
- packages/javascript/zirbana/src/kernel.ts:1 — the file has no section divider and mixes `[CONSTANTS]` (`reference`, `called`), `[TYPES]` (`Kind` at :36), and `[OPERATIONS]`, against CLAUDE.md [05]; fix: `[TYPES]`, `[CONSTANTS]`, and `[OPERATIONS]` dividers, with `Kind` moved under `[TYPES]`; checked: read of the whole file.

### [02.2]-[TEST_TS]

`packages/javascript/zirbana/src/test.ts`:
- packages/javascript/zirbana/src/test.ts:65 — `attached` keeps its promise after the attach child exits, so every later `fixture` or `release` writes to a destroyed stdin, which raises no event (the write callback alone gets `ERR_STREAM_DESTROYED`), and waits on an entry no handler settles, so the test hangs until its timeout; fix: set `attached = undefined` in the `exit` handler so the next call starts a new child; checked: probe writing to a child's stdin after `exit` showed `destroyed true`, no `error` event, and the callback error alone.
- packages/javascript/zirbana/src/test.ts:71 — `child.unref()` and `stdin.unref()` run at spawn, so when `session attach` exits before its hold line, the loop ends before `exit` fires: the rejection naming its status is never seen, and a top-level `await fixture(...)` ends with Node's status 13 ("unsettled top-level await"); fix: call both `unref`s in the first-line branch, once the hold arrives; checked: probe of the same spawn pattern on `sh -c 'exit 3'` ended with 13 in all 15 runs, and with the `unref`s moved there it printed "rejected: ended 3".
- packages/javascript/zirbana/src/test.ts:85 — `relational` reads a missing value as `''`, a port as `Number` (so `''` gives 0 and a malformed value gives `NaN`), and TLS as `=== 'true'`, so a wrong engine answer becomes a plausible record; fix: decode `values` with the readers codegen already writes for app files (port 1 to 65535, `true` or `false`, refusing a missing key), as tests/fixtures/portfolio/resources.ts:93-110 does; checked: read of test.ts:84-97 against session.rs:327, which answers a property-to-text map.
- packages/javascript/zirbana/src/test.ts:8 — `RelationalDatabase` is a hand-written copy of the record codegen writes for each app file (tests/fixtures/portfolio/resources.ts:50-60, its property names taken from the catalog), so the two drift apart; fix: have codegen write each category's record and reader into the declaring package's generated module, and have `Fixed` map each request to that record; checked: read of both files.
- packages/javascript/zirbana/src/test.ts:78 — `asked` registers the waiting entry and refs stdout before `JSON.stringify` runs, so a request that cannot be serialized (a BigInt at run time) leaves an entry that holds stdout ref'd and the process alive forever; fix: build the line first, then register, ref, and write; checked: read of test.ts:75-82.
- packages/javascript/zirbana/src/test.ts:8 — the file has no section divider over `[TYPES]` (the interfaces, `Fixed`), `[SERVICES]` (`attached`, `attach`, `asked`), and `[OPERATIONS]`; fix: those dividers in table order; checked: read of the whole file.

### [02.3]-[PLATFORM_TS]

`packages/javascript/zirbana/src/platform.ts`:
- packages/javascript/zirbana/src/platform.ts:9 — the bare `catch` turns every resolution failure (`ERR_PACKAGE_PATH_NOT_EXPORTED`, a malformed `package.json`) into `undefined`, which engine.ts:7 and test.ts:43 report as "not installed"; fix: return `undefined` only for an error whose `code` is `MODULE_NOT_FOUND`, and rethrow every other (`module.findPackageJSON` throws `ERR_MODULE_NOT_FOUND` for a missing package too, so it removes nothing); checked: read, and a probe of `findPackageJSON` on a missing package.
- packages/javascript/zirbana/src/platform.ts:4 — the file has no `[CONSTANTS]` or `[OPERATIONS]` divider; fix: add both; checked: read.

### [02.4]-[ENGINE_TS]

`packages/javascript/zirbana/src/engine.ts`:
- packages/javascript/zirbana/src/engine.ts:10 — `spawnSync` leaves the engine a separate child, so a SIGTERM sent to the launcher alone (by npx's forwarding, a supervisor, or a CI cancel) kills Node by default and orphans a running `zirbana up` with the terminal still inherited; fix: `process.execve(binary, [binary, ...process.argv.slice(2)])`, which replaces the launcher with the engine so every signal and the exit status are the engine's own; checked: probe of the same `spawnSync` pattern showed `sleep` reparented to pid 1 after `kill -TERM` of the launcher, and `process.execve` on Node 26.13.1 replaced the process and returned the child's status 7.
- packages/javascript/zirbana/src/engine.ts:5 — the entry point's statements sit under no `[COMPOSITION]` divider; fix: add it; checked: read.

### [02.5]-[DEFINITION_TS]

`packages/javascript/zirbana/src/definition.ts`:
- packages/javascript/zirbana/src/definition.ts:33 — `JSON.stringify` prints `NaN` and `±Infinity` as `null`, and the engine reads `null` in an `Option` field as absent (serde_json-1.0.154 de.rs:1677-1681 `visit_none`; `Process.cpus` and `port` are plain `Option` at crates/document/src/app.rs:372-376), so `cpus: NaN` silently becomes "no limit", where the Python runner refuses with `allow_nan=False`; fix: give both `JSON.stringify` calls a replacer that throws a `TypeError` naming the key for a non-finite number, which the existing `catch` reports; checked: `JSON.stringify({a: NaN, b: Infinity})` printed `{"a":null,"b":null}`.
- packages/javascript/zirbana/src/definition.ts:16 — `placed` accepts a frame at line `0`, and `emit` then drops the whole `written.json` map; this is recorded in docs/PLAN.md 03.14; fix: the `find` accepts a line above `0` only; checked: read.
- packages/javascript/zirbana/src/definition.ts:6 — the file has no `[CONSTANTS]` (`own`), `[OPERATIONS]` (`placed`, `failed`), or `[COMPOSITION]` divider; fix: add those three; checked: read.

### [02.6]-[ZIRBANA_TSCONFIG_JSON]

`packages/javascript/zirbana/tsconfig.json`:
- packages/javascript/zirbana/tsconfig.json:16 — the package's own sources are checked without `noUncheckedIndexedAccess` and `noUnusedLocals`, which tests/fixtures/tsconfig.json:10-11 applies to consumer definitions; fix: add both options; checked: read of both files.

### [02.7]-[ZIRBANA_PACKAGE_JSON]

`packages/javascript/zirbana/package.json`:
- packages/javascript/zirbana/package.json:6 — the manifest states no `engines`, where BRIEF 09 and ARCHITECTURE 07 say a manifest states the runtime its package is built for (Node 26); the `engines` exemption at ARCHITECTURE 04.3 covers `@zirbana/worker` alone; fix: `"engines": { "node": ">=26" }`; checked: read of package.json and docs/ARCHITECTURE.md:352 and 634.

### [02.8]-[TESTS_TEST_FIXTURES_PY]

`packages/python/zirbana/tests/test_fixtures.py`:
- packages/python/zirbana/tests/test_fixtures.py:23 — `_defined` reads `document.json` and `written.json` before anything checks the status, so a failing runner raises `FileNotFoundError` and its stderr never shows; fix: `assert run.returncode == 0, run.stderr` before the reads; checked: read.
- packages/python/zirbana/tests/test_fixtures.py:166 — each refused case passes on any error on line 2 whose rule is not `unresolved-*`, so an unrelated diagnostic (for example a different `invalid-argument-type`) satisfies it; fix: have each `REFUSED` entry state the rule ty names for it, and compare the set of `(line, rule)` pairs; checked: read of :140-167.
- packages/python/zirbana/tests/test_fixtures.py:164 — the refusal test parses ty's concise text by splitting on `:`, where ty writes structured output; fix: `--output-format gitlab`, then read `location.path`, `location.positions.begin.line`, and `check_name` with `json.loads`; checked: `ty check --output-format gitlab` on a probe file printed those fields.
- packages/python/zirbana/tests/test_fixtures.py:12 — the module has no section divider, and the constant `REFUSED` sits at :140 between test functions, where CLAUDE.md [05] puts constants under `[CONSTANTS]` ahead of operations; fix: `[CONSTANTS]` holding `ROOT` through `REFUSED`, then `[OPERATIONS]` for the helpers and tests; checked: read.

### [02.9]-[ZIRBANA_PYPROJECT_TOML]

`packages/python/zirbana/pyproject.toml`:
- packages/python/zirbana/pyproject.toml:1 — no table has a divider, where CLAUDE.md [05] names configuration sections by their tool, as Cargo.toml:1-36 and deny.toml do; fix: `[BUILD]`, `[PROJECT]`, `[MATURIN]`, `[UV]`, `[PYTEST]`, and `[RUFF]` dividers; checked: rg for dividers across the repository's TOML files.

### [02.10]-[ZIRBANA_KERNEL_PY]

`packages/python/zirbana/python/zirbana/_kernel.py`:
- packages/python/zirbana/python/zirbana/_kernel.py:48 — `named` matches by `is`, and the generated `secret()` returns the interned literal `"secret"` (_generated/__init__.py:971-973), so two `secret()` settings make an env print `"secret"`, and one declared secret captures every inline `secret()`; a text equal to a key also passes as that reference; fix: have the generated `secret` return a fresh `str` subclass instance per call, so `is` holds per call and `json` still prints `"secret"`, and have `named` match records alone; checked: probe printed `{'env': {'X': 'secret'}}`, `{'env': {'X': 'only'}}`, and `{'env': {'X': 'a'}}`.
- packages/python/zirbana/python/zirbana/_kernel.py:139 — `among` returns any value it did not match, so `place({"entry": ["x"]})` accepts a row no `app` returned and `among("container:x", …)` accepts identity text, where DESIGN 03.3 says a row no `app` returned is refused at run time in Python; fix: as in kernel.ts, the generator passes the union's plain members and `among` raises `_refused` for anything else, a `Mapping` that is not a `Row` included; checked: probe of the generated `place` accepted the plain dict.
- packages/python/zirbana/python/zirbana/_kernel.py:21 — `Row` copies a `_Written` record into a plain `dict` subclass with no `site`, so a refusal names no line of a process row; this is recorded in docs/PLAN.md 03.14; fix: `Row` keeps the row's `site`; checked: probe showed `hasattr(Row(w, "ref"), "site")` is `False`.
- packages/python/zirbana/python/zirbana/_kernel.py:33 — the site is the first frame outside the package whatever its file, so a builder called from `exec` of a string or from `python -c` records `('<string>', n)` in `written.json`, where the contract is a file of the writer's source and the TypeScript kernel skips frames naming no path (DESIGN 03.4); fix: take the first frame whose `co_filename` is an absolute path, `next(…, None)` when there is none, and have `placed` skip a record with no site; checked: probe printed `('<string>', 2)` for an exec'd builder.
- packages/python/zirbana/python/zirbana/_kernel.py:86 — `stated` recurses without bound, so a cyclic definition (`tools["apps"] = [tools]`) ends in a `RecursionError` traceback from `_kernel.py` with status 1, instead of the runner's "declares a backend JSON cannot hold" (definition.py:29-30); fix: have `stated` carry the ids of the containers on its path and raise `ValueError` on a repeat, which the runner's existing `except` reports; checked: probe run of `python -m zirbana.definition` on that file.
- packages/python/zirbana/python/zirbana/_kernel.py:48 — `named` builds a list over every key for each leaf, a linear search per value; fix: one dict from `id(value)` to its keys, built once per `keyed` call; checked: read of :45-69.
- packages/python/zirbana/python/zirbana/_kernel.py:9 — `__all__` opens the module ahead of every declaration, and no section divider exists, where CLAUDE.md [05] puts `__all__` under `[EXPORTS]` closing the module; fix: `[CONSTANTS]`, `[MODELS]`, and `[OPERATIONS]` dividers, with `__all__` moved under `[EXPORTS]` at the end; checked: read.

### [02.11]-[ZIRBANA_DEFINITION_PY]

`packages/python/zirbana/python/zirbana/definition.py`:
- packages/python/zirbana/python/zirbana/definition.py:13 — `sys.argv[1]` is read unguarded, so a run naming no file raises `IndexError`; this is recorded in docs/PLAN.md 03.14; fix: exit with a sentence naming the missing definition, as definition.ts:30 does; checked: probe run without an argument ended in `IndexError: list index out of range`.
- packages/python/zirbana/python/zirbana/definition.py:9 — the entry point sits under no `[COMPOSITION]` divider; fix: add it; checked: read.

## [03]-[DRIVERS_EXECUTOR]

Faults in `crates/drivers` and `crates/executor`:

### [03.1]-[DOCKER_RS]

`crates/drivers/src/docker.rs`:
- crates/drivers/src/docker.rs:280 — when `create_container` succeeds and the tar build, `upload_to_container`, or `start_container` then fails, the container stays under its wanted labels (`zirbana.config-hash`, `zirbana.uploads`), and the next plan reads it `Change::Unchanged` (crates/planner/src/docker.rs:278-284 compares labels and host config alone), which neither uploads, starts, nor gates it, so a part sits created with no `pgbouncer.ini` or `users.acl` and every later `up` reports nothing to do (S 280, N 284, N 301 for the general start failure); fix: remove the created container (forced, `gone`-guarded) on every failure between its create and its start, accumulating the removal's own failure; checked: read of `created`/`started` and of `planned` in crates/planner/src/docker.rs
- crates/drivers/src/docker.rs:360 — for a part unit, a recreate whose `created(&beside)`, `removed`, or `rename_container` fails leaves `<id12>_<name>`, and since part containers carry `zirbana.session` the planner's orphan rule skips it (crates/planner/src/docker.rs:310), so every retry draws the same `beside` from the unchanged old id and fails with 409; a declared container heals, its stray copy removed as an orphan in `prepared` (S 360, N 361); fix: remove any held `<id12>_<name>` (`gone`-guarded) before creating it, so a retry resumes; checked: read of `Change::Recreate` and the planner's orphan filter
- crates/drivers/src/docker.rs:160 — `transported` turns `DriverError::Unreached` and `DriverError::Machine` from `opened` into `io::Error::other`, which bollard wraps as `Error::IOError` and `From<Error>` makes `DriverError::Docker`, so an absent socket exits `Unavailable` where `Unreached` maps its `io::ErrorKind` (crates/cli/src/main.rs:291), and the spawned connection task's own error is dropped (N); fix: in `From<Error> for DriverError`, take an `IOError` whose inner error downcasts to `DriverError` back as that variant; checked: read of `transported`, `From<Error>`, and the exit map
- crates/drivers/src/docker.rs:182 — `observed` joins four independent queries and then returns the first `?` failure, dropping the others (S 182, N 179); fix: collect the four outcomes into one `NEVec<DriverError>`; checked: read of lines 182-184
- crates/drivers/src/docker.rs:205 — a `SystemVersion` with no `os` or `arch` becomes the platform `"/"` or `"linux/"` under an `expect(empty_string_default)`, and surfaces later as `PlanError::Unbuilt` naming that text instead of failing where it was read (S, N); fix: `os.zip(arch).ok_or(DriverError::Unanswered { .. })` and drop the `expect`; checked: read of `daemon`
- crates/drivers/src/docker.rs:266 — an `AutoRemove` container that exits between `plan` and `removed` reads `running: false`, so `automatic` is false and `remove_container` meets Docker's 409 "removal already in progress", which `gone` (404 alone) passes up (N); fix: wait on `condition=removed` whenever `auto_remove` is true, whatever its running state; checked: read of `removed`
- crates/drivers/src/docker.rs:346 — `Change::RemoveNetwork` fails on a 404 for a network removed between plan and apply, where `Change::Remove` reads 404 as done through `gone` (N); fix: wrap the call in `gone`; checked: read of lines 346 and 370
- crates/drivers/src/docker.rs:333 — the warning "the next is tried" is logged for the last route too, when no route follows (N); fix: log the fallback only when another route remains; checked: read of the route loop

### [03.2]-[DOCKER_ACCESS_RS]

`crates/drivers/src/docker/access.rs`:
- crates/drivers/src/docker/access.rs:30 — a failed install step is reported through `format!("{:?}", step.as_std())`, `Command`'s Debug form with every word quoted, where the ledger's `shlex` writes shell words (N); fix: `shlex::bytes::try_join` over the program and its arguments; checked: read of line 30 and docs/STANDARD.md:153

### [03.3]-[DOCKER_CONTEXT_RS]

`crates/drivers/src/docker/context.rs`:
- crates/drivers/src/docker/context.rs:16 — the evaluation container has no label and no log config, so a crash or interrupt between its create and its removal leaves it where `tend`'s `listed()` (crates/planner/src/tend.rs:64) never looks (N); fix: label it as the probe helper is labelled, with a value `listed()` names, and give it `log_config`; checked: read of `evaluated` and `listed`
- crates/drivers/src/docker/context.rs:30 — `try_fold(0, ..)` reads a wait stream that ends with no answer as exit 0, so the evaluation passes, and the wait has no bound, so a hung `uv` or `dotnet msbuild` hangs the plan (N); fix: a wait with no answer is `DriverError::Unanswered`, and the wait runs under `tokio::time::timeout`; checked: read of lines 30-34
- crates/drivers/src/docker/context.rs:50 — `printed?` returns before `removed?` is read, so a failed evaluation hides a failed removal (S, N); fix: return both failures together; checked: read of lines 48-52

### [03.4]-[DOCKER_DEADLINE_RS]

`crates/drivers/src/docker/deadline.rs`:
- crates/drivers/src/docker/deadline.rs:26 — `docker.stats` is not `gone`-guarded, so a container removed between `tend`'s listing and its renewal fails the renewal with 404, which then stops the sweep (docs/PLAN.md 164) (N); fix: `gone(..)` the stats call and read a vanished container as no renewal; checked: read of `renewed`

### [03.5]-[DOCKER_GUEST_RS]

`crates/drivers/src/docker/guest.rs`:
- crates/drivers/src/docker/guest.rs:62 — `prepared` fetches Lima and the install script one after the other, the second never tried once the first fails, though neither reads the other (N); fix: run both installs at once and return both failures; checked: read of lines 62-63

### [03.6]-[DOCKER_PROBE_RS]

`crates/drivers/src/docker/probe.rs`:
- crates/drivers/src/docker/probe.rs:54 — under `{ exec }`, an ephemeral (`AutoRemove`) container that exits and is removed between two polls makes `inspect_container` answer 404, which fails as `DriverError::Docker` where docs/DESIGN.md:3216 fails it as exited (N); fix: `gone(..)` the inspect and read `None` as `Unready::Exited`; checked: read of the health loop

### [03.7]-[DOCKER_REGISTRY_RS]

`crates/drivers/src/docker/registry.rs`:
- crates/drivers/src/docker/registry.rs:34 — two commands calling `served` at once both inspect no `zirbana.registry`, both create it, and the second fails with 409 (S); fix: read a 409 on the create as the registry held and inspect again; checked: read of lines 34-46
- crates/drivers/src/docker/registry.rs:82 — a failed push returns before `untagged?` is read, hiding a failed removal of the temporary tag (S 80, N 82); fix: return both failures; checked: read of lines 80-83
- crates/drivers/src/docker/registry.rs:40 — the registry's create body is built in `drivers`, where `planner` holds each container's create body (docs/ARCHITECTURE.md:92), and it states no `log_config`, so its log grows unbounded under the daemon's default `json-file` (N); fix: build the body in `crates/planner/src/docker.rs` beside the probe helper's, with `log_config`; checked: read of `served`
- crates/drivers/src/docker/registry.rs:50 — an unpublished port, an unparsable port, a non-200 status, and a manifest decode failure travel as `io::Error` built from `format!` text, a form docs/STANDARD.md:59 refuses (N); fix: typed variants in the crate's one error type; checked: read of lines 50-59 and 85-86
- crates/drivers/src/docker/registry.rs:58 — a `got` failure shortly before the deadline sleeps past it, and the next `timeout_at` returns the generic "answered no `GET /v2/`" with the last failure dropped, while `pushed`'s manifest read has no bound (N); fix: on the deadline return the last answer or failure, and bound `got`; checked: read of the loop

### [03.8]-[DOCKER_REMOVAL_RS]

`crates/drivers/src/docker/removal.rs`:
- crates/drivers/src/docker/removal.rs:36 — `matches!(failure, DriverError::Outdated { .. })` over a workspace enum, a form docs/STANDARD.md:62 refuses, and removals run one at a time through `.then` (N); fix: a `match` naming every variant, and `buffer_unordered` under a bound; checked: read of lines 16 and 36

### [03.9]-[DOCKER_SOLVE_RS]

`crates/drivers/src/docker/solve.rs`:
- crates/drivers/src/docker/solve.rs:70 — consumer `env` is chained after `SOURCE` and `SOURCE_DATE_EPOCH` into a `HashMap`, so an app stating `env: { SOURCE: .. }` replaces the snapshot URL that `ADD ${SOURCE} /` fetches, and `SOURCE_DATE_EPOCH` replaces the release's epoch, and no rule of `document` refuses either name (N); fix: refuse both names as `env` keys at decode in `crates/document/src/app.rs`; checked: read of `built`, `rg SOURCE` over crates/document and crates/resolver, docs/DESIGN.md:4267
- crates/drivers/src/docker/solve.rs:69 — `served.path`, the repository folder's name, is put in the `git://` URL unencoded, so a folder named with a space, `#`, or `?` breaks BuildKit's URL (N); fix: write the path segment through `url`'s path-segment encoding; checked: read of lines 69 and crates/drivers/src/git.rs:218
- Unsettled: crates/drivers/src/docker/solve.rs:83 — the base check compares `os/architecture` of `inspect_image`'s default-platform answer (bollard 0.21.1 sends no `platform`), so a cross build may re-pull each base every build on containerd, or swap the tag's platform on the graph store (N); settles: build one app for the non-native platform twice on a containerd daemon and a graph-driver daemon, counting pulls in `docker events --filter type=image`
- Unsettled: crates/drivers/src/docker/solve.rs:114 — a connection that ends cleanly in the same poll as the reply drops the answer as `Unanswered` (N); settles: moby's `/grpc` hijack handler (`api/server/router/grpc`) read for whether it closes the connection after a unary answer; where it can, await the answer on `Right(Ok)` as crates/drivers/src/supervisor.rs:110 does

### [03.10]-[GIT_RS]

`crates/drivers/src/git.rs`:
- crates/drivers/src/git.rs:213 — two repositories whose canonical paths hash to one of the 4,096 ports both bind it under `SO_REUSEPORT`, and the kernel hands a builder's fetch to either listener, whose `git daemon` serves the other repository's base path, so the fetch fails (BuildKit's `checksum` refuses a wrong commit) (S, N); fix: keep the port derived from the path, but bind without `SO_REUSEPORT` and on `AddrInUse` reuse the holder only where it serves this repository's snapshot ref, else take the next port of the range; checked: read of `served`
- crates/drivers/src/git.rs:133 — `repo.submodules()` is reloaded and searched in full for each modified submodule (S, N); fix: read the submodules once into a map keyed by path before the status walk; checked: read of line 133
- crates/drivers/src/git.rs:162 — staged entries report the blob size (`find_header`), worktree entries the on-disk length before the clean filter, so one path reports two sizes for one content under `eol` or a filter (S, N); fix: report the size of the object `worktree_file_to_object` wrote; checked: read of lines 108 and 162
- crates/drivers/src/git.rs:203 — `Served.accepting` is public, so any crate can build a `Served` around another task or take the handle its `Drop` aborts (N); fix: a private field; checked: read of lines 199-208
- Unsettled: crates/drivers/src/git.rs:218 — `--base-path` and the whitelist take the uncanonicalized path, so a relative repository may fail under `--strict-paths` (N); settles: `served` of a relative `.git` path, then `git ls-remote git://127.0.0.1:<port>/.git` against it

### [03.11]-[LIB_RS]

`crates/drivers/src/lib.rs`:
- crates/drivers/src/lib.rs:1 — no file of `crates/drivers/src` holds a section divider (`rg '// --- \['` finds none), where CLAUDE.md's file organization places every declaration under one and the rebuilt `planner` files hold them (S, N); fix: dividers and section order in each file as it is rebuilt; checked: `rg -c` over crates/drivers and crates/planner

### [03.12]-[MACHINE_RS]

`crates/drivers/src/machine.rs`:
- crates/drivers/src/machine.rs:20 — any nonzero exit of `sudo -n docker version` reads as no Docker, so a stopped daemon plans `Step::Docker` (crates/planner/src/machine.rs:34), the install script reruns over the installed release, and the daemon stays stopped while the converge reports success (S); fix: `Held` reads the installed release (the client's version) apart from whether the daemon answers, and the planner names a start for an installed, stopped daemon; checked: read of `held` and `baseline`
- crates/drivers/src/machine.rs:10 — three independent SSH reads run one after another, the first failure ending the rest (N); fix: run them at once and return each failure; checked: read of lines 10-12

### [03.13]-[POSTGRES_RS]

`crates/drivers/src/postgres.rs`:
- crates/drivers/src/postgres.rs:194 — `Step::Queue` writes `retention.as_micros()` while the wanted value is a nanosecond `SignedDuration` the document accepts (`'1500ns'`, crates/types/src/measure.rs:75), so the stored 1 µs never equals the wanted value and every plan queues the row again, and `'500ns'` stores 0 (N); fix: refuse a retention finer than a microsecond at decode; checked: read of line 194, crates/types/src/measure.rs, and the `ROWS` read at line 48
- crates/drivers/src/postgres.rs:269 — `Fixture::Copy` creates the role, then the database; a failed `CREATE DATABASE` leaves a login role in the template's role, and the caller drops nothing (crates/cli/src/commands/session/fixture.rs:146) (S); fix: on a failed copy issue `Fixture::Drop` of that name before returning; checked: read of `fixed` and its caller
- crates/drivers/src/postgres.rs:83 — `observed` stops at the first failing share of one server, though each share's reading is independent (S); fix: read every share and return each failure; checked: read of the loop
- crates/drivers/src/postgres.rs:92 — the login probe matches 21 `ShareError` variants inside a `match` inside a `for` inside a `for`, six levels deep, past CLAUDE.md's three (N); fix: a probe connect returning `sqlx::Error` itself, matched on `08P01` and its error; checked: read of lines 88-121
- crates/drivers/src/postgres.rs:163 — one tuple of statements, database, and `Option` of files decides the role (line 220), the password (line 221), and the transaction (line 223) by three tests of that `Option` (S); fix: one value per execution form, the migrator form holding its files; checked: read of `created`
- crates/drivers/src/postgres.rs:193 — `Step::Queue` renders DML through `format('%L')` and `raw_sql`, where the values bind as parameters of one prepared statement (N); fix: `sqlx::query` with binds for both queue statements; checked: read of lines 192-199
- crates/drivers/src/postgres.rs:31 — no connect bound, so a part that accepts on its published port and never answers the startup message hangs the share procedure (N); fix: `tokio::time::timeout` around the connect; checked: read of `session`
- crates/drivers/src/postgres.rs:295 — `read` is synchronous and walks the structure folder with blocking file reads, called from async `up` and the session's fixture (crates/cli/src/commands/up.rs:130, session/fixture.rs:71) (N); fix: run it under `spawn_blocking`, or read through `fs_err::tokio`; checked: read of `read` and its callers

### [03.14]-[PROCEDURE_RS]

`crates/drivers/src/procedure.rs`:
- crates/drivers/src/procedure.rs:86 — `up` keeps each mover and sender as a login share keyed by its role (crates/cli/src/commands/up.rs:72), so `spellings` holds `<db>_mover`, and `observed` runs the database query and a role lookup of `<db>_mover_owner` and `<db>_mover_mover` for each, none of which exists (N); fix: take spellings from the database shares alone; checked: read of `planned` and up.rs:72
- crates/drivers/src/procedure.rs:102 — SeaweedFS's observation calls the server before the local key lookup, which stops at the first missing key (N); fix: look every key up first and return each missing one; checked: read of lines 101-104

### [03.15]-[SEAWEEDFS_RS]

`crates/drivers/src/seaweedfs.rs`:
- crates/drivers/src/seaweedfs.rs:116 — `sent` sets no bound on the request or the body, so a SeaweedFS that accepts and never answers hangs the share procedure (N); fix: `tokio::time::timeout` around the request and the body; checked: read of `sent`
- crates/drivers/src/seaweedfs.rs:179 — `observed` stops at the first failing bucket or identity, though each share is independent (S 171); fix: read every share and return each failure; checked: read of the loop
- crates/drivers/src/seaweedfs.rs:197 — each call's name is passed twice, once to `sent` or `iam` and again in the tuple `created` hands to `succeeded` (S 187); fix: let `sent` return the labelled failure itself; checked: read of `created`

### [03.16]-[SECRETS_RS]

`crates/drivers/src/secrets.rs`:
- crates/drivers/src/secrets.rs:44 — the Doppler request and body read have no bound, so a stalled exchange hangs `plan` (S, N); fix: `tokio::time::timeout` around the request and the body; checked: read of `downloaded`
- crates/drivers/src/secrets.rs:50 — `Err(_)` over a decode result, a form docs/STANDARD.md:56 refuses, drops why the error body failed to decode (S, N); fix: an arm naming `serde_path_to_error::Error`; checked: read of lines 48-51

### [03.17]-[SSH_RS]

`crates/drivers/src/ssh.rs`:
- crates/drivers/src/ssh.rs:218 — when a foreign process holds the remote port, `tcpip_forward` is denied and the direct-tcpip probe connects, so the loop sleeps and retries forever (S, N); fix: bound the wait by a deadline and fail as `Step::Forward` naming the port; checked: read of `forwarded`
- crates/drivers/src/ssh.rs:191 — when reading local input fails, `sending` ends with no EOF sent, and the `Right` arm awaits a remote that waits on its standard input forever (N); fix: on a send failure close the channel, then return the send failure; checked: read of `ran`

### [03.18]-[SUPERVISOR_RS]

`crates/drivers/src/supervisor.rs`:
- crates/drivers/src/supervisor.rs:132 — an `{ exec }` try runs under `timeout_at(ends.max(now + 1 s))`, so the first try may take the whole `within`, where docs/DESIGN.md:3247 limits each try to one second (S, N); fix: `time::timeout(TRY, ..)` as `reached` bounds its tries; checked: read of line 132
- crates/drivers/src/supervisor.rs:587 — local `ran` writes standard input with `?` before `wait_with_output`, so a child that exits first (`sudo -n` refusing) fails as `JobError::Run` with `BrokenPipe`, its status and stderr lost (N); fix: write the input beside `wait_with_output` and read `BrokenPipe` as the child having ended; checked: read of lines 584-590
- crates/drivers/src/supervisor.rs:573 — `systemctl` sets `XDG_RUNTIME_DIR` from this computer's uid, and the machine branch of `ran` sends program and arguments alone, so no environment reaches a machine and the local uid would be wrong there (S, N); fix: on a machine write `XDG_RUNTIME_DIR=/run/user/$(id -u)` into the shell line, as `managed` (line 538) does; checked: read of `systemctl`, `ran`, and `managed`
- crates/drivers/src/supervisor.rs:434 — on a machine any failed `sha256sum` (a refused `sudo -n`, an unreadable file) reads as a differing copy, and GNU's `\`-prefixed line for a name holding `\` never matches, so `observed` drops the daemon's files and the plan reloads it each apply (N); fix: `test -e "$1" || exit 3` before the hash, as `contents` does, failing on every other status; checked: read of `same` and its use at line 199
- crates/drivers/src/supervisor.rs:306 — a `bootout` still answering 0 or 36 at the deadline fails as `JobError::Failed` showing exit status 0 (N); fix: a variant naming the job and the seconds it waited; checked: read of lines 302-309
- crates/drivers/src/supervisor.rs:221 — `timed` reads `is-active` alone, so a timer a person disabled while active reads installed until the next boot leaves it stopped (S 218); fix: read `UnitFileState` beside `ActiveState`; checked: read of `timed`
- crates/drivers/src/supervisor.rs:377 — `changed` with `On::Machine` and `Os::Macos` runs launchd's steps on this computer, a state the types admit (N); fix: `On` carries the host's `Os`, a machine being Linux; checked: read of lines 376-379
- crates/drivers/src/supervisor.rs:324 — a daemon whose uploaded binary changes its file name leaves the old file in `daemons/<name>/`, which `named` never lists (it reads files at depth 1) (N); fix: replace the uploads folder whole when placing; checked: read of `placed`, `named`, and the removal at line 324

### [03.19]-[TEND_RS]

`crates/drivers/src/tend.rs`:
- crates/drivers/src/tend.rs:81 — `cleared` returns at the first failed container removal, so no network, volume, or deadline file of the sweep is removed that run (S, N); fix: run every stage in its order and return each stage's failures together; checked: read of `cleared`
- crates/drivers/src/tend.rs:52 — every failed connect reads as a dead session, so `EMFILE`, `EACCES`, or a full backlog removes a live session's containers (S); fix: read `ConnectionRefused`, `NotFound`, and the one-second timeout as dead, and fail the sweep on any other error; checked: read of lines 49-58
- crates/drivers/src/tend.rs:38 — the three container listings, the network listing, and the volume listing run one after another, though none reads another (N); fix: run them at once; checked: read of `observed`

### [03.20]-[VALKEY_RS]

`crates/drivers/src/valkey.rs`:
- crates/drivers/src/valkey.rs:58 — when `ACL SAVE` fails after `SETUSER` applied, the next plan reads each user `Current` from memory, and `users` plans `Save` only beside a change (crates/planner/src/share.rs:281), so the ACL file stays unsaved and a restart loses every share user (S); fix: plan `Acl::Save` on every run that holds a wanted user; checked: read of `created` and `users`
- crates/drivers/src/valkey.rs:31 — `ACL GETUSER`, `SETUSER`, and `SAVE` go through `redis::cmd` by name, where redis 2.0.0-rc.4 gives `acl_getuser`, `acl_setuser_rules`, and `acl_save` (src/commands/mod.rs:1707-1749) (S, N); fix: those typed commands; checked: read of redis's commands module

### [03.21]-[LIB_RS]

`crates/executor/src/lib.rs`:
- crates/executor/src/lib.rs:38 — daemon changes run one at a time outside `bound` and stop at the first failure, though none reads another (S 36, S 38, N); fix: run them through the bounded, accumulating stream `applied` uses; checked: read of `carried`
- crates/executor/src/lib.rs:35 — "installed the engine's own copy and its timer" is logged when `differs` is false and the timer's act is `Unchanged`, and "changed" for each daemon whose act is `Unchanged` (N); fix: log only for a change made; checked: read of `carried` and crates/drivers/src/supervisor.rs:277
- crates/executor/src/lib.rs:1 — no section dividers (N); fix: dividers as CLAUDE.md places them; checked: `rg -c` over crates/executor

## [04]-[CLI]

Faults in `crates/cli`:

### [04.1]-[CLI_CARGO_TOML]

`crates/cli/Cargo.toml`:
- crates/cli/Cargo.toml:27 — `itertools.workspace = true` sits between `derive_more` and `fs-err` in a group that is otherwise alphabetical, which breaks the rule that each dependency group keeps one order; fix: move the row between `hyper` and `jiff`; checked: read lines 23-48.
- crates/cli/Cargo.toml:33 — `nonempty-collections` turns on `serde`, but no type the crate declares serializes or decodes an `NEVec`: `document`, `types`, `store`, and `planner` each declare the feature in their own rows, against STANDARD.md:166 ("Member rows add a feature their member alone reads"); fix: `nonempty-collections.workspace = true`; checked: `rg nonempty crates/*/Cargo.toml` and the crate's serde derives (session.rs:58-89 holds no `NEVec`).

### [04.2]-[COMMANDS_RS]

`crates/cli/src/commands.rs`:
- crates/cli/src/commands.rs:1 — No file under `crates/cli/src` holds a section divider. `crates/cli/tests/emit.rs:595` holds one bare `// --- [RESOURCES]` subsection with no section, and `exec.rs`, `plan.rs`, `session.rs`, and `tend.rs` under `tests` hold none, against CLAUDE.md [05]-[FILE_ORGANIZATION]. Every other rebuilt crate (`types` 7/7, `planner` 17/17, `resolver` 7/7, `document`, `store`, `catalog`, `providers`) divides every file. The same rule also covers `mod` lines placed above models (main.rs:37-38, session.rs:44, resources.rs:17), which belong under `[COMPOSITION]`, and constants and helpers placed between tests (tests/tend.rs:49-53, tests/emit.rs:597-846); fix: in the slice [05] rebuild, divide each file by the table's sections; checked: `rg -c -- '// --- \['` per crate.

### [04.3]-[COMMANDS_APPLY_RS]

`crates/cli/src/commands/apply.rs`:
- crates/cli/src/commands/apply.rs:69 — Whether `zirbana.lima` is booted out depends on the new document's `start`, not on the agent's live state, which gives two failures. (1) A definition that drops `start: 'login'` in the same apply that edits the guest leaves the loaded `KeepAlive` agent running `limactl start` while `limactl stop`/`edit` run, the race DESIGN.md:2971-2972 orders against. (2) `up` and `exec` reach `guested` through up.rs:81, which boots the agent out and plans no daemons, so nothing loads it again, against DESIGN.md:2971 ("the daemons' plan loads it again"); fix: boot out when `supervisor::observed_status` of `zirbana.lima` is not `Unloaded`, and have `up`/`exec` carry the agent's planned change (`changes` of plan.rs:140) after the guest step; checked: read apply.rs:57-74, executor/src/lib.rs:20-26, planner/src/docker/guest.rs:139-156.
- crates/cli/src/commands/apply.rs:86 — On a Mac, `guested` starts, edits, or restarts the guest (and boots out its agent) before `printed("the plan")` at line 98, so `guest: <act>` prints after it has run, against DESIGN.md:4771 ("`apply` prints its plan, then carries it out"); fix: print the plan's `guest` and `restarted` rows before `zirbana_executor::guested`, and the container and daemon rows once Docker answers; checked: read apply.rs:57-101.

### [04.4]-[COMMANDS_EMIT_RS]

`crates/cli/src/commands/emit.rs`:
- crates/cli/src/commands/emit.rs:31 — `Written::refused` finds a refused subject's record by its `id` text over the whole document, and `Node::found` walks `BTreeMap` keys, so `environments` comes before `local`. A `container:web` refused under `local` that shares its name with a valid container of a named environment is reported at the environment's line; fix: pass `refused` the path prefix of the scope being resolved (`["local"]` from `resolved`, `["environments", <index>]` from `placed`), and have `holders` search only under it; checked: read emit.rs:28-92 (Neon also ran it and saw `backend.ts:4` reported for line 5).
- crates/cli/src/commands/emit.rs:58 — The document is parsed three times: `decoded` (line 130), again into `resources::Written` by resources.rs:32 to recover each request's raw form, and again into `Node` on each refusal. Lines 58, 122-123, and resources.rs:32 each hand-write `serde_path_to_error::deserialize` over `serde_json::Deserializer`, the body of `zirbana_types::read` (types/src/tagged.rs:318), and lines 58 and resources.rs:32 skip its `json.end()`. This breaks CLAUDE.md's "walks and parses its input once" rule; fix: decode once, keeping each `needs` entry's document form beside its typed `Request` (or writing that form back from the typed value), and call `zirbana_types::read` for `written.json`; checked: read emit.rs:58,119-145, resources.rs:31-35.

### [04.5]-[COMMANDS_EXEC_RS]

`crates/cli/src/commands/exec.rs`:
- crates/cli/src/commands/exec.rs:88 — When the caller's stdout is a pipe whose reader closed (`zirbana exec web -- cmd | head -1`), `io::copy` gets `EPIPE` and `relayed` returns, but the controller fd stays open in `out`. A child writing past the pty buffer then blocks forever, and `tokio::join!` at line 161 waits on it: a deadlock. With short output, line 163 fails the command with "could not relay between the caller and the session process" (the `Relay` text session.rs uses) in place of the command's status, against DESIGN.md:3630 and main.rs:415's rule that a closed reader ends output as success; fix: on `BrokenPipe`, `relayed` keeps reading the controller and discards what it reads until EIO/EOF, and `exec` gets an `Operation` of its own for a relay fault; checked: read exec.rs:88-95,135-170, main.rs:170,415 (Neon also ran it: a hang under `head -n 1`, exit 75 under `| true`).
- crates/cli/src/commands/exec.rs:64 — A receiver (`queue()` or `receive(...)`) with two PostgreSQL requests and `database: "db2"` gets `Home::There` on `db1` and `Home::Here` on `db2` from resolver/src/shares.rs:141-147. `homed` takes the first owned database whose work is `There`, so `ZIRBANA_<KEY>_URL` names `db1`, against DESIGN.md:819 ("A queue's `URL` names its home for its receiver"); fix: let `homed` know whether the request receives: a receiver takes the database holding the work `Here`, and only a named-queue sender takes its own `There` database before the home's sender role; checked: read exec.rs:55-73,108-122, resolver/src/shares.rs:117-150.
- crates/cli/src/commands/exec.rs:66 — `homed` searches `databases` linearly twice for each queue request, and line 126 searches `outputs` linearly for each variable, against CLAUDE.md's "looks keyed data up by key"; fix: key the databases' work by `(name, home)` once and collect `outputs` into a map by `Property`; checked: read exec.rs:55-73,125-126.
- Unsettled: crates/cli/src/commands/exec.rs:161 — `exec` blocks after its command exits while a descendant still holds a pty slave (`sh -c 'sleep 600 &'`), since each relay ends only at EIO; settles: an owner ruling in DESIGN.md 20.2 on whether `exec` relays until every writer closes or ends at its command's exit, then a run of `zirbana exec web -- sh -c 'sleep 30 &'` timed against it.

### [04.6]-[COMMANDS_PLAN_RS]

`crates/cli/src/commands/plan.rs`:
- crates/cli/src/commands/plan.rs:56 — On Linux, `answers` is whether the socket file exists. A stale `/var/run/docker.sock` (dockerd ended uncleanly) makes `accessed` return `DriverError::Stopped`, and `plan` fails with exit 69 where DESIGN.md:4734 prints `containers: planned once Docker answers`. On a Mac, a guest Lima lists as running while its Docker still starts (the boot-time install of DESIGN.md:2940) fails `steps` the same way; fix: let `docker(host)`'s outcome decide `answers`, mapping `Stopped`, and a refused connect to the guest's socket, to `containers: None`; checked: read plan.rs:55-69,99-108, drivers/src/docker/access.rs:22-48.
- crates/cli/src/commands/plan.rs:114 — Independent reads (each container's deadline record, line 114, and each container's digest and wanted body, line 121) go through `try_collect`, which returns the first failure and drops the rest, against CLAUDE.md's "independent operations combine and accumulate every error"; fix: collect every outcome within the bound and return the failures as one `NEVec<DriverError>` (plan errors through `DriverError::Plan`); checked: read plan.rs:111-127.
- crates/cli/src/commands/plan.rs:142 — `PlanError::Refused` from `zirbana_planner::supervisor::planned` reaches `?` as `EngineError::Plan`, so a daemon refusal prints with no `written at <file>:<line>`, unlike `located` at line 54; fix: map `PlanError::Refused(refusals)` from both `planned` calls through `written.refused`; checked: read plan.rs:51-55,140-155.
- crates/cli/src/commands/plan.rs:79 — `named` decides by matching the text `"local"`, and main.rs:62,77 repeat it, where `zirbana_types::reserved(Kind::Environment)` (types/src/identity.rs:305) states it and planner/src/variables.rs:87 reads it; fix: compare against `const { reserved(Kind::Environment).unwrap() }` and default the argument from it; checked: read plan.rs:78-88.
- crates/cli/src/commands/plan.rs:39 — A named plan builds two Tokio runtimes one after the other (lines 39 and 47) for two calls one `block_on` serves; fix: one runtime and one `block_on` over both the download and the bucket check; checked: read plan.rs:33-49.

### [04.7]-[COMMANDS_SESSION_RS]

`crates/cli/src/commands/session.rs`:
- crates/cli/src/commands/session.rs:355 — `attach` reads its stdin with `BufReader::lines()` and no limit, while `serve` frames the same protocol with a 1 MiB `LinesCodec` (line 99-102, DESIGN.md:3700,3708). An unterminated line grows memory without bound, and an oversized one gets a parse answer where `serve` gives `OversizedRequest`; fix: `FramedRead::new(tokio::io::stdin(), codec())`, mapping `MaxLineLengthExceeded` to `ErrorCode::OversizedRequest` as `served` does at line 172; checked: read session.rs:99-102,163-178,355-366.
- crates/cli/src/commands/session.rs:322 — The same `params` bytes are decoded twice, as `Fixture` and as `Formed`, to get the typed request and its raw form; fix: one record `{ request: Box<RawValue>, instance }` under `deny_unknown_fields`, then `read::<ExternallyTagged<Request>>` of `request.get()`; checked: read session.rs:71-89,321-325.

### [04.8]-[SESSION_FIXTURE_RS]

`crates/cli/src/commands/session/fixture.rs`:
- crates/cli/src/commands/session/fixture.rs:74 — Each `attach` counts handles from 1 (session.rs:317), and every test process of a run shares one label, so two test processes asking their first `instance: 'own'` fixture both name project `fixture.<label>.1`. The second finds the first's server (`found`, line 77) and gets a copy on it, and either one's release removes the server under the other (lines 155-160), against DESIGN.md:3816 and SHAPE.md:837; fix: name an own project by something unique within the label, e.g. `fixture.<label>.<attach pid>.<handle>`, with DESIGN.md:3816 stating it; checked: read session.rs:303-326, fixture.rs:74-79,151-160.
- crates/cli/src/commands/session/fixture.rs:79 — `found` takes any existing pair of containers as the server without checking their state, so a server stopped by a Docker or guest restart is handed out and every `templated` call fails for the rest of the run. A `made` interrupted after the network or one container was created leaves `found` at `None`, and `made` plans against empty observed slices (line 101), so each later fixture of the run fails on Docker's 409 for the name; fix: `found` requires both containers running, and `made` plans against the project's observed containers, networks, and volumes (`observed` of `drivers::docker`), so the planner starts or replaces what is there; checked: read fixture.rs:77-110, drivers/src/docker.rs (no 409 handling).
- crates/cli/src/commands/session/fixture.rs:158 — `released` removes the PgBouncer container, the server, and the network one after another with `?`, so a failed PgBouncer removal leaves the server running, against CLAUDE.md's accumulation of independent errors; fix: remove both containers, keeping every failure, then the network once both are gone, returning one `NEVec<DriverError>`; checked: read fixture.rs:151-164.
- crates/cli/src/commands/session/fixture.rs:111 — `instance: 'own'` takes the global `fixture/<instance>.lock` too, so own servers across every run start one after another through image pull, start, and template, where the lock guards only the find-or-make of a shared name (DESIGN.md:3810); fix: take the lock for `Instance::Shared` alone, once own names are unique (entry above); checked: read fixture.rs:111-124.
- crates/cli/src/commands/session/fixture.rs:72 — The template hash takes the request's JSON text exactly as the client sent it, so one request spelled with other spacing or key order makes a second template, against STANDARD.md:102 ("Hashed bytes are RFC 8785 bytes from `serde_jcs`"); fix: hash the request's `serde_jcs` bytes in place of `form.as_bytes()`; checked: read fixture.rs:72-73, session.rs:322-325.
- crates/cli/src/commands/session/fixture.rs:117 — `file.file().lock()` takes std's lock past `fs_err`, losing the path in its error, where fs-err 3.3.2 `File::lock` (file.rs:185-189) adds it and STANDARD.md:128 names "std's `File::lock` through `fs-err`"; fix: `file.lock()?`; checked: read fs-err-3.3.2/src/file.rs:185-205.
- crates/cli/src/commands/session/fixture.rs:79 — `"-pgbouncer"` is spelled by hand at lines 79 and 158, where `part` of planner/src/docker.rs:197 names each unit's container `<instance>-<unit.name>` from `zirbana_catalog::machine` (catalog/src/postgres.rs:185); fix: take each unit's container name from the formed machine's `units` through planner `name`, and keep them in `Held`; checked: read planner/src/docker.rs:187-205.

### [04.9]-[COMMANDS_TEND_RS]

`crates/cli/src/commands/tend.rs`:
- crates/cli/src/commands/tend.rs:41 — `[trimming.await, sweeping.await]` runs two independent sweeps one after the other, so a slow trim delays Docker's expiry; fix: `futures::future::join(trimming, sweeping)`, keeping the accumulation; checked: read tend.rs:17-44.

### [04.10]-[COMMANDS_UP_RS]

`crates/cli/src/commands/up.rs`:
- crates/cli/src/commands/up.rs:171 — `up` installs its `INT` and `TERM` handlers before it awaits `started`, which replaces the default end. A Ctrl-C during the guest's start, image pulls, or migrations is ignored until startup finishes, and then `up` exits 0 at once; fix: select `started(...)` against both signals, so a signal during startup drops the future and its session connection; checked: read up.rs:169-180.
- crates/cli/src/commands/up.rs:114 — On Linux nothing serializes two `up`/`exec` of one backend between `observed` and `applied`. The store's lock covers only the record's write (DESIGN.md:3920), so both plan the same network and container creates, and one fails on Docker's 409 (drivers handle none). On a Mac the guest lock `_lock` (line 81) happens to hold across `started`; fix: one lock per backend's local project, held from `observed` through the share steps on both systems; checked: read up.rs:81-145, apply.rs:57-73.
- crates/cli/src/commands/up.rs:81 — `started` passes `needs = true` to `guested` and calls `docker(host)` even when the backend has no container and no part. `up` of such a backend then starts the guest on a Mac and installs Docker on Linux (`accessed`, access.rs:22-33), where DESIGN.md:4735 starts none. It also reads `observed` and `daemon` at lines 84 and 105, and `steps` reads both again (plan.rs:112); fix: `needs = !containers.is_empty() || !instances.is_empty()`, with no Docker reached when false, and `steps` taking the observed state and gateway it was handed; checked: read up.rs:80-114, plan.rs:111-113.
- crates/cli/src/commands/up.rs:155 — Each port is formatted into a `String`, collected into a `Vec`, and joined, where `itertools` (already a dependency, main.rs:199) formats an iterator directly; fix: `.format_with(", ", ...)` over the ports; checked: read up.rs:152-157.

### [04.11]-[MAIN_RS]

`crates/cli/src/main.rs`:
- crates/cli/src/main.rs:241 — `Stranger` with an empty `held` prints "the definition holds no app `ghost`, where it holds", a cut-off sentence, for `exec` against a definition with no apps; fix: `held: Option<NEVec<Name>>`, whose `None` prints that the definition holds no app; checked: read main.rs:241-242, exec.rs:39-40 (Neon also ran it).
- crates/cli/src/main.rs:324 — `EngineError::Resources` maps every `CodegenError` to `DataErr`, so an unreadable tsconfig (`Unread`, a `PermissionDenied`) exits 65 where every other file read maps by its kind (main.rs:315,394), and `Unformatted`/`Format`, engine faults, exit 65 where DESIGN.md:4795 gives 70; fix: match `CodegenError`'s variants, `Unread` by `source.kind()`, `Unformatted` and `Format` as `Software`, the config refusals as `DataErr`; checked: read codegen/src/refusal.rs:5-39.
- crates/cli/src/main.rs:141 — One `Operation` serves `Io`, `System`, `Decode`, and `Unserved`, so pairs that are never built (`Io` with `Memory`, `Process`, `Answer`, or `Hold`) must still be matched (main.rs:320). One more mismatch: up.rs:103 reports a dropped oneshot as `Io { Lock }`; fix: give each variant its own operation type, holding only the operations it is built with; checked: read main.rs:140-206,298-327, every construction site (`rg 'Operation::'`).
- crates/cli/src/main.rs:192 — `Definitions([(&str, bool); 2])` admits the two one-file states, which line 190 prints as "both"; fix: two variants, `Undefined` and `Doubled`, each naming the two files from `LANGUAGES`; checked: read main.rs:188-192, emit.rs:99-103.

### [04.12]-[RESOURCES_RS]

`crates/cli/src/resources.rs`:
- crates/cli/src/resources.rs:34 — Two apps whose source names one folder resolve to one file. The loop writes the first app's file, then the second's over it, so the first app's `resources()` reads the second app's names. No rule of `document` refuses two apps on one folder (document/src/app.rs:446-520); fix: a `Duplicate` rule in `document` over `app::folder` of each app, so the writer never meets two; checked: read resources.rs:31-87, `rg folder crates/document/src/app.rs`.

### [04.13]-[RESOURCES_CARGO_RS]

`crates/cli/src/resources/cargo.rs`:
- crates/cli/src/resources/cargo.rs:37 — The `backend` collision checks `package.name`, but the name a crate exposes is its library target's. A `[lib] name = "backend"` under package `tiler` passes and gets `src/backend/mod.rs`, while package `backend` with `[lib] name = "tiles"` is refused; fix: check `reached(&library.name)` in place of `package.name` (and the dependency names as now); checked: read cargo.rs:30-52 (Neon ran the first case to exit 0).
- crates/cli/src/resources/cargo.rs:56 — A regular file at `src/backend` makes the read of `src/backend/.gitignore` fail `NotADirectory`, which exits 74 where line 59 would refuse it as `Unrooted::Backend { Module }` (65); fix: treat `NotFound | NotADirectory` as absent, as resources.rs:53 does; checked: read cargo.rs:54-66 (Neon ran it to exit 74).

### [04.14]-[TESTS_EMIT_RS]

`crates/cli/tests/emit.rs`:
- crates/cli/tests/emit.rs:40 — `engine` keeps the caller's `ZIRBANA_LOG`, so a caller who sets it gets engine events on stderr and fails every case that asserts an empty stderr (lines 81, 132, 153, 166). tests/exec.rs:21 has the same fault (its exact `"apart\n"` at line 86), while plan, session, and tend tests remove the variable; fix: `.env_remove("ZIRBANA_LOG")` in both launchers; checked: read emit.rs:40-44, exec.rs:19-26, plan.rs:26, tend.rs:14.
- crates/cli/tests/emit.rs:46 — `#[expect(clippy::disallowed_methods)]` at lines 46 and 59 overrides the ban on `serde_json::from_slice`/`from_str` in tests, against STANDARD.md:77; fix: decode through `zirbana_types::read::<Value>` and drop both attributes; checked: read emit.rs:46-49,59-69.
- crates/cli/tests/emit.rs:751 — The Python app case asserts stdout and stderr but not the exit status; fix: assert `ran.status.code() == Some(0)` in the same tuple; checked: read emit.rs:744-752.

### [04.15]-[TESTS_EXEC_RS]

`crates/cli/tests/exec.rs`:
- crates/cli/tests/exec.rs:21 — Its launcher keeps `ZIRBANA_LOG`; this is the claim listed under `crates/cli/tests/emit.rs:40`, which holds its entry and fix.

### [04.16]-[TESTS_SESSION_RS]

`crates/cli/tests/session.rs`:
- crates/cli/tests/session.rs:161 — The case sleeps 200 ms and then checks that `attach` still runs, so its verdict rests on timing. This is not one of the session's two waits that PLAN.md 172 names; fix: write one request line (`{"jsonrpc":"2.0","id":1,"method":"open"}`) to `attach`'s stdin and read its `-32601` answer, which proves it holds and serves, then close stdin; checked: read session.rs:147-175.
- crates/cli/tests/session.rs:66 — `decoded` hand-writes `zirbana_types::read` with no `json.end()`, so a line with text after its answer decodes; fix: `zirbana_types::read(line.as_bytes()).map_err(io::Error::other)`; checked: read session.rs:66-69, types/src/tagged.rs:318-323.

### [04.17]-[TESTS_TEND_RS]

`crates/cli/tests/tend.rs`:
- crates/cli/tests/tend.rs:38 — `tend --system` runs the real sweep over the host's `/var/lib/zirbana` and system job folders (planner/src/folder.rs:54). On a Mac holding system-scope daemons, its trim fails first and the expected `Unavailable` becomes another code, and under root it rotates and removes real files; fix: hold `Swept`'s parse rule (`required_unless_present`, `default_value_if`) through `Arguments::try_parse_from` without running a sweep, and keep binary runs at user scope; checked: read tend.rs:35-47, main.rs:117-126,439.
- crates/cli/tests/tend.rs:118 — The trim-failure case asserts neither the exit status nor that its second line is Docker's. Its `0o444` log does not fail under root, so the case fails falsely there; fix: assert `Unavailable` and the endpoint in line 2, and force the trim's failure with a directory at the `.1` path, which fails the copy whatever the user; checked: read tend.rs:102-121.
