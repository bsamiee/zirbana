# [ACCESSOR_SHAPES]

Facts on which form lets app code read what its declaration requested with the least code in this product, read on 2026-11-24 by trial: each candidate built in a scratch workspace and run through `tsc`, the TypeScript language server, Node, esbuild, and, for the other languages, the .NET SDK, Cargo, rust-analyzer, ty, and Pyright. It starts where `research/accessor-mechanisms.md` section 03, `research/accessor-consumers.md`, and the TypeScript trials of open rows [95] and [99] to [103] stop, runs the forms `research/accessor-peers.md` section 12 names, and repeats none of their results. Spec files read: `CLAUDE.md`, `BRIEF.md`, and `STANDARD.md` whole, `SHAPE.md` sections 03.3, 05, 07, 08, and 09, and `DESIGN.md` decisions [16], [57], [77], [288], [292] to [298], [344] to [353], and [376]. Code read: `crates/codegen/src/typescript/builders.rs`, `crates/codegen/src/description.rs`, `packages/javascript/zirbana/src/kernel.ts`, and `packages/javascript/zirbana/src/generated/zirbana.ts` at `HEAD`. A citation is `FILE:line` for a spec, `mech`, `cons`, or `peers` with a section and row for the earlier accessor files, and `trial` with a section and row for a run of section 03. Unlike the other files of `docs/research`, this one holds a recommendation, in section 06, because its question asked for one; it changes no governing file, and section 08 holds the replacement text the directing session can take.

## [01]-[VERSIONS]

| [INDEX] | [TOOL]              | [READ_AT]                                          | [DATE]     |
| :-----: | :------------------ | :------------------------------------------------- | :--------- |
|  [01]   | TypeScript          | `7.1.0-beta` (npm `beta`), its `tsc --lsp --stdio` | 2026-11-24 |
|  [02]   | Node, `@types/node` | `v26.13.1`, 26.6.6                                 | 2026-10-28 |
|  [03]   | esbuild, rolldown   | 0.28.2, 1.3.3                                      | 2026-11-18 |
|  [04]   | T3 Env, zod         | `@t3-oss/env-core` 0.13.11, 4.6.7                  | 2026-10-12 |
|  [05]   | ArkEnv, arktype     | `@arkenv/core` 1.0.0-rc.4 (npm `latest`), 2.2.10   | 2026-11-21 |
|  [06]   | Varlock             | 1.25.0                                             | 2026-11-13 |
|  [07]   | .NET SDK            | 11.0.100                                           | 2026-10-21 |
|  [08]   | Rust, rust-analyzer | 1.102.0-nightly of 2026-11-22, same date           | 2026-11-22 |
|  [09]   | uv, ty, Pyright     | 0.13.9, 0.0.109, 1.1.414                           | 2026-11-23 |

- `arkenv` on npm is a scaffolding command line since 1.0.0-rc.3, and the library is `@arkenv/core`
- `@t3-oss/env-core` 0.13.11 declares `typescript >=5.0.0` as a peer, which npm's strict peers refuse for `7.1.0-beta`; it installs under `--legacy-peer-deps`

## [02]-[STANDING]

What the landed code and the decided form hold today:

| [INDEX] | [FACT]                                                                                                                     | [SOURCE]                                                           |
| :-----: | :------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------- |
|  [01]   | Generated `zirbana.ts` holds no `const` type parameter, no overload signature, and no `Variables`                          | `grep` over `packages/javascript/zirbana/src/generated/zirbana.ts` |
|  [02]   | `app` returns `App`, whose `needs` and `settings` are optional string index maps, so decision [344] is decided and unbuilt | `zirbana.ts:329-338`                                               |
|  [03]   | Each builder returns its named shape (`named(read, module, shape)`), so a builder of one form of a union returns the union | `crates/codegen/src/typescript/builders.rs:187`                    |
|  [04]   | Description has no role for a category's property list, which `Variables` needs                                            | `crates/codegen/src/description.rs:126-136`, mech 02[10]           |
|  [05]   | `node`, `postgres`, `queue`, `setting`, and `secret` have no generated builder                                             | `research/declaring-forms.md` 01[02]                               |

Every trial ran under one consumer floor, since a project of Node 26 that imports its own `.ts` files fails `strict` alone:
- `strict` alone refuses each relative value import ending `.ts` with TS5097, and accepts `import type` of a `.ts` path (trial 03.1[03])
- `strict` alone refuses `process` with TS2591, since TypeScript 7 includes no `@types` package unless `types` names it (trial 03.1[03], 03.6[01])
- `allowImportingTsExtensions` is refused with TS5096 unless `noEmit`, `emitDeclarationOnly`, or `rewriteRelativeImportExtensions` is set
- Floor of every trial: `strict`, `noEmit`, `allowImportingTsExtensions`; a candidate that needs `"types": ["node"]` beyond it says so

## [03]-[TRIALS]

Each candidate ran in a workspace of TypeScript apps `portfolio` (needs `db: postgres()`, `files: bucket()`, and a named queue `uploads`; settings `logLevel` and `stripeKey`) and `ledger` (needs `jobs: queue()` and `portfolio`'s `uploads`; setting `region`), with a root program of both apps and a program of `portfolio` alone. A file `wrong.ts` in `portfolio` reads a misspelling (`ZIRBANA_DB_ULR`) and `ledger`'s name (`ZIRBANA_JOBS_URL`). Stand-in declaring packages were built from the repository's generated `zirbana.ts`: `plain` adds the missing request builders as the generator writes builders today, and `const` adds decision [344]'s generic `app`, request builders that return their own form, and `Variables`. Scripts that rerun each trial sit in the scratchpad under `closures/accessor-shapes/`: `c1.sh` to `c6.sh`, `others.sh`, and the `common.sh` and `lib/` they share.

### [03.1]-[DECIDED_FORM]

Candidate 1, decision [344]: `env.ts` per app binds `process.env as Variables<typeof portfolio>`.

| [INDEX] | [CASE]                                                                               | [RESULT]                                                                                      |
| :-----: | :----------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | `tsc -p` over both programs                                                          | TS2551 on both wrong names in each program, as row [100] found                                |
|  [02]   | Completion after `env.ZIRBANA_`                                                      | All 17 names of `portfolio`, none of `ledger`                                                 |
|  [03]   | `strict` alone                                                                       | TS2591 on `process` in `env.ts`, TS5097 on each `./env.ts` import, none on `import type`      |
|  [04]   | Node with the declaring package removed                                              | Runs: `import type` and the cast are erased                                                   |
|  [05]   | `cache: cache()` added to `app.ts`, no command run                                   | `env.ZIRBANA_CACHE_URL` checks at once                                                        |
|  [06]   | Bundle of `portfolio`'s server, by esbuild                                           | 304 bytes from `env.ts` and `server.ts`, nothing of the declaring package                     |
|  [07]   | Plain type parameters, no `const`, on `app`                                          | Keys and categories kept: `{ db: { postgres }; files: 'bucket'; jobs: 'queue' }`              |
|  [08]   | Request builder returning `Request`, under the generic `app`                         | `ZIRBANA_DB_URL`, `ZIRBANA_DB_BUCKET`, and `ZIRBANA_DB_STORE` all accepted for one `postgres` |
|  [09]   | `tsc` emit of `ledger` (`outDir`, no `rootDir`)                                      | TS5011: common source directory is `..`, as `ledger`'s `app.ts` imports `portfolio`'s         |
|  [10]   | Row [09] with `rootDir: "."`                                                         | TS6059: `apps/portfolio/app.ts` is not under `rootDir`                                        |
|  [11]   | `Partial<Variables<typeof portfolio>> = process.env`, no cast                        | Compiles, and the misspelling fails TS2551                                                    |
|  [12]   | Row [11] and the cast under `exactOptionalPropertyTypes`, `noUncheckedIndexedAccess` | Both compile, wrong names refused as before                                                   |
|  [13]   | Program of both apps, `--extendedDiagnostics`                                        | 226 files, 0.25 s to 0.38 s of checking over runs                                             |
|  [14]   | Program of app `a0` of a backend of 200 apps of 12 needs                             | 223 files, 0.141 s of checking, 293 ms ± 69 ms wall over 20 runs                              |

- Row [07] answers peers 12[01]: `const` is not needed for keys or categories, since each request builder's declared return type is already a literal type
- Row [08] answers peers 12[02]: `Variables` needs each request builder to return its own form, and with `Request` every category's names pass
- Rows [09] and [10] hold wherever an app's declaration imports another app's declaration, as `SHAPE.md` section 03.3 draws for a named request
- Row [14] declares the four queues in a module of their own; trial [99] declared them in `backend.ts`, which Node refuses to run as a definition (`ReferenceError: Cannot access 'q0' before initialization`), since each `app.ts` reads a queue before `backend.ts` has made it

### [03.2]-[ENGINE_FILE]

Candidate 2: one file the engine writes per app from the document, builders unchanged. A 35-line writer stood in for the engine and wrote four forms: `cast` exports `variables`, a cast of `process.env`, and `fixtures`; `dts` holds `export type Variables` alone; `values` exports one record per key read at import; `call` exports `resources()`, reading every variable at its call, and `fixtures`. Each reads the environment through `(globalThis as unknown as { process: { env: Record<string, string | undefined> } }).process`, the form decision [293] states.

```typescript
// apps/portfolio/zirbana.ts, form cast, as the writer wrote it (names cut)
const { env } = (globalThis as unknown as { process: { env: Record<string, string | undefined> } }).process;
export const variables = env as unknown as {
    readonly ZIRBANA_DB_URL: string;
    readonly ZIRBANA_UPLOADS_STORE: 'postgres';
    readonly ZIRBANA_LOG_LEVEL: string;
};
export const fixtures = {"db":{"postgres":{"extensions":["vector"]}},"files":"bucket","uploads":{"queue":{"name":"uploads"}}} as const;
```

| [INDEX] | [CASE]                                                                                       | [RESULT]                                                                                   |
| :-----: | :------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | Form `cast`, `tsc -p` over both programs                                                     | TS2551 on both wrong names in each program, under the floor with no `types`                |
|  [02]   | Completion after `variables.ZIRBANA_`                                                        | All 17 names of `portfolio`                                                                |
|  [03]   | Same program with `"types": ["node"]`, and a module-scoped `declare const process` beside it | Compiles: neither the file's cast nor a local declaration clashes with `@types/node`       |
|  [04]   | `strict` alone                                                                               | TS5097 on each `../zirbana.ts` import, no TS2591                                           |
|  [05]   | Node with `node_modules` removed                                                             | Runs                                                                                       |
|  [06]   | Bundle of `portfolio`'s server, by esbuild                                                   | 291 bytes from `server.ts` and `zirbana.ts`                                                |
|  [07]   | `fixtures.db` passed where `Request` is wanted, and `fixtures.cache`                         | First compiles, second fails TS2339                                                        |
|  [08]   | `cache: cache()` added to `app.ts`, no command run                                           | `variables.ZIRBANA_CACHE_URL` fails TS2339; passes once the writer runs again              |
|  [09]   | Fresh clone, every `zirbana.ts` absent                                                       | TS2307 "Cannot find module '../zirbana.ts'" once per importing file                        |
|  [10]   | Row [09] under Node                                                                          | `ERR_MODULE_NOT_FOUND` before the first line runs                                          |
|  [11]   | Form `dts` with app code's own `env.ts` casting `process.env`                                | TS2551 on both names once `"types": ["node"]` is stated, TS2591 without                    |
|  [12]   | Form `values`: `db.port`, `db.poolURL`                                                       | `port` is `number`; TS2551 "Did you mean 'poolUrl'?"                                       |
|  [13]   | Form `values` under Node with no variable set                                                | Throws `ZIRBANA_DB_HOST is not set` at import                                              |
|  [14]   | Form `call`: completion after `resources().db.`                                              | `database host password poolUrl port url user`; `db.poolURL` fails TS2551                  |
|  [15]   | Form `call` imported with no variable set, then `start()` called                             | Import passes; the call throws `ZIRBANA_DB_HOST is not set`                                |
|  [16]   | File in `apps/portfolio/.zirbana/` beside a `.gitignore` of `*`                              | `git status` lists neither file; `git check-ignore` names `.zirbana/.gitignore:1:*`        |
|  [17]   | Document alone, with `app.ts`, `backend.ts`, and `node_modules` removed                      | Both programs check, wrong names refused: a definition of another language changes nothing |
|  [18]   | `tsc` emit of `ledger`, file at the app's root, no `rootDir`                                 | Emits `dist/src/server.js` and `dist/zirbana.js`                                           |
|  [19]   | Row [18] with `rootDir: "src"`                                                               | TS6059: `zirbana.ts` is not under `rootDir`                                                |
|  [20]   | Program of both apps, `--extendedDiagnostics`                                                | 96 files, 0.121 s of checking                                                              |
|  [21]   | Program of app `a0` of the backend of trial 03.1[14]                                         | 220 files, 0.161 s of checking, 297 ms ± 66 ms wall over 20 runs                           |

- Row [17] needs no `zirbana` installed for a type check: an app's program holds its own code and the written file alone
- Row [21] and trial 03.1[14] differ by less than their spread: when each `app.ts` imports no backend, `typeof` costs no measurable time
- Form `call` typed a queue's `store` as `string`, since the stand-in writer read it as text; a writer casts it to its member word as form `cast` does

### [03.3]-[RUNTIME_MEMBER]

Candidate 3: `variables(name)` of the declaring package, typed by nothing or by an engine-written `declare module 'zirbana' { interface Apps {...} }` at each app's root.

| [INDEX] | [CASE]                                                               | [RESULT]                                                                                     |
| :-----: | :------------------------------------------------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | Typed by nothing                                                     | Every name reads `string \| undefined`; refused only where `string` is wanted; no completion |
|  [02]   | Augmentation present, not referenced from app code                   | Same as row [01]: the file sits outside a program whose `include` is `src`                   |
|  [03]   | `/// <reference path="../zirbana.d.ts" />` added, program of one app | Wrong names on `variables('portfolio')` fail TS2551; `variables('ledger')` falls to row [01] |
|  [04]   | Same, program of both apps                                           | `variables('ledger').ZIRBANA_JOBS_URL` passes in `portfolio`'s code                          |
|  [05]   | Completion after `variables('portfolio').ZIRBANA_`                   | Names the augmentation holds                                                                 |
|  [06]   | Node with the declaring package removed                              | `ERR_MODULE_NOT_FOUND: Cannot find package 'zirbana'`                                        |
|  [07]   | esbuild bundle                                                       | 715 bytes, from `package.json`, `kernel.js`, and generated `zirbana.js` of the package       |
|  [08]   | Fresh clone, augmentations absent                                    | TS6053 "File '../zirbana.d.ts' not found" per reference, then row [01]                       |

### [03.4]-[DECLARATION_VALUE]

Candidate 4: app code imports its `app.ts` value and reads `variables(portfolio)`, a member of the `const` stand-in.

| [INDEX] | [CASE]                                                                 | [RESULT]                                                                                |
| :-----: | :--------------------------------------------------------------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | `tsc -p` over both programs, and completion                            | As trial 03.1[01], [02]                                                                 |
|  [02]   | `portfolio.needs.files.bucket`                                         | TS2339 "Property 'bucket' does not exist on type '\"bucket\"'"                          |
|  [03]   | Node with the declaring package removed, `ledger`                      | `ERR_MODULE_NOT_FOUND: Cannot find package 'zirbana'`                                   |
|  [04]   | Bundle of `portfolio`                                                  | 1,477 bytes from the package (3,367 bytes of input), `app.ts`, and `server.ts`          |
|  [05]   | Bundle of `ledger`                                                     | 1,569 bytes, with `portfolio`'s `app.ts` among its inputs                               |
|  [06]   | 200 apps importing a queue from `backend.ts`, run unbundled under Node | `ReferenceError: Cannot access 'shared' before initialization`                          |
|  [07]   | Row [06] bundled                                                       | 35,351 bytes from 205 inputs: every app's declaration                                   |
|  [08]   | The queue in a module of its own                                       | Runs; bundle of 1,303 bytes from 6 inputs                                               |
|  [09]   | Start, 100 runs each, minimum wall time                                | Unbundled: 88.2 ms against 88.9 ms for candidate 2's shape; bundled: 63.8 ms to 72.1 ms |

- Row [02] holds for every option-less request: the document holds `bucket`, `cache`, `stream`, `queue`, and `secret` as words (`zirbana.ts:266-281`), so `portfolio.needs.<key>.<property>` has no object to hold a property, and reading through the value needs a function
- Row [09] means ranged from 83 ms to 134 ms with standard deviations of 12 ms to 44 ms on a machine other agents shared, so start time showed no difference this trial can name

### [03.5]-[ENV_LIBRARIES]

Candidate 5: the engine writes a schema, and a library reads it.

| [INDEX] | [LIBRARY] | [ENGINE_WRITES]                       | [WRONG_NAME] | [COMPLETES] | [MISSING_VALUE]                                  | [BUNDLE]                  |
| :-----: | :-------- | :------------------------------------ | :----------- | :---------- | :----------------------------------------------- | :------------------------ |
|  [01]   | T3 Env    | `zirbana.ts` calling `createEnv`      | TS2551       | Yes         | Throws "Invalid environment variables" at import | 758,843 bytes, 99 inputs  |
|  [02]   | ArkEnv    | `zirbana.ts` calling `arkenv`         | TS2551       | Yes         | Throws `ArkEnvError` at import                   | 319,683 bytes, 120 inputs |
|  [03]   | Varlock   | `.env.schema`, then `varlock codegen` | TS2551       | Yes         | Not reached: see below                           | 15,334 bytes, 6 inputs    |

- ArkEnv's declarations name `buffer`, so a program without `"types": ["node"]` fails TS2591 inside `@ark/util/out/objectKinds.d.ts`
- Varlock's `env.d.ts` must be in the program (`include`), and `import { ENV } from 'varlock/env'` throws "varlock ENV not initialized" under plain `node`; under `varlock run -- node` the value printed redacted, since items are sensitive by default
- Varlock's `codegen` writes TypeScript, Python (`@generatePythonEnv`), Rust (`@generateRustEnv`), Go, and PHP from one schema and no C#; its Rust module needs `serde` and `serde_json` and reads a `__VARLOCK_ENV` blob that only `varlock run` sets
- Each library is a production dependency of the app, beside every cost of candidate 2: the schema file is written by the engine and absent in a fresh clone

### [03.6]-[PLAIN_VARIABLES]

Candidate 6: `process.env.ZIRBANA_DB_URL`.

| [INDEX] | [CASE]                                  | [RESULT]                                                                        |
| :-----: | :-------------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | Floor with no `types`                   | TS2591 at each read                                                             |
|  [02]   | With `"types": ["node"]`                | Both wrong names pass as `string \| undefined`; TS2322 where `string` is wanted |
|  [03]   | Completion after `process.env.ZIRBANA_` | None                                                                            |
|  [04]   | Node with nothing installed; bundle     | Runs; 88 bytes                                                                  |

### [03.7]-[OTHER_LANGUAGES]

The mechanism of candidate 2 in the other three languages, where the earlier files ran a build target, a source generator, a build crate, and stubs and no plain engine-written file:

| [INDEX] | [LANGUAGE] | [CASE]                                                                      | [RESULT]                                                                                     |
| :-----: | :--------- | :-------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | C#         | `Zirbana.g.cs` at the project's root, the project referencing nothing       | `dotnet build` passes, `dotnet run` prints both values                                       |
|  [02]   | C#         | `Resources.Load().Db.Urll`                                                  | CS1061 "'Db' does not contain a definition for 'Urll'"                                       |
|  [03]   | C#         | `dotnet publish`                                                            | `Api`, `Api.deps.json`, `Api.dll`, `Api.pdb`, `Api.runtimeconfig.json` alone                 |
|  [04]   | C#         | File moved to `.zirbana/`                                                   | CS0103 "The name 'Resources' does not exist": the SDK excludes `**/.*/**`                    |
|  [05]   | C#         | File moved to `zirbana/` beside a `.gitignore` of `*`                       | Builds; `git check-ignore` names `api/zirbana/.gitignore:1:*`                                |
|  [06]   | C#         | Fresh clone, file absent                                                    | CS0103 on `Resources`                                                                        |
|  [07]   | Rust       | `src/zirbana.rs` read by `mod zirbana;`, no `build.rs`, no build dependency | Builds and runs; `cargo tree -e normal` lists the app alone                                  |
|  [08]   | Rust       | `r.db.urll`                                                                 | E0609; `rust-analyzer diagnostics .` reports "no field `urll` on type `Db`"                  |
|  [09]   | Rust       | File written again with a new field                                         | Next `cargo build` compiles it                                                               |
|  [10]   | Rust       | Fresh clone, file absent                                                    | E0583 "file not found for module `zirbana`"                                                  |
|  [11]   | Rust       | `src/zirbana/mod.rs` beside a `.gitignore` of `*`, the same `mod` line      | Builds; rust-analyzer resolves the module; Git ignores both files                            |
|  [12]   | Rust       | Generated structs a program leaves unread                                   | `dead_code` warnings from the generated file; `#![allow(dead_code)]` at its top removes them |
|  [13]   | Python     | `src/ingest/zirbana_env.py` inside the app's package, `r.db.urll`           | ty `missing-attribute`, Pyright `reportAttributeAccessIssue`                                 |
|  [14]   | Python     | Fresh clone, module absent                                                  | ty `import-not-found` on `ingest.zirbana_env`                                                |

- Row [04] rests on `Microsoft.NET.Sdk.DefaultItems.targets:59` of SDK 11.0.100: `$(DefaultItemExcludesInProjectFolder);**/.*/**`
- A Python module named `zirbana` at an app's root would shadow the installed declaring package of that name, as mech 03.2[04] found for a first-party `.pyi`

## [04]-[CANDIDATES]

Each candidate by the measures asked. "Two" and "one" are the programs of two apps and of one; "Other" is a TypeScript app under a Python or C# definition:

| [INDEX] | [CANDIDATE]       | [WRONG_NAME_TWO] | [WRONG_NAME_ONE] | [COMPLETES] | [FRESH_CLONE]                 | [NEED_ADDED]          | [BUNDLE_GAINS]           |
| :-----: | :---------------- | :--------------- | :--------------- | :---------- | :---------------------------- | :-------------------- | :----------------------- |
|  [01]   | Decided, `typeof` | Fails            | Fails            | Yes         | Checks and runs               | Fresh at once         | Nothing                  |
|  [02]   | Engine file       | Fails            | Fails            | Yes         | TS2307 per file; Node refuses | Stale until a command | Nothing                  |
|  [03]   | Runtime member    | Other app passes | Fails            | With file   | TS6053; runs where bundled    | Stale until a command | Declaring package        |
|  [04]   | Declaration value | Fails            | Fails            | Yes         | Checks; runs where bundled    | Fresh at once         | Package and declarations |
|  [05]   | Env library       | Fails            | Fails            | Yes         | As [02]                       | As [02]               | Library and validator    |
|  [06]   | Plain             | Passes           | Passes           | No          | Checks and runs               | Nothing to refresh    | Nothing                  |

| [INDEX] | [CANDIDATE]       | [PER_APP]         | [PER_FILE]              | [BUILDERS_HOLD]                              | [ENGINE_WRITES]           | [TSCONFIG]                  | [OTHER]           |
| :-----: | :---------------- | :---------------- | :---------------------- | :------------------------------------------- | :------------------------ | :-------------------------- | :---------------- |
|  [01]   | Decided, `typeof` | `env.ts`, 3 lines | One import              | Generic `app`, own-form returns, `Variables` | `zirbana.d.ts`, Other     | `types: node`, no `rootDir` | Second mechanism  |
|  [02]   | Engine file       | Nothing           | One import              | Nothing                                      | One file and `.gitignore` | No `rootDir: src`           | Same file         |
|  [03]   | Runtime member    | Nothing           | Import, reference, call | `variables`, `Apps`                          | One augmentation          | None                        | Same augmentation |
|  [04]   | Declaration value | Nothing           | Two imports, a call     | As [01], and `variables` at run time         | `zirbana.d.ts`, Other     | No `rootDir`                | No form           |
|  [05]   | Env library       | Nothing           | One import              | Nothing                                      | One schema file           | `types: node` for ArkEnv    | Same file         |
|  [06]   | Plain             | Nothing           | One read per name       | Nothing                                      | Nothing                   | `types: node`               | Same              |

- Ignore rules: [01] none for an app under a TypeScript definition and one for `zirbana.d.ts` otherwise; [02], [03], and [05] none when the engine writes its file into a folder with a `.gitignore` of `*` (trial 03.2[16]); [04] and [06] none
- Production: [03] and [04] fail under Node without the declaring package, which decision [32] makes a development dependency, and run only where a bundler inlines it

## [05]-[LANGUAGES]

What this product builds and publishes for app code to read its names, under the decided native mechanisms and under one engine-written file per app:

| [INDEX] | [LANGUAGE] | [NATIVE_DECIDED]                                                                                                                 | [ONE_FILE]                                |
| :-----: | :--------- | :------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------- |
|  [01]   | TypeScript | Generic `app`, own-form returns on each request builder, `Variables`, a description role, and a writer for Other                 | One writer                                |
|  [02]   | C#         | A writer, `build/*.targets` in package `Zirbana` with inputs, outputs, and design-time runs, and the reference attributes        | One writer; the app references nothing    |
|  [03]   | Rust       | A writer, a published build crate with its name (row [93]), `build.rs` per app, and the document in `build.rs` (rows [96], [97]) | One writer; the app writes `mod zirbana;` |
|  [04]   | Python     | One writer                                                                                                                       | One writer                                |

- Each native mechanism still needs a writer of the file's text: the C# target writes `obj/Zirbana.g.cs` and the build crate a file under `OUT_DIR`, so four writers exist under both columns
- One file removes, beyond its writers: the TypeScript generics and mapped type, the targets file and its packaging, the build crate and its publishing, and the second TypeScript mechanism of decision [345]
- One file adds: a file and a `.gitignore` per app on each command that starts from the definition, the engine adding each app's file to its image build as decision [348] states for Python, and a fresh clone that fails every language until a command runs (trials 03.2[09], 03.7[06], [10], [14])
- A Rust `build.rs` that runs a TypeScript definition needs Node and `zirbana` on every computer that builds the Rust app (mech 05.4 notes); one file needs nothing at build
- Varlock's `codegen` is a peer that writes one typed file per language from one schema (trial 03.5)

## [06]-[RECOMMENDATION]

Candidate 2 in every language: the engine writes one file per app, in its base's language, into a folder `zirbana` of the app's folder that holds a `.gitignore` of `*`, on each command that starts from the definition, and app code imports it. The file holds `resources()`, reading each variable at its call as decision [297] states, and `fixtures`, each `needs` key's declared part value. It needs no type parameter on any builder, no `Variables`, no build target, no build crate, and no second mechanism for a definition of another language, and it gives each language the same record shape a fixture returns (decision [292]). It costs a fresh clone that fails until any command runs, and names that stay stale between an edit of the declaration and the next command.

```typescript
// apps/portfolio/src/server.ts, reading apps/portfolio/zirbana/resources.ts
import { queue } from '@zirbana/worker';
import { resources } from '../zirbana/resources.ts';

const { db, uploads, logLevel } = resources();
const jobs = queue<Upload>(uploads);
```

```typescript
// apps/portfolio/test/orders.test.ts
import { fixture } from 'zirbana/test';
import { fixtures } from '../zirbana/resources.ts';

await using db = await fixture(fixtures.db);
```

```python
# apps/ingest/src/ingest/main.py, reading the module of decision [348]
from ingest.zirbana import resources

r = resources()
```

```csharp
// apps/api/Program.cs, with apps/api/zirbana/Zirbana.g.cs compiled by the SDK's default glob
var r = Resources.Load();
builder.Services.AddNpgsqlDataSource(r.Db.PoolUrl);
```

```rust
// apps/tiler/src/main.rs, with apps/tiler/src/zirbana/mod.rs
mod zirbana;

fn main() -> Result<(), zirbana::Unset> {
    let r = zirbana::resources()?;
    println!("{}", r.db.url);
    Ok(())
}
```

- Folder name `zirbana` without a dot, since the .NET SDK excludes dot folders from compilation (trial 03.7[04])
- TypeScript reaches the file by a relative `.ts` import, so no `include`, `paths`, or `types` setting decides whether it is read, and a consumer states no `rootDir` of `src` (trial 03.2[19])
- Python's file sits inside the app's package, where row [94] still names its place; the `ingest.zirbana` above is that row's open answer, not a trial
- A consumer's own CI step that checks or tests before any command of this product runs a command first, as Encore's `encore gen wrappers` does for its ignored files (mech 06.5[07])

## [07]-[REFUSED]

| [INDEX] | [FORM]                             | [REFUSING_RUN]                                                                                                                            |
| :-----: | :--------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Decided `typeof` form              | Trials 03.1[08] to [10]: needs own-form returns on every request builder, and an app's emit build fails TS5011 or TS6059                  |
|  [02]   | Engine file, form `dts`            | Trial 03.2[11]: app code writes `env.ts` again and states `types: node`                                                                   |
|  [03]   | Engine file, form `values`         | Trial 03.2[13]: a test that imports app code throws at import with no variable set                                                        |
|  [04]   | Engine file, form `cast`           | Trial 03.2[01]: a missing variable reads `undefined` typed `string`; form `call` names it at the call                                     |
|  [05]   | Runtime member                     | Trials 03.3[04], [06]: another app's names pass by naming it, and Node refuses without the development dependency                         |
|  [06]   | Declaration value                  | Trials 03.4[02], [03], [07]: option-less requests hold no property, production needs the package, and a bundle can hold every declaration |
|  [07]   | Env library                        | Trial 03.5: every cost of [02] plus a production dependency of 15 KB to 759 KB, and Varlock needs its own runner                          |
|  [08]   | Plain variables                    | Trial 03.6[02], [03]: no wrong name fails, nothing completes                                                                              |
|  [09]   | A dot folder for the engine's file | Trial 03.7[04]: C# compiles nothing under it                                                                                              |

- Peers 12[04], a writer-named `env` map, was not run: it adds a field to the document, and under the recommendation no builder types app code

## [08]-[CHANGES]

Lines that change under section 06, with their replacement text. [ROW] is the decision each row replaces, and each reason cell names this research.

`DESIGN.md` section 16:

| [INDEX] | [ROW] | [DECISION]                                                                                                                                                                                                                                                                                                                           | [REASON]                                                                                                                                                                                         |
| :-----: | :---- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | [344] | Each command that starts from the definition writes, for each app, one file in its base's language into a folder `zirbana` of the app's folder holding a `.gitignore` of `*`: `zirbana/resources.ts` for `node`, `zirbana/Zirbana.g.cs` for `dotnet`, `src/zirbana/mod.rs` for `rust`, and the module of decision [348] for `python` | One writer per language serves a definition of any language, no builder holds a type parameter, and Git ignores the folder with no rule of the consumer's (accessor-shapes research, 2026-11-24) |
|  [02]   | [345] | A TypeScript app under a definition of another language reads the file of decision [344], written from the document alone                                                                                                                                                                                                            | The file needs no TypeScript value of the declaration (accessor-shapes research, 2026-11-24)                                                                                                     |
|  [03]   | [346] | C# app code reads `zirbana/Zirbana.g.cs`, which the SDK's default compile glob takes in, and an app with no workers references nothing of this product                                                                                                                                                                               | The SDK compiles a file at that path and excludes `**/.*/**`, and publish output holds the app alone (accessor-shapes research, 2026-11-24)                                                      |
|  [04]   | [347] | Rust app code declares `mod zirbana;` over `src/zirbana/mod.rs`, which opens with `#![allow(dead_code)]`, and no `build.rs` or build crate exists for it                                                                                                                                                                             | Cargo and rust-analyzer read the module as source, and Cargo compiles it again when the engine rewrites it (accessor-shapes research, 2026-11-24)                                                |
|  [05]   | [350] | The engine adds each app's file of decision [344] to that app's image build, and no build runs the definition                                                                                                                                                                                                                        | A file Git ignores reaches an image only where the engine adds it, and the engine holds the document when it writes each Dockerfile (accessor-shapes research, 2026-11-24)                       |
|  [06]   | [351] | Connection values and settings reach a process as `ZIRBANA_<KEY>_<PROPERTY>` and `ZIRBANA_<SETTING>` variables that any language reads with no library, and the file of decision [344] types them, amending decision [16]                                                                                                            | Each language reads names written from the document (accessor-shapes research, 2026-11-24)                                                                                                       |
|  [07]   | [352] | A test in any language takes a fixture by key as `fixtures.<key>` of its app's file, the declared part value, amending decision [57]                                                                                                                                                                                                 | The file holds the part value in every language (accessor-shapes research, 2026-11-24)                                                                                                           |
|  [08]   | [353] | Decisions [293] to [296] hold for the file of decision [344] at its path in each language, `up` writes it in place of each accessor, and [293]'s `zirbana.gen.ts` is `zirbana/resources.ts`, amending decisions [288] and [293] to [296]                                                                                             | One file per app replaces each accessor (accessor-shapes research, 2026-11-24)                                                                                                                   |
|  [09]   | [376] | Each file types a queue's or a stream's `store` as the member word its request resolved to, and a golden of each writer passes it to the worker's binding of its language under that language's checker                                                                                                                              | The worker package reads no description, and the writer knows each request's member (accessor-shapes research, 2026-11-24)                                                                       |
|  [10]   | [292] | A fixture returns the record its app's `resources()` holds for its request's category, with the same field names and types, in every language                                                                                                                                                                                        | A test passes it where app code passes what `resources()` returns, and TypeScript has that record again (accessor-shapes research, 2026-11-24)                                                   |

Decisions [348] and [349] stand as written.

`SHAPE.md` section 05.1, lines 412 to 426, the sketch:

```typescript
// apps/portfolio/src/server.ts
import { resources } from '../zirbana/resources.ts';

const { db, logLevel } = resources();
```

`SHAPE.md` lines 437 to 453 become:
- `- Each command that starts from the definition writes one file per app in its base's language into a folder \`zirbana\` of the app's folder, which holds a \`.gitignore\` of \`*\``
- `- The file exports \`resources()\`, one record per \`needs\` key and setting read at its call, and \`fixtures\`, each key's declared part value`
- `- TypeScript apps import \`zirbana/resources.ts\` by its relative path, C# apps compile \`zirbana/Zirbana.g.cs\` by the SDK's glob, Rust apps declare \`mod zirbana;\` over \`src/zirbana/mod.rs\`, and Python apps import the module the engine writes inside their package`
- `- A name the declaration lacks, another app's or a misspelling, is refused at its access in any program, and no builder holds a type parameter for it`
- `- An app's file is written from the document alone, so an app in another language than its definition reads it the same way`
- `- A clone before its first command lacks each file, and every import of one fails until a command runs`
- `- No project commits a file of these, and no stale check of one runs in CI`
- `- Image builds take each app's file from the engine`
- `- Generated code holds names alone, reads environment variables, imports no package of this product, and returns plain data`

`SHAPE.md` section 05.2, lines 463 to 466 and 484 to 486: each `queue<…>({ store: env.ZIRBANA_<KEY>_STORE, url: …, name: … })` becomes `queue<…>(resources().<key>)`, as section 07.2 draws Python and C#.

`SHAPE.md` other lines:
- Line 671: `- Apps of every language read the same names from the file the engine writes from the document`
- Line 682: `check --> files["File of each app, which Git ignores"]`
- Line 753: `E-->>D: File written for each app`
- Line 807: the reference becomes the test project's alone, `<PackageReference Include="Zirbana" Version="<version>" PrivateAssets="all" />`
- Line 815: `- Apps with no workers add no dependency of this product`
- Line 816: deleted
- Line 817: `- No generated file of app code is committed: the engine writes each into a folder that ignores itself`

`ARCHITECTURE.md` line 276 takes line 815's text. `BRIEF.md` lines 20 and 21 become one line, `- App code in every language reads one file the engine writes per app, which Git ignores`, and decision [68] becomes `Replaces decision [28]'s committed accessor file: each app reads one file the engine writes in its language, which Git ignores`. Rows [93], [96], [97], and [98] of `STANDARD.md` section 08 leave, and row [94] keeps the Python module's name and place alone.

## [09]-[BUILDERS]

Builder surface each form needs in the generated `zirbana.ts`, counted against today's (section 02):

| [INDEX] | [ITEM]                                | [TODAY] | [DECIDED_FORM]                                                        | [RECOMMENDED]        |
| :-----: | :------------------------------------ | :-----: | :-------------------------------------------------------------------- | :------------------: |
|  [01]   | Type parameters on `app`              |    0    | 2, `const` not needed (trial 03.1[07])                                |          0           |
|  [02]   | Return type of `app`                  |  `App`  | `App` without `needs`, `settings`, plus both                          |        `App`         |
|  [03]   | Request builders returning their form |    0    | 7 of 7 (trial 03.1[08])                                               |          0           |
|  [04]   | Overload signatures                   |    0    | 2, for `queue` with and without a name                                |          0           |
|  [05]   | `Variables` and its helpers           |    0    | 15 lines                                                              |          0           |
|  [06]   | Description role for property lists   |    0    | 1                                                                     |          0           |
|  [07]   | Writers of an app's file              |    0    | 4: two in the engine, C# in the build target, Rust in the build crate | 4, all in the engine |

- Counts under the decided form come from the stand-in of trial 03.1, which is the least that passed its cases
- The recommended form returns each request builder to its named union, as the generator writes builders today

## [10]-[ROW_TRIALS]

Trials of open rows [73], [94], and [96] to [98], run on 2026-11-24 for the native mechanisms before the owner chose one file per app, on Rust `nightly-2026-11-23`, Node 26.13.1, .NET SDK 11.0.100 with the Roslyn server of C# extension 2.160.4, Python 3.15.2, uv 0.13.9, and ty 0.0.109. C# Dev Kit and Rider were not installed.

| [INDEX] | [ROW] | [CASE]                                                                              | [RESULT]                                                                                               |
| :-----: | :---- | :---------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------- |
|  [01]   | [73]  | C# test project reading `Fixtures.Db` of its referenced app's generated file        | CS0122: decision [295] makes each generated type `internal`                                            |
|  [02]   | [73]  | Same, with the build target imported in the test project                            | Target wrote the test project's own file for the referenced app, and the test read it                  |
|  [03]   | [73]  | Rust integration test under `tests/`                                                | Own crate, reaching generated constants only through a library that exports them                       |
|  [04]   | [73]  | pytest plugin of a development dependency, writing the module in `pytest_configure` | `uv run pytest` passed on a checkout with no module                                                    |
|  [05]   | [94]  | `uv init --app`, with and without `--package`                                       | `src/<name>/__init__.py` under `uv_build` both ways                                                    |
|  [06]   | [94]  | `uv init --app --no-package`                                                        | `main.py` at the app's root, no build system                                                           |
|  [07]   | [94]  | Module `src/ingest/_zirbana.py`                                                     | `from ._zirbana import resources` in app code and `from ingest._zirbana import fixtures` in a test ran |
|  [08]   | [94]  | Module `zirbana.py` inside a package, a script in that folder running               | `import zirbana` reaches it through `sys.path[0]`, shadowing the declaring package                     |
|  [09]   | [94]  | ty over a module Git ignores                                                        | Resolves it, and refuses a wrong type and a misspelled field in it                                     |
|  [10]   | [96]  | C# target in `build/*.targets`, the files a definition's run read as `Inputs`       | Skipped when nothing changed or only `Program.cs` did, reran on a definition file's edit               |
|  [11]   | [96]  | Target paths in a `PropertyGroup` evaluated before the SDK's targets                | `$(IntermediateOutputPath)` empty, and the file written into the project folder                        |
|  [12]   | [96]  | Supplied file, `cargo::rerun-if-env-changed` and `dotnet build -p:<property>`       | Each copied it and built with no Node on `PATH`                                                        |
|  [13]   | [97]  | `build.rs` naming each file a Node load hook saw the definition read                | Reran on each such file and on no other                                                                |
|  [14]   | [97]  | `build.rs` naming its own output under `OUT_DIR`                                    | Package dirty on every build                                                                           |
|  [15]   | [98]  | rust-analyzer over `include!` of `OUT_DIR`                                          | Completed each field, and a new key after a save ran `cargo check`                                     |
|  [16]   | [98]  | Roslyn server, `obj` deleted, then a key added to the declaration                   | Completed after its design-time build, and showed the key after a build alone                          |

- uv workspaces share one `.venv` among their apps, so a module at one top-level place resolves to one app of the workspace
- Roslyn's `LoadedProject` watches the project file and the creation or removal of `.cs`, `.cshtml`, and `.razor` files under the project folder alone
- Rows [01], [03], [04], [08], and [09] bear on one file per app, and open rows [73] and [94] hold what they leave open

## [11]-[UNVERIFIED]

- Unverified: live completion in C# Dev Kit or Rider over `zirbana/Zirbana.g.cs` and in rust-analyzer over `src/zirbana/mod.rs`, where builds and `rust-analyzer diagnostics` resolved both as ordinary source; settled by typing `r.` in each editor over the scratch projects
- Unverified: whether a Python package `src/<package>/zirbana/` beside a `.gitignore` of `*` resolves under ty, Pyright, and `uv run` as the module of trial 03.7[13] did; settled by that folder in the scratch project of `others.sh`
- Unverified: how an editor's TypeScript server picks up a rewritten `zirbana/resources.ts` without a restart, where `tsc` read each rewrite; settled by rewriting the file with the project open in an editor
- Unverified: start time differences under one millisecond's resolution, since the shared machine gave standard deviations of 12 ms to 44 ms; settled by `hyperfine` on an idle machine
- Unverified: the generator lines each writer costs in Rust with `genco`, where only a 35-line JavaScript stand-in was measured; settled by writing the TypeScript writer in `crates/codegen`
- Unverified: a writer-named `env` map (peers 12[04]), not run
