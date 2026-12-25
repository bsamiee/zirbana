# [ZIRBANA_ENGINE]

`Zirbana.Engine` handles the jobs of a [Zirbana](https://github.com/bsamiee/zirbana) backend in .NET, gives tests a real PostgreSQL database and runs `zirbana` commands from a program. Zirbana runs a company's apps and their services from one definition, on a laptop and on Linux machines.

```sh
dotnet add package Zirbana.Engine
```

- .NET 11 or later, on Linux (x64, arm64) or a Mac with Apple silicon
- Docker for tests. [Without one](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#06-docker), Zirbana installs it
- [Engine](#04-engine), a native program which the package contains
- Definition in `backend.ts` or `backend.py`, whose [npm](https://github.com/bsamiee/zirbana/blob/main/sdks/typescript/zirbana/README.md) or [PyPI](https://github.com/bsamiee/zirbana/blob/main/sdks/python/zirbana/README.md) package has the `zirbana` command
- [`Zirbana`](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana/README.md), which comes with this package, for connections and `SendAsync`

No version is on NuGet before the first release. Until then, [reference a checkout](#041-checkout).

## [01]-[WORK]

`WorkAsync` runs a handler for each job of a queue the app receives, up to `Slots` at once. This `Program.cs` of a worker project handles the queue `receipts` of an app with the root namespace `Mail`:

```csharp
using System.Text.Json;
using Mail;
using Zirbana;

HostApplicationBuilder builder = Host.CreateApplicationBuilder(args);
builder.Services.AddSingleton<Engine>().AddHostedService<Receipts>();
await builder.Build().RunAsync();

internal sealed record Order(string Id);

internal sealed class Receipts(Engine engine, ILogger<Receipts> logger) : BackgroundService
{
    protected override Task ExecuteAsync(CancellationToken stopping) => engine.WorkAsync(
        Resources.Receipts.Read(),
        async (job, cancelled) =>
        {
            Order order = job.Payload.Deserialize<Order>()!;
            await Task.Delay(100, cancelled);
            logger.LogInformation("Mailed the receipt of {Order} for job {Job}", order.Id, job.Id);
        },
        new() { Slots = 10, Timeout = TimeSpan.FromMinutes(2) },
        stopping);
}
```

Jobs run at least once. When a worker dies after the mail left and before the database recorded it, the job runs again. `job.Id` is the same on every attempt, so pass it to an outside service as its idempotency key. [Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) covers retries and dead letters. C# has none of its steps, sleeps, waits, schedules and stream readers.

- Handlers that return nothing complete their job. An exception repeats it after a wait, with the error as its reason
- Return `Outcome.Retry(delay)` to choose the wait, or `Outcome.Failed(reason)` to keep the job as a dead letter without another attempt
- Handlers that can return one of these return `Outcome.Completed` for a job that is done
- `cancelled` fires when the `Timeout` passed, a shutdown ran out of time or another worker took the job. The job runs again, even if the handler completes
- State a `Timeout`. Without one, a handler that hangs keeps its slot forever
- When `stopping` is cancelled, running handlers have 8 seconds to finish, which `GracePeriod` changes. `WorkAsync` then returns
- Hosts wait 30 seconds for that. For a longer `GracePeriod`, raise `HostOptions.ShutdownTimeout` with it
- `WorkAsync` throws `EngineException` when the database refuses it or its engine ends, which stops the host. Its container then starts again
- Failed attempts are written to standard error. Set `Failed` to call your logger. If `Failed` throws, the worker ends
- Add the `ActivitySource` named `Zirbana` to OpenTelemetry for one span per attempt, in the trace of the sender

## [02]-[TEST]

`FixtureAsync` creates a PostgreSQL database for one scope and deletes it at the end of the scope. It works in every test runner. The app references `Zirbana`, and the test project the app and `Zirbana.Engine`.

```csharp
using Npgsql;
using Shop;
using Zirbana;

await using Fixture db = await new Engine().FixtureAsync(Resources.Db);
await using NpgsqlDataSource source = NpgsqlDataSource.Create(db.Connection.PoolConnectionString);
await using NpgsqlCommand command = source.CreateCommand("SELECT count(*) FROM orders");
Console.WriteLine(await command.ExecuteScalarAsync());
```

The database has the tables, extensions and settings of `Resources.Db`. Without an app, state the request yourself:

```csharp
using Zirbana;

Resource<RelationalDatabaseConnection> search = new("tests", "ZIRBANA_DB", RelationalDatabaseConnection.Read, """{"postgres":{"extensions":["pg_trgm"]}}""");
await using Fixture db = await new Engine().FixtureAsync(search);
Console.WriteLine(db.Connection.Database);
```

Fixtures of one test process share a server, each with its own database. The server holds its data in memory with `fsync` off, so no fixture can test a crash. [Development](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#05-fixtures) lists what a fixture contains.

- Fixtures hold no rows and no queue, so `SendAsync` fails in them. Run such a test under `zirbana exec app:shop -- <command>`
- `dedicated: true` starts a server for one fixture, to count connections or change logins
- `EngineException` holds the reason of the engine when it refuses a fixture
- `Variables` holds the connection under the names the app reads. Pass it to `AddInMemoryCollection` or a child process to test the whole app
- Tests find the project from their output folder, once `zirbana generate` ran there. Elsewhere, set `Directory` of the `Engine`

## [03]-[OPERATE]

`Engine` runs any [command](https://github.com/bsamiee/zirbana/blob/main/cli/README.md) from a program.

```csharp
using System.Diagnostics;
using System.Text.Json;
using Zirbana;

Engine engine = new() { Directory = "/srv/studio" };
ProcessTextOutput plan = await engine.RunAsync(["plan", "production", "--json"]);
if (plan.ExitStatus.ExitCode != 0) throw new InvalidOperationException(plan.StandardError);
using JsonDocument document = JsonDocument.Parse(plan.StandardOutput);
Console.WriteLine(document.RootElement);
```

- `RunAsync` returns both output streams and the [exit status](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#03-results), also of a command that failed
- When its token is cancelled, `RunAsync` asks the engine to stop, waits until it has and throws with what it wrote to standard error
- Repeat an `apply` that was stopped. It [continues with what is missing](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#041-apply_stopped)
- `Command` returns a `ProcessStartInfo`, for `logs --follow` and commands that need a terminal. Start it with `Process.Start`
- `Environment` adds variables to those of the program

## [04]-[ENGINE]

`WorkAsync`, `FixtureAsync`, `RunAsync` and `Command` all start the engine. They take the first of these:
1. `Executable` of the `Engine`, as a path or a name on `PATH`
2. `zirbana` from the package, among the native files of the app
3. `zirbana` beside the app

Without one, they throw `FileNotFoundException`.

- `dotnet build` copies the engine of the build computer alone. Deploy the output of `dotnet publish`, with that of each platform or of its `--runtime`
- NuGet makes the engine executable for its owner alone. In a Dockerfile of your own with another `USER`, copy the app with `COPY --chmod=a+rX`

Package and engine have one version. The engine refuses a definition of another version, and a worker when the protocol between the two differs. A worker runs the engine in its own image, so update this package together with the npm or PyPI package of the definition.

### [04.1]-[CHECKOUT]

Add a `ProjectReference` to `sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj`. It contains no engine, so [build one](https://github.com/bsamiee/zirbana/blob/main/README.md#02-run) and state its path, as in `new Engine { Executable = "/path/to/zirbana/target/debug/zirbana" }`.

Images hold neither a project outside your own folder nor that engine. Run a worker on your computer instead, with `zirbana exec app:mail -- dotnet run --project Mail`.
