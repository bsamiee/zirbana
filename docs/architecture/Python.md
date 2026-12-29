# [PYTHON]

Each [Python SDK][sdk] wheel includes the native engine and the Python modules that call it. Backend definitions import builders from `zirbana`. Apps import their generated readers and open connections with their own drivers.

Use [Python](../python/Python.md) for language and runtime behavior and [functional Python](../functional/Python.md) for decisions, results and effects.

## [01]-[DISTRIBUTION]

As a member of the [uv workspace](../../pyproject.toml), the SDK uses the workspace lockfile for development. Declare the Python requirement, runtime dependencies, optional extras, development group and Maturin build settings in the [SDK manifest][manifest].

- Maturin takes Python sources from `python/zirbana/` and the `zirbana` executable from the [CLI target][cli]
- Maturin reads the version from Cargo. Changes to Rust sources can change the wheel even when the Python files stay the same
- Keep the package's `py.typed` marker with the modules so type checkers can use their annotations
- Install the `postgres` extra for sends, signals and worker transactions. Keep Psycopg imports lazy in [jobs.py][jobs]
- Development installs include the binary distribution of Psycopg. The SDK itself requires no database driver

When adding build inputs, include them in the manifest's `tool.uv.cache-keys`. An editable install exposes Python edits directly. An edit to the engine needs a new executable.

See the [distribution guide](../ARCHITECTURE.md#041-distributions) for wheel targets and the [build design](../design/builds.md) for the contents of an app image.

## [02]-[IMPORTS]

Give each operation one public module. Clients import the names they use from its installed path.

| [INDEX] | [MODULE]             | [CALLER]                                                   |
| :-----: | :------------------- | :--------------------------------------------------------- |
|  [01]   | `zirbana`            | Definition using `app`, `backend` and other builders       |
|  [02]   | `zirbana.aws`        | Definition selecting AWS resources with `ec2` or `s3`      |
|  [03]   | `zirbana.evaluation` | Engine loading a definition, fixture serializing a request |
|  [04]   | `zirbana.operations` | Program selecting an operation and naming its types        |
|  [05]   | `zirbana.engine`     | Program running commands or invoking typed operations      |
|  [06]   | `zirbana.jobs`       | App sending messages or running a handler                  |
|  [07]   | `zirbana.testing`    | Caller leasing a PostgreSQL database                       |

Python runs the generated [package initializer][builders] before importing a submodule. The initializer defines builders and exports the record types their arguments use. Keep engine discovery, database access and worker startup out of the initializer.

Provider modules such as [aws.py][aws] define builders for one supplier. The schema tag determines the qualified name of each builder, such as `aws.ec2`.

- Use absolute imports within the distribution. On a name collision, qualify the name with its module
- Keep internal modules private by [name](../quality/Naming.md). Use the public import path for record types exported from `_records.py`
- List [public names](../quality/FileOrganization.md) in `__all__`. Python still allows explicit imports of unlisted names
- Keep errors with the operation that raises them. Publish the fields callers need for [recovery](../quality/API.md#02-outcomes)

## [03]-[SDK_GENERATION]

Rust contracts supply the fields and operations that the [SDK generator][generator] writes to Python modules. Change a field or operation in its Rust definition. For a Python naming or representation error that affects a whole class of inputs, correct the rule in the renderer.

### [03.1]-[DEFINITIONS]

Start with the [project model][project] for the document structure. [Builder annotations][annotations] specify a declaration's positional parameters, references and addressable children. The [Python renderer][python] uses both sources to generate the initializer, provider modules and record definitions.

- Builders map Python parameters to document keys. For example, `aws.rds` writes `security_groups` as `securityGroups`
- Nested `TypedDict` records keep their wire keys. Use `securityGroups` directly in `aws.Launch`
- [Sequence arguments][lists] require indexing and membership tests for arbitrary objects. This lets a type checker reject a lone string
- [Declaration construction][values] keeps the supplied fields, references, children and call site. It omits options whose value is `None`

After [selecting the definition][definition], the engine starts `python3 -m zirbana.evaluation`. The [evaluator][evaluation] runs the chosen file as a module and reads `project`. Keep its output files separate from any text the definition prints.

- `document.json` holds the serialized backend. An owned declaration expands in place and a reference names its target
- `positions.json` relates document paths to files and lines. The evaluator combines the caller's instruction position with the syntax of the call
- When a computed value lacks a source position, use the nearest enclosing position for diagnostics

Wrapping a builder can make diagnostics point to the wrapper instead of the definition. Preserve the author's call site when changing how builders record positions. [Definition evaluation](../design/definition.md#01-evaluation) explains what the engine decodes and compiles.

### [03.2]-[OPERATIONS]

Each entry in the [operation registry][requests] specifies a request name, argument type and result type. The [renderer][operations] uses the input and output schemas to generate [operations.py][models]. Given an `Operation[Input, Output]`, [`Engine.invoke`][engine] accepts an `Input` and returns an `OperationResult[Output]` when awaited. Keep progress events and failures in the same generated contract.

Worker messages follow a separate [protocol][protocol]. The generator writes its identifier to `_protocol.py`. Update the Rust protocol and the Python exchange together when message shapes change. Definition compatibility and worker compatibility have separate rules.

## [04]-[APP_READERS]

[App generation](../design/definition.md#06-app_access) writes `app_resources/__init__.py` for one app. [Discovery][location] uses the app's packaging settings and source layout. A package named `shop` can use `from shop.app_resources import get_db`. A script beside `app_resources` can use `from app_resources import get_db`. An installed app that lists packages explicitly in `tool.setuptools.packages` must include the generated subpackage.

For each app, the [reader generator][readers] combines its variables with the [Python decoder][decoder]. It uses a fixture app to generate the SDK's [database.py][database] the same way. Changes to connection decoding belong in the shared decoder.

- Readers take a mapping by position or read the environment at the call
- `get_db()` reads one resource. `resources()` reads the whole app. Each call reports its missing and malformed values together in a `LookupError`
- [Named queries][queries] return SQL and parameters for a Psycopg `RawCursor`. The app chooses the connection and transaction
- Fixture descriptors give `fixture` both a request and the reader that converts the lease's values to the app's connection type

### [04.1]-[MESSAGES]

Queue and stream readers use only the standard library. For a server app, the generator writes a generic dataclass for each connection role. The [message schema][messages] supplies the payload type, which defaults to `object` when the declaration omits it. A [static site](../design/definition.md#061-static_files) gets only the public fields.

Apps import [`zirbana.jobs`][jobs] to send or handle messages. Its protocols accept generated records by structure. Pass a sender to `send`, a receiver to `work` or a private queue to either operation. Streams support `send` and `subscribe`.

For example, when `inbox` receives the named queue `receipts`, both `get_inbox()` and `resources().inbox` return a [`QueueReceiver[ReceiptsMessage]`](../python/Python.md#034-annotations). The app can read connection fields such as `tls` and pass the same record to `work` with a handler taking `Job[ReceiptsMessage]`. Stored messages can still differ from the current schema.

## [05]-[PROCESS_OWNERS]

[`Engine`][engine] resolves the executable from the installed distribution unless the caller supplies one. It passes the working directory and environment to each child and puts the current Python executable's directory first on the child's search path.

| [INDEX] | [ENTRY]                | [OWNER]                                                 |
| :-----: | :--------------------- | :------------------------------------------------------ |
|  [01]   | `start`, `start_async` | Caller takes the child and its streams                  |
|  [02]   | `run`                  | SDK collects bytes and status for a single command      |
|  [03]   | `invoke`               | SDK sends one request and reads a result and progress   |
|  [04]   | [`fixture`][fixture]   | Context manager leases and releases one database        |
|  [05]   | `work`, `subscribe`    | Worker owns the engine process and active handler tasks |

[`fixture`][fixture] runs synchronously. It can reuse a session after release. An exception that escapes the scope ends the session. Keep driver connections inside the lease. [Fixture lifetime](../design/development.md#05-fixtures) describes what the engine shares and reclaims.

[`work` and `subscribe`][jobs] dispatch deliveries to Python handlers. The Rust worker manages leases, attempts and recorded steps. Keep [shutdown handling][termination] at the process boundary and [replay decisions](../design/jobs-and-streams.md#05-workflows) with the workflow.

For an `ask` request, the SDK sends `decoded` only after it decodes the final result. Opening a step leaves the operation pending. If decoding fails while the attempt is active, the SDK sends `failed`. Both messages include the delivery ID and the original request number.

[sdk]: ../../sdks/python/zirbana/README.md
[manifest]: ../../sdks/python/zirbana/pyproject.toml
[cli]: ../../cli/Cargo.toml
[builders]: ../../sdks/python/zirbana/python/zirbana/__init__.py
[aws]: ../../sdks/python/zirbana/python/zirbana/aws.py
[lists]: ../../sdks/python/zirbana/python/zirbana/_lists.py
[values]: ../../sdks/python/zirbana/python/zirbana/_values.py
[evaluation]: ../../sdks/python/zirbana/python/zirbana/evaluation.py
[models]: ../../sdks/python/zirbana/python/zirbana/operations.py
[engine]: ../../sdks/python/zirbana/python/zirbana/engine.py
[database]: ../../sdks/python/zirbana/python/zirbana/database.py
[fixture]: ../../sdks/python/zirbana/python/zirbana/testing.py
[jobs]: ../../sdks/python/zirbana/python/zirbana/jobs.py
[termination]: ../../sdks/python/zirbana/python/zirbana/_termination.py
[generator]: ../../xtask/sdks.rs
[project]: ../../crates/definition/project/README.md
[annotations]: ../../crates/definition/bindings/README.md#02-annotations
[python]: ../../crates/definition/bindings/python.rs
[definition]: ../../crates/infrastructure/deployment/definition.rs
[requests]: ../../crates/infrastructure/deployment/requests.rs
[operations]: ../../crates/definition/bindings/operations/scripting.rs
[protocol]: ../../crates/messaging/jobs/bindings.rs
[location]: ../../crates/definition/configuration/discovery/python.rs
[readers]: ../../crates/definition/configuration/python.rs
[decoder]: ../../crates/definition/configuration/python/reading.py
[messages]: ../../crates/definition/configuration/README.md#04-messages
[queries]: ../../crates/definition/configuration/python/queries.rs
