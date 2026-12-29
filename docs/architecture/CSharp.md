# [CSHARP]

C# apps read their configuration, exchange jobs and call the engine. Teams write the [backend definition](../design/definition.md) in TypeScript or Python.

## [01]-[ASSEMBLIES]

Choose the dependency by the work the caller owns.

| [INDEX] | [CALLER]                      | [REFERENCE]      | [ENTRY]                                        |
| :-----: | :---------------------------- | :--------------- | :--------------------------------------------- |
|  [01]   | App reading its own settings  | None required    | Generated `Resources`                          |
|  [02]   | Library sharing connections   | `Zirbana`        | `Resource<T>` and connection records           |
|  [03]   | App sending in a transaction  | `Zirbana`        | `SendAsync` and `SignalAsync`                  |
|  [04]   | Queue worker or stream reader | `Zirbana.Engine` | `Engine.WorkAsync` and `Engine.SubscribeAsync` |
|  [05]   | Test leasing a database       | `Zirbana.Engine` | `Engine.FixtureAsync`                          |
|  [06]   | Program operating a backend   | `Zirbana.Engine` | `Engine.InvokeAsync` and `Requests`            |

[`Zirbana.Engine`](../../sdks/dotnet/Zirbana.Engine/README.md) depends on [`Zirbana`](../../sdks/dotnet/Zirbana/README.md). Both assemblies declare types in `Zirbana`. Import `Zirbana.Operations` for the operation catalog, requests and reports. Keep engine dependencies out of apps that only read connections or send jobs.

[MSBuild](../dotnet/MSBuild.md) explains how the reference in the app project selects shared or embedded connection types and how the executable reaches the output.

## [02]-[GENERATED_SOURCE]

### [02.1]-[SDK]

[`cargo xtask generate`][generation] writes C# declarations alongside the code that uses them. Change the contract at its source. Change the generator when only its C# representation needs to change.

| [INDEX] | [OUTPUT]           | [CONTRACT]                                  | [GENERATOR]                        |
| :-----: | :----------------- | :------------------------------------------ | :--------------------------------- |
|  [01]   | `Connections.g.cs` | [Connection fields][fields]                 | [Record declarations][connections] |
|  [02]   | `Operations.g.cs`  | [Requests][requests] and [results][results] | [Operation bindings][bindings]     |
|  [03]   | `Protocol.g.cs`    | [Worker messages][messages]                 | [Protocol identifier][generation]  |

[fields]: ../../crates/definition/project/resource/connection.rs
[connections]: ../../crates/definition/configuration/csharp.rs
[requests]: ../../crates/infrastructure/deployment/requests.rs
[results]: ../../crates/infrastructure/deployment/requests/results.rs
[bindings]: ../../crates/definition/bindings/operations/dotnet.rs
[messages]: ../../crates/messaging/jobs/bindings.rs
[generation]: ../../xtask/sdks.rs

Each generated member of `Requests` pairs an operation's input and report types in `Operation<TInput, TOutput>`. Its constructor stays internal. Callers pass the member to `InvokeAsync`, so adding an operation to the registry needs no new method on `Engine`.

For workers, the identifier derives from the protocol schema. [`Worker.cs`][worker] sends it when opening the session. Change the C# readers and writers with the messages they handle. Generating the identifier alone leaves those unchanged.

### [02.2]-[APP]

[`zirbana generate`](../design/definition.md#06-app_access) writes `zirbana/Zirbana.g.cs` into the app project. For an app named `shop`, `Zirbana.ShopApp` contains `Resources` and `ResourceValues`. Change app names, setting keys and [message declarations](../../crates/definition/configuration/README.md#04-messages) in the backend definition.

For a server app with a library reference, the generator pairs each declared message type with its connection and includes the PostgreSQL request that `FixtureAsync` needs. Standalone readers omit both. For a static site, [field selection](../../crates/definition/configuration/variables.rs) excludes private fields. The generator embeds any record with fewer fields than its library counterpart even when the app references the library.

Change the lookup and decoding rules in [`Reading.cs`](../../crates/definition/configuration/csharp/Reading.cs). The library compiles that file directly. For a standalone reader the generator includes its declarations in the app namespace. Keep the mapping from a declared field to its parser in the [C# generator][connections].

## [03]-[OPERATIONS]

Keep the [public entry](../quality/API.md) with the implementation responsible for the work. `Engine` is a partial class. Each part implements a distinct exchange with the executable.

| [INDEX] | [SOURCE]                    | [OWNS]                                                                |
| :-----: | :-------------------------- | :-------------------------------------------------------------------- |
|  [01]   | [Engine.cs][engine]         | Executable lookup, command arguments, environment and captured output |
|  [02]   | [Operations.cs][operations] | Typed invocation, progress and JSON conversion                        |
|  [03]   | [Fixture.cs][fixture]       | Database request and transfer of the live session to `Fixture`        |
|  [04]   | [Worker.cs][worker]         | Queue and stream sessions, concurrent deliveries and shutdown         |

[engine]: ../../sdks/dotnet/Zirbana.Engine/Engine.cs
[operations]: ../../sdks/dotnet/Zirbana.Engine/Operations.cs
[fixture]: ../../sdks/dotnet/Zirbana.Engine/Fixture.cs
[worker]: ../../sdks/dotnet/Zirbana.Engine/Worker.cs

[`Job.cs`](../../sdks/dotnet/Zirbana.Engine/Job.cs) belongs to a delivery. `Job<TMessage>` exposes the payload and operations a handler can request. `JobAttempt` associates replies, cancellation and completion with that delivery. Put a new step operation here and keep transport for the whole session in the worker.

[`Jobs.cs`](../../sdks/dotnet/Zirbana/Jobs.cs) defines the sender extensions on queues and streams. They use an app's open `DbConnection`. [`InternalsVisibleTo`](../../sdks/dotnet/Zirbana/Zirbana.csproj) lets `Zirbana.Engine` reuse `Jobs.SelectAsync` for transactional steps without exposing the SQL operation to app code.

## [04]-[VISIBILITY]

Use [file organization](../quality/FileOrganization.md) for declaration order and [naming](../quality/Naming.md) for shared terms. In C#, group the operations a caller discovers through one `using` in the same namespace.

- Keep members `private` to their type. Use a `file` type for an implementation detail shared only within one file
- Use `internal` for code shared across files in the assembly, including serializer contexts and protocol messages
- Publish the types an app constructs, receives or matches. Limit construction when only an owner can supply valid state
- Keep extension members with the receiver's operation. Constrain the receiver to the capability required by that operation
- Use a delegate for one caller decision and an interface for related operations that callers implement together

Queues that only receive jobs implement `IJobReceiver`. `SendAsync` requires `IJobSender`. On `MessageConnection<TConnection, TMessage>` the constraint applies to `TConnection` and the payload type follows from `TMessage`. Keep both facts in the signature when adding an operation on typed messages.
