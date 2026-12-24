# [DEFINITION]

One executable project produces a versioned document and source positions. Resolution binds its app requests to services in one environment. The generated app interface follows the requests.

Write `backend.ts` or `backend.py`, or construct a document with the Rust library. The [product shape](../SHAPE.md) shows the current builders. [Zirbana.Engine](../../sdks/dotnet/Zirbana.Engine/) runs the engine from .NET. Discovering and evaluating C# and Rust definition files remains [roadmap work](../ROADMAP.md).

## [01]-[EVALUATION]

| [INDEX] | [LANGUAGE] | [PROJECT_VALUE]      | [SOURCE_POSITION]   |
| :-----: | :--------- | :------------------- | :------------------ |
|  [01]   | TypeScript | Default export       | V8 call site        |
|  [02]   | Python     | `project` value      | Python caller frame |
|  [03]   | C#         | File-based app value | Caller attributes   |
|  [04]   | Rust       | Named Cargo target   | Tracked caller      |

Projects compose ordinary modules under one entry point. Discovery reports every candidate when the directory supplies competing entry points. Each host runs in the project directory with its toolchain and writes a document and source positions to the supplied output directory. Compiler errors and user logs stay separate from the document. Container-only and daemon-only definitions use the same entry point.

Rust publishes one JSON Schema. Schema annotations describe builder names, positional arguments and variants. Builders preserve omission, empty collections and null wherever the schema distinguishes them. Constant defaults belong to the model. Platform and supplier defaults belong to resolution. Definition identity excludes diagnostic positions and host-specific absolute paths.

## [02]-[IDENTITY]

- Apps, environments, machines and named resources have typed logical addresses. An unnamed request takes its app and key
- Name shared resources and agree on interface and options at one address. Services can serve distinct addresses
- Record native ID and ownership receipt per address. Display names and output hostnames can change independently
- Move recorded identity and references with an alias. Report both declarations on a conflict or simultaneous claim on the former address
- Preserve request addresses and app names across supplier moves. Apply release rules to end access and retain data on removal

Names follow the shared model's DNS label grammar. Resolution derives supplier names within the selected API's rules and detects collisions after normalization and truncation. App keys follow the identifier and environment variable rules of every generated language. Checks include collisions after conversion, including keys whose properties become the same variable.

## [03]-[REFERENCES]

References name producer addresses and typed outputs. Consumers wait for producer results. Resolution orders references and reports cycles with source positions. Plans retain expressions and expected types for unresolved outputs. Interpolation preserves identity and sensitivity in each language.

- Resolve process addresses for the caller's host, remote machine or cluster
- External outputs name the project, environment and recorded revision. Retaining the dependency prevents disposal while a consumer uses it
- Use public outputs in builds. Resolve secret outputs at runtime, including text expressions that interpolate them
- Grant only declared access. Queue senders, receivers and database readers receive distinct credentials

## [04]-[DIAGNOSTICS]

| [INDEX] | [STAGE]    | [REPORTS]                                               |
| :-----: | :--------- | :------------------------------------------------------ |
|  [01]   | Evaluation | Entry point and language error with source output       |
|  [02]   | Decode     | First malformed value with its path and source position |
|  [03]   | Compile    | Independent declaration faults with related positions   |
|  [04]   | Resolve    | Missing references, unsupported options and collisions  |
|  [05]   | Observe    | Supplier, account, operation and incomplete evidence    |

Supplier errors retain their request identity. Unknown observations block conclusions that depend on them. Text, JSON, automation clients and MCP report the same logical address and outcome. An operator request identifying more than one target reports the candidates.

## [05]-[APP_ACCESS]

Each kind publishes its connection properties with their types and meaning. Variables are named from the app key and property in upper snake case. Explicit `env` entries keep their spelling. Replacing a runtime value updates the processes that consume it. App code can read values directly or through the generated interface. In a Python package named `shop`, import a reader with `from shop.app_resources import get_db`.

| [INDEX] | [LANGUAGE] | [GENERATED_FILE]            | [LOCATION]             |
| :-----: | :--------- | :-------------------------- | :--------------------- |
|  [01]   | TypeScript | `zirbana/resources.ts`      | Compiler root          |
|  [02]   | Python     | `app_resources/__init__.py` | Importable app package |
|  [03]   | C#         | `zirbana/Zirbana.g.cs`      | Compile items of app   |
|  [04]   | Rust       | `resources/mod.rs`          | Relative to crate root |

Generation follows the app's compiler configuration, including inherited projects and workspaces. It leaves app-owned files alone. Reading a single resource reports the missing or malformed fields of that resource. Loading all resources collects every such fault.

- TypeScript uses `getDb()` and Python uses `get_db()`. Both expose `resources()` to load the full set
- Rust uses `resources::DB.read()?` or `resources::RESOURCES.read()?`. Use `read_from` to supply another source
- C# uses `Resources.Db.Read()` or `Resources.Load()`. Pass a lookup to read values from application configuration

Rust and C# apps that depend on [zirbana-resources](../../crates/definition/resources/) or [Zirbana](../../sdks/dotnet/Zirbana/) use those shared types. Other apps receive self-contained readers. TypeScript hides connection credentials in default JSON and Node inspection output. Python excludes them from generated representations. Drivers receive the actual values. Custom serializers can expose them.

Builds receive the interface without environment values. File apps expose public settings through the file server at runtime. A binding that would publish credentials fails before any file or image is published.
