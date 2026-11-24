# [ACCESSOR_CONSUMERS]

Facts on what a developer who installs this product writes in app code to read what an app's declaration requested, read on 2026-11-24 from the consumer's side so that a way of providing those values is weighed by what each consumer writes, commits, installs, and learns. It holds the promises the governing files make a consumer, with their lines, five candidate arrangements, what each language already teaches for reading configuration, six consumers worked as cases with the app code each writes under each candidate, what breaks for whom when one candidate is the one way, what developers say of each form in seven peers, and what the word "gen" names. How each mechanism works inside a language, read from source and by trial, belongs to `research/accessor-mechanisms.md`. Files read: `CLAUDE.md`, `BRIEF.md`, `SHAPE.md`, `STANDARD.md`, and `research/ORIGIN.md` whole, `DESIGN.md` sections 03, 05, 12, and decisions [16], [17], and [57] of section 16, `ARCHITECTURE.md` sections 01 and 04, `research/rasm-audit.md` whole, `research/parts.md` sections 01 and 07 to 11, `research/reachability.md` whole, `research/declaring-forms.md` section 07.4, and `packages/javascript/zirbana/src/generated/zirbana.ts` and `crates/codegen/src` at `HEAD`. Nothing of `parts.md` sections 07, 09, and 10 is repeated: this file cites their rows.

Citations take these forms:
- `FILE:line` cites a spec, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, `STANDARD`, and `ORIGIN` are the files of `docs` and `docs/research`
- `parts` and `reach` cite rows of `research/parts.md` and `research/reachability.md` as section and row
- `zirbana.ts` is `packages/javascript/zirbana/src/generated/zirbana.ts` at `HEAD`
- Any other source is `<owner>/<repo>@<tag>:<path>:<line>`, an issue or discussion address with its number and date, or a page address with its read date

This file records facts and decides nothing: no row picks a candidate, closes a gap, or proposes a type.

## [01]-[PROMISES]

What the governing files promise a consumer about writing, committing, depending, and languages:

| [INDEX] | [SUBJECT]      | [PROMISE]                                                                                               | [SOURCE]                      |
| :-----: | :------------- | :------------------------------------------------------------------------------------------------------ | :---------------------------- |
|  [01]   | Writes         | Consumers state what they want, and the product holds everything else                                   | BRIEF:9                       |
|  [02]   | Writes         | Consumer code holds declarations and values, and no person writes a build file, service file, or YAML   | BRIEF:51                      |
|  [03]   | Writes         | Adding an app costs one file in its folder and one line at root                                         | BRIEF:177, DESIGN:124         |
|  [04]   | Writes         | A `needs` key names what app code reads                                                                 | SHAPE:216                     |
|  [05]   | Writes         | On the run plane app code passes what its accessor returns, and never a key as text                     | SHAPE:56                      |
|  [06]   | Writes         | A program configures its logger once, and code logs through one interface without knowing a destination | DESIGN:129                    |
|  [07]   | Commits        | The accessor is generated code a project commits, never edited                                          | BRIEF:19, SHAPE:422, 742      |
|  [08]   | Commits        | `up`, `plan`, `apply`, and `generate` write it, and the plan run of delivery fails when it is stale     | SHAPE:389, 422, DESIGN:1061   |
|  [09]   | Commits        | It changes only when its app's declaration does                                                         | SHAPE:424                     |
|  [10]   | Commits        | A consuming repository holds no `.env` file and no per-computer setting                                 | SHAPE:751                     |
|  [11]   | Depends        | The accessor imports nothing of this product and returns plain data                                     | BRIEF:19, SHAPE:423           |
|  [12]   | Depends        | `zirbana` is a development dependency holding declaring, fixtures, the CLI, and the engine              | BRIEF:285, SHAPE:781          |
|  [13]   | Depends        | The worker package is a production dependency only of an app that receives or sends work                | BRIEF:17, SHAPE:782           |
|  [14]   | Depends        | An app with no workers adds nothing, since its accessor needs no package                                | SHAPE:783, ARCH:270           |
|  [15]   | Depends        | One package with subpaths would bring the engine binary into every production image                     | ARCH:272                      |
|  [16]   | Depends        | The worker library depends on nothing else of this product, and its link to a backend is plain data     | SHAPE:473, DESIGN:79          |
|  [17]   | Every language | Logic is written once in the engine, and TypeScript, Python, and C# get identical behavior              | BRIEF:21, 59                  |
|  [18]   | Every language | Using the product from another language costs nothing: same declarations, same result                   | BRIEF:186                     |
|  [19]   | Every language | Any language reads the variables with no library, and the accessor is a typed reading of them           | SHAPE:419                     |
|  [20]   | Every language | One accessor per app, in its base's language: `node`, `python`, `dotnet`, `rust`                        | SHAPE:420                     |
|  [21]   | Every language | A Python or C# app under a TypeScript definition reads the same names, generated from the document      | SHAPE:642                     |
|  [22]   | Every language | An accessor writer reads a document alone, and an app's language needs no declaring package             | ARCH:209                      |
|  [23]   | Every language | No function and no generic trick that carries meaning, and a request takes no type argument             | ARCH:217, SHAPE:219           |
|  [24]   | Every language | A test in any language starts a fixture by `needs` key without running the definition                   | SHAPE:551, DESIGN:1024, 1235  |
|  [25]   | Every language | `fixture` arrives with `zirbana` as a development dependency, in every language                         | SHAPE:552                     |
|  [26]   | Names          | `ZIRBANA_<KEY>_<PROPERTY>` and `ZIRBANA_<SETTING>`, upper case with an underscore at each word boundary | SHAPE:414-416, DESIGN:202-204 |
|  [27]   | Names          | Two names that yield one variable are refused at check                                                  | SHAPE:354, DESIGN:205         |

Owner's words on what the product is for, and the challenge this file answers:
- "Infrastructure as pure code only, no docker files, composing headache, no yml, just pure code" (ORIGIN:9)
- "an app for example, only needs to just simply lists, here is the rows of what i want, thats it" (ORIGIN:12)
- "consumed like a build a <thing> all fields/etc is done for you, you just set configs for things/choices" (ORIGIN:13)
- "if someone installs our product, the usage pattern, why the 'gen' wording, shouldn't it be essentially a replacement of native things, we aren't generating the configs as in, we aren't making generators for others to use, they just use our package right? or no?" (owner, 2026-11-24)

Facts those lines fix for every candidate:
- `rasm-audit.md` 11 [04] and 14 found one app model, `App` of `@rasm/hosting`, with a binding union that each deployer edits, and app code reading Cloudflare's own binding objects (14 [BETWEEN_PACKAGES])
- A TypeScript declaration today erases `needs` keys: `app()` returns `App`, whose `needs` is `{ readonly [key: string]: Request }` and optional (`zirbana.ts:6-17`, `329-338`)
- Every accessor writer of `codegen` is a one-line file holding its doc comment alone (`crates/codegen/src/{typescript,python,csharp,rust}/accessor.rs`)
- A Rust app has no declaring crate and no fixture crate: one crate, `zirbana-worker`, is published to crates.io (ARCH:293), and Rust lines add the worker alone (SHAPE:769-772)

## [02]-[CANDIDATES]

Five arrangements, each named by a letter the sections below use. `<package>` stands for a runtime package no spec names:

| [INDEX] | [CANDIDATE]          | [IN_THE_REPOSITORY]                             | [APP_CODE_IMPORTS]               | [TYPES_FROM]              |
| :-----: | :------------------- | :---------------------------------------------- | :------------------------------- | :------------------------ |
|  [01]   | A, committed source  | `apps/<app>/zirbana.gen.<ext>`, committed       | That file                        | That file                 |
|  [02]   | B, types and runtime | A type-only file per app, and a runtime package | `<package>`                      | The type-only file        |
|  [03]   | C, runtime alone     | Nothing generated                               | `<package>`                      | The app's own declaration |
|  [04]   | D, language's build  | Nothing committed; output under a build folder  | Generated code, or a build macro | Output of that build      |
|  [05]   | E, plain variables   | Nothing generated                               | Nothing                          | None; documented names    |

What each candidate needs of the engine beyond the specs:
- [A]: Needs nothing beyond SHAPE:414-425, and its file holds the key names, so it splits no variable name
- [B]-[C]: A reader with no generated code reads values, and a variable name alone does not say where a key ends: `ZIRBANA_DB_POOL_URL` is key `db` with `POOL_URL`, or key `dbPool` of a `queue` with `URL` (DESIGN:208), so a runtime reader needs the key list from somewhere, such as one variable per key holding all its properties, as SST holds one JSON value per linked resource (section 10)
- [B]-[C]: Both put a reading package into production, and its home is one of three: `zirbana` (ARCH:272 refuses its engine binary in production images), the worker package (SHAPE:473 and DESIGN:79 keep it free of infrastructure), or a third package (decision [32] of BRIEF:240 names two per language)
- [D]: Needs the document at every build of the app, in an editor, in CI, and inside the engine's image build: the document comes from running the definition (SHAPE:387, ARCH:233), which for a TypeScript definition needs Node and `zirbana` installed wherever a Python, C#, or Rust app builds, or a committed copy of the document
- [E]: Needs nothing beyond SHAPE:414-419, and its documented names are the whole contract

## [03]-[NATIVE_READING]

What each app language already teaches a developer for reading a configured value, with no package of this product:

| [INDEX] | [LANGUAGE] | [NATIVE_FORM]                                                               | [MISSING_VALUE]             | [SOURCE]              |
| :-----: | :--------- | :-------------------------------------------------------------------------- | :-------------------------- | :-------------------- |
|  [01]   | TypeScript | `process.env.NAME`, typed `string \| undefined` once `@types/node` is named | `undefined` at the read     | parts 07.2 [01], [02] |
|  [02]   | Python     | `os.environ["NAME"]`, `os.getenv("NAME")`                                   | `KeyError`, or the default  | parts 07.2 [09]       |
|  [03]   | C#         | `Environment.GetEnvironmentVariable("NAME")`, or `IConfiguration`           | `null`                      | parts 07.2 [12]       |
|  [04]   | Rust       | `std::env::var("NAME")`                                                     | `Err(VarError::NotPresent)` | parts 07.2 [16]       |

Configuration in .NET reads variables as a tree, which no other app language does:
- A double underscore in a variable name becomes `:`, so `Zirbana__Db__Url` is key `Zirbana:Db:Url`, and `AddEnvironmentVariables(prefix)` strips a prefix (`dotnet/docs@main:docs/core/extensions/configuration-providers.md:154, 193-204`, read 2026-11-24)
- `ConnectionStrings__DefaultConnection` is read by `GetConnectionString("DefaultConnection")` (`dotnet/AspNetCore.Docs@main:aspnetcore/fundamentals/configuration/index.md:279, 307`, read 2026-11-24)
- `ZIRBANA_DB_URL` under SHAPE:414 holds a single underscore, so `IConfiguration` reads it as one flat key, `ZIRBANA_DB_URL`, and binds no section of it to an options class

## [04]-[CASE_ONE]

A TypeScript app under a TypeScript definition in one repository, with a database, a bucket, a cache, a queue, two settings, and a secret. Its declaration, the same under every candidate:

```typescript
// apps/shop/app.ts
import { app, bucket, cache, node, postgres, queue, secret, setting } from 'zirbana';

export const shop = app('shop', node('./apps/shop'), {
    needs: { db: postgres({ structure: './sql' }), files: bucket(), cache: cache(), jobs: queue() },
    settings: { logLevel: setting('info'), region: setting('eu'), stripeKey: secret() },
});
```

Property names past `URL`, `POOL_URL`, `STORE`, `NAME`, and `BUCKET` are unstated (parts 01.2 [11], DESIGN:208), so code below writes `cache.url` and `files.bucket`. App code under each candidate, the worker calls drawn as SHAPE:454-458 draws them:

```typescript
// [A] apps/shop/src/server.ts
import pg from 'pg';
import { createClient } from 'redis';
import { queue, send } from '@zirbana/worker';
import { resources } from '../zirbana.gen.ts';

const { db, files, cache, jobs, logLevel, region, stripeKey } = resources();
const pool = new pg.Pool({ connectionString: db.poolUrl });
const redis = await createClient({ url: cache.url }).connect();
await send(queue<{ id: string }>(jobs), { id: 'first' });
```

```typescript
// [B] apps/shop/src/server.ts, beside a generated apps/shop/zirbana.gen.d.ts
import { resources } from '<package>';
const { db, files, cache, jobs, logLevel, region, stripeKey } = resources();
```

```typescript
// [C] apps/shop/src/server.ts
import { resources } from '<package>';
import type { shop } from '../app.ts';
const { db, files, cache, jobs, logLevel, region, stripeKey } = resources<typeof shop>();
```

```typescript
// [D] apps/shop/src/server.ts, with a build step that writes apps/shop/.zirbana/resources.ts and a gitignore line
import { resources } from '../.zirbana/resources.ts';
const { db, files, cache, jobs, logLevel, region, stripeKey } = resources();
```

```typescript
// [E] apps/shop/src/server.ts
const db = { url: process.env.ZIRBANA_DB_URL!, poolUrl: process.env.ZIRBANA_DB_POOL_URL! };
const jobs = { store: process.env.ZIRBANA_JOBS_STORE!, url: process.env.ZIRBANA_JOBS_URL!, name: process.env.ZIRBANA_JOBS_NAME! };
const logLevel = process.env.ZIRBANA_LOG_LEVEL ?? 'info';
const stripeKey = process.env.ZIRBANA_STRIPE_KEY!;
```

What each candidate gives this developer:

| [INDEX] | [CONCERN]           | [A]                              | [B]                                   | [C]                             | [D]                                  | [E]                           |
| :-----: | :------------------ | :------------------------------- | :------------------------------------ | :------------------------------ | :----------------------------------- | :---------------------------- |
|  [01]   | Lines written       | One import, one call             | One import, one call                  | Two imports, one generic call   | One import, one call, one build step | One read per property         |
|  [02]   | Files that appear   | `zirbana.gen.ts`, committed      | Type file, committed or ignored       | None                            | Ignored output folder                | None                          |
|  [03]   | Editor completes    | Each key and property            | Each key, once the type file is found | Keys only if `app()` keeps them | Keys after a first build             | Nothing                       |
|  [04]   | Production installs | Nothing                          | `<package>`                           | `<package>`                     | Nothing                              | Nothing                       |
|  [05]   | Reviewer sees       | `app.ts` diff and generated diff | `app.ts` diff, type diff if committed | `app.ts` diff                   | `app.ts` diff                        | `app.ts` diff, names as text  |
|  [06]   | Developer learns    | File, regeneration, commit       | Package, type file placement          | Package, generic form           | Build step, ignore rule              | Naming rule and property list |

Facts behind those rows:
- [A]: Node strips types from a project's own `.ts` files and a relative import names its `.ts` extension (parts 07.2 [04]), and a `tsconfig.json` with no `include` takes the file into its program (parts 07.2 [08])
- [A]: The file's types appear only after a command writes it: an edit of `app.ts` shows no error in `server.ts` until `up`, `plan`, `apply`, or `generate` runs (SHAPE:389)
- [B]: A `.d.ts` file holds no value, so `fixtures` of SHAPE:425 cannot sit in it (section 07)
- [C]: `typeof shop` today is `App`, with `needs` an optional string index (`zirbana.ts:6-17`), so `resources<typeof shop>()` checks no key; checking keys needs `app()` generic over its `needs` and `settings`, which ARCH:217 and SHAPE:219 bound
- [C]: `import type` is erased when Node strips types (parts 07.2 [04]), so `zirbana` stays a development dependency, and type-checking app code needs `zirbana` installed where that check runs
- [D]: TypeScript has no build hook that writes code: language service plugins change editing alone and `tsc` loads none (`microsoft/TypeScript` wiki, "Writing a Language Service Plugin", line 7, read 2026-11-24), and Node runs stripped files with no build (parts 07.2 [04]), so [D] in TypeScript is a script or a bundler plugin the project adds, against BRIEF:56
- [E]: Each property is one string literal, and the `!` assertion moves a missing value from the compiler to the first use

## [05]-[CASE_TWO]

A Python service and a C# service in that repository, whose declarations are TypeScript (`apps/ingest/app.ts`, `apps/api/app.ts`, as SHAPE:741 draws `app.ts` in every app folder), each with `db: postgres()`, `jobs: queue()`, and `logLevel: setting('info')`:

```python
# [A] apps/ingest/src/ingest/main.py
from ingest.zirbana_gen import resources   # file placement: parts 10 [02]
r = resources()
pool = await asyncpg.create_pool(r.db.pool_url)
```

```python
# [B] with a generated stub the type checker finds
from <package> import resources
r = resources()
```

```python
# [C] no Python type can be read from a TypeScript declaration
from <package> import resources
url: str = resources()["db"]["pool_url"]
```

```python
# [E]
import os
pool = await asyncpg.create_pool(os.environ["ZIRBANA_DB_POOL_URL"])
log_level = os.environ.get("ZIRBANA_LOG_LEVEL", "info")
```

```csharp
// [A] apps/api/Program.cs, with apps/api/Zirbana.Gen.cs compiled by the project's default glob (parts 07.2 [15])
var r = Resources.Load();
var builder = WebApplication.CreateBuilder(args);
builder.Services.AddNpgsqlDataSource(r.Db.PoolUrl);
```

```csharp
// [D] a source generator in a package referenced with PrivateAssets="all", reading the document as an additional file
var r = Resources.Load();
```

```csharp
// [E]
var builder = WebApplication.CreateBuilder(args);
builder.Services.AddNpgsqlDataSource(builder.Configuration["ZIRBANA_DB_POOL_URL"]!);
```

| [INDEX] | [CONCERN]           | [A]                                     | [B]                               | [C]                   | [D]                                       | [E]                             |
| :-----: | :------------------ | :-------------------------------------- | :-------------------------------- | :-------------------- | :---------------------------------------- | :------------------------------ |
|  [01]   | Python              | Generated module, placement unsolved    | `.pyi` stub on the checker's path | Keys as text, untyped | No build step runs for app code           | `os.environ` by documented name |
|  [02]   | C#                  | Generated class in the project glob     | No type-only file exists in C#    | Keys as text          | Generator package, document at each build | `IConfiguration` by flat name   |
|  [03]   | Production installs | Nothing                                 | `<package>`                       | `<package>`           | Nothing                                   | Nothing                         |
|  [04]   | Failure at edit     | Checker or compiler, after regeneration | Checker, when the stub is found   | None                  | Compiler, after a build                   | None                            |
|  [05]   | Failure otherwise   | Python at the first read                | Python at the first read          | At the first read     | Build fails with no document              | First read of a missing name    |

Facts behind those rows:
- [A]: A relative `from .zirbana_gen import` resolves inside the importing package, and uv lays a project out under `src/<name>/` (parts 07.3 [11], [12]), so a file at `apps/<app>/zirbana_gen.py` is outside the package (parts 10 [02])
- [A]: Roslyn reads `Zirbana.Gen.cs` as hand-written, and a file it reads as generated has nullable annotations off unless `#nullable enable` is stated (parts 07.3 [03] to [05], 10 [04])
- [A]: Python checks nothing at edit unless the developer runs a type checker, and Ruff, mypy, and pyright detect no generated file by its header (parts 07.3 [13])
- [B]: Pyright reads custom stubs from `stubPath`, default `./typings`, one folder per package (`microsoft/pyright@main:docs/configuration.md:27`), and mypy from `mypy_path` (`python/mypy@master:docs/source/config_file.rst:182`), so a stub per app for one shared module needs one checker root per app
- [B]: C# has no declaration-only file: a type exists in compiled source alone, so [B] in C# reduces to [A] or [D]
- [C]: Neither Python nor C# reads a TypeScript value's types, so [C] for these apps is a key passed as text, which SHAPE:56 refuses on the run plane
- [D]: Python compiles no app code before it runs, so [D] for Python is an import hook or a step the project adds
- [D]: The C# build needs the document, which a TypeScript definition prints only when Node runs it with `zirbana` installed (ARCH:228, 233), so the C# developer's editor, CI job, and image build each need Node and the definition's packages, or a committed document
- [E]: With names written `Zirbana__Db__PoolUrl`, .NET would bind a section to an options class with no package (section 03); under SHAPE:414 it reads flat keys

## [06]-[CASE_THREE]

A Rust program that uses the worker crate and nothing else of this product. Two forms exist, and the crate's queue and worker API is unbuilt (STANDARD:159 [W3] open), so calls follow SHAPE:433-447:
- With no backend, the program states its link by hand, `{ store, url, name }` (SHAPE:475), and no candidate gives it anything: it reads its own configuration as any Rust program does
- As an app on the `rust` base, it is one of SHAPE:420's four accessor languages, and no sketch draws its call shape (parts 09 [28])

```rust
// [A] apps/tiler/src/main.rs, with apps/tiler/zirbana_gen.rs outside src (parts 10 [03])
#[path = "../zirbana_gen.rs"]
mod zirbana_gen;

#[tokio::main]
async fn main() -> Result<(), zirbana_worker::Error> {
    let r = zirbana_gen::resources()?;
    let uploads = zirbana_worker::queue::<Upload>(r.uploads);
    zirbana_worker::run([zirbana_worker::worker("resize", uploads, shrink)]).await
}
```

```rust
// [E] apps/tiler/src/main.rs
let uploads = zirbana_worker::queue::<Upload>(zirbana_worker::Link {
    store: std::env::var("ZIRBANA_UPLOADS_STORE")?.parse()?,
    url: std::env::var("ZIRBANA_UPLOADS_URL")?,
    name: std::env::var("ZIRBANA_UPLOADS_NAME")?,
});
```

| [INDEX] | [CANDIDATE]  | [RUST_APP_ON_A_BACKEND]                                                                                     | [PRODUCTION_INSTALLS]  |
| :-----: | :----------- | :---------------------------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | A, committed | One `#[path]` line, or the file under `src`; rustc and rustfmt read no `@generated` (parts 07.3 [06], [07]) | `zirbana-worker` alone |
|  [02]   | B, types     | No type-only file exists in Rust                                                                            | Not applicable         |
|  [03]   | C, runtime   | No Rust declaration exists to read types from, since declaring in Rust comes fourth (BRIEF:233)             | A reading crate        |
|  [04]   | D, build     | `build.rs` or a macro in the app's crate, with a build dependency and the document at `cargo build`         | `zirbana-worker` alone |
|  [05]   | E, variables | `std::env::var` per property, and `Link` built by hand                                                      | `zirbana-worker` alone |

- A reading crate for [C] cannot be `zirbana-worker`, which knows nothing of infrastructure (SHAPE:473, DESIGN:79), and no other crate is published (ARCH:293)
- rust-analyzer runs build scripts and expands proc macros, so [D] completes in the editor after a first build; `research/accessor-mechanisms.md` holds the mechanism

## [07]-[CASE_FOUR]

A test in each language that takes a fixture by a key of its app's `needs`. Fixture forms past TypeScript are undrawn (parts 09 [11]):

```typescript
// [A] apps/shop/test/orders.test.ts
import { fixture } from 'zirbana/test';
import { fixtures } from '../zirbana.gen.ts';
await using db = await fixture(fixtures.db);
```

```typescript
// [C] same language: the declaration value is the part value (DESIGN:1023)
import { fixture } from 'zirbana/test';
import { shop } from '../app.ts';
await using db = await fixture(shop.needs.db);
```

```typescript
// [E] the part value repeated
await using db = await fixture(postgres({ structure: './sql' }));
```

```python
# [A] apps/ingest/tests/test_load.py
from zirbana.test import fixture
from ingest.zirbana_gen import fixtures
async with fixture(fixtures.db) as db: ...
```

```csharp
// [A] apps/api.Tests/LoadTests.cs, with Zirbana referenced PrivateAssets="all" (SHAPE:776-779)
await using var db = await Fixture(Fixtures.Db);
```

| [INDEX] | [LANGUAGE] | [A]                     | [B]                     | [C]                                           | [D]                     | [E]                                 |
| :-----: | :--------- | :---------------------- | :---------------------- | :-------------------------------------------- | :---------------------- | :---------------------------------- |
|  [01]   | TypeScript | `fixtures.db`           | No value in a type file | `shop.needs.db`, today `Request \| undefined` | Generated `fixtures.db` | Part value repeated by hand         |
|  [02]   | Python     | `fixtures.db`           | No value in a stub      | Key as text, or the definition run            | No build step           | Part value repeated, or key as text |
|  [03]   | C#         | `Fixtures.Db`           | No type-only file       | Key as text, or the definition run            | Generated `Fixtures.Db` | Part value repeated, or key as text |
|  [04]   | Rust       | No fixture crate exists | No fixture crate exists | No fixture crate exists                       | No fixture crate exists | No fixture crate exists             |

- A test by key without running the definition (SHAPE:551, DESIGN:1024) holds under [A] and [D] alone, since only those place the declared part value in the app's own language
- [C]: TypeScript reads `shop.needs.db` from the declaration, and `needs` is optional on `App` (`zirbana.ts:10`), so a strict check refuses `shop.needs.db` until `needs` is required or the request is exported on its own (`export const db = postgres(...)`)
- A part value repeated by hand under [E] can drift from the declaration with nothing to report it
- Rust tests have no fixture route: SHAPE:552 promises `fixture` in every language through `zirbana`, and no `zirbana` crate is published (ARCH:293)

## [08]-[CASE_FIVE]

A project that adopts this product for one app among many, and one that later removes it:

| [INDEX] | [CANDIDATE]  | [ADOPTS_ONE_APP]                                            | [REMOVES_THE_PRODUCT]                                                                        |
| :-----: | :----------- | :---------------------------------------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | A, committed | One generated file in that app's folder; no manifest change | The file stays, compiles, and reads `ZIRBANA_*` names nothing sets; it becomes code they own |
|  [02]   | B, types     | A type file, and `<package>` in the app's manifest          | Every import of `<package>` fails at build until rewritten                                   |
|  [03]   | C, runtime   | `<package>` in the app's manifest                           | Every import of `<package>` and of `app.ts` fails at build until rewritten                   |
|  [04]   | D, build     | A build step or generator package in that app's build       | Every generated name fails at build until rewritten                                          |
|  [05]   | E, variables | Nothing in the app's manifest                               | Code compiles; names keep the `ZIRBANA_` prefix nothing sets                                 |

- An app among many under [A] gains one file, which a tool of another app reads only if its own globs take it: a root `tsconfig.json` with no `include` takes every `.ts` file below it (parts 07.2 [08])
- Removal under [A] leaves a file that imports nothing of this product (BRIEF:19), so app code keeps compiling with no package present
- `linguist-generated` needs a `.gitattributes` line, which the consumer layout of SHAPE:735-749 does not hold (parts 09 [29])

## [09]-[CASE_SIX]

A developer renames a `needs` key, adds a setting, or removes a request, and what first tells them app code no longer matches:

| [INDEX] | [CANDIDATE]  | [TYPESCRIPT]                                                | [PYTHON]                                    | [CSHARP]                        | [RUST]                          |
| :-----: | :----------- | :---------------------------------------------------------- | :------------------------------------------ | :------------------------------ | :------------------------------ |
|  [01]   | A, committed | Editor, after a command rewrites the file; CI plan when not | Type checker after rewrite, else first read | Compiler, after rewrite         | Compiler, after rewrite         |
|  [02]   | B, types     | Editor, after the type file is rewritten                    | Checker, after the stub is rewritten        | Not applicable                  | Not applicable                  |
|  [03]   | C, runtime   | Editor at once, only if `app()` keeps its keys              | First read in a running process             | First read in a running process | Not applicable                  |
|  [04]   | D, build     | Next build, through a step the project adds                 | No build step                               | Next build                      | Next `cargo check`              |
|  [05]   | E, variables | First read in a running process                             | First read in a running process             | First read in a running process | First read in a running process |

- Under [A] the stale check of the plan run (SHAPE:422) reports a declaration changed without its file, so a developer who never runs a command locally learns at their pull request
- Under [A] and [D] an added setting appears as a field, and under [E] it is a name the developer types after reading the naming rule
- When a missing variable fails depends on the reader: a reader that reads every variable at its first call fails at start, and one that reads per property fails at first use; parts 09 [27] leaves the generated reader's choice open
- A removed request under [A], [B], [D] fails at build in TypeScript, C#, and Rust wherever app code names it, and under [E] reads `undefined`, `None`, `null`, or `Err` in production

## [10]-[PEERS]

PLACEHOLDER

## [11]-[COUNTERFACTUALS]

What breaks, and for whom, if one candidate is the one way:

| [INDEX] | [ONE_WAY]    | [BREAKS]                                                                                                                      | [FOR]                                     |
| :-----: | :----------- | :---------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------- |
|  [01]   | A, committed | A generated file per app to commit, and a stale file refused at the plan run; Python placement and the Rust `#[path]` line    | Each app; Python and Rust apps most       |
|  [02]   | B, types     | A production package in every app, and no form at all in C# or Rust; fixtures by key need values a type file cannot hold      | Every app's image; C#, Rust, and tests    |
|  [03]   | C, runtime   | Types only where the definition and the app share TypeScript and `app()` is generic; keys as text elsewhere, against SHAPE:56 | Python, C#, and Rust apps, and every test |
|  [04]   | D, build     | No form in TypeScript or Python without a project-added step; the document needed at every build of every language            | TypeScript and Python apps, polyglot CI   |
|  [05]   | E, variables | No completion, no build failure on a renamed or removed key, and fixtures by key with no value to pass                        | Every developer, at production time       |

## [12]-[NAMING]

What the word "gen" names, and who reads it:
- SHAPE:421 names the file `zirbana.gen.ts`, `zirbana_gen.py`, `Zirbana.Gen.cs`, or `zirbana_gen.rs`, and SHAPE:381 names the command that writes it `zirbana generate`
- No tool reads `gen` in those names: Linguist matches none of them, and Roslyn reads `.g.cs`, `.generated.cs`, and `.designer.cs` names as generated and not `.Gen.cs` (parts 07.3 [01], [03])
- The word marks the file for a person: it states that a command wrote it and an edit is lost at the next write
- The consumer writes no generator under any candidate: [A] and [D] run the engine's own writer, [B] runs it for types, and [C] and [E] run none
- Decision [41] of BRIEF:249 refuses a general client generator for declaring packages, and that decision is about builders, not accessors
- ORIGIN.md uses neither "generate" nor "accessor"; its words are rows, fields done for you, and no YAML (ORIGIN:9-13)

## [13]-[CONTRADICTIONS]

Each row quotes both sides:

| [INDEX] | [SUBJECT]          | [ONE_SIDE]                                                                                                                | [OTHER_SIDE]                                                                                                     |
| :-----: | :----------------- | :------------------------------------------------------------------------------------------------------------------------ | :--------------------------------------------------------------------------------------------------------------- |
|  [01]   | Rust fixtures      | SHAPE:552: "`fixture` and the engine that starts it arrive with `zirbana` as a development dependency, in every language" | ARCH:293 publishes one crate, `zirbana-worker`, and SHAPE:769-772 adds the worker alone to Rust                  |
|  [02]   | Inferred types     | Candidate [C] needs `app()` to keep its `needs` and `settings` keys in its type                                           | ARCH:217: "No function and no generic trick that carries meaning"; SHAPE:219: "a request takes no type argument" |
|  [03]   | Runtime reading    | SHAPE:414: one variable per property, `ZIRBANA_<KEY>_<PROPERTY>`                                                          | A reader without generated code cannot split a name into key and property (section 02)                           |
|  [04]   | Native .NET config | SHAPE:419: "Any language reads those variables with no library"                                                           | .NET's own configuration reads `__` as a section, and `ZIRBANA_DB_URL` binds no section (section 03)             |
|  [05]   | Test by key        | SHAPE:551: a test in Python or C# starts one "without running the definition"                                             | Holds under [A] and [D] alone (section 07)                                                                       |

## [14]-[UNVERIFIED]

- Unverified: whether a generic `app<const N, const S>()` that keeps `needs` and `settings` keys prints the same document and passes ARCH:217, settled by a golden document type-checked under `tsc --build tests/fixtures` with that signature
- Unverified: whether pyright and mypy find a per-app `.pyi` stub for one shared runtime module when two Python apps sit in one repository, settled by two apps and one `pyright` run at the root
- Unverified: whether one root `tsconfig.json` program holding two apps' type-only augmentations of one module merges them into one type, settled by `tsc --noEmit` over two augmenting files
