# [TYPESCRIPT]

Authors of `backend.ts` construct declarations with the [TypeScript SDK][sdk]. Programs can use its engine, jobs and database fixtures independently of a definition module. Map each public import to the module that implements it.

## [01]-[ENTRY_POINTS]

During development, the [package manifest][manifest] maps each import to a source file. The [guestbook definition](../../examples/guestbook/backend.ts) uses the root entry and exports its own backend as the default.

| [INDEX] | [IMPORT]             | [MODULE]                    | [PURPOSE]                                            |
| :-----: | :------------------- | :-------------------------- | :--------------------------------------------------- |
|  [01]   | `zirbana`            | [definition.ts][definition] | Construct the backend and its declarations           |
|  [02]   | `zirbana/aws`        | [providers/aws.ts][aws]     | Construct AWS requests with `aws`                    |
|  [03]   | `zirbana/engine`     | [engine.ts][engine]         | Start commands and invoke typed operations           |
|  [04]   | `zirbana/operations` | [operations.ts][operations] | Name inputs, reports, progress and failures          |
|  [05]   | `zirbana/jobs`       | [jobs.ts][jobs]             | Send messages, run workers and subscribe to streams  |
|  [06]   | `zirbana/testing`    | [testing.ts][testing]       | Lease a PostgreSQL fixture for a scope               |
|  [07]   | `zirbana/evaluation` | [evaluation.ts][evaluation] | Evaluate a definition in a process the engine starts |

Pattern `./*` maps a provider name to `./providers/*.ts`. Exact entries like `./jobs` take precedence. Keep provider names distinct from these subpaths. Define the root builders directly in their entry so callers have one import for each operation.

Use the [file organization rules](../quality/FileOrganization.md) for local declarations and exports. Name each [public type](../quality/API.md) through the entry its callers use. For example, `zirbana/jobs` exposes `Transaction` and `CommitUnknownError` alongside the operations that use them. The [transaction module](../../sdks/typescript/zirbana/transaction.ts) keeps the SQL client adapters private to the package.

## [02]-[GENERATED_SOURCES]

Change generated declarations at their source. The [SDK generator](../../xtask/sdks.rs) selects the Rust inputs and output files for `cargo xtask generate`.

| [INDEX] | [CHANGE]                        | [SOURCE]                        | [OUTPUT]                      |
| :-----: | :------------------------------ | :------------------------------ | :---------------------------- |
|  [01]   | Definition or reference rule    | [Project model][project]        | Document schema               |
|  [02]   | Builder signature or conversion | [TypeScript bindings][builders] | `definition.ts`, `providers/` |
|  [03]   | Operation arguments or results  | [Request registry][requests]    | `operations.ts`               |
|  [04]   | Operation type in TypeScript    | [Operation renderer][scripting] | `operations.ts`               |
|  [05]   | Fixture connection and reader   | [Reader generator][readers]     | `database.ts`                 |
|  [06]   | Worker protocol identifier      | [Job bindings][protocol]        | `protocol.ts`                 |

### [02.1]-[DEFINITIONS]

[Builder annotations](../../crates/definition/bindings/README.md) identify positional arguments, children, references and fields whose types depend on the caller. Each builder sends a description of those choices and the arguments to `build` in [values.ts][values]. Put shared conversions there, such as assigning addresses to child processes.

`build` stores the call site and reference on the result under a nonenumerable symbol. Object spread drops this metadata and changes the [identity](../javascript/JavaScript.md#03-objects_and_keys) the evaluator uses to resolve a reference. Pass each declaration intact to another builder.

[Evaluation][evaluation] loads the user's module and writes the document and source positions for Rust. Only this entry starts evaluation on import. Keep imports from a definition free of process startup. The [definition design](../design/definition.md) describes decoding, compilation and compatibility.

### [02.2]-[APP_READERS]

`zirbana generate` writes a reader for the selected app. It uses the same [reader generator][readers] as the SDK's fixture database, with that app's settings, connections and message types. The [query generator](../../crates/definition/configuration/typescript/queries.rs) adds functions for named SQL statements.

Keep the reader import local to the app. Use the [compiler reference](../typescript/TypeScript.md#053-app_discovery) for folder selection and [app access](../design/definition.md#06-app_access) for the reader's path and lifetime. A plain server reader needs no SDK dependency. A typed message refers to `zirbana/jobs`, and a typed query uses `postgres`.

## [03]-[PROCESS_OWNERS]

Choose the entry that owns the lifetime a caller needs.

- `Engine.start` returns the child to the caller. `Engine.run` collects command output and returns its status
- `Engine.invoke` takes a typed [`Invocation`][engine], delivers progress in order and returns the operation result
- `work` and `subscribe` own worker sessions. Each handler receives the signal for its attempt
- `fixture` shares a session by `Engine` instance. Each returned database has its own asynchronous release

[Exchange](../../sdks/typescript/zirbana/exchange.ts) reads and writes messages for workers and fixtures. Each [fixture session][testing] matches replies by JSON-RPC ID. Each [worker][jobs] matches replies by delivery and request. Use [JavaScript](../javascript/JavaScript.md#07-promises_and_cancellation) for the timing of worker acknowledgments and [functional TypeScript](../functional/TypeScript.md) for decisions a caller makes from each reply.

## [04]-[DISTRIBUTION]

Declare dependencies in the package that imports them. The SDK uses the [pnpm workspace catalog](../../pnpm-workspace.yaml) for development tools and marks `@opentelemetry/api` and `@types/node` as optional peers.

Within the SDK, `#engine` resolves through `imports`. The package uses `zirbana/package.json` to read its own manifest. Keep the development and distribution mappings together in [package.json][manifest].

| [INDEX] | [SPECIFIER]    | [CHECKOUT]           | [PACKED]                  |
| :-----: | :------------- | :------------------- | :------------------------ |
|  [01]   | `zirbana`      | `./definition.ts`    | `./dist/definition.js`    |
|  [02]   | `zirbana/jobs` | `./jobs.ts`          | `./dist/jobs.js`          |
|  [03]   | `zirbana/aws`  | `./providers/aws.ts` | `./dist/providers/aws.js` |
|  [04]   | `#engine`      | `./engine.ts`        | `./dist/engine.js`        |

`prepack` runs the compiler to write JavaScript and declarations under `dist/`. Keep internal modules in the `files` list so consumers can resolve references from public declarations. During packing, `publishConfig` redirects `imports` and `exports` to the compiled modules and sets `bin` to [the launcher](../../sdks/typescript/zirbana/launcher.ts) at `dist/launcher.js`. Keep `evaluation` in `sideEffects` because importing it starts the evaluator.

`Engine` supplies the launcher with the executable and the evaluator location. SDK callers can pass `executable` to the constructor. By default, an unversioned checkout uses `zirbana` on `PATH` and a versioned package resolves the optional engine package for the current operating system and architecture. Each [platform manifest](../../sdks/typescript/cli-linux-x64/package.json) identifies its executable and target. See [installation][sdk] for the packages an app needs.

[sdk]: ../../sdks/typescript/zirbana/README.md
[manifest]: ../../sdks/typescript/zirbana/package.json
[definition]: ../../sdks/typescript/zirbana/definition.ts
[aws]: ../../sdks/typescript/zirbana/providers/aws.ts
[engine]: ../../sdks/typescript/zirbana/engine.ts
[operations]: ../../sdks/typescript/zirbana/operations.ts
[jobs]: ../../sdks/typescript/zirbana/jobs.ts
[testing]: ../../sdks/typescript/zirbana/testing.ts
[evaluation]: ../../sdks/typescript/zirbana/evaluation.ts
[values]: ../../sdks/typescript/zirbana/values.ts
[project]: ../../crates/definition/project/README.md
[builders]: ../../crates/definition/bindings/typescript.rs
[requests]: ../../crates/infrastructure/deployment/requests.rs
[scripting]: ../../crates/definition/bindings/operations/scripting.rs
[readers]: ../../crates/definition/configuration/typescript.rs
[protocol]: ../../crates/messaging/jobs/bindings.rs
