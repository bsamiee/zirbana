# [DECLARING]

Every declaring package turns a definition in its language into one document: a kernel written by hand, and builders generated from the engine's annotated Rust types, committed in the package and checked in CI.

## [01]-[PACKAGES]

- Engine is written in Rust, and every builder of every declaring package is generated from the engine's types
- Fields, defaults, and closed sets of words cannot differ between languages
- Declaring packages of TypeScript, Python, C#, and Rust are equal targets, each a kernel and a generator target
- Kernels hold the value and reference model, the runner, and the fixture client, which their package's own tests and checks read
- No general client generator is used, since a consumer writes builders (`postgres({...})`) and no such generator writes those
- `cargo xtask write` writes the description and every generated file, and its check mode runs in CI
- Each generated TypeScript and Python file opens with a header naming `cargo xtask write`
- Every generated file, the description among them, is marked `linguist-generated`

## [02]-[DESCRIPTION]

Interface description is the `Schema` that `schemars` derives from the types of `document`, built by `xtask` in process with one `SchemaGenerator` and bound by `codegen` into the description every generator reads. `zirbana.schema.json` at the repository root is that same `Schema` written for editors and review, and no generator reads it. Per builder the description states its name, its module, its positional fields, which fields refer to which kind, closed sets, the defaults its type holds with no context, and the forms that hold each option. A shape with no builder of its own is exported by the first module.

Roles are variants of one typed `Role` of `document`, each attached at the field or variant it marks by `#[schemars(transform = ...)]` and written as `x-zirbana`:

| [INDEX] | [ROLE]          | [SITS_ON] | [MARKS]                                                                         |
| :-----: | :-------------- | :-------- | :------------------------------------------------------------------------------ |
|  [01]   | `Builder`       | Variant   | Shape or variant a builder makes, its module from `module_path!()`              |
|  [02]   | `Positional(n)` | Field     | Field its builder takes at position `n`                                         |
|  [03]   | `Identity`      | Field     | Field holding its thing's identity, taken by position as the name               |
|  [04]   | `Kind`          | Shape     | Text that is an identity of that kind, its name part a member reference         |
|  [05]   | `Key`           | Field     | Field printed as the key under which a member of its builder holds the value    |
|  [06]   | `Attach`        | Field     | Map whose rows its builder returns with a reference of the shape it names       |
|  [07]   | `Uncalled`      | Field     | Field taking a builder of the shape it names passed uncalled, printed as a word |
|  [08]   | `Fill`          | Field     | Field its builder fills, `schema` with its package's version                    |
|  [09]   | `Forms`         | Field     | Option of a category a vendor's form serves, with each form holding it          |

- Links name a shape by its `JsonSchema::schema_name()` and a field by `field!`, which `offset_of!` checks, so a renamed field or type fails the build
- No role holds a field name as text, and binding never reads a variant from a one-key object or a `const`
- `Key` on `env` of a base names `settings` of `App`, and on `database` of a queue or a `receive` names `needs` of `App`
- `Attach` on `processes` of `App` names `ProcessReference`
- Each option of a category a vendor's form serves takes `Forms` listing each form that holds it
- Options no form holds take an empty list, and every self-hosted member holds every option
- One exhaustive `const fn holds(form: Form) -> &'static [BucketOption]` of `document` feeds both the role and the resolver's refusal
- Each generated doc comment ends its field's text with one sentence, as "Held by every self-hosted form, and by `cloudflare.r2`."
- Lists that are empty end it with "Held by every self-hosted form alone."
- Lists per option whose silence meant every form would let a new form claim each option unread
- Exhaustive functions fail to compile until they answer a new form

Binding checks what no role or compiler holds, naming the builder and the field, and reports every refusal of one description in one run:
- Positions: a position stated twice, a position skipped, and a required field after a positional one that can be left out
- Links: a link whose target the description holds no builder of, as a `Kind` or an `Uncalled` shape no builder makes
- Spellings: a builder repeated in a module, one no JavaScript identifier names or strict JavaScript reserves, a parameter a language cannot spell
- Spellings across languages: parameters some language spells alike, and modules sharing a last segment, the name each language exports a module by

## [03]-[BUILDERS]

Modules:
- Module `zirbana` holds every builder but a vendor's, each tagged by its own word, and no source, request, or setting holds a mark
- Kernel builders are `backend`, `machine`, `environment`, `ssh`, `instance`, `place`, `route`, `set`, `app`, `container`, `daemon`, and `file`
- Sources are `node`, `python`, `dotnet`, `rust`, `files`, and `image`, and settings `setting` and `secret`
- Requests are `postgres`, `bucket`, `cache`, `kv`, `stream`, `queue`, `receive`, and `identity`
- Each vendor is module `zirbana/<vendor>` of builders named for their resource, and no hand-written file changes per vendor
- Vendor modules are `export const <vendor>` under one `"./*"` export pattern in TypeScript
- Vendor modules are modules in the root `__all__` in Python, static classes in C#, and modules of the crate in Rust (`zirbana::digitalocean`)
- Modules hold one builder per name, and one builder serves a word and a record of one tag, printing the word when its optional argument is absent
- `queue()` beside `queue('uploads')`, and `cloudflare.r2()` in `forms` beside `cloudflare.r2('<bucket>')` as a `backup`, are one builder each

Each builder takes by position what its sketch passes by position, and every other field as an option:

| [INDEX] | [BUILDER]                       | [POSITIONAL]                  |
| :-----: | :------------------------------ | :---------------------------- |
|  [01]   | `backend`, `environment`        | Name                          |
|  [02]   | `machine`                       | Name, capacity                |
|  [03]   | `app`                           | Name, source                  |
|  [04]   | `container`, `daemon`           | Name                          |
|  [05]   | `instance`                      | Part's builder uncalled, name |
|  [06]   | `place`                         | Thing                         |
|  [07]   | `route`                         | Target                        |
|  [08]   | `set`                           | App, values                   |
|  [09]   | `node`, `python`, `rust`        | Folder                        |
|  [10]   | `dotnet`                        | Project                       |
|  [11]   | `files`                         | Folder, base                  |
|  [12]   | `image`                         | Reference                     |
|  [13]   | `queue`                         | Name                          |
|  [14]   | `receive`                       | Queue                         |
|  [15]   | `setting`                       | Default                       |
|  [16]   | `file`                          | File                          |
|  [17]   | `expiring`                      | Time                          |
|  [18]   | `cloudflare.zone`               | Domain                        |
|  [19]   | `backblaze.b2`, `cloudflare.r2` | Bucket                        |

- `ssh`, every other request, `secret`, and each vendor's `server`, `tailnet`, and `project` take options alone
- `files` takes the base whose build it serves as its second positional argument in every language, `files('dist', node('./apps/docs'))`
- Documents print that base as `from`, a keyword of Python, so no field needs a reserved word
- Lists of at least one item are plain sequences in Python (`command=["exporter"]`), as every other list is
- Engine refuses an empty list of at least one item at its field's path
- Python builders take positional fields as positional-only parameters and options as keyword-only ones
- Python parameters spelling a keyword take a trailing `_`
- Rust builders take positional fields as arguments and options as one record of their builder, written with `..Default::default()`
- Fields taking a known name or any text are their words or text: `'a' | (string & {})` in TypeScript, `Literal['a'] | str` in Python, and text in C# and Rust
- TypeScript 7.1's language service completes the words of `'a' | (string & {})`, and `'a' | string` widens to `string`, which completes none
- Builders passed uncalled print their word: TypeScript and Python read the function's name, and C# a method group converted to `Delegate`, by `Method.Name`
- Rust takes that word as a variant of a generated enum of the shape's builders, since `std::any::type_name` states no output a program can rely on

Each builder is one generated function whose signature is its runtime's and whose body is a record of kernel calls, one per field step:
- Description decides each step: an identity, a reference, a row, an uncalled word, a keyed value, or an attach
- Each step refuses at the writer's call a value no builder of its kind returned, naming builder and field
- Definitions run with no type checker, so a wrong value passed unrefused would reach the document
- No kernel interprets rows, and no stub stands apart from its body
- Python names a builder from a `def` alone, and a body is checked against its declaration only where it is written
- C# and Rust need a body per builder
- Projection in the engine fails `keyed`, which needs object identity

References:
- Fields referring to a kind print the identity of a value a builder of that kind returned, so each compiler checks that a named thing exists
- References hold an identity independent of their target's construction, so a pair of apps can each name the other's process
- Resolver checks that each reference meets exactly one compatible target
- Process references print `{ "app": "app:<name>", "process": "<name>" }`
- `place` and `route` read a process reference that the `app` builder attaches to each process row outside what it prints
- Rows a writer passes hold neither their app nor their name, and a process name as text loses the compiler's check
- `Attach` of `processes` makes the `app` builder copy each row and attach its reference
- References are a `unique symbol` key in TypeScript, a `reference` slot of a `dict` subclass in Python, a `[JsonIgnore]` property in C#, and a field serde skips in Rust
- Each language's own JSON writer leaves its carrier out of the printed document
- Rows no `app` returned are refused at compile time in TypeScript, C#, and Rust and at run time in Python

Keyed values:
- `Key` of `env` makes the `app` builder print, for each value of `env`, the key of `settings` holding that same object
- `app` compares objects by `===`, `is`, `ReferenceEquals`, and `Rc::ptr_eq`
- Words a key holds (`secret()`) are a `String` object per call in TypeScript, typed `Distinct<word>`, which `tsc` refuses to compare to a word
- Where no key or more than one holds that object, `app` prints the value as passed, which the document refuses at its path
- `Key` of `database` prints the key of `needs` holding the PostgreSQL request passed the same way

## [04]-[DEFINITION_RUN]

Every definition is a module whose backend value its declaring package's runner writes as one document, and declaring needs no live protocol, since a declaration is plain data and passes no handle or callback:

| [INDEX] | [FILE]       | [BACKEND]                       | [STARTED_AS]                                                           |
| :-----: | :----------- | :------------------------------ | :--------------------------------------------------------------------- |
|  [01]   | `backend.ts` | Default export                  | `node --input-type=module --eval 'await import("zirbana/definition")'` |
|  [02]   | `backend.py` | One module-level `backend(...)` | `python3 -m zirbana.definition`                                        |
|  [03]   | `backend.cs` | Value of its one `Emit` call    | `dotnet backend.cs <command>`                                          |
|  [04]   | `backend.rs` | Value of its one `emit` call    | `cargo run --example backend -- <command>`                             |

- C# and Rust definitions a person starts start the engine that `Zirbana` holds or that crate `zirbana` fetches
- Engine starts every definition in its folder, the runtime found on `PATH`, with `ZIRBANA_OUTDIR` naming its run folder
- Engine starts a TypeScript or Python definition with its file as the last argument
- Engine starts a C# definition as `dotnet backend.cs` and a Rust one as `cargo run --quiet --example backend`
- `Emit` and `zirbana::emit` write both files into that folder where `ZIRBANA_OUTDIR` names one, and exit 0
- Started by a person, with no `ZIRBANA_OUTDIR`, each starts the engine with its program's arguments and returns its status, so one path runs every definition
- Scripts of npm and `uv run` each put that runtime first on `PATH`
- Runner is a file of the declaring package, which each runtime resolves from the consumer's environment as the definition resolves `zirbana`
- Eval imports the runner `ZIRBANA_RUNNER` names before `zirbana/definition`, and npm's `bin` launcher names its own copy's there
- Launcher's runner lets `npx`, `pnpm dlx`, and a folder with no `node_modules` above it run a definition
- Eval form runs alike in Node, Bun, and Deno, where a preload does not
- Engine removes `NODE_OPTIONS` for Node, which can turn type stripping off
- Engine removes `PYTHONSAFEPATH`, which takes the definition's folder off the module path, for Python
- Engine removes `PYTHONINSPECT`, which prints the runner's own `SystemExit` after a failing definition's traceback, for Python
- Node's warnings, the one a `package.json` with no `type` draws included, reach stderr as `node backend.ts` prints them
- Backend of a Python definition is its one module-level value `backend(...)` returned, under any name, and the definition calls no `emit`
- Python runner refuses a file holding no backend or more than one, naming what it found
- Python writers write no call a TypeScript writer does not, whose default export is a value the runner reads
- Dagster and Airflow find what a Python file declares by type among its module-level values
- Folders holding more than one of `backend.ts`, `backend.py`, `backend.cs`, and `backend.rs` are refused, naming each
- No variable of `npx` or `uv run` names the writer's language, and the folder is what a writer edits

C#:
- C# definitions are one-file programs opening `#!/usr/bin/env dotnet`, then `#:package Zirbana@<version>`
- .NET 11 warns CA2266 at a file-based entry point that opens with no `#!`
- `#:include <file>` takes an app's value from a file beside its app's code, which .NET 11's file-based programs compile with the definition

Rust:
- `backend.rs` at the repository root is the example `backend` of the root package, `[[example]] name = "backend" path = "backend.rs"` in its manifest
- `zirbana` is a development dependency of that package, which an example reaches and a binary does not, so no production build takes it
- Cargo 1.100.1 refuses a single-file package without `-Zscript`, which stable Cargo refuses, so the definition is a target of the root manifest
- `#[path = "apps/<app>/app.rs"] mod <app>;` takes an app's value from a module beside its app's code
- Rust's `zirbana` fetches its pinned engine release at first use, since crates.io holds no binary and Cargo puts no dependency's binary on `PATH`

Files:
- Engine creates a folder for each run and names it in `ZIRBANA_OUTDIR`
- Runner creates `document.json` and `written.json` in that folder, each once and exclusively
- `written.json` maps each record's path in the document to the file and line of the writer's source where its builder was called
- Engine reads both after the definition exits 0 and neither after any other status
- Run exiting 0 with its map absent or undecodable fails with status 78, naming the definition and its map of records' sites
- Run folder goes, with whatever the definition wrote into it, once the run ends, a definition killed after writing included
- Run folders are named `zirbana-<pid>-`, and each run first removes those of its user whose engine no longer runs, so an interrupted run's folder goes at the next
- Folders hold in Node, Bun, Deno, and Python with nothing to drain while the engine waits
- No descriptor in a folder is one a spawn on another thread inherits, and a pipe or a socket needs the engine to read while it waits
- Descriptors past 2 failed in Deno and stayed open across another thread's spawn
- Folders cost Node's and Deno's permission models a write grant for one folder

Each runner of TypeScript and Python:
- Imports the definition as a module, so `import.meta.main` is false and `__name__` is the file's stem, and writes no bytecode beside it
- Runs a Python file from its source as a module of its stem in `sys.modules`, so no package or bytecode of that name stands in for it
- Keeps that `sys.modules` entry, which a pickle of a class needs
- Finds its backend among module-level values, a lazy import's included, each read by `getattr`
- Refuses a backend JSON cannot hold before writing either file
- Reports a throw while the definition evaluates after stdout and stderr drain, stdout flushed first, and ends with status 1
- Node's runner waits until no stream handle holds a pending write, the definition's own handle on descriptor 2 included
- It then writes its report to descriptor 2 and exits
- Throws after the definition evaluated keep the run's status, and timers or handles the definition leaves hold no run open
- Rejection the definition leaves unhandled is reported and fails the run with status 1, as plain Node ends on one
- Reports it in Python as `python backend.py` does, through `sys.excepthook` from the writer's first frame
- Reports it in Node as `console.error` prints the error
- Node drops pending pipe writes on `process.exit` and on an uncaught throw, and its own report of one stops at 64 KiB on a macOS pipe

Positions of records:
- TypeScript kernel's position of a record is the first frame outside the declaring package whose file is a path
- Frames of `new Function`, `eval`, or a `vm` context name no file and are skipped
- Kernel holds each record's stack behind a function, and the runner reads its frames under one swap of `Error.prepareStackTrace`
- Writers' logs of a record format no stack
- Tail calls drop the builder's frame in Bun, so a fixed index names the wrong frame there, and Pulumi's Node SDK takes the first user frame
- Python's kernel holds each record as a `dict` subclass with its site, the first frame outside the package whose file is a path
- Process row's site is the line where its `app(` call starts, since a `dict` literal holds no site of its own
- Python's `keyed` copies a builder's record with `copy.copy`, keeping its type and site
- C# builders take `[CallerFilePath]` and `[CallerLineNumber]` parameters, which the compiler fills with each call's file and line
- Rust builders are `#[track_caller]`, and the kernel keeps `Location::caller()` of each record, its file relative to the package root

Exit statuses tell failures of a definition apart, and the definition's own stdout reaches the engine's stderr:

| [INDEX] | [STATUS] | [MEANS]                                                                  |
| :-----: | :------: | :----------------------------------------------------------------------- |
|  [01]   |    66    | Folder holds no definition                                               |
|  [02]   |    77    | Definition cannot be read                                                |
|  [03]   |    74    | Folder in the definition's place                                         |
|  [04]   |    69    | Runtime cannot start, named                                              |
|  [05]   |    78    | More than one definition, a definition that fails, or no document or map |
|  [06]   |    65    | Document refused                                                         |

## [05]-[ATTACH]

Each kernel's fixture client starts `zirbana session attach` as a child and speaks JSON-RPC 2.0 with it over its standard input and output, one message per line, its first line answering its hold:

| [INDEX] | [METHOD]  | [PARAMS]                                             | [ANSWER]                                                   |
| :-----: | :-------- | :--------------------------------------------------- | :--------------------------------------------------------- |
|  [01]   | `fixture` | `{ "request": <document form>, "instance": <word> }` | `{ "handle": <n>, "values": { "<PROPERTY>": "<value>" } }` |
|  [02]   | `release` | `{ "handle": <n> }`                                  | `null`, at the end of the fixture's scope                  |

- Attach records are types of `document` deriving `serde` and `JsonSchema`, since each holds a document `Request` or a `Property`
- `xtask` takes `subschema_for` of each attach record and then `root_schema_for::<Document>()` of the same `SchemaGenerator`
- Description then holds the attach records beside the document's shapes, sharing `Request` with them
- Each writer writes its language's types of the attach records, so no kernel holds a hand-written check of an answer
- Kernels pair `fixture` with its answer and `release` with `null`, since that pairing is the fixture client's own logic
- `instance` is `shared` or `own`, `shared` where absent
- Params that fail to decode are answered `-32602` with the path of the refusal from the params, as `request.postgres.bogus`
