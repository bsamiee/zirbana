# [ACCESSOR_MECHANISMS]

Facts on every mechanism by which app code in TypeScript, Python, C#, and Rust can read what its app's declaration requested (connection values of each `needs` key, settings, secrets, and fixtures) with names its editor completes and its checker enforces, and on which of them need no generated file a project commits, read on 2026-11-24. It holds what the specs and the landed code state today, trials run with each language's newest compiler or checker on scratch projects, what each language's tooling allows and refuses, how nine peers give app code its resources and what their users report, and the spec lines these facts contradict. Spec files read: `CLAUDE.md`, `STANDARD.md`, and `BRIEF.md` whole, `SHAPE.md` sections 02, 03.3, 03.6, 04 to 07, and 09, `DESIGN.md` sections 05, 09.1, and 16, `ARCHITECTURE.md` sections 01 and 04.1 to 04.3, and `research/parts.md`, `research/packaging-and-workers.md`, and `research/declaring-forms.md` whole. Code read: `crates/codegen/src` and `packages/javascript/zirbana/src/generated/zirbana.ts` at `HEAD` with the working tree. Peers were read from source at their newest tags through shallow clones and GitHub's contents, release, and issue APIs. A citation is `FILE:line` for a spec, `parts` or `forms` with a section and row for `research/parts.md` or `research/declaring-forms.md`, `trial` with a section and row for a run of section 03, and `<owner>/<repo>@<tag>:<path>:<line>` for any other source. Facts those two research files record are cited and not repeated. This file records facts and decides nothing: no row picks a mechanism, closes a gap, or proposes a type.

## [01]-[VERSIONS]

| [INDEX] | [TOOL]                                         | [READ_AT]                                                 | [DATE]     |
| :-----: | :--------------------------------------------- | :-------------------------------------------------------- | :--------- |
|  [01]   | TypeScript                                     | `7.1.0-dev.20261124.1` (npm `next`), `v7.1-beta` source   | 2026-11-24 |
|  [02]   | Node, `@types/node`                            | `v26.13.1`, 26.6.6                                        | 2026-11-11 |
|  [03]   | CPython                                        | 3.15.2                                                    | 2026-10-25 |
|  [04]   | ty, Pyright, mypy                              | 0.0.109, 1.1.414, 2.4.1                                   | 2026-11-23 |
|  [05]   | uv, hatchling                                  | 0.13.9, `hatchling-v1.33.0`                               | 2026-11-17 |
|  [06]   | .NET SDK, C# compiler                          | 11.0.100, Roslyn 5.12.0 (`Microsoft.CodeAnalysis.CSharp`) | 2026-10-21 |
|  [07]   | Rust                                           | 1.100.0 stable, 1.102.0-nightly of 2026-11-22             | 2026-11-22 |
|  [08]   | rust-analyzer, prost-build, tonic-prost-build  | `2026-11-23`, `v0.14.6`, `tonic-prost-build-v0.14.9`      | 2026-11-23 |
|  [09]   | Grpc.Tools                                     | `v1.85.4`, and `v1.86.0-pre1` with the same targets file  | 2026-11-20 |
|  [10]   | SST                                            | `v4.17.2` (repository now `anomalyco/sst`)                | 2026-10-08 |
|  [11]   | Wrangler, `@cloudflare/workers-types`          | `wrangler@4.167.0`, 5.20261124.1                          | 2026-11-23 |
|  [12]   | workers-py                                     | `workers-py-v1.17.9`, `workers-runtime-sdk-v1.9.7`        | 2026-10-23 |
|  [13]   | Convex                                         | `convex-js` `npm/1.51.0`, docs at `convex-backend@3934f2c` | 2026-11-18 |
|  [14]   | tRPC                                           | `v11.31.0`, no v12 tag                                    | 2026-11-24 |
|  [15]   | T3 Env                                         | `@t3-oss/env-core@0.13.11`                                | 2026-03-22 |
|  [16]   | Encore                                         | `v1.58.10`                                                | 2026-11-23 |
|  [17]   | Aspire                                         | `v17.0.0`                                                 | 2026-11-18 |
|  [18]   | Prisma                                         | 7.10.1 stable, `v8.0.0-rc.25` (repository now `prisma/orm`) | 2026-11-23 |
|  [19]   | Drizzle                                        | `v1.0.0-rc.6`, 0.45.4 stable                              | 2026-11-20 |

## [02]-[STANDING]

What the specs and the code hold today:

| [INDEX] | [FACT]                                                                                                                                       | [SOURCE]                                     |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------- |
|  [01]   | The engine writes one accessor file per app, generated code a project commits, which imports nothing of this product                         | BRIEF:19, 236                                |
|  [02]   | `up`, `plan`, `apply`, and `generate` write it, a project commits it, and the plan run of delivery fails when it is stale                    | SHAPE:391, 426, DESIGN:1083                  |
|  [03]   | It holds names alone, reads environment variables, returns plain data, and holds each fixture by `needs` key as the declared part value      | SHAPE:427, 429, DESIGN:1257                  |
|  [04]   | An app in Python or C# under a TypeScript definition reads the same names, since its accessor is generated from the document                 | SHAPE:646, ARCH:212                          |
|  [05]   | An app with no workers adds no package, since its accessor file imports none                                                                 | SHAPE:787, ARCH:275                          |
|  [06]   | `zirbana` is a development dependency holding declaring, fixtures, the CLI, and the engine, and one package with subpaths would bring the engine binary into every production image | BRIEF:285, ARCH:272 |
|  [07]   | No function or generic of one language carries meaning in a declaration                                                                      | SHAPE:56, ARCH:220                           |
|  [08]   | Every accessor writer is a one-line module comment: `typescript/accessor.rs`, `python/accessor.rs`, `csharp/accessor.rs`, `rust/accessor.rs` | `crates/codegen/src/*/accessor.rs:1`         |
|  [09]   | The landed TypeScript `app` takes `needs?: { readonly [key: string]: Request }` and returns `App`, so `typeof portfolio` holds no key name    | `packages/javascript/zirbana/src/generated/zirbana.ts:329-337` |
|  [10]   | The property list of each category sits in `types` and `catalog`, and the description has no role for it                                     | forms 01[16], 01[20], 06[02]                 |
|  [11]   | The engine generates each app's Dockerfile in memory and builds every image itself                                                           | DESIGN:836, 1224                             |
|  [12]   | A file Git ignores enters no build                                                                                                           | SHAPE:206, DESIGN:792                        |
|  [13]   | Rust declaring comes fourth, after TypeScript, Python, and C#                                                                                | BRIEF:233, 235                               |

## [03]-[TRIALS]

### [03.1]-[TYPESCRIPT]

A scratch package stood in for `zirbana`: builders with `const` type parameters returning plain data, a type `Resources<A>` mapping an app value's `needs` and `settings` to property records (`port` as `number`), a type `Variables<A>` mapping them to `ZIRBANA_<KEY>_<PROPERTY>` names through a template literal that turns `logLevel` into `LOG_LEVEL`, and a runtime `resources()` of eight lines that returns a `Proxy` reading `process.env` by the accessed name. App code read `apps/portfolio/app.ts` through `import type { portfolio } from '../app.ts'`. Checked with `tsc -p .` under `strict`, `module: nodenext`, `erasableSyntaxOnly`, `verbatimModuleSyntax`, `allowImportingTsExtensions`, and `types: ["node"]`; completions came from `tsc --lsp --stdio` on `textDocument/completion`.

| [INDEX] | [CASE]                                                              | [RESULT]                                                                                                       |
| :-----: | :------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------------------- |
|  [01]   | `resources<typeof portfolio>()`, then `r.db.url`, `r.db.port`, `r.logLevel`, `r.uploads.name` | Exit 0, `port` typed `number`                                                          |
|  [02]   | `r.dbx`                                                             | TS2339 "Property 'dbx' does not exist on type ..."                                                              |
|  [03]   | `r.db.bucket`                                                       | TS2339 on the postgres record                                                                                   |
|  [04]   | `const p: string = r.db.port`                                       | TS2322 "Type 'number' is not assignable to type 'string'"                                                       |
|  [05]   | Completion after `r.`                                               | `db files uploads logLevel stripeKey`                                                                          |
|  [06]   | Completion after `r.db.`                                            | `database host password poolUrl port url user`                                                                 |
|  [07]   | Node 26 runs `server.ts` with `app.ts` deleted                       | Runs: `import type` is erased under type stripping, so the declaration and `zirbana` are absent at run time     |
|  [08]   | `interface ProcessEnv extends Variables<typeof portfolio> {}` in `declare global`, no runtime package | `process.env.ZIRBANA_DB_POOL_URL` and `ZIRBANA_STRIPE_KEY` typed `string`, exit 0                      |
|  [09]   | Completion after `process.env.ZIRBANA_` under row [08]              | All 16 names: `ZIRBANA_DB_*` (seven), `ZIRBANA_FILES_*` (four), `ZIRBANA_LOG_LEVEL`, `ZIRBANA_STRIPE_KEY`, `ZIRBANA_UPLOADS_*` (three) |
|  [10]   | `process.env.ZIRBANA_DB_URLL` under row [08]                        | `string \| undefined` from the index signature, TS2322 where a `string` is wanted                               |
|  [11]   | Row [10] with `noPropertyAccessFromIndexSignature`                  | TS4111 "Property 'ZIRBANA_DB_URLL' comes from an index signature, so it must be accessed with [...]"           |
|  [12]   | Runtime package `@z/env` exporting an empty `interface Resources` and `Resource`, with a generated `.d.ts` holding `declare module '@z/env' { interface Resources {...} }` | `Resource.db.url` typed, `Resource.dbx` TS2339 |
|  [13]   | Row [12] with the `.d.ts` outside the program                       | `Resource.db` TS2339: every name fails until the file is in the program                                         |

### [03.2]-[PYTHON]

Each case ran under ty, Pyright, and mypy at the versions of section 01, on CPython 3.15.2.

| [INDEX] | [CASE]                                                                                       | [TY]                                   | [PYRIGHT]                               | [MYPY]                                  |
| :-----: | :------------------------------------------------------------------------------------------- | :------------------------------------- | :-------------------------------------- | :-------------------------------------- |
|  [01]   | `app[N: Mapping[str, Request]](name, *, needs: N) -> App[N]` given `needs={"db": postgres()}` | `App[dict[str, Postgres]]`, key lost   | `App[dict[str, Postgres]]`, key lost    | `zb.App[dict[str, zb.Postgres]]`, key lost |
|  [02]   | Class form `class Portfolio(App): db = postgres(); log_level = setting("info")`, where `postgres()` returns a descriptor `Need[PostgresValue]` whose `__get__` overloads give the request on the class and the value on an instance, read as `r: "Portfolio" = load("portfolio")` under `if TYPE_CHECKING:` | `r.db` is `PostgresValue`, `r.db.port` is `int` | Same | Same |
|  [03]   | `r.dbx` and `r.db.bucket` under row [02]                                                     | `missing-attribute` on both            | "Cannot access attribute" on both       | `attr-defined` on both, "maybe `db`?"   |
|  [04]   | Row [02] run by CPython                                                                      | Reads both variables; `zb.cls` absent from `sys.modules`, so the declaration is not imported at run time |  |  |
|  [05]   | Runtime package `zbenv` installed untyped (`__getattr__` over `os.environ`), with a generated `zbenv.pyi` at the project root | `Resource.db.port` is `int`, `Resource.dbx` refused | Same | Same |
|  [06]   | Row [05] with the app under `src/app/` and the stub at the root                              | Stub read                              | Stub read                               | Not run                                 |
|  [07]   | Row [05] with no stub                                                                        | `Unknown`, nothing refused             | `Unknown`, and errors from the runtime's `str \| None` return | `Any`, nothing refused  |

- Row [01] holds for every checker read: a dict literal's keys do not reach a type parameter, so a function-form declaration (SHAPE:576-578) gives app code no key name
- Row [02] is a declaration form `SHAPE.md` does not draw: SHAPE:52 rules out a class instance in a declaration, and SHAPE:574-578 draws Python declaring as function calls with dicts
- Row [05] settles for ty, Pyright, and mypy that a first-party `.pyi` shadows an installed package of that name, which is how SST's `sst.pyi` reaches a checker (section 05.1)

### [03.3]-[CSHARP]

Run with the .NET SDK 11.0.100 on a document holding one app with `db` (postgres), `uploads` (queue), `logLevel`, and `stripeKey`:

| [INDEX] | [CASE]                                                                                                          | [RESULT]                                                                                                                       |
| :-----: | :-------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Incremental generator (`IIncrementalGenerator`, netstandard2.0, Roslyn 5.12.0) reading AdditionalFiles `zirbana.json`, referenced as a project with `OutputItemType="Analyzer" ReferenceOutputAssembly="false"` | `Resources.Db.Url` compiles and runs                                       |
|  [02]   | `Resources.Dbx`, `Resources.Db.Urll`                                                                             | CS0117 "'Resources' does not contain a definition for 'Dbx'", CS1061 on `Urll`                                                   |
|  [03]   | `EmitCompilerGeneratedFiles=true`                                                                                | File at `obj/Debug/net11.0/generated/<assembly>/<generator type>/Zirbana.Resources.g.cs`, never in the project folder            |
|  [04]   | Same generator packed (`analyzers/dotnet/cs/`, `build/<Id>.props` adding the AdditionalFiles item, `developmentDependency=true`), referenced with `PrivateAssets="all"` | Compiles; `project.assets.json` lists only its `build` group; publish output and `.deps.json` name nothing of it |
|  [05]   | A field added to the document, then a build                                                                      | Generated file gains `ZIRBANA_SENTRY_DSN`                                                                                       |
|  [06]   | Generator reads the file through `System.IO.File.ReadAllText` with `EnforceExtendedAnalyzerRules=true`           | RS1035 error "The symbol 'File' is banned for use by analyzers"; passes with the rule set off                                   |
|  [07]   | MSBuild target in `build/*.targets` with `Inputs` and `Outputs`, running a program that prints the document, then writing `$(IntermediateOutputPath)Zirbana.g.cs` and adding it to `Compile` before `BeforeCompile` | Compiles; a second build skips the target as up to date; publish output names nothing of it |
|  [08]   | Row [07] under a simulated design-time compile (`-t:Compile -p:DesignTimeBuild=true -p:SkipCompilerExecution=true -p:ProvideCommandLineArgs=true`) with both files deleted | Both files written again, `Zirbana.g.cs` on the compiler command line |
|  [09]   | Package with a native binary under `runtimes/osx-arm64/native/`, referenced with `PrivateAssets="all"`            | Binary copied into `bin/` and listed in `.deps.json`; not copied by `dotnet publish -r osx-arm64`                               |
|  [10]   | Row [09] with `IncludeAssets="build;analyzers"` or `ExcludeAssets="native;runtime"`                               | Binary in neither output, and the package's `build/*.props` still runs it from the package folder                               |
|  [11]   | `Zirbana.g.cs` with `// <auto-generated/>` in a project with `Nullable=enable`                                   | No nullable warning in it; `string?` raises CS8669; `#nullable enable` in the file restores CS8600 and CS8603                    |

- Row [09]: `PrivateAssets="All"` sets `Publish="false"` unless the reference states `Publish` — `dotnet/sdk@v11.0.100:src/Tasks/Microsoft.NET.Build.Tasks/targets/Microsoft.NET.Sdk.Shared.targets:50-55`
- Row [11] extends parts 07.3[05]: the `.g.cs` name alone marks a file generated

### [03.4]-[RUST]

| [INDEX] | [CASE]                                                                                                     | [RESULT]                                                                                                                  |
| :-----: | :--------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `[build-dependencies]` crate `zirbana-build` called from `build.rs`, writing `$OUT_DIR/zirbana.rs`, and `include!(concat!(env!("OUT_DIR"), "/zirbana.rs"))` in `main.rs` | `resources().db.url` compiles on nightly and on stable 1.100.0                    |
|  [02]   | `resources().dbx`, `resources().db.urll`, `Db { hots: .. }`                                                 | E0609 "no field `dbx` on type `Resources`", E0609 on `urll`, E0560 "struct `Db` has no field named `hots`"                 |
|  [03]   | `cargo tree -e normal` under row [01]                                                                       | The app alone; `-e build` shows `zirbana-build`                                                                            |
|  [04]   | `cargo:rerun-if-changed` on the document, then `touch`                                                      | "Dirty app5: the file `../../zirbana.json` has changed", build script reruns                                              |
|  [05]   | `rust-analyzer diagnostics .` under row [01]                                                                | Reports `no field dbx`, resolves `db.url`: the `OUT_DIR` include is read                                                   |
|  [06]   | Function-like procedural macro `resources!("../zirbana.json")` reading the file at expansion                 | Compiles on stable                                                                                                         |
|  [07]   | Row [06] after the document changes, on stable and on nightly                                               | `Fresh`: the binary keeps the old names                                                                                    |
|  [08]   | Row [06] with `include_bytes!` of the document in the expansion, or `proc_macro::tracked::path` on nightly   | "Dirty ... the file has changed", recompiled with the new names                                                            |
|  [09]   | Row [06] linkage                                                                                            | `cargo tree -e normal` lists `zirbana-macros (proc-macro)`, `-e normal,no-proc-macro` the app alone; no symbol of it in the binary |
|  [10]   | `build.rs` running a program that prints the document (`Command::output()`)                                 | Stdout returns as bytes; `rerun-if-changed` on a file under `OUT_DIR` the script writes leaves the package dirty on every build |

- The nightly feature of row [08] is `proc_macro_tracked_path`, covering `proc_macro::tracked::path` — `rust-lang/rust@137d1d494:library/proc_macro/src/lib.rs:1906-1912, 1933-1938`
- rust-analyzer loads no `include!` file outside a package's root, and loads files under `OUT_DIR` (row [05] and a side run of the trial)

## [04]-[TOOLING]

What each language's tooling allows for code generated or computed from a file outside the language:

| [INDEX] | [LANGUAGE] | [FACT]                                                                                                                                                    | [SOURCE]                                                                                                     |
| :-----: | :--------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------- |
|  [01]   | TypeScript | TypeScript 7 parses `plugins` "only so tools can report that native TypeScript does not support them"                                                       | `microsoft/TypeScript@v7.1-beta:tsc/internal/core/options_generated.go:88-89`                                |
|  [02]   | TypeScript | Interfaces merge across declarations, so a `declare module` or `declare global` block adds members to an interface another package declares                | Trial 03.1[08], [12]                                                                                         |
|  [03]   | Python     | Pyright has no plugin mechanism, and mypy has one                                                                                                         | `microsoft/pyright@1.1.414:docs/mypy-comparison.md:432-434`                                                  |
|  [04]   | Python     | ty has "no plans to build a plugin system", preferring "a general means to the type system"; the plugin issue closed not planned on 2026-01-08              | `astral-sh/ty#291`, comments of 2025-05-09 and 2026-01-08                                                    |
|  [05]   | Python     | mypy's `get_function_hook()` adjusts a call's return type, and `get_dynamic_class_hook()` defines a class from a call                                     | `python/mypy@v2.4.1:docs/source/extending_mypy.rst:157, 209`                                                 |
|  [06]   | Python     | 3.15 adds `TypeForm` (PEP 747); no PEP of 3.15 types a mapping's keys from a value                                                                        | `python/cpython@v3.15.2:Doc/whatsnew/3.15.rst:126, 1785-1800`                                                |
|  [07]   | Python     | `uv init` writes `build-backend = "uv_build"`, whose documents name no build hook and which "only supports pure Python code"                               | `astral-sh/uv@0.13.9:docs/concepts/projects/init.md:67-68`, `docs/concepts/build-backend.md:11-19`           |
|  [08]   | Python     | Hatchling build hooks run before each build of each target version, `editable` included                                                                   | `pypa/hatch@hatchling-v1.33.0:docs/plugins/build-hook/reference.md:22-24`                                    |
|  [09]   | C#         | A generator reads a file through AdditionalFiles; file IO inside it is RS1035 under extended analyzer rules                                               | Trial 03.3[01], [06]                                                                                         |
|  [10]   | C#         | `CompilerGeneratedFilesOutputPath` defaults to `$(IntermediateOutputPath)/generated` when `EmitCompilerGeneratedFiles` is true                             | SDK 11.0.100 `Roslyn/Microsoft.Managed.Core.targets:336-340`                                                 |
|  [11]   | C#         | `CompileDesignTime` depends on `Compile`, so a target before `BeforeCompile` runs in a design-time build                                                  | `dotnet/project-system@release/vs/18.3.3:.../DesignTimeTargets/Microsoft.CSharp.DesignTime.targets:82-84`    |
|  [12]   | C#         | A partial member needs a defining and an implementing declaration in one type, so no file of declarations alone compiles against a runtime of another assembly | Unverified: <https://learn.microsoft.com/dotnet/csharp/language-reference/keywords/partial-member>     |
|  [13]   | Rust       | rust-analyzer runs build scripts and expands procedural macros by default                                                                                 | `rust-lang/rust-analyzer@2026-11-23:crates/rust-analyzer/src/config.rs:392, 798, 829, 2416-2417`             |
|  [14]   | Rust       | prost-build writes into `OUT_DIR` "suitable for use with the include! macro" and emits no `rerun-if-changed`                                              | `tokio-rs/prost@v0.14.6:prost-build/src/lib.rs:65, 211-212`, `prost-build/src/config.rs:1037-1041`           |
|  [15]   | Rust       | tonic's `include_proto!` is `include!(concat!(env!("OUT_DIR"), ...))`                                                                                     | `hyperium/tonic@tonic-prost-build-v0.14.9:tonic/src/macros.rs:55-57`                                         |
|  [16]   | Rust       | No Rust type of a `needs` key exists to infer from, since no Rust definition exists before Rust declaring                                                 | Section 02 row [13]                                                                                          |

## [05]-[MECHANISMS]

Each mechanism with what it gives in each language. "Document" is the JSON the engine prints from a definition (SHAPE:598). A definition in another language than the app means the app's language has no value of the declaration, only the document.

### [05.1]-[COMMITTED_SOURCE_FILE]

The present design: the engine writes `zirbana.gen.<ext>` per app and the project commits it.

| [INDEX] | [CONCERN]           | [TYPESCRIPT]                                     | [PYTHON]                                     | [CSHARP]                                  | [RUST]                                         |
| :-----: | :------------------ | :----------------------------------------------- | :------------------------------------------- | :---------------------------------------- | :--------------------------------------------- |
|  [01]   | App code writes     | `import { resources } from '../zirbana.gen.ts'`  | `from .zirbana_gen import resources`         | `Resources.Load()`                        | Undrawn (parts 09[28])                         |
|  [02]   | Imported by         | A `.ts` extension under stripping (parts 07.2[04], [07]) | The file inside the app's package (parts 10[02]) | The SDK's `**/*.cs` glob (parts 07.2[15]) | `#[path]` or a file under `src` (parts 10[03]) |
|  [03]   | Completes, refuses  | Names; TS2339                                    | Names; each checker's attribute error        | Names; CS0117, CS1061                     | Names; E0609                                   |
|  [04]   | Project commits     | One file per app                                 | Same                                         | Same                                      | Same                                           |
|  [05]   | Production needs    | Nothing                                          | Nothing                                      | Nothing                                   | Nothing                                        |
|  [06]   | Other language      | Written from the document                        | Same                                         | Same                                      | Same, and the only case for Rust               |
|  [07]   | Stale state         | File differs from what `generate` writes; the plan run refuses it in CI (SHAPE:426) | Same                    | Same                                      | Same                                           |
|  [08]   | Fixtures            | `fixtures.<key>` holds the part value            | Same                                         | Same                                      | Same                                           |
|  [09]   | Repository writes   | Four accessor writers in `codegen`, a stale check | Same                                        | Same                                      | Same                                           |

### [05.2]-[TYPE_FILE_BESIDE_RUNTIME]

A generated file of types alone beside a small runtime package that reads variables by name, as SST's `sst-env.d.ts` and `sst.pyi` (section 06.1).

| [INDEX] | [CONCERN]           | [TYPESCRIPT]                                                       | [PYTHON]                                              | [CSHARP]                 | [RUST]                   |
| :-----: | :------------------ | :----------------------------------------------------------------- | :---------------------------------------------------- | :----------------------- | :----------------------- |
|  [01]   | App code writes     | `import { Resource } from '<runtime>'`, `Resource.db.url`          | `from <runtime> import Resource`, `Resource.db.url`   | No form (section 04 row [12]) | No form: Rust has no declaration without a body |
|  [02]   | Completes, refuses  | Names; TS2339 (trial 03.1[12])                                     | Names; refused by all three checkers (trial 03.2[05]) |                          |                          |
|  [03]   | Project commits     | The `.d.ts`, or regenerates it before each check                   | The `.pyi`, or regenerates it                         |                          |                          |
|  [04]   | Production needs    | The runtime package                                                | The runtime package                                   |                          |                          |
|  [05]   | Other language      | Written from the document                                          | Same                                                  |                          |                          |
|  [06]   | Stale or missing    | Missing: every name fails the check (trial 03.1[13]); stale: no check in SST, a hash check in Wrangler (section 06.2) | Missing: `Unknown` or `Any`, nothing refused (trial 03.2[07]) |  |                |
|  [07]   | Repository writes   | A type writer per language and a runtime package per language      | Same                                                  |                          |                          |

### [05.3]-[INFERENCE]

No generation: app code's types come from the app's own declaration value.

| [INDEX] | [CONCERN]           | [TYPESCRIPT]                                                                                       | [PYTHON]                                                                                   | [CSHARP]                                                            | [RUST]                               |
| :-----: | :------------------ | :------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------- | :------------------------------------------------------------------ | :----------------------------------- |
|  [01]   | App code writes     | `import type { portfolio } from '../app.ts'`, then `resources<typeof portfolio>()` or plain `process.env.ZIRBANA_DB_URL` under one `ProcessEnv` line | Function form: nothing to infer from; class form: `r: "Portfolio" = load(...)` under `TYPE_CHECKING` | Nothing: no type computes members from a value, so a generator is mechanism 05.4 | Nothing: no Rust declaration exists |
|  [02]   | Completes, refuses  | Keys, properties, and variable names; TS2339, TS2322, TS4111 (trial 03.1)                          | Function form: nothing (trial 03.2[01]); class form: names, refused by all three (trial 03.2[03]) |                                                              |                                      |
|  [03]   | Needs of the declaring package | Builders with `const` type parameters, absent today (section 02 row [09]), and each category's properties as types | A class-form declaration, or a mypy plugin over the function form (section 04 row [05]) |                                               |                                      |
|  [04]   | Project commits     | Nothing                                                                                            | Nothing                                                                                    |                                                                     |                                      |
|  [05]   | Production needs    | Nothing under `ProcessEnv`; a runtime package for `resources()`, since `zirbana` is a development dependency (section 02 row [06]) | A runtime package                                             |                                                                     |                                      |
|  [06]   | Other language      | Unavailable: no TypeScript value exists                                                            | Unavailable                                                                                |                                                                     |                                      |
|  [07]   | Stale state         | None for names: the check reads the declaration itself; a variable missing at run time fails at its access | Same for the class form                                              |                                                                     |                                      |
|  [08]   | Fixtures            | A test imports `portfolio.needs.db`, the declared part value, at run time                          | `Portfolio.db` on the class returns the request (trial 03.2[02])                           |                                                                     |                                      |
|  [09]   | Repository writes   | Generic builders and type mappings in the declaring package, generated from the description        | A class form beside the function form, or a mypy plugin                                    |                                                                     |                                      |

- TypeScript compiles the declaration into the app's program: `tsc` over app code resolves `app.ts` and `zirbana`'s declarations, and Node needs neither (trial 03.1[07])
- A peer does the same in tRPC (`typeof appRouter`), Drizzle (`$inferSelect`), T3 Env (`createEnv`), Encore (`secret<Name>`), Prisma 8's no-emit workflow, and Convex's default `dataModel.d.ts` (section 06)

### [05.4]-[BUILD_TIME_GENERATION]

Generation by the language's own tooling, written under a build folder and never committed. Its input is the document, or the declaration where both share a language.

| [INDEX] | [CONCERN]           | [TYPESCRIPT]                                                                         | [PYTHON]                                                                        | [CSHARP]                                                                                   | [RUST]                                                                                  |
| :-----: | :------------------ | :----------------------------------------------------------------------------------- | :------------------------------------------------------------------------------ | :----------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | Tooling             | No compiler plugin (section 04 row [01]); a file under an ignored folder reached by `paths` or `imports`, as Encore's `~encore/*` | No build step runs app source; a hatchling hook on an installed project (section 04 rows [07], [08]) | Source generator, or an MSBuild target as Grpc.Tools                             | `build.rs` with a build dependency, or a procedural macro                               |
|  [02]   | App code writes     | An import of that path                                                               | An import of that module                                                        | `Resources.Db.Url`                                                                         | `include!` once, then `resources().db.url`, or `resources!("<document>")`               |
|  [03]   | Completes, refuses  | Once a command wrote the file                                                        | Once a build wrote the file                                                     | CS0117, CS1061 (trial 03.3[02]); completion unverified                                     | E0609, E0560 (trial 03.4[02]); rust-analyzer resolves it (trial 03.4[05])               |
|  [04]   | Project commits     | An ignore line                                                                       | An ignore line                                                                  | Nothing: output under `obj/`                                                               | Nothing: output under `OUT_DIR`                                                         |
|  [05]   | Production needs    | Nothing                                                                              | Nothing                                                                         | Nothing, with `PrivateAssets="all"`; a package holding a native binary also needs `IncludeAssets` (trial 03.3[09], [10]) | Nothing: build dependencies and procedural macros link nothing (trial 03.4[03], [09]) |
|  [06]   | Input               | The document from the engine                                                         | Same                                                                            | AdditionalFiles document, or a target that runs the engine (trial 03.3[07])                | A document file, or `build.rs` running the engine (trial 03.4[10])                      |
|  [07]   | Stale or missing    | Missing until `up` or `generate` runs; a fresh clone fails the check                 | Same                                                                            | Rewritten on each build and design-time build                                              | `build.rs` reruns on a changed document; a macro needs `include_bytes!` or a nightly feature (trial 03.4[07], [08]) |
|  [08]   | Repository writes   | Accessor writers as in 05.1, to an ignored path                                      | Same                                                                            | A generator or a targets file in a package, beside or inside `Zirbana`                     | A published build crate or macro crate, where only `zirbana-worker` is published today (ARCH:293) |

- Running the engine to get the document runs the definition, which needs the definition's language on that computer: Node for a TypeScript definition under a Python, C#, or Rust app
- Inside an image build the engine holds the document already, and it writes each Dockerfile in memory (section 02 row [11]); a generated file that Git ignores reaches an image only where the engine adds it (section 02 row [12])

### [05.5]-[LOOSE_RUNTIME_PACKAGE]

A runtime package alone, read by text: `resource('db').url`.

| [INDEX] | [CONCERN]           | [TYPESCRIPT]                                   | [PYTHON]                                | [CSHARP]                                  | [RUST]                                              |
| :-----: | :------------------ | :--------------------------------------------- | :-------------------------------------- | :---------------------------------------- | :-------------------------------------------------- |
|  [01]   | Completes, refuses  | A property list of one category where the call names it; no key | `Unknown` or `Any` (trial 03.2[07]) | Properties of a returned type; no key    | Fields of a type the caller supplies, as SST's `get<D>` |
|  [02]   | Project commits     | Nothing                                        | Nothing                                 | Nothing                                   | Nothing                                             |
|  [03]   | Production needs    | The package                                    | The package                             | The package                               | The crate                                           |
|  [04]   | Other language      | Works                                          | Works                                   | Works                                     | Works                                               |
|  [05]   | Wrong name          | Fails at run time                              | Same                                    | Same                                      | Same                                                |
|  [06]   | Peers               | Encore `new SQLDatabase("db")`                 | SST's `Resource` with no stub           | Aspire `AddNpgsqlDataSource("db")`        | SST Go `resource.Get(...)`, SST Rust `get::<D>(name)` |

### [05.6]-[PLAIN_VARIABLES]

Documented names and no package of this product: `process.env.ZIRBANA_DB_URL`, `os.environ["ZIRBANA_DB_URL"]`, `Environment.GetEnvironmentVariable("ZIRBANA_DB_URL")`, `std::env::var("ZIRBANA_DB_URL")`.

| [INDEX] | [CONCERN]           | [TYPESCRIPT]                                                             | [PYTHON]                    | [CSHARP]                    | [RUST]                          |
| :-----: | :------------------ | :----------------------------------------------------------------------- | :-------------------------- | :-------------------------- | :------------------------------ |
|  [01]   | Type of a read      | `string \| undefined` (parts 07.2[01])                                   | `str` (parts 07.2[09])      | `string?` (parts 07.2[12])  | `Result<String, VarError>` (parts 07.2[16]) |
|  [02]   | Completes, refuses  | Nothing, unless `ProcessEnv` is extended (trial 03.1[08] to [11])         | Nothing                     | Nothing                     | Nothing                         |
|  [03]   | Project commits     | Nothing                                                                  | Nothing                     | Nothing                     | Nothing                         |
|  [04]   | Production needs    | Nothing                                                                  | Nothing                     | Nothing                     | Nothing                         |
|  [05]   | Peers               | Aspire's TypeScript, Python, and Go starters read `process.env`, `os.environ`, `os.Getenv` | Same | Aspire binds `ConnectionStrings:<name>` through configuration | Same |

## [06]-[PEERS]

### [06.1]-[SST]

| [INDEX] | [FACT]                                                                                                                                       | [SOURCE]                                                                                  |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | JS `Resource` is a `Proxy` over a record filled from `SST_RESOURCE_<Name>` variables (JSON each) and an AES-256-GCM file opened with `SST_KEY` | `sst/sst@v4.17.2:sdk/js/src/resource/shared.ts:13-34, 48-80`, `node.ts:24-47`            |
|  [02]   | An unlinked name throws "is not linked in your sst.config.ts"                                                                                 | `shared.ts:57-66`                                                                          |
|  [03]   | `Resource` is an open interface holding `App` alone, which the generated file augments with `declare module "sst"`                             | `node.ts:54-56`, `shared.ts:1-6`, `pkg/types/typescript/typescript.go:34-48`              |
|  [04]   | Value types come from deployed values, so the file is written after a deploy and not from the declaration                                     | `typescript.go:119-129, 145-188`                                                           |
|  [05]   | A root `sst-env.d.ts` holds every link, and every folder with a `package.json` gets a `/// <reference path>` to it                             | `typescript.go:62-108, 131-139`                                                            |
|  [06]   | `sst.pyi` is written beside every `pyproject.toml`; the Python SDK is a `__getattr__` proxy with no stubs of its own                            | `pkg/types/python/python.go:14-45`, `sdk/python/src/sst/__init__.py:10-106`               |
|  [07]   | Go reads `resource.Get(path ...string) (any, error)`; Rust reads `get<D: DeserializeOwned>(name)` with a struct the caller writes               | `sdk/golang/resource/resource.go:67-69`, `sdk/rust/src/lib.rs:74-78`                      |
|  [08]   | Types are written after every stack run (deploy, dev, diff, refresh, remove), with no standalone command                                      | `pkg/project/run.go:633`                                                                   |
|  [09]   | Docs: "You can check the generated `sst-env.d.ts` types into source control"; `sst init` ignores `.sst` alone; SST's own repository ignores `examples/**/sst-env.d.ts` and `sst.pyi` | `www/src/content/docs/docs/linking.mdx:180`, `pkg/project/create.go:67-72`, `.gitignore:29-30` |
|  [10]   | Every package sees every link: scoping per function was closed as "turned out to be impossible"                                              | `anomalyco/sst#5520`                                                                       |
|  [11]   | No staleness check exists                                                                                                                     | Searched `pkg/` and `cmd/`                                                                 |

### [06.2]-[CLOUDFLARE]

| [INDEX] | [FACT]                                                                                                                                       | [SOURCE]                                                                                         |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------- |
|  [01]   | `wrangler types` writes `worker-configuration.d.ts`, a `.d.ts` alone, declaring `Cloudflare.Env` and a global `Env`, and merging string vars into `NodeJS.ProcessEnv` | `cloudflare/workers-sdk@wrangler@4.167.0:packages/wrangler/src/type-generation/index.ts:135-140, 2277, 2293` |
|  [02]   | The runtime types declare an empty `Cloudflare.Env` "intended to be declared in project-specific files" and `env` of `cloudflare:workers`      | `@cloudflare/workers-types@5.20261124.1:index.d.ts:16598-16605, 16898-16905`                      |
|  [03]   | The header records the flags and a hash of the configuration; `--check` regenerates in memory and fails when the hash differs                 | `helpers.ts:20, 157-285`, `index.ts:177-182, 247-277`                                             |
|  [04]   | Docs: "You can commit your types file to git if you wish", "We recommend you commit your generated types file for use in CI", and `--check` "does not compare or validate the generated file body" | `cloudflare/cloudflare-docs@4ad1160:src/content/docs/workers/languages/typescript/index.mdx:60, 143, 199` |
|  [05]   | `wrangler dev` warns "Your types might be out of date", and rewrites the file when `dev.generate_types` is set                                 | `helpers.ts:299-413`, `packages/workers-utils/src/config/config.ts:303-308`                       |
|  [06]   | Python Workers: `pywrangler types` runs `wrangler types` and `@pyodide/ts-to-python`, writing `src/js-stubs/__init__.pyi`                      | `cloudflare/workers-py@workers-py-v1.17.9:packages/cli/src/pywrangler/types.py:30-48`             |

### [06.3]-[CONVEX]

| [INDEX] | [FACT]                                                                                                                                       | [SOURCE]                                                                                  |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | The default `dataModel.d.ts` re-exports a type inferred from the user's schema: `DataModelFromSchemaDefinition<typeof schema>`                | `get-convex/convex-js@npm/1.51.0:src/cli/codegen_templates/dataModel.ts:76-78, 116`       |
|  [02]   | `api.d.ts` holds `import type * as moduleA` and `ApiFromModules<{ "moduleA": typeof moduleA }>`; `api.js` is `anyApi`, a path-building `Proxy` | `codegen_templates/api.ts:86-130`, `src/server/api.ts:348, 606`                          |
|  [03]   | Typed variables: `defineApp({ env: { KEY: v.string() } })`, read as `env` of `_generated/server`, a literal type written from the deployment's analysis over plain `process.env` | `src/server/components/index.ts:377-402`, `codegen_templates/server.ts:464-479` |
|  [04]   | Docs: "Check in everything in your `convex/_generated/` directory", and the CLI says "your code won't typecheck without it"                     | `convex-backend@3934f2c:npm-packages/docs/docs/understanding/workflow.mdx:113-119`, `src/cli/codegen.ts:16` |
|  [05]   | `npx convex codegen` has `--dry-run` and no `--check`                                                                                         | `src/cli/codegen.ts:22-25`                                                                 |

### [06.4]-[TRPC_AND_T3_ENV]

| [INDEX] | [FACT]                                                                                                                                       | [SOURCE]                                                                                  |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | tRPC exports `type AppRouter = typeof appRouter`, and a client imports it with `import type`, "stripped at build time"                        | `trpc/trpc@v11.31.0:www/v11/docs/quickstart.md:48, 428-434`                               |
|  [02]   | tRPC: "no code generation step"; its client is a recursive `Proxy` turning a property path into a call                                       | `www/v11/docs/introduction.md:55, 63`, `packages/client/src/createTRPCClient.ts:180`       |
|  [03]   | tRPC "is designed for monorepos", and across separate configurations asks equal versions and `strict` on both sides                          | `www/v11/docs/further-reading.md:13`, `faq.md:43-60`                                       |
|  [04]   | T3 Env's `createEnv` computes its return type from the schema value through Standard Schema's `InferOutput`, with no generated file          | `t3-oss/t3-env@@t3-oss/env-core@0.13.11:packages/core/src/index.ts:297-314`               |
|  [05]   | T3 Env validates at the call and throws "Invalid environment variables"; its result is a `Proxy`                                             | `index.ts:354-411`                                                                         |
|  [06]   | T3 Env's docs show the hand-written alternative `interface ProcessEnv extends z.infer<typeof envVariables> {}`                              | `docs/src/app/docs/introduction/page.mdx:35-50`                                            |

### [06.5]-[ENCORE]

| [INDEX] | [FACT]                                                                                                                                       | [SOURCE]                                                                                  |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | A declaration sits in app code: `secret(name)` returns `Secret<Name>` with the name as a literal type, refused when not a literal             | `encoredev/encore@v1.58.10:runtimes/js/encore.dev/config/secrets.ts:18, 32, 50-52`, `internal/utils/constraints.ts:12` |
|  [02]   | `new SQLDatabase(name: string)` is not typed per database                                                                                    | `runtimes/js/encore.dev/storage/sqldb/database.ts:317-337`                                |
|  [03]   | The runtime reads `ENCORE_RUNTIME_CONFIG`, a base64 protobuf, and resolves databases and secrets by name                                      | `runtimes/core/src/lib.rs:690-722`, `runtimes/js/src/runtime.rs:142-146, 253-258`          |
|  [04]   | Go secrets are a `var secrets struct{ Key string }` that the compiler fills by rewriting source at build, with no file on disk                | `v2/parser/infra/secrets/secrets.go:47, 82-85`, `v2/codegen/infragen/secretsgen/secretsgen.go:28-51` |
|  [05]   | TypeScript output goes to `encore.gen/`, reached through the alias `"~encore/*": ["./encore.gen/*"]`                                         | `tsparser/src/builder/codegen.rs:228-240`, `e2e-tests/testdata/tsapp/tsconfig.json:9-10`   |
|  [06]   | The daemon appends `encore.gen.go`, `encore.gen.cue`, `/.encore`, and `/encore.gen` to an app's `.gitignore`; a comment calls them "not intended to be checked in" | `cli/daemon/watch.go:28-29, 106-140`, `v2/internals/pkginfo/pkgparse.go:110-114` |
|  [07]   | `encore gen wrappers` writes the ignored files for CI linters                                                                                | `cli/cmd/encore/gen.go:159-170`                                                            |

### [06.6]-[ASPIRE]

| [INDEX] | [FACT]                                                                                                                                       | [SOURCE]                                                                                  |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | A .NET service repeats the resource name as text: `AddNpgsqlDataSource(builder, "db")` reads `ConnectionStrings:db`                          | `microsoft/aspire@v17.0.0:src/Components/Aspire.Npgsql/AspirePostgreSqlNpgsqlExtensions.cs:32, 60-69` |
|  [02]   | Settings classes are fixed per integration, not per resource                                                                                 | `src/Components/Aspire.Npgsql/NpgsqlSettings.cs:9-38`                                     |
|  [03]   | TypeScript, Python, and Go starters read plain variables (`process.env.PORT`, `os.environ.get("CACHE_URI")`, `os.Getenv("CACHE_URI")`)        | `src/Aspire.Cli/Templating/Templates/{ts,py,go}-starter/...`                              |
|  [04]   | `Projects.<Name>` classes of an AppHost come from an MSBuild target before `CoreCompile`, written to `$(IntermediateOutputPath)Aspire\references\*.ProjectMetadata.g.cs`, never committed | `src/Aspire.Hosting.AppHost/build/Aspire.Hosting.AppHost.in.targets:14, 43-107, 207-212` |
|  [05]   | A polyglot AppHost's generated SDK in `.aspire/modules/` is ignored by every starter template                                                | `docs/specs/polyglot-apphost.md:1090-1102`, `Templates/ts-starter/.gitignore:3-4`         |
|  [06]   | No generator in `src/` emits code for a service                                                                                              | `rg 'IIncrementalGenerator\|ISourceGenerator' src`                                         |

### [06.7]-[PRISMA_AND_DRIZZLE]

| [INDEX] | [FACT]                                                                                                                                       | [SOURCE]                                                                                  |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | Prisma 7's `prisma-client` generator requires `output`, and `prisma init` appends that output to `.gitignore` "regardless of whether we created it" | `prisma/prisma@7.10.1:packages/client-generator-ts/src/generator.ts:13-27`, `packages/cli/src/Init.ts:657-661` |
|  [02]   | Prisma 8 emits `contract.json` and `contract.d.ts`, marked `linguist-generated` and committed                                                | `prisma/orm@v8.0.0-rc.25:packages/1-framework/3-tooling/cli/src/commands/init/hygiene-gitattributes.ts:6-9, 31-38` |
|  [03]   | Prisma 8's no-emit workflow types a contract written in TypeScript from its value, with CI emitting JSON where tools need it                 | `docs/architecture docs/subsystems/9. No-Emit Workflow.md:3-8, 26, 131-145`               |
|  [04]   | Drizzle's `InferSelectModel<T>` and `$inferSelect` compute from the table value with no generation                                           | `drizzle-team/drizzle-orm@v1.0.0-rc.6:drizzle-orm/src/table.ts:224-239`                   |
|  [05]   | Grpc.Tools is a development dependency writing under `obj/`, adding outputs to `Compile`, and running in design-time builds because skipping it "can lead to errors in Visual Studio" | `grpc/grpc@v1.85.4:src/csharp/Grpc.Tools/Grpc.Tools.csproj:29`, `build/_protobuf/Google.Protobuf.Tools.targets:20-21, 105-123, 198-208`, `implementation_notes.md:194-213` |

## [07]-[USER_REPORTS]

Issues in peers' trackers on generated or committed files, staleness, inference cost, and other languages:

| [INDEX] | [ISSUE]                            | [STATE]               | [REPORT]                                                                                                 |
| :-----: | :--------------------------------- | :-------------------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | `anomalyco/sst#5926`               | Closed                | `sst remove` emptied the generated types, a commit took the empty file, and CI's type check broke        |
|  [02]   | `anomalyco/sst#6907`               | Open                  | The files "aren't supposed to be .gitignored", so an emptied one is committed by accident                |
|  [03]   | `anomalyco/sst#5189`               | Closed, completed     | CI cannot type-check without cloud credentials; one user reports 50 or more generated files in pull requests |
|  [04]   | `anomalyco/sst#4551`, `#6908`      | Closed, open          | Regenerated files keep showing in diffs and formatters                                                   |
|  [05]   | `anomalyco/sst#6228`               | Closed                | Two SST apps in one monorepo overwrite one `sst-env.d.ts`                                                |
|  [06]   | `cloudflare/workers-sdk#16561`     | Closed                | `--check` always reports a committed file stale under CRLF line endings                                  |
|  [07]   | `cloudflare/workers-sdk#16101`     | Closed                | `--check` reports an edited file body as up to date                                                      |
|  [08]   | `cloudflare/workers-sdk#10020`     | Closed                | One global `Cloudflare.Env` per TypeScript program breaks types for a second worker                      |
|  [09]   | `convex/convex-js#173`             | Closed                | A committed `api.d.ts` orders modules differently on Windows and on macOS or Linux                       |
|  [10]   | `convex/convex-js#154`             | Open                  | `typeof` imports drag the whole backend module graph into each client's program                          |
|  [11]   | `convex/convex-js#225`             | Open                  | Inferred `api` turns `never` past about 1,700 modules                                                    |
|  [12]   | `convex/convex-js#81`              | Open                  | `codegen` on Vercel needs a deploy key                                                                   |
|  [13]   | `prisma/prisma#18726`              | Closed, not planned   | Asks to stop ignoring generated code, on supply-chain grounds                                            |
|  [14]   | `prisma/prisma#27076`              | Closed                | Asks `prisma init` to ignore the output folder, since generated clients were committed                   |
|  [15]   | `prisma/prisma#27419`, `#18136`    | Open                  | Generating on `postinstall` breaks under pnpm's cache, and users want it off                             |
|  [16]   | `prisma/orm#30441`                 | Open                  | Committed `contract.d.ts` snapshots went stale after a toolchain upgrade and broke type checks           |
|  [17]   | `drizzle-team/drizzle-orm#4162`    | Closed                | Inferred types resolve to `any` across monorepo packages                                                 |
|  [18]   | `drizzle-team/drizzle-orm#870`, `#437` | Closed            | Inference slows the TypeScript checker                                                                   |
|  [19]   | `trpc/trpc#5004`                   | Open                  | Exporting `AppRouter` across npm packages exposes server source and dependencies                         |
|  [20]   | `t3-oss/t3-env#168`, `#222`        | Closed                | Inference fell back to `{ [x: string]: any }` in a pnpm monorepo, and on one validator release            |
|  [21]   | `encoredev/encore#1499`            | Closed                | Gitignored `encore.gen.go` was missing on a shared project, so calls between services failed             |
|  [22]   | `microsoft/aspire#601`             | Open                  | The MSBuild-written `Projects` file could be edited, and a user asks for a source generator              |
|  [23]   | `grpc/grpc#17898`                  | Closed                | Rider did not index generated files under `obj/` after a build                                           |

- Searches that found nothing: a typed Go or Python SDK request in SST (`go sdk typed`, `python types Resource`, `sst.pyi`), committing or ignoring `worker-configuration.d.ts` in workers-sdk, `_generated commit` and `python types` in Convex, Python access in Drizzle

## [08]-[CONTRADICTIONS]

Each row quotes a spec line and the fact beside it:

| [INDEX] | [SUBJECT]                      | [SPEC]                                                                                                       | [FACT]                                                                                                                                                         |
| :-----: | :----------------------------- | :----------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Generation needed              | BRIEF:19: "That file is generated code a project commits"                                                     | A TypeScript app under a TypeScript definition reads every name, property, and variable with completion and refusal and no generated file (trial 03.1)            |
|  [02]   | Generation needed, C# and Rust | BRIEF:236 decision [28]: "App code reads a generated accessor file per app"                                   | A C# generator or targets file and a Rust `build.rs` give the same refusal with output under `obj/` and `OUT_DIR`, and nothing in production (trials 03.3, 03.4)  |
|  [03]   | Generics carry no meaning      | SHAPE:56, ARCH:220: no generic "carries meaning"                                                             | Inference needs builders whose `const` type parameters keep each key, which change no document and type only app code (trial 03.1[01])                          |
|  [04]   | Python declaring form          | SHAPE:52 rule [05] and SHAPE:574-578: plain data, function calls with dicts                                   | The one Python form a checker reads names from is a class with descriptors (trial 03.2[01] to [03])                                                             |
|  [05]   | No production package          | SHAPE:787, ARCH:275: an app with no workers "adds nothing"                                                   | Mechanisms 05.2, 05.3 with `resources()`, and 05.5 need a runtime package in production; 05.1, 05.4, 05.6, and `ProcessEnv` under 05.3 need none                |
|  [06]   | Ignored output in a build      | SHAPE:206: "a file Git ignores enters no build"                                                              | A generated file kept out of Git reaches an image only where the engine adds it to the build it already writes in memory (DESIGN:836, 1224)                      |
|  [07]   | Fixtures across languages      | SHAPE:555: a test in Python or C# "starts one without running the definition"                                 | Without a file holding the part value, a test in another language than the definition gets it from the engine, which runs the definition (section 05.4 notes)   |

## [09]-[UNVERIFIED]

- Unverified: live C# completion over a source generator's output and over a targets file's `obj/Zirbana.g.cs`, where trials proved compilation and a simulated design-time compile; settled by typing `Resources.` in C# Dev Kit or Rider over the scratch projects, or by `get_generated_code` of the roslyn-codelens server
- Unverified: whether C# Dev Kit or Rider reruns a targets file after an edit of a document that is no `Compile` item and holds no `MSBuild:Compile` generator metadata; settled by editing the document with the project open
- Unverified: live rust-analyzer completion over `include!` of `OUT_DIR` and over a procedural macro, where its diagnostics resolved both; settled by typing `resources().` in an editor
- Unverified: whether rust-analyzer expands a procedural macro again after its input file changes with no tracked path; settled by editing the document with the project open
- Unverified: the C# rule of section 04 row [12], read from no compiler source; settled by compiling a `partial` property declared in one assembly and implemented in another
- Unverified: whether Aspire's `WriteAspireProjectMetadataSources` runs in a design-time build; settled by `dotnet msbuild <AppHost>.csproj -t:CoreCompile -p:DesignTimeBuild=true -p:SkipCompilerExecution=true -bl`
- Unverified: whether Convex refuses a deploy when a declared variable is missing, which rests on one docs sentence; settled by a push with the variable unset
- Unverified: TypeScript type-check cost of `typeof` over a declaration that imports a whole backend definition, which Convex #154 and Drizzle #870 report for their own types; settled by `tsc --extendedDiagnostics` over a fixture with many apps
- Unverified: whether a mypy plugin can give `resources(portfolio)` a key-typed result from the function form, read from documentation alone; settled by a plugin whose `get_function_hook` returns a `TypedDictType` built from the `needs` literal
- Issue searches stopped short in Encore and gRPC under GitHub's search rate limit, so their rows of section 07 are incomplete
