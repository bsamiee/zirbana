# [ZIRBANA_ENGINE]

Run queue handlers, test against real databases and operate a backend from .NET 11 or later. The package holds the engine for macOS and Linux. Write the definition in `backend.ts` or `backend.py`. [Zirbana](../Zirbana/) comes with it and holds the connections and `SendAsync`.

To use a checkout, add a `ProjectReference` to `sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj`. Build `zirbana` from the [repository root](../../../README.md#02-run) and set `Executable` to the absolute path of `target/debug/zirbana`.

## [01]-[WORK]

Jobs run at least once. Write each handler so that it can run again for the same job, after a retry, a lost worker or an upgrade of the engine. `job.Id` is the same on every attempt, so use it to name an outside effect. [What repeats a job](../../../crates/messaging/jobs/README.md)

`WorkAsync` leases jobs of a queue the app receives and runs a handler for each. It returns once the token is cancelled and the drain ended, which is what a `BackgroundService` needs.

```csharp
using System.Text.Json;
using Mail;
using Zirbana;

internal sealed class Receipts(Engine engine, Mailer mailer) : BackgroundService
{
    protected override Task ExecuteAsync(CancellationToken stopping) => engine.WorkAsync(
        Resources.Receipts.Read(),
        async (job, cancelled) => await mailer.SendAsync(job.Payload.Deserialize<Order>()!, cancelled),
        new() { Slots = 10, Timeout = TimeSpan.FromMinutes(2) },
        stopping);
}
```

- Handlers that return complete their job. An exception requests a retry with backoff
- Return `Outcome.Retry(delay)` to choose the delay, or `Outcome.Failed(reason)` to keep a job as a dead letter without another attempt
- Dead letters keep the reason of the last attempt, which is the type and message of its exception unless the handler states one
- Token `cancelled` ends an attempt past its `Timeout`, at the end of a drain or after its lease is lost. The job is tried again even if its handler then completes
- `WorkerOptions` also takes `Retry` limits, the `GracePeriod` of a drain, 8 seconds unless stated, and a worker `Version`
- `Failed` receives the exception of each attempt that was not cancelled. Set it to call your logger in place of writing to standard error
- If `Failed` throws, the worker ends
- Add the `ActivitySource` named `Zirbana` to OpenTelemetry to record a span per attempt, in the trace of the sender
- `EngineException` reports an engine that ended early, with its status or signal, or wrote a line the package cannot read, and shows that line

## [02]-[TEST]

`FixtureAsync` starts a real PostgreSQL database with the schema, extensions and settings the app declares, and releases it at the end of the scope. Reference this package from the test project and `Zirbana` from the app.

```csharp
await using Fixture db = await new Engine().FixtureAsync(Resources.Db);
await using var source = NpgsqlDataSource.Create(db.Connection.PoolConnectionString);
```

- Fixtures share one server, each with a database of its own. Pass `dedicated: true` for a server of its own
- `Variables` holds the settings under the names the app reads. Pass them to `AddInMemoryCollection` or a child process to test the whole app
- Tests find the project from their output folder once `zirbana generate` ran there. Set `Directory` to run from elsewhere
- For a library without an app, state the request of the definition:

```csharp
Resource<RelationalDatabaseConnection> search = new("tests", "ZIRBANA_DB", RelationalDatabaseConnection.Read, """{"postgres":{"extensions":["pg_trgm"]}}""");
```

## [03]-[OPERATE]

```csharp
Engine engine = new() { Directory = "/srv/studio" };
ProcessTextOutput plan = await engine.RunAsync(["plan", "production", "--json"]);
if (plan.ExitStatus.ExitCode != 0) throw new InvalidOperationException(plan.StandardError);
using JsonDocument document = JsonDocument.Parse(plan.StandardOutput);
```

- `RunAsync` returns both output streams and the exit status
- Cancelling its token asks the command to stop, waits until it has and throws with its standard error
- `Command` returns the `ProcessStartInfo` of a command. Start it with `Process.Start` for a terminal, or redirect it to follow `logs`
- `Environment` adds variables to this process's own, and `Executable` selects another engine
- In an image whose `USER` does not own the app, copy it with `COPY --chmod=a+rX`, as NuGet makes the engine executable for its owner alone
