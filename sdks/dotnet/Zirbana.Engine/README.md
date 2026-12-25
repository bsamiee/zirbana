# [ZIRBANA_ENGINE]

`Zirbana.Engine` handles the jobs of a [Zirbana](https://github.com/bsamiee/zirbana) backend in .NET, gives tests a real PostgreSQL database and runs `zirbana` commands from a program. Zirbana runs a company's apps and their services from one definition, on a laptop and on Linux machines.

```sh
dotnet add package Zirbana.Engine
```

- .NET 11 or later, on Linux (x64, arm64) or a Mac with Apple silicon
- Docker for tests. [Without one](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#06-docker), Zirbana installs it

[`Zirbana`](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana/README.md) comes with this package. It reads connections and sends jobs. The definition is in [TypeScript](https://github.com/bsamiee/zirbana/blob/main/sdks/typescript/zirbana/README.md) or [Python](https://github.com/bsamiee/zirbana/blob/main/sdks/python/zirbana/README.md), whose package has the `zirbana` command.

No version is on NuGet before the first release. Until then, [reference a checkout](#041-checkout).

## [01]-[JOBS]

`WorkAsync` runs a handler for each job of a queue the app receives. This `Program.cs` of a worker project handles the queue `receipts` of an app with the root namespace `Mail`:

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

Jobs run at least once, and attempts of one job can overlap. `job.Id` is the same on every attempt, so pass it to an outside service as its idempotency key.

- Throw to repeat a job after a wait, and return `Outcome.Failed(reason)` to give up
- After 5 failed attempts, which can take only 15 seconds, a job is a dead letter. Set `Retry` to survive longer outages
- Queues delete their dead letters after 7 days, unless `retention` states otherwise
- State a `Timeout`. Without one, a handler that hangs keeps its job and slot forever
- Pass `cancelled` on. Handlers that ignore it run on beside the next attempt
- After SIGTERM, handlers have 8 seconds to finish, or the time in `GracePeriod`. Jobs that did not finish run again
- For a `GracePeriod` above 30 seconds, raise `HostOptions.ShutdownTimeout` with it
- `WorkAsync` throws when its database refuses it or its engine ends, which stops the host. Its container starts again
- Set `Failed` to call your logger for a failed attempt. The worker ends if `Failed` throws
- Add the `ActivitySource` named `Zirbana` to OpenTelemetry for one span per attempt

[Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) explains queues. This package has none of the workflows, schedules and streams described there.

## [02]-[TEST]

`FixtureAsync` creates a PostgreSQL database for one scope and deletes it at the end of the scope. The test project references the app and this package, and the app references `Zirbana`.

```csharp
using Npgsql;
using Shop;
using Zirbana;

await using Fixture db = await new Engine().FixtureAsync(Resources.Db);
await using NpgsqlDataSource source = NpgsqlDataSource.Create(db.Connection.PoolConnectionString);
await using NpgsqlCommand command = source.CreateCommand("SELECT count(*) FROM orders");
Console.WriteLine(await command.ExecuteScalarAsync());
```

This database has the tables, extensions and settings of `Resources.Db`. [Development](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#05-fixtures) lists what a fixture contains and what it cannot test.

- Fixtures hold no rows and no queue. Test jobs and other services under `zirbana exec app:shop -- <command>`
- `dedicated: true` starts a server for one fixture, to count connections or change logins
- `Variables` holds the connection under the names the app reads. Pass it to `AddInMemoryCollection` or a child process to test the whole app
- Tests find the project once `zirbana generate` ran there. Tests outside of it set `Directory` of the `Engine`

## [03]-[COMMANDS]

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

- `RunAsync` does not throw when a command fails, so look at its [exit status](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#03-results)
- `Command` returns a `ProcessStartInfo` for `Process.Start`, for `logs --follow` and commands that need a terminal

When you stop an `apply`, a part of its changes is made. [Repeat it](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#041-apply_stopped) for the rest.

## [04]-[ENGINE]

Commands, workers and fixtures run in the engine, a native program. The package contains it. `Executable` of an `Engine` names another one.

- Deploy the output of `dotnet publish`. `dotnet build` copies the engine of the build computer alone, which does not run on another platform
- In a Dockerfile of your own with another `USER`, copy the app with `COPY --chmod=a+rX`. NuGet lets only the owner run the engine

Update this package together with the npm or PyPI package of the definition. The engine refuses a definition of another version, and a worker whose protocol differs.

### [04.1]-[CHECKOUT]

Add a `ProjectReference` to `sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj`. It contains no engine, so [build one](https://github.com/bsamiee/zirbana/blob/main/README.md#02-run) and state its path, as in `new Engine { Executable = "/path/to/zirbana/target/debug/zirbana" }`.

Images hold neither a project outside your own folder nor that engine. Run a worker on your computer instead, with `zirbana exec app:mail -- dotnet run --project Mail`.
