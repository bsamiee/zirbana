# [ZIRBANA_ENGINE]

`Zirbana.Engine` handles the jobs of a [Zirbana](https://github.com/bsamiee/zirbana) backend in .NET, gives tests the real services of an app and runs `zirbana` commands from a program. Zirbana runs a company's apps and their services from one definition, on a laptop and on Linux machines.

Download the [installation bundle](https://github.com/bsamiee/zirbana/blob/main/README.md#01-start). Add `<add key="local" value="vendor/zirbana" />` to `packageSources` in the repository's `NuGet.Config` and keep the packages in that repository. Replace `Mail` with the project folder.

```sh
mkdir -p vendor/zirbana
cp "$bundle"/nuget/*.nupkg vendor/zirbana/
(cd Mail && dotnet package add Zirbana.Engine --version "$version")
```

- .NET 11 or later, on Linux (x64, arm64) or a Mac with Apple silicon
- Docker for tests. [Without one](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#06-docker), Zirbana installs it

[`Zirbana`](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana/README.md) comes with this package. It reads connections and sends jobs. The definition is in [TypeScript](https://github.com/bsamiee/zirbana/blob/main/sdks/typescript/zirbana/README.md) or [Python](https://github.com/bsamiee/zirbana/blob/main/sdks/python/zirbana/README.md), whose package has the `zirbana` command.

To develop the SDK itself, [reference a checkout](#041-checkout).

## [01]-[JOBS]

`WorkAsync` runs a handler for each job of a queue the app receives. This worker prints the order and job IDs for the `mail` app's `receipts` queue.

```csharp
using System.Text.Json;
using Zirbana;
using Zirbana.MailApp;

HostApplicationBuilder builder = Host.CreateApplicationBuilder(args);
builder.Services.AddSingleton<Engine>().AddHostedService<Receipts>();
await builder.Build().RunAsync();

internal sealed record Order(string Id);

internal sealed class Receipts(Engine engine) : BackgroundService
{
    protected override Task ExecuteAsync(CancellationToken stopping) => engine.WorkAsync(
        Resources.Receipts.Read(),
        async (job, cancelled) =>
        {
            Order order = job.Payload.Deserialize<Order>()!;
            await Console.Out.WriteLineAsync($"Order {order.Id}, job {job.Id}".AsMemory(), cancelled);
        },
        new() { Slots = 10, Timeout = TimeSpan.FromMinutes(2) },
        stopping);
}
```

Jobs run at least once, and attempts of one job can overlap. For a single delivery, pass `job.Id` to a supplier that deduplicates requests for the full retry period.

- Throw to repeat a job after a wait. Return `Outcome.Retry(delay)` to choose the wait, and `Outcome.Failed(reason)` to give up
- After 5 failed attempts, which can take only 15 seconds, a job is a dead letter. Set `Retry` to survive longer outages
- Dead letters stay until an operator releases them or monitoring releases them after alert delivery
- Released letters expire after the queue's `retention` from failure, seven days by default. Unresolved effects keep the letter from expiring
- Use the queue, `--job` and `--finished` from `queue dead` to replay, release or discard a failure
- `queue replay` resets attempts and keeps the job ID and steps. Cancellation or another job's reservation of the key blocks replay
- Resolve pending effects with the supplier before `queue discard` deletes their keys and receipts
- Seeking a stream back replaces delivery history and can repeat effects
- State a `Timeout`. Without one, a handler that hangs keeps its job and slot forever
- `Slots` counts handlers. Requests that one handler makes at once share its slot, so limit them yourself
- `job.Enqueued` is the time the job arrived, also on a later attempt. Compare it with an age limit to skip stale jobs
- Pass `cancelled` on. Handlers that ignore it run on beside the next attempt
- When the host signals `stopping`, handlers have `GracePeriod` to finish, 8 seconds by default. Unfinished jobs can run again
- The drain itself signals `cancelled` only once that time is over
- For a longer wait use `SleepAsync` or `WaitAsync`, which suspend the job and let the worker go
- What a handler records and returns within `GracePeriod` after its `Timeout` still counts
- `WorkAsync` and `SubscribeAsync` wait for handlers that ignore cancellation, even after the grace period
- Allow `GracePeriod` plus one lease in `HostOptions.ShutdownTimeout` for settlement. The default grace and lease can need 38 seconds
- `WorkAsync` throws after handler cleanup if the engine exits unexpectedly. Restart depends on the host and container settings
- Set `Failed` to call your logger for a failed attempt. The worker ends if `Failed` throws
- Add the `ActivitySource` named `Zirbana` to OpenTelemetry for one span per attempt
- With a schema in `message`, `Job<ReceiptsMessage>.Payload` has the generated type, and a payload that does not match it fails before your handler runs. Without a schema it is a `JsonElement`
- `Json` states how payloads, signals and results of steps are read. Trimmed apps set the options of their `JsonSerializerContext`
- `Schedules` sends jobs at the times of a cron expression, as in `Schedules = [new("0 4 * * * [Europe/Vienna]", "digest")]`

### [01.1]-[STEPS]

Record work as steps and suspend the job without holding a slot. Here `QuoteAsync`, `AuditAsync` and `MailAsync` belong to the app.

```csharp
await engine.WorkAsync(Resources.Receipts.Read(), async (job, cancelled) =>
{
    Task<Quote> quoted = job.StepAsync("quote", () => QuoteAsync(job.Payload, cancelled));
    await Task.WhenAll(quoted, job.StepAsync("audit", () => AuditAsync(job.Payload, cancelled)));
    try
    {
        await job.WaitAsync<JsonElement>($"approved {(await quoted).Id}", TimeSpan.FromDays(2));
    }
    catch (TimeoutException)
    {
        return Outcome.Failed("Nobody approved the quote");
    }

    await job.SleepAsync(TimeSpan.FromHours(1));
    await job.StepAsync("mail", () => MailAsync(job.Payload, job.IdempotencyKey("mail"), cancelled));
    return Outcome.Completed;
}, stopping: stopping);
```

`job.IdempotencyKey(name)` gives the same key anywhere in this job, including inside nested steps and across retries. Give each distinct request a distinct name.

- Retries restart the handler and read recorded results. Ordinary steps can repeat if the worker dies before recording them
- Ordinary steps can run side by side and call other steps. Sleeps and waits begin once the worker has decoded all preceding results
- Decoding errors fail the step even when the handler catches the exception
- Calls of the same kind and name count within their enclosing step. Replaying a recorded parent skips its children
- Unfinished parents must read their recorded children again before finishing
- Handlers that branch on the time or another reading can take another branch on a retry. Record the reading in a step
- When `SleepAsync` or `WaitAsync` suspends the job, let `OperationCanceledException` pass. A recorded timeout raises `TimeoutException`
- When you catch the exception of a failed step, return `Outcome.Failed` or `Outcome.Retry`, as the attempt can no longer complete

`StepInTransactionAsync` records a result with the app's writes. Make `CompleteInTransactionAsync` the last operation to commit final writes with job completion. Give each operation an open, idle connection to the database holding the job. Use the supplied `DbTransaction` for every write and let the SDK commit or roll back.

```csharp
await engine.WorkAsync(Resources.Receipts.Read(), async (job, cancelled) =>
{
    await using (NpgsqlConnection connection = await source.OpenConnectionAsync(cancelled))
        await job.StepInTransactionAsync("reserve", connection, tx => ReserveOrderAsync(job.Payload, tx, cancelled));

    Charge payment = await job.StepExternalAsync<Charge>(
        "charge",
        (key, receipt) => FindChargeAsync(key, receipt, cancelled),
        key => ChargeOrderAsync(job.Payload, key, cancelled));

    await using (NpgsqlConnection connection = await source.OpenConnectionAsync(cancelled))
        await job.CompleteInTransactionAsync(connection, tx => RecordReceiptAsync(payment, tx, cancelled));
}, stopping: stopping);
```

`StepExternalAsync` reserves a key for this occurrence of the step under its parent before calling `ChargeOrderAsync`. Pass that key to the supplier. After an interruption, `FindChargeAsync` receives the same key and any saved receipt. It must also work when the worker lost the reply before saving a receipt.

- You can nest `StepExternalAsync` inside `StepAsync` or `StepInTransactionAsync`. Rolling back leaves the supplier request in place
- Successful lookups skip dispatch. Supplier callbacks cannot run nested steps, sleeps or waits
- Return `new EffectOutcome<Charge>.Applied(result, receipt)` for an applied charge. The receipt is optional
- Return `new EffectOutcome<Charge>.Unknown(receipt)` to retry lookup with any saved receipt. `EffectUnknownException` reports the key and receipt
- Return `new EffectOutcome<Charge>.Absent()` only when lookup confirms no request exists and repeating the request is safe
- Draining lets a lookup record a confirmed charge. The worker leaves a fresh dispatch for the next attempt
- If cancellation interrupts recording, `EffectUnknownException` carries the key and the most recent receipt
- Timeouts and expired supplier records leave the outcome unknown
- New jobs get new effect keys. Keep one charge per order in application data if resubmissions can outlive the queue key
- After a lost commit reply, the SDK reads back the step or completion
- Let the worker retry after `CommitUnknownException`, which identifies the job and delivery if the lookup fails

### [01.2]-[STREAMS]

`SubscribeAsync` runs a handler for each record of a stream. Consumers with one name share the records, and each name gets all of them. A new name begins at `From`, and a known one where it stopped.

```csharp
await engine.SubscribeAsync(
    Resources.Events.Read(),
    "thumbnails",
    (record, cancelled) => RenderAsync(record.Payload, record.Position, cancelled),
    new() { From = InitialPosition.End },
    stopping);
```

[Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) explains queues, workflows, schedules and streams. Read it before you change the [steps](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#05-workflows) of a handler, as open jobs can fail.

## [02]-[TEST]

`FixtureAsync` leases the services of an app for one scope. Each lease has data and logins of its own, which go when the scope ends. The test project references the app and this package, and the app references `Zirbana`. Read a connection by its resource:

```csharp
using Npgsql;
using Zirbana;
using Zirbana.ShopApp;

await using Fixture shop = await new Engine().FixtureAsync([Resources.Db, Resources.Receipts]);
await using NpgsqlConnection connection = new((string)shop[Resources.Db].PoolConnectionString);
await connection.OpenAsync();
await using NpgsqlTransaction transaction = await connection.BeginTransactionAsync();
await using NpgsqlCommand order = new("INSERT INTO orders (id) VALUES ('a')", connection, transaction);
await order.ExecuteNonQueryAsync();
await shop[Resources.Receipts].SendAsync(connection, new { order = "a" });
await transaction.CommitAsync();
```

Tests run at once, in one process and in many. They share servers and see their own data alone. Pass the token of the test, such as `TestContext.Current.CancellationToken` of xUnit, and its timeout ends the wait too. Declare clients after the fixture, so they close before their services go. On a new computer, the first fixture starts Docker and downloads the images of its servers, which can take minutes.

One fixture for all tests of a class is an `IAsyncLifetime` of xUnit, which the class takes as `IClassFixture<Shop>`:

```csharp
public sealed class Shop : IAsyncLifetime
{
    public Fixture Services { get; private set; } = null!;

    public async ValueTask InitializeAsync() => Services = await new Engine().FixtureAsync([Resources.Db, Resources.Receipts]);

    public ValueTask DisposeAsync() => Services.DisposeAsync();
}
```

`Variables` has the environment variables that the app reads those resources from. Pass them to an app that runs in the test process and reads `Resources.Load(name => builder.Configuration[name])`:

```csharp
await using WebApplicationFactory<Program> app = new WebApplicationFactory<Program>().WithWebHostBuilder(host =>
{
    foreach ((string name, string value) in shop.Variables) host.UseSetting(name, value);
});
```

Lease the app itself to run all its processes, with everything they use. A test can end any of them, for example a worker in the middle of a step.

```csharp
await using Fixture api = await engine.FixtureAsync(Resources.App, cancellationToken);
using HttpClient client = new() { BaseAddress = new(api[Processes.Web].Url) };
await api.CrashAsync(Processes.Worker);
```

`OwnFixtureAsync` starts servers for one fixture, which can go away and come back. `StopAsync`, `CrashAsync` and `StartAsync` keep address, logins and data. In a fixture of more than one resource, pass the one to act on.

```csharp
await using OwnFixture db = await engine.OwnFixtureAsync([Resources.Db], cancellationToken);
await db.CrashAsync();
await db.StartAsync();
```

- `Resources.Receipts.Queue` sends and receives, whichever side the app has. Lease and read it in place of `Resources.Receipts` to send to a handler or work off what the app sent
- `DisposeAsync` writes a release that failed to standard error, so the failure of the test stays the one you see. `ReleaseAsync` throws it
- `FixtureException` names what the engine refused, with its code in `Code` and the path of an invalid field in `Detail`
- For malformed connection values, inspect `ResourceException.Faults`
- Tests find the project once `zirbana generate` ran there. Tests outside of it set `Directory` of the `Engine`
- `Environment` of the `Engine` sets variables for a leased app, which otherwise has those of your first fixture
- [Development](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#05-fixtures) says what a fixture contains and what it cannot test

## [03]-[COMMANDS]

`Engine.InvokeAsync` takes typed operation arguments and returns a result or a failure with any partial result. Project commands search upward from `Directory` for the nearest definition. To use a [compiled definition](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#011-compiled_definitions) in its place, pass `definition:` with the result of `Requests.Config`. This example starts a deployment and follows its run.

```csharp
using Zirbana;
using Zirbana.Operations;

Engine engine = new() { Directory = "/srv/studio" };
var started = await engine.InvokeAsync(Requests.Apply, new() { Environment = "production", Detach = true });
switch (started)
{
    case OperationResultFailed<ApplyReport> failed:
        Console.Error.WriteLine(failed.Failure);
        break;
    case OperationResultCompleted<ApplyReport> { Result: ApplyReportReceipt { Value: var run } }:
        Console.WriteLine(run);
        var followed = await engine.InvokeAsync(Requests.RunFollow, new() { Environment = run.Environment, Id = run.Id });
        Console.WriteLine(followed);
        break;
}
```

- Keep the run's `Environment` and `Id` together. Omitting `Environment` selects `local`
- Read `Failure.Diagnostics` for messages and source positions and `Failure.Run` for an accepted run
- Cancelling a follow leaves the worker running. Use `Requests.RunCancel` to request a stop
- If the worker failed to start, review the environment's release history before retrying with `Requests.RunResume`

`Requests.RunCancel` and `Requests.RunResume` return the observed status. Use `Requests.RunFollow` to wait for the outcome. A completed call can report a failed deployment. Match `Result.Status` against `RunStateFailed` to read `Failure.Partial`.

`RunStateSucceeded`, `RunStateFailed` and `RunStateCancelled` are final even when `End` is `null`. To read more events, set `After = report.Cursor` while `report.End is { } end && report.Cursor < end`. Zero in `End` means no events. If the final sequence is unknown, save the last processed sequence and follow again once the event history is readable.

Passing an already cancelled token throws `OperationCanceledException` before launch. After launch, cancellation preserves a complete reply. For an unreadable reply, catch `OperationException` directly or find it in `OperationCanceledException.InnerException` after cancellation.

Read `ExitStatus` and `Diagnostics` from the `OperationException`. When `error.Follow is { } follow`, reconnect with `await engine.InvokeAsync(Requests.RunFollow, follow)`. Follow, resume and cancel preserve the original run and cursor before the first event. For `Requests.Apply`, pass `IProgress<Progress>` so the SDK can learn the run ID before the receipt arrives. Repeating the deployment can start another run.

Live progress can extend beyond the report page. Events this version cannot read are passed over. Behind a gap in the run sequence, later events still arrive, and `Follow.After` stays before the gap. The SDK advances `Follow.After` when `Report` returns for a `ProgressRunEvent`. With `Progress<T>`, callbacks can still be pending. Set `After` to the last sequence you processed without a gap, even when `Follow.After` is higher.

- For `Exec`, `Connect` and `Logs`, inspect `Result.ExitCode`, `Result.Signal` and `Result.Interruption` even on a completed call
- While `Requests.Up` follows local edits, read `ProgressCurrent.Current` for each process with its ports
- `ProgressSettled` says that all processes run from your latest edit, or failed on it
- `RunAsync` returns [command](https://github.com/bsamiee/zirbana/blob/main/cli/README.md) output and exit status
- `Command` returns a `ProcessStartInfo` for `Process.Start`, for `logs --follow` and commands that need a terminal

### [03.1]-[DEAD_LETTERS]

Use `Requests.QueueDead` with the queue address and order key. This example selects a single failure in a single database. The app's `ShouldReplay` reviews the cause and any pending supplier calls.

```csharp
QueueDeadInput query = new() { Address = "queue:receipts", Environment = "production", Key = orderId };
var found = await engine.InvokeAsync(Requests.QueueDead, query);
if (found is OperationResultCompleted<QueueReport<IReadOnlyList<DeadLetter>>>
    { Result.Databases: [{ Database: var database, Result: [var letter] }] } && ShouldReplay(letter))
{
    var replay = await engine.InvokeAsync(Requests.QueueReplay, new()
    {
        Address = query.Address,
        Environment = query.Environment,
        Database = database,
        Job = letter.Id,
        Finished = letter.Finished,
    });
    Console.WriteLine(replay);
}
```

`Requests.QueueDiscard` and `Requests.QueueRelease` use the same fields. Keep the exact `Finished` value. If a replayed job fails again, its new finish time distinguishes it from the earlier failure.

## [04]-[ENGINE]

Commands, workers and fixtures run in the engine, a native program. The package contains it. `Executable` of an `Engine` names another one.

- Deploy the output of `dotnet publish`. `dotnet build` copies the engine of the build computer alone, which does not run on another platform
- In a Dockerfile of your own with another `USER`, copy the app with `COPY --chmod=a+rX`. NuGet lets only the owner run the engine

See [definition versions](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md) for SDK releases the engine reads. Keep packages that handle jobs on the worker protocol of their engine.

### [04.1]-[CHECKOUT]

Add a `ProjectReference` to `sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj`. It contains no engine, so [build one](https://github.com/bsamiee/zirbana/blob/main/README.md#03-run) and state its path, as in `new Engine { Executable = "/path/to/zirbana/target/debug/zirbana" }`.

Images omit projects outside your folder and the engine built there. Run a worker on your computer with `zirbana exec app:mail -- dotnet run`.
